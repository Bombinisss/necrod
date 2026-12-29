use super::{Game, medical::crafting::craft_skill_level, room_lights::fixture_key};
use nec_game::inventory::ItemEdit;
use nec_persist::{Key, StoreWrite};
use nec_proto::{
    PacketType,
    inventory::ContainerId,
    item::ItemRecord,
    map_object::LampSettings,
    timed_action::{self, Argument, DURATION_UNIT_MS, ObjectRef, TimedRequest},
};
use serde::{Deserialize, Serialize};

type At = (i32, i32, i32);
const PREFIX: &str = "lamp:settings:";

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    object: ObjectRef,
    mode: String,
    input: Option<(ContainerId, i32)>,
    pub duration: i64,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    at: At,
    sprite: i32,
    minute: i64,
    battery_mode: bool,
    charge: Option<f32>,
    bulb: Option<String>,
    rgb: [f32; 3],
}

fn key(at: At, sprite: i32) -> String {
    format!("{PREFIX}{}:{}:{}:{sprite}", at.0, at.1, at.2)
}

impl Saved {
    fn settings(self) -> LampSettings {
        LampSettings {
            use_battery: self.battery_mode,
            has_battery: self.charge.is_some(),
            power: self.charge.unwrap_or(0.0),
            bulb: self.bulb,
            ..LampSettings::new(self.rgb)
        }
    }
}

fn writes(
    at: At,
    sprite: i32,
    minute: i64,
    active: bool,
    lamp: &LampSettings,
) -> Result<Vec<StoreWrite>, &'static str> {
    let saved = Saved {
        at,
        sprite,
        minute,
        battery_mode: lamp.use_battery,
        charge: lamp.has_battery.then_some(lamp.power),
        bulb: lamp.bulb.clone(),
        rgb: lamp.color,
    };
    Ok(vec![
        StoreWrite::put(
            Key::Meta(key(at, sprite)),
            serde_json::to_vec(&saved).map_err(|_| "invalid lamp state")?,
        ),
        StoreWrite::put(Key::Meta(fixture_key(at, sprite)), vec![active as u8]),
    ])
}

fn position(obj: ObjectRef) -> At {
    (obj.x, obj.y, i32::from(obj.z))
}

impl Game {
    /// SyncCustomLightSettingsPacket.processServer accepts only bulb loss.
    /// The client also sends its local battery, RGB and switch values.
    /// Never apply those values to the server's copy.
    pub fn on_lamp_bulb_loss(&mut self, actor: i16, bytes: &[u8]) {
        // Placed NetObject, five flags (last is hasBulb), five floats.
        let Ok(packet) = <&[u8; 37]>::try_from(bytes) else { return };
        if packet[0] != 1 || packet[16] != 0 || packet[12..16].iter().any(|&v| v > 1) {
            return;
        }
        let obj = ObjectRef {
            index: i16::from_be_bytes([packet[1], packet[2]]),
            x: i32::from_be_bytes(packet[3..7].try_into().unwrap()),
            y: i32::from_be_bytes(packet[7..11].try_into().unwrap()),
            z: packet[11] as i8,
        };
        let at = position(obj);
        if !self.contact_site_exists(at, Some(i32::from(obj.index))) {
            return;
        }
        let Some(sprite) = self.site(at).and_then(|s| s.sprites.get(obj.index as usize).copied())
            else { return };
        let Some(rgb) = self.map.as_ref().and_then(|m| m.tiles().fixture_light(sprite))
            .and_then(|f| f.bulb_color) else { return };
        let mut lamp = self.lamp_settings(at, sprite, rgb);
        if lamp.bulb.take().is_none() {
            return;
        }

        let owner = self.connection_owner(actor);
        let mut distance = f32::INFINITY;
        let mut recipients = std::collections::BTreeSet::new();
        for (&id, &(x, y, _)) in &self.positions {
            let peer = self.connection_owner(id);
            let dx = x - obj.x as f32;
            let dy = y - obj.y as f32;
            if peer == owner {
                distance = distance.min(dx.hypot(dy));
            } else if dx.abs().max(dy.abs()) <= f32::from(self.player_relevant_range(peer)) * 8.0 {
                recipients.insert(peer);
            }
        }
        let range = f32::from(self.player_relevant_range(owner)) * 8.0 * 1.2;
        if distance > range {
            self.report_hit_validation(actor, "HitLongDistance", "SyncCustomLightSettingsPacket",
                &format!("distance={distance:.6} > range={range:.6}"));
            return;
        }
        let active = self.fixture_light_active(at, sprite);
        // IsoLightSwitch.update turns an active lamp off as soon as the
        // bulb is missing. Commit the final state atomically.
        let Ok(changes) = writes(at, sprite, self.lamp_time(), false, &lamp) else { return };
        if self.inventory.store_mut().commit(&changes).is_err() {
            return;
        }
        self.track_lamp(at, sprite, false);
        self.generator_load_changes.insert(at);
        for peer in recipients {
            self.push(super::Target::Player(peer), PacketType::SyncCustomLightSettings, lamp.sync(obj, active));
        }
        if active {
            // syncCustomizedSettings(null) also updates the reporting client.
            self.push(super::Target::Near, PacketType::SyncCustomLightSettings, lamp.sync(obj, false));
        }
    }

