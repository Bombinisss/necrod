use super::*;
use crate::game::Target;
use nec_game::inventory::{ItemEdit, Reject};
use nec_proto::{
    inventory::ContainerId,
    timed_action::{self, Argument, TimedRequest},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Endpoint {
    Placed(Square, usize, i32),
    Held(i16, i32),
}

impl Endpoint {
    fn key(self) -> Key {
        let Self::Placed((x, y, z), i, sprite) = self else {
            unreachable!()
        };
        Key::Meta(format!("radio:slot:{x}:{y}:{z}:{i}:{sprite}"))
    }
    fn send(self, game: &mut Game, kind: i16, bytes: &[u8], echo: bool) {
        let mut packet = Vec::new();
        match self {
            Self::Placed((x, y, z), i, _) => {
                packet.push(1);
                for n in [x, y, z, i as i32] {
                    packet.extend(n.to_be_bytes());
                }
            }
            Self::Held(actor, id) => {
                packet.push(0);
                packet.extend(actor.to_be_bytes());
                let hands = game.hands.get(&actor).copied().unwrap_or((-1, -1));
                if hands.0 == id {
                    packet.push(1)
                } else if hands.1 == id {
                    packet.push(2)
                } else {
                    packet.push(0);
                    packet.extend(id.to_be_bytes())
                }
            }
        }
        packet.extend(kind.to_be_bytes());
        packet.extend(bytes);
        match self {
            Self::Placed(at, ..) => {
                game.announce_m8_square(at, PacketType::RadioDeviceDataState, packet)
            }
            Self::Held(actor, _) => game.push(
                if echo {
                    Target::Near
                } else {
                    Target::OthersOfPlayer(actor)
                },
                PacketType::RadioDeviceDataState,
                packet,
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    device: Endpoint,
    slot: Slot,
    insert: Option<(ContainerId, i32)>,
    previous: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Slot {
    Recording,
    Headphones,
    Battery,
}

impl Slot {
    fn state(self, d: &DeviceData) -> Option<i32> {
        match self {
            Self::Recording => Some(i32::from(d.media_index)),
            Self::Headphones => Some(d.headphone_type),
            Self::Battery if d.is_battery_powered => Some(if d.has_battery { 0 } else { -1 }),
            Self::Battery => None,
        }
    }
}

pub(super) struct Playback {
    index: i16,
    line: usize,
    due: u64,
}

fn slot_data(d: &DeviceData) -> Vec<u8> {
    let mut out = d.media_index.to_be_bytes().to_vec();
    out.push(d.media_item.is_some() as u8);
    if let Some(name) = &d.media_item {
        nec_proto::services::put_utf(&mut out, name);
    }
    out
}

fn carried(actor: i16) -> ContainerId {
    ContainerId::PlayerInventory { player: actor }
}

impl Game {
    pub(super) fn restore_slot(&self, at: Square, index: usize, sprite: i32, d: &mut DeviceData) {
        if d.media_type != 1 {
            return;
        }
        if let Some(bytes) = self
            .inventory
            .store()
            .get(&Endpoint::Placed(at, index, sprite).key())
        {
            let Ok(raw) = bytes.try_into() else { return };
            let id = i16::from_be_bytes(raw);
            if let Some(name) = self.radio.recordings.item_type(id) {
                d.media_index = id;
                d.media_item = Some(name.into());
            }
        }
    }

    fn read_device(&mut self, endpoint: Endpoint) -> Option<DeviceData> {
        match endpoint {
            Endpoint::Placed(at, index, sprite) => {
                if self.device_sprite(at, index) != Some(sprite)
                    || self.fires.burnt_sprite(at, index).is_some()
                {
                    return None;
                }
                self.placed_device(at, index, sprite)
            }
            Endpoint::Held(actor, id) => {
                self.own_inventory_item(actor, &carried(actor), id)?
                    .radio()?
                    .device
            }
        }
    }

    fn portable_update(&mut self, actor: i16, id: i32, d: DeviceData) -> Option<ItemEdit> {
        let container = carried(actor);
        let item = self.own_inventory_item(actor, &container, id)?;
        let mut radio = item.radio()?;
        radio.device = Some(d);
        Some(ItemEdit {
            container,
            remove: Some(id),
            insert: Some(item.with_radio(&radio)?),
        })
    }

    pub(in crate::game) fn is_slot_action(request: &TimedRequest) -> bool {
        matches!(
            request.kind.as_str(),
            "ISDeviceMediaAction" | "ISDeviceBatteryAction"
        ) || (request.kind == "ISRadioAction"
            && timed_action::arguments(&request.arguments).is_ok_and(|args| {
                matches!(Argument::named(&args, "mode"),Some(Argument::Text(mode))
                    if matches!(mode.as_str(),"AddHeadphones"|"RemoveHeadphones"))
            }))
    }

    pub(in crate::game) fn prepare_device_action(
        &mut self,
        actor: i16,
        req: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&req.arguments).map_err(|_| "invalid device arguments")?;
        let named = |key| Argument::named(&args, key);
        let slot = match req.kind.as_str() {
            "ISRadioAction" => Slot::Headphones,
            "ISDeviceMediaAction" => Slot::Recording,
            "ISDeviceBatteryAction" => {
                if !matches!(named("character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
                {
                    return Err("wrong battery actor");
                }
                Slot::Battery
            }
            _ => return Err("unknown device operation"),
        };
        let headphones = slot == Slot::Headphones;
        let remove = if headphones {
            match named("mode") {
                Some(Argument::Text(mode)) if mode == "AddHeadphones" => false,
                Some(Argument::Text(mode)) if mode == "RemoveHeadphones" => true,
                _ => return Err("unknown headphone operation"),
            }
        } else {
            named("isRemove")
                .and_then(Argument::boolean)
                .ok_or("missing device operation")?
        };
        let device = match named(if headphones { "device" } else { "parameter" }) {
            Some(Argument::Square(x, y, z)) if !headphones => {
                let at = (*x, *y, *z as i32);
                if !self.near_site(actor, at, 4.0) {
                    return Err("device too far");
                }
                let site = self.site(at).ok_or("unknown device square")?;
                site.sprites
                    .iter()
                    .enumerate()
                    .find_map(|(i, &sprite)| {
                        let d = self.placed_device(at, i, sprite)?;
                        // IsoGridSquare.getDeviceData resolves the first wave signal.
                        (slot == Slot::Battery || d.media_type == 1)
                            .then_some(Endpoint::Placed(at, i, sprite))
                    })
                    .ok_or("no matching radio or television")?
            }
            Some(Argument::Number(n)) if !headphones && *n == (*n as i32) as f64 => {
                Endpoint::Held(actor, *n as i32)
            }
            Some(Argument::Item(_, id)) if headphones => Endpoint::Held(actor, *id),
            _ => return Err("invalid device"),
        };
        let d = self.read_device(device).ok_or("missing device")?;
        let previous = slot.state(&d).ok_or("device lacks this slot")?;
        if (previous >= 0) != remove {
            return Err("device slot changed");
        }
        let insert = if remove {
            None
        } else {
            let Some(Argument::Item(container, id)) = named("secondaryItem") else {
                return Err("missing device item");
            };
            let mut container = container.clone();
            self.resolve_container_player(actor, &mut container);
            Some((container, *id))
        };
        let job = Job {
            device,
            slot,
            insert,
            previous,
        };
        if slot == Slot::Battery {
            self.check_radio_battery(actor, &job)?;
        }
        Ok(job)
    }

    pub(in crate::game) fn finish_device_action(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), Reject> {
        let bad = Reject::Unsupported("device or recording changed");
        let endpoint = job.device;
        if self.dead.contains(&actor)
            || matches!(endpoint,Endpoint::Placed(at,..) if !self.near_site(actor,at,4.0))
        {
            return Err(bad);
        }
        let mut d = self.read_device(endpoint).ok_or(Reject::NotInSource)?;
        if job.slot.state(&d) != Some(job.previous) {
            return Err(bad);
        }
        if job.slot == Slot::Battery {
            return self.change_radio_battery(actor, job, d);
        }
        let mut edits = vec![];
        if let Some((container, id)) = job.insert {
            let item = self
                .own_inventory_item(actor, &container, id)
                .ok_or(Reject::NotInSource)?;
            let name = &self
                .inventory
                .catalog()
                .info(item.registry_id())
                .ok_or(Reject::NotInSource)?
                .full_type;
            if job.slot == Slot::Headphones {
                d.headphone_type = match name.as_str() {
                    "Base.Headphones" => 0,
                    "Base.Earbuds" => 1,
                    _ => return Err(bad),
                };
            } else {
                let Some(index) = item.recorded_media() else {
                    return Err(bad);
                };
                if self.radio.recordings.item_type(index) != Some(name.as_str())
                    || d.media_type != u8::from(name != "Base.Disc_Retail")
                {
                    return Err(bad);
                }
                d.media_index = index;
                d.media_item = Some(name.clone());
            }
            edits.push(ItemEdit {
                container,
                remove: Some(id),
                insert: None,
            });
        } else {
            let name = if job.slot == Slot::Headphones {
                if d.headphone_type == 0 {
                    "Base.Headphones"
                } else {
                    "Base.Earbuds"
                }
            } else {
                self.radio
                    .recordings
                    .item_type(d.media_index)
                    .ok_or(Reject::NotInSource)?
            };
            let registry = self
                .inventory
                .catalog()
                .lookup(name)
                .ok_or(Reject::NotInSource)?;
            let id = self.inventory.allocate_container_id();
            let mut item = self
                .inventory
                .build_item(registry, id)
                .ok_or(Reject::NotInSource)?;
            if job.slot == Slot::Headphones {
                d.headphone_type = -1
            } else {
                item.set_recorded_media(d.media_index)
                    .ok_or(Reject::NotInSource)?;
                d.media_item = None;
                d.media_index = -1;
            }
            edits.push(ItemEdit {
                container: carried(actor),
                remove: None,
                insert: Some(item),
            });
        }
        let mut writes = vec![];
        let mut batch = edits.clone();
        match endpoint {
            Endpoint::Held(_, id) => batch.push(
                self.portable_update(actor, id, d.clone())
                    .ok_or(Reject::NotInSource)?,
            ),
            Endpoint::Placed(..) => writes.push(if d.media_index < 0 {
                StoreWrite::delete(endpoint.key())
            } else {
                StoreWrite::put(endpoint.key(), d.media_index.to_be_bytes().to_vec())
            }),
        }
        self.inventory.apply_item_edits(&batch, writes)?;
        let hands = self.hands_after_edits(actor, &edits);
        self.publish_item_edits(actor, edits);
        self.publish_edited_hands(actor, hands);
        if job.slot == Slot::Headphones {
            endpoint.send(self, 6, &d.headphone_type.to_be_bytes(), true)
        } else {
            if d.media_index < 0 {
                self.stop_playback(endpoint)
            }
            endpoint.send(self, 7, &slot_data(&d), true);
        }
        Ok(())
    }

    // RWMPower uses a separate 30-unit action. It is not the crafting recipe.
    fn check_radio_battery(&mut self, actor: i16, job: &Job) -> Result<Option<f32>, &'static str> {
        if self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor) {
            return Err("unavailable operator");
        }
        match job.device {
            Endpoint::Held(owner, id) => {
                let item = self
                    .own_inventory_item(actor, &carried(actor), id)
                    .ok_or("missing radio")?;
                if actor != owner
                    || !self
                        .inventory
                        .catalog()
                        .info(item.registry_id())
                        .is_some_and(|i| i.script.kind == "radio")
                {
                    return Err("invalid inventory radio");
                }
            }
            Endpoint::Placed((x, y, z), ..) => {
                let site = ContainerId::Floor {
                    x,
                    y,
                    z: z as i8,
                    squares: vec![],
                };
                if !self.near_site(actor, (x, y, z), 4.)
                    || !self.services.house_container_allowed(actor, &site)
                {
                    return Err("inaccessible radio");
                }
            }
        }
        let Some((container, id)) = &job.insert else {
            return Ok(None);
        };
        let cell = self
            .own_inventory_item(actor, container, *id)
            .ok_or("missing radio battery")?;
        let info = self
            .inventory
            .catalog()
            .info(cell.registry_id())
            .ok_or("unknown battery")?;
        let uses = cell
            .base_fields()
            .ok_or("invalid battery")?
            .uses
            .unwrap_or(1);
        let delta = info.script.use_delta.ok_or("invalid battery type")?;
        if info.full_type != "Base.Battery"
            || !(1..=nec_game::item_build::full_uses(Some(delta))).contains(&uses)
        {
            return Err("invalid radio battery");
        }
        Ok(Some((uses as f32 * delta).min(1.0)))
    }

    fn change_radio_battery(
        &mut self,
        actor: i16,
        job: Job,
        mut d: DeviceData,
    ) -> Result<(), Reject> {
        let power = self
            .check_radio_battery(actor, &job)
            .map_err(Reject::Unsupported)?;
        let was_on = d.is_turned_on;
        let edit = if let Some((container, id)) = job.insert {
            ItemEdit {
                container,
                remove: Some(id),
                insert: None,
            }
        } else {
            let catalog = self.inventory.catalog();
            let reg = catalog.lookup("Base.Battery").ok_or(Reject::NotInSource)?;
            let script = &catalog.info(reg).ok_or(Reject::NotInSource)?.script;
            // DeviceData.getBattery truncates maxUses * power, not power / useDelta.
            let uses = (nec_game::item_build::full_uses(script.use_delta) as f32
                * d.power_delta.clamp(0., 1.)) as i32;
            let id = self.inventory.allocate_container_id();
            let battery = self
                .inventory
                .build_item(reg, id)
                .ok_or(Reject::NotInSource)?;
            let cell = self
                .inventory
                .catalog()
                .with_item_uses(&battery, uses)
                .ok_or(Reject::NotInSource)?;
            ItemEdit {
                container: carried(actor),
                remove: None,
                insert: Some(cell),
            }
        };
        d.has_battery = power.is_some();
        d.power_delta = power.unwrap_or(0.);
        d.is_turned_on &= d.has_battery;
        let mut edits = vec![edit];
        let mut writes = vec![];
        match job.device {
            Endpoint::Held(_, id) => edits.push(
                self.portable_update(actor, id, d.clone())
                    .ok_or(Reject::NotInSource)?,
            ),
            Endpoint::Placed(at, index, sprite) => {
                writes.push(self.device_write(at, index, sprite, &d))
            }
        }
        self.inventory.apply_item_edits(&edits, writes)?;
        edits.truncate(1);
        let hands = self.hands_after_edits(actor, &edits);
        self.publish_item_edits(actor, edits);
        self.publish_edited_hands(actor, hands);
        if let Endpoint::Placed(at, index, sprite) = job.device {
            self.track_radio(at, index, sprite, &d);
        }
        let mut data = vec![u8::from(d.has_battery)];
        data.extend(d.power_delta.to_be_bytes());
        job.device.send(self, 2, &data, true);
        if was_on && !d.is_turned_on {
            self.stop_playback(job.device);
            job.device.send(self, 0, &[0], true);
        }
        self.sync_carry_change(actor);
        Ok(())
    }

    fn stop_playback(&mut self, endpoint: Endpoint) {
        if self.radios.playing.remove(&endpoint).is_some() {
            endpoint.send(self, 9, &[], true)
        }
    }

    pub(super) fn playback_command(&mut self, endpoint: Endpoint, kind: i16, d: &DeviceData) {
        if kind == 9 {
            self.stop_playback(endpoint);
            return;
        }
        if !d.is_turned_on
            || d.media_index < 0
            || self.radios.playing.contains_key(&endpoint)
            || self.radio.recordings.delay(d.media_index, 0).is_none()
        {
            return;
        }
        self.radios.playing.insert(
            endpoint,
            Playback {
                index: d.media_index,
                line: 0,
                due: self.now_ms() + 2500,
            },
        );
        endpoint.send(self, 8, &slot_data(d), true);
    }

    pub(in crate::game) fn tick_playback(&mut self, now: u64) {
        if self.radios.playing.is_empty() {
            return;
        }
        let mut active = std::mem::take(&mut self.radios.playing);
        active.retain(|&endpoint, job| {
            if now < job.due {
                return true;
            }
            if let Some(d) = self
                .read_device(endpoint)
                .filter(|d| d.is_turned_on && d.media_index == job.index)
            {
                let table = self.radio.recordings.clone();
                if let Some((guid, codes, delay)) = table.line(job.index, job.line) {
                    let audible = d.device_volume > 0.0;
                    match endpoint {
                        Endpoint::Placed(at, ..) => {
                            let mut bytes = job.index.to_be_bytes().to_vec();
                            bytes.extend((job.line as i32).to_be_bytes());
                            endpoint.send(self, 10, &bytes, true);
                            if audible {
                                for actor in self.listeners(at) {
                                    self.media_effects(actor, Some(guid), codes, now);
                                }
                            }
                        }
                        Endpoint::Held(..) => {
                            // Stock advances the CD on the listening client. Its local stat
                            // changes do not become server awards.
                            job.due = now + 1000;
                            return true;
                        }
                    }
                    job.line += 1;
                    job.due = now + delay;
                    return true;
                }
            }
            endpoint.send(self, 9, &[], true);
            false
        });
        self.radios.playing = active;
    }

    pub(super) fn portable_state(&mut self, actor: i16, mut reader: Reader<'_>) {
        if self.dead.contains(&actor) || reader.u8() != Ok(0) {
            return;
        }
        let hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let Ok(hand) = reader.u8() else { return };
        let id = match hand {
            1 => hands.0,
            2 => hands.1,
            // DeviceData sends the item ID for an attached, unheld radio.
            0 => {
                let Ok(id) = reader.i32() else { return };
                let Some(item) = self.own_inventory_item(actor, &carried(actor), id) else {
                    return;
                };
                if !item.attachment().is_some_and(|slot| slot.slot >= 0) {
                    return;
                }
                id
            }
            _ => return,
        };
        if id == -1 {
            return;
        }
        let endpoint = Endpoint::Held(actor, id);
        let Some(mut d) = self.read_device(endpoint) else {
            return;
        };
        let Ok(kind) = reader.i16() else { return };
        if hand == 0 && (!d.is_portable || !matches!(kind, 0 | 1 | 3 | 4)) {
            return;
        }
        let data = match kind {
            0 => {
                let Ok(on) = reader.bool() else { return };
                d.is_turned_on = on && d.has_battery && d.power_delta > 0.0;
                vec![d.is_turned_on as u8]
            }
            1 => {
                let Ok(channel) = reader.i32() else { return };
                if !(d.min_channel_range..=d.max_channel_range).contains(&channel) {
                    return;
                }
                d.channel = channel;
                channel.to_be_bytes().to_vec()
            }
            3 | 4 => {
                let Ok(value) = reader.f32() else { return };
                if !(0.0..=1.0).contains(&value) {
                    return;
                }
                if kind == 3 {
                    if value > d.power_delta {
                        return;
                    }
                    d.power_delta = value;
                    if value == 0.0 {
                        d.is_turned_on = false
                    }
                } else {
                    d.device_volume = value
                }
                value.to_be_bytes().to_vec()
            }
            8 | 9 => {
                if reader.finish().is_ok() {
                    self.playback_command(endpoint, kind, &d)
                }
                return;
            }
            _ => return,
        };
        if reader.finish().is_err() {
            return;
        }
        let on = d.is_turned_on;
        let Some(edit) = self.portable_update(actor, id, d) else {
            return;
        };
        if self.inventory.apply_item_edits(&[edit], vec![]).is_ok() {
            // Stock does not fan out item-ID updates. Retain the local state
            // for battery persistence and validation of subsequent speech.
            if hand != 0 {
                endpoint.send(self, kind, &data, false);
            }
            if !on {
                self.stop_playback(endpoint)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inserted_recording_survives_reload_and_one_ejection_returns_one_copy() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.radio.recordings = data.items.recordings.clone();
        game.set_world(data.world.clone());
        game.inventory.player_joined(0, "porter", 0);
        game.positions.insert(0, (10638.5, 10270.5, 0.0));
        game.positions.insert(1, (10638.5, 10270.5, 0.0));
        let at = (10639, 10270, 0);
        let sprite = data
            .world
            .tiles()
            .sprite_id("appliances_television_01_7")
            .unwrap();
        let i = game
            .site(at)
            .unwrap()
            .sprites
            .iter()
            .position(|s| *s == sprite)
            .unwrap();
        let device = Endpoint::Placed(at, i, sprite);
        let player = data.items.lookup("Base.CDplayer").unwrap();
        let radio = game.inventory.build_item(player, 123).unwrap();
        game.inventory.insert_item(&carried(0), radio).unwrap();
        let cd = Endpoint::Held(0, 123);
        game.on_television_state(0, &[0, 0, 0, 0, 0, 0, 123, 0, 0, 1]);
        assert!(!game.read_device(cd).unwrap().is_turned_on);
        game.hands.insert(0, (123, -1));
        game.on_television_state(0, &[0, 0, 1, 0, 0, 1]);
        assert!(game.read_device(cd).unwrap().is_turned_on);
        let registry = data.items.lookup("Base.VHS_Retail").unwrap();
        let mut item = game.inventory.build_item(registry, 55).unwrap();
        item.set_recorded_media(3).unwrap();
        game.inventory.insert_item(&carried(0), item).unwrap();
        let insert = Job {
            device,
            slot: Slot::Recording,
            insert: Some((carried(0), 55)),
            previous: -1,
        };
        game.finish_device_action(0, insert.clone()).unwrap();
        assert!(game.finish_device_action(0, insert).is_err());
        game.radios = RadioClock::default();
        let d = game.read_device(device).unwrap();
        assert_eq!(d.media_index, 3);
        game.playback_command(device, 8, &d);
        assert!(game.radios.playing.is_empty());
        let mut power = vec![1];
        for n in [at.0, at.1, at.2, i as i32] {
            power.extend(n.to_be_bytes())
        }
        power.extend([0, 0, 1]);
        game.on_television_state(0, &power);
        let d = game.read_device(device).unwrap();
        game.playback_command(device, 8, &d);
        game.outbox.clear();
        let due = game.radios.playing[&device].due;
        game.tick_playback(due);
        game.tick_playback(due);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|o| o.payload.ends_with(&[0, 10, 0, 3, 0, 0, 0, 0]))
                .count(),
            2
        );
        let eject = Job {
            device,
            slot: Slot::Recording,
            insert: None,
            previous: 3,
        };
        game.finish_device_action(0, eject.clone()).unwrap();
        assert!(game.finish_device_action(0, eject).is_err());
        assert!(game.radios.playing.is_empty());
        assert_eq!(game.read_device(device).unwrap().media_index, -1);
        assert_eq!(
            game.inventory
                .items_in(&carried(0))
                .unwrap()
                .iter()
                .filter(|v| v.recorded_media() == Some(3))
                .count(),
            1
        );
    }

    #[test]
    fn power_panel_preserves_charge_and_commits_the_battery_with_the_radio() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 42));
        game.set_world(data.world.clone());
        game.prepare_character(0, "radio", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(0, 0);
        let pos = (10639.5, 10271.5, 0.);
        assert!(game.player_ready(0, pos));
        let reg = game
            .inventory
            .catalog()
            .lookup("Base.WalkieTalkie1")
            .unwrap();
        let radio = game.inventory.build_item(reg, 298047465).unwrap();
        game.inventory.insert_item(&carried(0), radio).unwrap();
        let held = Endpoint::Held(0, 298047465);
        let decode = |hex: &str| {
            let frame: Vec<_> = (0..hex.len())
                .step_by(2)
                .map(|p| u8::from_str_radix(&hex[p..p + 2], 16).unwrap())
                .collect();
            timed_action::NetTimedAction::decode(&frame)
                .unwrap()
                .request
                .unwrap()
        };
        // stock44 radioTakeNow/radioInsert, RWMPower on a carried, unheld radio.
        let take = decode(concat!(
            "080100000015495344657669636542617474657279416374696f6e000000000004010009636861",
            "72616374657208000000010008697352656d6f7665050101000d7365636f6e646172794974656d",
            "1b010009706172616d657465720241b1c3d7e9000000",
        ));
        let mut put = decode(concat!(
            "090100000015495344657669636542617474657279416374696f6e000000000004010009636861",
            "72616374657208000000010008697352656d6f7665050001000d7365636f6e646172794974656d",
            "06070000190f7763010009706172616d657465720241b1c3d7e9000000",
        ));
        assert!(Game::is_slot_action(&take));
        assert!(game.prepare_device_action(1, &take).is_err());
        assert!(game.prepare_device_action(0, &put).is_err());
        let job = game.prepare_device_action(0, &take).unwrap();
        let baseline = game.inventory.items_in(&carried(0)).unwrap();
        game.outbox.clear();
        fail();
        assert!(game.finish_device_action(0, job.clone()).is_err());
        assert_eq!(baseline, game.inventory.items_in(&carried(0)).unwrap());
        assert!(game.outbox.is_empty());
        game.finish_device_action(0, job.clone()).unwrap();
        assert!(game.finish_device_action(0, job).is_err());
        assert!(!game.read_device(held).unwrap().has_battery);
        let battery = game.inventory.catalog().lookup("Base.Battery").unwrap();
        let cell = game
            .inventory
            .items_in(&carried(0))
            .unwrap()
            .into_iter()
            .find(|it| it.registry_id() == battery)
            .unwrap();
        assert_eq!(cell.base_fields().unwrap().uses, Some(142));
        let at = put
            .arguments
            .windows(4)
            .position(|w| w == 420444003_i32.to_be_bytes())
            .unwrap();
        put.arguments[at..at + 4].copy_from_slice(&cell.id().to_be_bytes());
        let insert = game.prepare_device_action(0, &put).unwrap();
        let mut wrong = insert.clone();
        wrong.insert = Some((carried(1), cell.id()));
        assert!(game.finish_device_action(0, wrong).is_err());
        game.finish_device_action(0, insert.clone()).unwrap();
        assert!(game.finish_device_action(0, insert).is_err());
        let state = game.read_device(held).unwrap();
        assert!(state.has_battery);
        assert_eq!(state.power_delta, 142. * 0.007);
        assert!(game.own_inventory_item(0, &carried(0), cell.id()).is_none());

        // The placed radio keeps battery presence separately from an installed empty cell.
        let square = (10639, 10271, 0);
        let sprite = game.site(square).unwrap().sprites[3];
        let placed = Endpoint::Placed(square, 3, sprite);
        let mut d = game.read_device(placed).unwrap();
        d.is_turned_on = true;
        d.power_delta = 0.994;
        let key = state_key(square, 3, sprite);
        let mut legacy = vec![1];
        legacy.extend(d.channel.to_be_bytes());
        legacy.extend(d.device_volume.to_be_bytes());
        legacy.extend(d.power_delta.to_be_bytes());
        legacy.extend(((game.world_age * 60.).floor() as i64).to_be_bytes());
        game.inventory
            .store_mut()
            .commit(&[StoreWrite::put(key.clone(), legacy.clone())])
            .unwrap();
        assert!(game.read_device(placed).unwrap().has_battery);
        let job = Job {
            device: placed,
            slot: Slot::Battery,
            insert: None,
            previous: 0,
        };
        game.positions.insert(0, (10649.5, 10271.5, 0.));
        assert!(game.finish_device_action(0, job.clone()).is_err());
        game.positions.insert(0, pos);
        game.outbox.clear();
        fail();
        assert!(game.finish_device_action(0, job.clone()).is_err());
        assert_eq!(
            game.inventory.store().get(&key).unwrap().as_slice(),
            legacy.as_slice()
        );
        assert!(game.outbox.is_empty());
        game.finish_device_action(0, job.clone()).unwrap();
        let empty = game.read_device(placed).unwrap();
        assert!(!empty.has_battery && !empty.is_turned_on && empty.power_delta == 0.);
        assert!(game.finish_device_action(0, job).is_err());
        let cell = game
            .inventory
            .items_in(&carried(0))
            .unwrap()
            .into_iter()
            .find(|it| it.registry_id() == battery)
            .unwrap();
        assert_eq!(cell.base_fields().unwrap().uses, Some(141));
        let put = Job {
            device: placed,
            slot: Slot::Battery,
            insert: Some((carried(0), cell.id())),
            previous: -1,
        };
        game.finish_device_action(0, put).unwrap();
        let loaded = game.read_device(placed).unwrap();
        assert!(loaded.has_battery && !loaded.is_turned_on);
        assert_eq!(loaded.power_delta, 141. * 0.007);
    }
}