    fn lamp_time(&self) -> i64 {
        (self.world_age * 60.0).floor() as i64
    }

    pub(super) fn lamp_settings(&self, at: At, sprite: i32, color: [f32; 3]) -> LampSettings {
        self.inventory
            .store()
            .meta(&key(at, sprite))
            .and_then(|b| serde_json::from_slice::<Saved>(&b).ok())
            .map(Saved::settings)
            .unwrap_or_else(|| LampSettings::new(color))
    }

    pub(super) fn set_lamp_active(
        &mut self,
        at: At,
        sprite: i32,
        color: Option<[f32; 3]>,
        active: bool,
    ) -> bool {
        let Some(rgb) = color else {
            return self.appliance_powered(at)
                && self
                    .inventory
                    .store_mut()
                    .set_meta(&fixture_key(at, sprite), &[active as u8])
                    .is_ok();
        };
        let lamp = self.lamp_settings(at, sprite, rgb);
        if active
            && (lamp.bulb.is_none()
                || if lamp.use_battery {
                    !lamp.has_battery || lamp.power <= 0.0
                } else {
                    !self.appliance_powered(at)
                })
        {
            return false;
        }
        let Ok(changes) = writes(at, sprite, self.lamp_time(), active, &lamp) else {
            return false;
        };
        if self.inventory.store_mut().commit(&changes).is_err() {
            return false;
        }
        self.track_lamp(at, sprite, active && lamp.use_battery);
        true
    }

    fn track_lamp(&mut self, at: At, sprite: i32, draining: bool) {
        if draining {
            self.draining_lamps.insert(key(at, sprite));
        } else {
            self.draining_lamps.remove(&key(at, sprite));
        }
    }

    pub(super) fn prepare_lamp_action(
        &mut self,
        actor: i16,
        req: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&req.arguments).map_err(|_| "invalid lamp arguments")?;
        let Some(Argument::Text(mode)) = Argument::named(&args, "mode") else {
            return Err("missing lamp mode");
        };
        let Some(Argument::Object(object)) = Argument::named(&args, "lightswitch") else {
            return Err("missing lamp");
        };
        let units = match mode.as_str() {
            "AddLightBulb" | "RemoveLightBulb" => 120,
            "AddBattery" | "RemoveBattery" => 60,
            "ModifyLamp" => 300,
            _ => return Err("unknown lamp mode"),
        };
        let input = if matches!(mode.as_str(), "AddLightBulb" | "AddBattery" | "ModifyLamp") {
            let Some(Argument::Item(c, id)) = Argument::named(&args, "item") else {
                return Err("missing lamp input");
            };
            let mut container = c.clone();
            self.resolve_container_player(actor, &mut container);
            Some((container, *id))
        } else {
            None
        };
        let job = Job {
            object: *object,
            mode: mode.clone(),
            input,
            duration: units * DURATION_UNIT_MS,
        };
        self.check_lamp(actor, &job)?;
        Ok(job)
    }

    fn check_lamp(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<(i32, LampSettings, Option<ItemRecord>), &'static str> {
        let at = position(job.object);
        if !self.near_site(actor, at, 2.5) {
            return Err("lamp is out of reach");
        }
        let sprite = self
            .site(at)
            .and_then(|sq| sq.sprites.get(job.object.index as usize).copied())
            .ok_or("lamp missing")?;
        let rgb = self
            .map
            .as_ref()
            .and_then(|map| map.tiles().fixture_light(sprite))
            .and_then(|f| f.bulb_color)
            .ok_or("lamp cannot be modified")?;
        let lamp = self.lamp_settings(at, sprite, rgb);
        let item = job
            .input
            .as_ref()
            .and_then(|(c, id)| self.own_inventory_item(actor, c, *id));
        let name = item
            .as_ref()
            .and_then(|i| self.inventory.catalog().info(i.registry_id()))
            .map_or("", |i| i.full_type.as_str());
        let valid = match job.mode.as_str() {
            "AddLightBulb" => lamp.bulb.is_none() && name.starts_with("Base.LightBulb"),
            "RemoveLightBulb" => lamp.bulb.is_some(),
            "ModifyLamp" => {
                !lamp.use_battery
                    && name == "Base.ElectronicsScrap"
                    && self
                        .bodies
                        .get(&actor)
                        .is_some_and(|b| craft_skill_level(&b.condition, "Electricity") >= 5)
            }
            "AddBattery" => lamp.use_battery && !lamp.has_battery && name == "Base.Battery",
            "RemoveBattery" => lamp.use_battery && lamp.has_battery,
            _ => false,
        };
        if !valid {
            return Err("lamp state, skill or item changed");
        }
        Ok((sprite, lamp, item))
    }
    pub(super) fn finish_lamp_action(&mut self, actor: i16, job: Job) -> Result<(), &'static str> {
        let at = position(job.object);
        let (sprite, mut lamp, item) = self.check_lamp(actor, &job)?;
        let mut active = self.fixture_light_active(at, sprite);
        let edit = if let Some((container, id)) = job.input {
            let item = item.ok_or("lamp item missing")?;
            let info = self
                .inventory
                .catalog()
                .info(item.registry_id())
                .ok_or("lamp item missing")?;
            match job.mode.as_str() {
                "AddLightBulb" => {
                    lamp.bulb = Some(info.full_type.clone());
                    let packed = item.packed_rgb().ok_or("invalid bulb color")?;
                    let rgb = if packed == [127; 3] {
                        info.script.color_rgb
                    } else {
                        packed.map(|b| b.wrapping_add(128))
                    };
                    lamp.color = rgb.map(|v| f32::from(v) / 255.0);
                }
                "ModifyLamp" => {
                    lamp.use_battery = true;
                    active = false;
                }
                "AddBattery" => {
                    let uses = item
                        .base_fields()
                        .ok_or("invalid battery")?
                        .uses
                        .unwrap_or(1);
                    lamp.power = (uses as f32
                        * info.script.use_delta.ok_or("missing battery delta")?)
                    .clamp(0.0, 1.0);
                    lamp.has_battery = true;
                }
                _ => return Err("unexpected lamp item"),
            }
            ItemEdit {
                container,
                remove: Some(id),
                insert: None,
            }
        } else {
            let battery = job.mode == "RemoveBattery";
            let name = if battery {
                "Base.Battery".to_owned()
            } else {
                lamp.bulb.take().ok_or("no bulb")?
            };
            let reg = self
                .inventory
                .catalog()
                .lookup(&name)
                .ok_or("unknown lamp part")?;
            let id = self.inventory.allocate_container_id();
            let part = self
                .inventory
                .build_item(reg, id)
                .ok_or("cannot create lamp part")?;
            let part = if battery {
                let delta = self
                    .inventory
                    .catalog()
                    .info(reg)
                    .and_then(|i| i.script.use_delta)
                    .ok_or("missing battery delta")?;
                let uses = ((1.0 / delta).floor() * lamp.power) as i32;
                lamp.power = 0.0;
                lamp.has_battery = false;
                self.inventory.catalog().with_item_uses(&part, uses)
            } else {
                part.with_packed_rgb(lamp.color.map(|f| (f * 255.0 - 128.0) as i8 as u8))
            }
            .ok_or("invalid lamp part")?;
            active = false;
            ItemEdit {
                container: ContainerId::PlayerInventory { player: actor },
                remove: None,
                insert: Some(part),
            }
        };
        let mut changes = writes(at, sprite, self.lamp_time(), active, &lamp)?;
        let hands = edit.remove.and_then(|id| {
            self.hands
                .get(&actor)
                .copied()
                .filter(|(p, s)| *p == id || *s == id)
                .map(|(p, s)| (if p == id { -1 } else { p }, if s == id { -1 } else { s }))
        });
        if let Some(pair) = hands {
            changes.push(
                self.bodies
                    .get(&actor)
                    .and_then(|b| self.profile_write_with_hands(actor, b, pair))
                    .ok_or("lamp profile unavailable")?,
            );
        }
        self.inventory
            .apply_item_edits(std::slice::from_ref(&edit), changes)
            .map_err(|_| "lamp edit failed")?;
        self.track_lamp(at, sprite, active && lamp.use_battery);
        self.publish_item_edits(actor, vec![edit]);
        if let Some(pair) = hands {
            self.hands.insert(actor, pair);
            self.send_equip(actor, super::Target::Near);
        }
        self.generator_load_changes.insert(at);
        self.announce_m8_square(
            at,
            PacketType::SyncCustomLightSettings,
            lamp.sync(job.object, active),
        );
        Ok(())
    }

    pub(super) fn tick_lamps(&mut self) {
        let now = self.lamp_time();
        if self.lamp_minute == Some(now) {
            return;
        }
        // Discover running lamps once per save load. Avoid scanning all world
        // metadata every game minute when almost every lamp is idle.
        if self.lamp_minute.is_none() {
            let Ok(entries) = self.inventory.store().meta_entries(PREFIX) else {
                return;
            };
            for (name, bytes) in entries {
                if let Ok(saved) = serde_json::from_slice::<Saved>(&bytes) {
                    if saved.battery_mode && self.fixture_light_active(saved.at, saved.sprite) {
                        self.draining_lamps.insert(name);
                    }
                }
            }
        }
        self.lamp_minute = Some(now);
        for name in self.draining_lamps.clone() {
            let Some(bytes) = self.inventory.store().meta(&name) else {
                continue;
            };
            let Ok(saved) = serde_json::from_slice::<Saved>(&bytes) else {
                continue;
            };
            let Saved {
                at, sprite, minute, ..
            } = saved;
            if !saved.battery_mode || minute >= now || !self.fixture_light_active(at, sprite) {
                continue;
            }
            let Some(index) = self
                .site(at)
                .and_then(|sq| sq.sprites.iter().position(|&s| s == sprite))
            else {
                continue;
            };
            let mut lamp = saved.settings();
            lamp.power = (lamp.power - lamp.delta * (now - minute) as f32).max(0.0);
            let active = lamp.power > 0.0 && lamp.has_battery && lamp.bulb.is_some();
            let Ok(changes) = writes(at, sprite, now, active, &lamp) else {
                continue;
            };
            if self.inventory.store_mut().commit(&changes).is_err() {
                continue;
            }
            if !active {
                self.draining_lamps.remove(&name);
                self.generator_load_changes.insert(at);
            }
            let obj = ObjectRef {
                x: at.0,
                y: at.1,
                z: at.2 as i8,
                index: index as i16,
            };
            self.announce_m8_square(
                at,
                PacketType::SyncCustomLightSettings,
                lamp.sync(obj, active),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lamp_bulb_loss_rechecks_range_preserves_settings_and_extinguishes_once() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-bulb-loss-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let open = || {
            let store = nec_persist::SqliteStore::open(&path).unwrap();
            let mut game = Game::new(data.inventory(Box::new(store), 417));
            game.set_world(data.world.clone());
            game
        };
        let mut game = open();
        let obj = ObjectRef { x: 10744, y: 9415, z: 0, index: 3 };
        let at = position(obj);
        let sprite = game.site(at).unwrap().sprites[3];
        let color = data.world.tiles().fixture_light(sprite).unwrap().bulb_color.unwrap();
        let mut expected = LampSettings::new(color);
        expected.has_battery = true;
        expected.power = 0.73;
        game.inventory.store_mut().commit(&writes(at, sprite, 0, true, &expected).unwrap()).unwrap();
        game.positions.insert(1, (10900., 9415., 0.));
        game.positions.insert(2, (10745., 9415., 0.));
        game.positions.insert(3, (10900., 9415., 0.));
        let mut client = LampSettings::new([0.1, 0.2, 0.3]);
        client.bulb = None;
        let request = client.sync(obj, false);
        game.on_lamp_bulb_loss(1, &request);
        game.positions.insert(1, (10745., 9415., 0.));
        game.on_lamp_bulb_loss(1, &expected.sync(obj, false));
        game.on_lamp_bulb_loss(1, &request[..36]);
        game.on_lamp_bulb_loss(1, &client.sync(ObjectRef { index: 0, ..obj }, false));
        assert!(game.outbox.is_empty());
        assert!(game.lamp_settings(at, sprite, color).bulb.is_some());
        game.on_lamp_bulb_loss(1, &request);
        game.on_lamp_bulb_loss(1, &request);
        expected.bulb = None;
        assert_eq!(game.outbox.len(), 2);
        assert!(matches!(game.outbox[0].target, super::super::Target::Player(2)));
        assert_eq!(game.outbox[0].kind, PacketType::SyncCustomLightSettings);
        assert_eq!(game.outbox[0].payload, expected.sync(obj, true));
        assert!(matches!(game.outbox[1].target, super::super::Target::Near));
        assert_eq!(game.outbox[1].payload, expected.sync(obj, false));
        drop(game);
        let game = open();
        assert_eq!(game.lamp_settings(at, sprite, color).sync(obj, game.fixture_light_active(at, sprite)),
            expected.sync(obj, false));
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn lamp_inventory_skill_recheck_reload_and_discharge() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let path = std::env::temp_dir().join(format!(
            "necrod-lamp-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let open = || {
            let mut game = Game::new(data.inventory(
                Box::new(nec_persist::SqliteStore::open(&path).unwrap()),
                417,
            ));
            game.set_world(data.world.clone());
            game.prepare_character(1, "lamp-owner", 0, &[], &[], &[])
                .unwrap();
            game.positions.insert(1, (10745.5, 9415.5, 0.0));
            game
        };
        let mut game = open();
        let root = ContainerId::PlayerInventory { player: 1 };
        let obj = ObjectRef {
            x: 10744,
            y: 9415,
            z: 0,
            index: 3,
        };
        let at = position(obj);
        let sprite = game.site(at).unwrap().sprites[3];
        let color = data
            .world
            .tiles()
            .fixture_light(sprite)
            .unwrap()
            .bulb_color
            .unwrap();
        let job = |name: &str, input: Option<i32>| Job {
            object: obj,
            mode: name.into(),
            input: input.map(|id| (root.clone(), id)),
            duration: 0,
        };
        for (id, name) in [
            (71, "Base.LightBulbRed"),
            (72, "Base.ElectronicsScrap"),
            (73, "Base.Battery"),
        ] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(reg, id).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
        }
        let take = job("RemoveLightBulb", None);
        game.finish_lamp_action(1, take.clone()).unwrap();
        assert!(game.finish_lamp_action(1, take).is_err());
        assert!(!game.set_lamp_active(at, sprite, Some(color), true));
        game.finish_lamp_action(1, job("AddLightBulb", Some(71)))
            .unwrap();
        assert_eq!(game.lamp_settings(at, sprite, color).color, [1., 0., 0.]);
        let modify = job("ModifyLamp", Some(72));
        assert!(game.finish_lamp_action(1, modify.clone()).is_err());
        assert!(game.own_inventory_item(1, &root, 72).is_some());
        game.bodies
            .get_mut(&1)
            .unwrap()
            .condition
            .set_skill_level("Electricity", 5);
        game.finish_lamp_action(1, modify).unwrap();
        assert!(!game.set_lamp_active(at, sprite, Some(color), true));
        game.finish_lamp_action(1, job("AddBattery", Some(73)))
            .unwrap();
        game.world_age = 5.;
        assert!(game.set_lamp_active(at, sprite, Some(color), true));
        drop(game);
        let mut game = open();
        assert!(game.fixture_light_active(at, sprite));
        let state = game.lamp_settings(at, sprite, color);
        assert_eq!(state.bulb.as_deref(), Some("Base.LightBulbRed"));
        assert!((state.power - 0.994).abs() < 0.00001);
        game.world_age = 6.;
        game.tick_lamps();
        assert!((game.lamp_settings(at, sprite, color).power - 0.979).abs() < 0.00001);
        game.world_age = 80.;
        game.tick_lamps();
        assert!(!game.fixture_light_active(at, sprite));
        assert_eq!(game.lamp_settings(at, sprite, color).power, 0.);
        game.finish_lamp_action(1, job("RemoveBattery", None))
            .unwrap();
        assert!(!game.lamp_settings(at, sprite, color).has_battery);
        drop(game);
        std::fs::remove_file(path).unwrap();
    }
}
