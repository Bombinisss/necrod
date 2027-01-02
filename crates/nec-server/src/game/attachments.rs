use std::path::Path;

use nec_game::inventory::{ItemEdit, Reject};
use nec_persist::StoreWrite;
use nec_proto::equip::{encode_attachment, AttachmentRequest, HotbarFields};
use nec_proto::inventory::{ContainerId, TransactionEntry};
use nec_proto::item::{ItemAttachment, ItemRecord};
use nec_proto::timed_action::{arguments, Argument, TimedRequest};
use nec_proto::PacketType;

use super::{Effect, Game, Target};

#[derive(Default)]
pub(super) struct LightClock {
    minute: Option<u8>,
    // Packet 136 carries the owner's integer as well as a lossy fraction.
    // Remember only an integer already covered by the pre-conversion charge.
    reported: Option<i32>,
    // A reactivation echo can put the owner back one use ahead of its
    // immediately following stats report. Consume that overlap only once.
    relit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AttachHotbar {
    pub item: i32,
    clear: (bool, bool),
}

pub(super) const ATTACH_CONNECT_MS: u64 = 250;

fn valid_slot_type(name: &str) -> bool {
    !name.is_empty() && name.len() <= 128 && !name.chars().any(char::is_control)
}

pub(super) fn stock_locations(media: &Path) -> Vec<String> {
    let file = media.join("lua/shared/NPCs/AttachedLocations.lua");
    let Ok(lua) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    let Some((_, human)) = lua.split_once("local group = AttachedLocations.getGroup(\"Human\")")
    else {
        return Vec::new();
    };
    human
        .lines()
        .filter_map(|line| {
            line.strip_prefix("group:getOrCreateLocation(\"")?
                .split_once("\")")
                .map(|(name, _)| name.to_owned())
        })
        .collect()
}

impl Game {
    pub(crate) fn load_attachment_locations(&mut self, media: Option<&Path>) {
        self.attachment_locations = media.map_or_else(Vec::new, stock_locations);
    }

    pub(super) fn attachment_links(&self, items: &[ItemRecord]) -> Vec<(String, i32)> {
        let mut links: Vec<_> = items
            .iter()
            .filter_map(|item| {
                let location = item.attachment()?.model;
                self.attachment_locations
                    .contains(&location)
                    .then(|| (location, item.id()))
            })
            .collect();
        links.sort_by_key(|(location, _)| {
            self.attachment_locations
                .iter()
                .position(|name| name == location)
        });
        links.dedup_by(|left, right| left.0 == right.0);
        links
    }

    pub(super) fn restore_attachment_links(&mut self, actor: i16, items: &[ItemRecord]) {
        let links = self.visible_attachment_links(actor, items);
        self.player_attachments.insert(actor, links);
    }

    pub(super) fn visible_attachment_links(
        &self,
        actor: i16,
        items: &[ItemRecord],
    ) -> Vec<(String, i32)> {
        let (main, off) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        self.attachment_links(items)
            .into_iter()
            .filter(|(_, id)| {
                *id != main && *id != off && !self.suppressed_hotbar_models.contains(&(actor, *id))
            })
            .collect()
    }

    fn sync_attachment_models(&mut self, actor: i16, items: &[ItemRecord]) {
        let links = self.visible_attachment_links(actor, items);
        let previous = self
            .player_attachments
            .insert(actor, links.clone())
            .unwrap_or_default();
        for (location, _) in previous.iter().filter(|link| !links.contains(link)) {
            self.send_attachment(actor, location, None);
        }
        for (location, id) in links.iter().filter(|link| !previous.contains(link)) {
            let item = items.iter().find(|item| item.id() == *id);
            self.send_attachment(actor, location, item);
        }
    }

    pub(super) fn refresh_attachment_models(&mut self, actor: i16) {
        if let Some(data) = self.inventory.player_inventory(actor) {
            self.sync_attachment_models(actor, &data.items);
        }
    }

    pub(super) fn set_hotbar_aware_hands(&mut self, actor: i16, hands: (i32, i32)) -> bool {
        let previous = self.hands.insert(actor, hands).unwrap_or((-1, -1));
        // The committed grip now suppresses the model. A later put-away can
        // show it again, even if the normal model packet reaches us first.
        self.suppressed_hotbar_models.remove(&(actor, hands.0));
        self.suppressed_hotbar_models.remove(&(actor, hands.1));
        if previous == hands {
            return false;
        }
        for action in self
            .timed
            .iter_mut()
            .filter(|action| action.online_id == actor)
        {
            if let Effect::AttachHotbar(job) = &mut action.effect {
                job.clear.0 &= hands.0 == previous.0;
                job.clear.1 &= hands.1 == previous.1;
            }
        }
        true
    }

    pub(super) fn hand_profile_write(
        &self,
        actor: i16,
        hands: (i32, i32),
    ) -> Result<StoreWrite, Reject> {
        self.bodies
            .get(&actor)
            .and_then(|body| self.profile_write_with_hands(actor, body, hands))
            .ok_or(Reject::Unsupported("missing equipped player's profile"))
    }

    pub(super) fn hands_after_transfer(
        &self,
        actor: i16,
        entries: &[TransactionEntry],
    ) -> Option<(i32, i32)> {
        let before = *self.hands.get(&actor)?;
        let root = ContainerId::PlayerInventory { player: actor };
        let keep = |id| {
            // A validated batch applies its moves in order. A round trip
            // through another container can still end in the main inventory.
            if id != -1
                && entries
                    .iter()
                    .any(|item| item.item_id == id && item.source == root)
                && entries
                    .iter()
                    .rfind(|item| item.item_id == id)
                    .is_some_and(|item| item.destination != root)
            {
                -1
            } else {
                id
            }
        };
        let after = (keep(before.0), keep(before.1));
        (after != before).then_some(after)
    }

    pub(super) fn transferred_attachment_links(&mut self, actor: i16, ids: &[i32]) {
        self.suppressed_hotbar_models
            .retain(|(owner, item)| *owner != actor || !ids.contains(item));
        let forget_completed = self
            .completed_hotbar_attach
            .get(&actor)
            .is_some_and(|(_, item)| ids.contains(item));
        if forget_completed {
            self.completed_hotbar_attach.remove(&actor);
        }
        // A same-container move keeps its fields. A real departure clears
        // them in the transfer, even if the same batch returns the item.
        self.refresh_attachment_models(actor);
    }

    pub(super) fn cancel_hotbar_draw(&mut self, actor: i16, item: i32) {
        if self.suppressed_hotbar_models.remove(&(actor, item)) {
            self.refresh_attachment_models(actor);
        }
    }

    pub(super) fn prepare_hotbar_attach(
        &mut self,
        actor: i16,
        action_id: i8,
        request: &TimedRequest,
    ) -> Result<AttachHotbar, &'static str> {
        if self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || !self.positions.contains_key(&actor)
        {
            return Err("hotbar actor is unavailable");
        }
        let args = arguments(&request.arguments).map_err(|_| "invalid hotbar action arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, slot))
            if (*slot == u8::MAX && *id == actor) || self.slots.get(&actor) == Some(&i16::from(*slot)))
        {
            return Err("hotbar action names another actor");
        }
        let Some(Argument::Item(source, item)) = Argument::named(&args, "item") else {
            return Err("missing hotbar item");
        };
        let Some(Argument::Text(model)) = Argument::named(&args, "slot") else {
            return Err("missing hotbar model");
        };
        let Some(slot) = Argument::named(&args, "slotIndex").and_then(Argument::number) else {
            return Err("missing hotbar slot index");
        };
        let Some(Argument::Table(slot_definition)) = Argument::named(&args, "slotDef") else {
            return Err("missing hotbar slot definition");
        };
        let Some(Argument::Text(slot_type)) = Argument::named(slot_definition, "type") else {
            return Err("missing hotbar slot type");
        };
        if !self.attachment_locations.contains(model)
            || !(1.0..=128.0).contains(&slot)
            || slot.fract() != 0.0
            || !valid_slot_type(slot_type)
        {
            return Err("invalid hotbar slot");
        }
        let mut source = source.clone();
        self.resolve_container_player(actor, &mut source);
        let root = ContainerId::PlayerInventory { player: actor };
        let old = (source == root)
            .then(|| self.own_inventory_item(actor, &root, *item))
            .flatten()
            .and_then(|item| item.attachment())
            .ok_or("hotbar item must be directly owned")?;
        let changed_slot =
            old.model != *model || old.slot != slot as i32 || old.slot_type != *slot_type;
        let new_action = self.completed_hotbar_attach.get(&actor) != Some(&(action_id, *item));
        let (main, off) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        Ok(AttachHotbar {
            item: *item,
            clear: (
                changed_slot && new_action && main == *item,
                changed_slot && new_action && off == *item,
            ),
        })
    }

    pub(super) fn complete_hotbar_attach(
        &mut self,
        actor: i16,
        action_id: i8,
        job: AttachHotbar,
    ) -> Result<(), Reject> {
        if self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || !self.positions.contains_key(&actor)
            || self.held_item(actor, job.item).is_none()
        {
            return Err(Reject::NotInSource);
        }
        let before = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let hands = (
            if job.clear.0 && before.0 == job.item {
                -1
            } else {
                before.0
            },
            if job.clear.1 && before.1 == job.item {
                -1
            } else {
                before.1
            },
        );
        if hands != before {
            let write = self.hand_profile_write(actor, hands)?;
            self.inventory
                .store_mut()
                .commit(&[write])
                .map_err(|error| Reject::Storage(error.to_string()))?;
            self.set_hotbar_aware_hands(actor, hands);
            self.send_equip(actor, Target::Near);
            self.refresh_attachment_models(actor);
            self.sync_carry_change(actor);
        }
        self.completed_hotbar_attach
            .insert(actor, (action_id, job.item));
        Ok(())
    }

    pub(crate) fn on_attach_item(&mut self, actor: i16, payload: &[u8]) {
        let Ok(request) = AttachmentRequest::decode(payload) else {
            return;
        };
        if request.player != actor
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || !self.positions.contains_key(&actor)
            || !self.attachment_locations.contains(&request.location)
        {
            return;
        }
        let container = ContainerId::PlayerInventory { player: actor };
        let target = match request.item {
            None => None,
            Some((mut source, id)) => {
                self.resolve_container_player(actor, &mut source);
                if source != container {
                    return;
                }
                Some(id)
            }
        };
        let Ok(mut items) = self.inventory.items_in(&container) else {
            return;
        };
        if target.is_some_and(|id| !items.iter().any(|item| item.id() == id)) {
            return;
        }
        let mut edits = Vec::new();
        let mut suppress = Vec::new();
        let (main, off) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        for item in &mut items {
            let Some(old) = item.attachment() else {
                // The selected record must be editable before any old model is cleared.
                if Some(item.id()) == target {
                    return;
                }
                continue;
            };
            let update = if Some(item.id()) == target {
                if old.model == request.location {
                    continue;
                }
                ItemAttachment {
                    model: request.location.clone(),
                    ..ItemAttachment::default()
                }
            } else if old.model == request.location {
                // detachConnect can send this before Equip reaches authority.
                // Packet 149 owns the durable clear of an assigned hotbar slot.
                if target.is_none() && old.slot >= 1 {
                    if item.id() != main && item.id() != off {
                        suppress.push(item.id());
                    }
                    continue;
                }
                ItemAttachment::default()
            } else {
                continue;
            };
            let Some(new) = item.with_attachment(&update) else {
                return;
            };
            edits.push(ItemEdit {
                container: container.clone(),
                remove: Some(item.id()),
                insert: Some(new.clone()),
            });
            *item = new;
        }
        if !edits.is_empty() && self.inventory.apply_item_edits(&edits, Vec::new()).is_err() {
            return;
        }
        for edit in edits {
            if let Some(item) = edit.remove {
                self.suppressed_hotbar_models.remove(&(actor, item));
            }
        }
        if let Some(item) = target {
            self.suppressed_hotbar_models.remove(&(actor, item));
        }
        self.suppressed_hotbar_models
            .extend(suppress.into_iter().map(|item| (actor, item)));
        self.sync_attachment_models(actor, &items);
        self.sync_carry_change(actor);
    }

    fn save_activation(&mut self, player: i16, item: &ItemRecord) -> Result<(), Reject> {
        self.inventory.apply_item_edits(&[ItemEdit {
            container: ContainerId::PlayerInventory { player },
            remove: Some(item.id()),
            insert: Some(item.clone()),
        }], Vec::new())
    }

    pub(super) fn turn_on_equipped_light(
        &mut self, player: i16, item: &ItemRecord,
    ) -> Result<Option<ItemRecord>, Reject> {
        let Some(info) = self.inventory.catalog().info(item.registry_id()) else { return Ok(None) };
        if !info.script.activated_item || info.script.kind != "drainable"
            || info.script.tags.iter().any(|tag| tag == "base:lighter")
            || item.base_fields().and_then(|b| b.uses).unwrap_or(1) <= 0
        {
            return Ok(None);
        }
        let updated = item.with_activated_state(true).ok_or(Reject::NotInSource)?;
        if &updated != item {
            self.save_activation(player, &updated)?;
        }
        Ok(Some(updated))
    }

    pub(super) fn switch_off_held_light(&mut self, player: i16, id: i32) -> Result<(), Reject> {
        let Some(items) = self.inventory.player_inventory(player) else { return Ok(()) };
        let Some(item) = items.items.iter().find(|it| it.id() == id && it.activated()) else { return Ok(()) };
        if self.inventory.catalog().info(item.registry_id()).is_some_and(|info| {
            info.script.activated_item && info.script.kind == "drainable"
        }) {
            let updated = item.with_activated_state(false).ok_or(Reject::NotInSource)?;
            self.save_activation(player, &updated)?;
            self.publish_activation(player, &updated, true);
        }
        Ok(())
    }

    // DrainableComboItem.syncItemFields sends 149 and then 136. Only
    // accept the dry, room-temperature player light layout from 136.
    pub(crate) fn on_light_stats(&mut self, owner: i16, payload: &[u8]) {
        let Ok(bytes) = <&[u8; 26]>::try_from(payload) else { return };
        if bytes[..2] != [7, 0] || bytes[19..] != [0, 0x3f, 0x80, 0, 0, 0, 0] {
            return;
        }
        let Some(actor) = self.local_player(owner, bytes[2]) else { return };
        if !self.positions.contains_key(&actor) { return; }
        if self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor) {
            return;
        }
        let id = i32::from_be_bytes(bytes[3..7].try_into().unwrap());
        let hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let held = id == hands.0 || id == hands.1;
        let Some(item) = self.own_inventory_item(actor, &ContainerId::PlayerInventory { player: actor }, id) else {
            return;
        };
        let Some(info) = self.inventory.catalog().info(item.registry_id()) else { return };
        let script = &info.script;
        // A burning candle is a distinct drainable type, not a flashlight
        // with an activation flag. It can burn even in the owner's bag.
        let burning = script.replace_on_extinguish.is_some() && !script.activated_item;
        if script.kind != "drainable" || script.tags.iter().any(|tag| tag == "base:scba")
            || if burning {
                !held && !script.use_while_unequipped
            } else {
                !item.activated() || !script.activated_item || !script.keep_on_deplete
                    || (!held && !self.player_attachments.get(&actor)
                        .is_some_and(|links| links.iter().any(|(_, v)| *v == id)))
            }
        {
            return;
        }
        let condition = i32::from_be_bytes(bytes[7..11].try_into().unwrap());
        let reported = i32::from_be_bytes(bytes[11..15].try_into().unwrap());
        let delta = f32::from_be_bytes(bytes[15..19].try_into().unwrap());
        let full = nec_game::item_build::full_uses(script.use_delta);
        let step = script.use_delta.unwrap_or(nec_game::item_build::DEFAULT_USE_DELTA);
        if condition != i32::from(item.condition().unwrap_or(script.condition_max))
            || !(0..=full).contains(&reported) || delta != reported as f32 * step
        {
            return;
        }
        // Stock applies the fractional charge, then forwards the original
        // fields to peers. A 143 echo sent with 136 can cause the next
        // interval to repeat that same integer (stock relight frames 4233,
        // 5038). Reconcile at most one lost use of a still live battery.
        let current = item.base_fields().and_then(|b| b.uses).unwrap_or(1);
        if burning {
            // ItemStatsPacket.loadItem uses the fractional field. Never
            // let an older owner report refill the authoritative item.
            let next = (full as f32 * delta) as i32;
            if next > current { return; }
            if next < current {
                let Some(updated) = item.with_uses(next) else { return };
                if self.save_activation(actor, &updated).is_err() { return; }
            }
            if held {
                let mut relay = *bytes;
                relay[1..3].copy_from_slice(&actor.to_be_bytes());
                self.relay_light(actor, PacketType::ItemStats, &relay);
            }
            return;
        }
        let clock = self.light_clocks.get(&actor).and_then(|lights| lights.get(&id));
        let previous = clock.and_then(|c| c.reported);
        let echo = previous == Some(reported) && clock.is_some_and(|c| c.relit);
        let converted = (full as f32 * delta) as i32;
        // The server can tick before or after this packet. Allow one
        // intervening clock debit on a verified descending sequence. Only
        // the one-shot echo can actually restore the rounding difference.
        if reported > current {
            let follows = previous.is_some_and(|last| last == reported || last == reported + 1);
            if current == 0 || !follows || converted > current + 1 + i32::from(echo) {
                return;
            }
        }
        let next = converted.min(current + i32::from(echo));
        if next != current {
            let Some(updated) = item.with_uses(next) else { return };
            if self.save_activation(actor, &updated).is_err() { return; }
        }
        let clock = self.light_clocks.entry(actor).or_default().entry(id).or_default();
        clock.relit &= previous.is_none() && (reported == current - 1 || reported == current);
        clock.reported = Some(reported);
        let mut relay = *bytes;
        relay[1..3].copy_from_slice(&actor.to_be_bytes());
        self.relay_light(actor, PacketType::ItemStats, &relay);
    }

    fn relay_light(&mut self, actor: i16, kind: PacketType, payload: &[u8]) {
        let Some(&(x, y, _)) = self.positions.get(&actor) else { return };
        let owner = self.connection_owner(actor);
        let mut delivered = std::collections::HashSet::new();
        for conn in self.zombie_connections() {
            let recipient = self.connection_owner(conn.id);
            if recipient != owner && conn.relevant_to(x, y, f32::from(conn.relevant_range) * 8.0)
                && self.can_see_player(conn.id, actor) && delivered.insert(recipient)
            {
                self.push(Target::Player(recipient), kind, payload.to_vec());
            }
        }
    }

    pub(crate) fn on_item_activated(&mut self, actor: i16, payload: &[u8]) {
        let Ok(bytes) = <&[u8; 11]>::try_from(payload) else { return };
        let wire = i16::from_be_bytes([bytes[0], bytes[1]]);
        if !self.wire_player_is(actor, wire) || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || !self.positions.contains_key(&actor) || bytes[6] > 1
        {
            return;
        }
        let id = i32::from_be_bytes(bytes[2..6].try_into().unwrap());
        let Some(root) = self.inventory.player_inventory(actor) else { return };
        let Some(item) = root.items.iter().find(|it| it.id() == id) else { return };
        let Some(info) = self.inventory.catalog().info(item.registry_id()) else { return };
        if info.script.tags.iter().any(|tag| tag == "base:scba") {
            self.on_scba_activated(actor, payload);
            return;
        }
        if !info.script.activated_item { return; }
        let requested = i32::from_be_bytes(bytes[7..11].try_into().unwrap());
        if requested < 0 { return; }
        // SyncItemActivated uses the integer directly. After packet 136 a
        // 141-use torch has 140 stored uses. Echo its verified integer once
        // without accepting an unrelated increase or reviving an empty cell.
        let current = item.base_fields().and_then(|b| b.uses).unwrap_or(1);
        let reported = self.light_clocks.get(&actor).and_then(|lights| lights.get(&id))
            .and_then(|clock| clock.reported);
        let remaining = if current > 0 && reported == Some(requested) && requested - 1 == current {
            requested
        } else {
            requested.min(current)
        };
        let Some(updated) = item.with_uses(remaining)
            .and_then(|it| it.with_activated_state(bytes[6] == 1 && remaining > 0))
        else { return };
        let relit = !item.activated() && updated.activated();
        if updated == *item || self.save_activation(actor, &updated).is_ok() {
            if let Some(clock) = self.light_clocks.get_mut(&actor).and_then(|lights| lights.get_mut(&id)) {
                clock.reported = None;
                let bucket = (self.world_age * 6.0).floor() as i64;
                clock.relit = relit && clock.minute.is_some_and(|m| m != (bucket.rem_euclid(6) * 10) as u8);
            }
            self.publish_activation(actor, &updated, true);
        }
    }

    pub(super) fn publish_activation(&mut self, actor: i16, item: &ItemRecord, relay: bool) {
        if !self.positions.contains_key(&actor) { return; }
        if item.activated() {
            self.light_updates.insert(actor);
        }
        let mut payload = actor.to_be_bytes().to_vec();
        payload.extend(item.id().to_be_bytes());
        payload.push(u8::from(item.activated()));
        payload.extend(item.base_fields().and_then(|b| b.uses).unwrap_or(1).to_be_bytes());
        // EquipPacket uses the owner's existing inventory instance. Observers
        // get a new item from that packet, so only explicit toggles need relay.
        self.push(Target::Player(actor), PacketType::SyncItemActivated, payload.clone());
        if relay {
            self.relay_light(actor, PacketType::SyncItemActivated, &payload);
        }
    }

    // Stock samples the minute of the hour while each item is active.
    // A relit torch can cross a bucket without the world clock advancing
    // again. Only revisit that carrier between regular clock changes.
    pub(super) fn tick_equipped_lights(&mut self) {
        let now = (self.world_age * 6.0).floor() as i64;
        let minute = (now.rem_euclid(6) * 10) as u8;
        if self.light_interval.replace(now) != Some(now) {
            self.light_updates.extend(self.positions.keys().copied());
        }
        if self.light_updates.is_empty() { return; }
        for actor in self.light_updates.drain().collect::<Vec<_>>() {
            if self.dead.contains(&actor) || !self.positions.contains_key(&actor) { continue; }
            let hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
            let Some(root) = self.inventory.player_inventory(actor) else { continue };
            let mut lights = self.light_clocks.remove(&actor).unwrap_or_default();
            lights.retain(|id, _| root.items.iter().any(|item| item.id() == *id));
            for item in root.items.iter().filter(|it| it.activated()) {
                let Some(info) = self.inventory.catalog().info(item.registry_id()) else { continue };
                if !info.script.activated_item || info.script.kind != "drainable" || !info.script.keep_on_deplete {
                    continue;
                }
                let held = item.id() == hands.0 || item.id() == hands.1
                    || self.player_attachments.get(&actor).is_some_and(|links| links.iter().any(|(_, id)| *id == item.id()));
                let uses = item.base_fields().and_then(|b| b.uses).unwrap_or(1);
                let clock = lights.entry(item.id()).or_default();
                if held && uses > 0 && *clock.minute.get_or_insert(minute) == minute {
                    continue;
                }
                let next = if held { (uses - 1).max(0) } else { uses };
                if let Some(updated) = item.with_uses(next).and_then(|it| it.with_activated_state(held && next > 0)) {
                    if self.save_activation(actor, &updated).is_err() {
                        self.light_updates.insert(actor);
                        continue;
                    }
                    if held { clock.minute = Some(minute); }
                    if !updated.activated() {
                        self.publish_activation(actor, &updated, true);
                    }
                }
            }
            if !lights.is_empty() { self.light_clocks.insert(actor, lights); }
        }
    }

    pub(crate) fn on_hotbar_fields(&mut self, actor: i16, payload: &[u8]) {
        let Ok(mut fields) = HotbarFields::decode(payload) else {
            return;
        };
        let update = fields.attachment.clone();
        let clearing = update == ItemAttachment::default();
        self.resolve_container_player(actor, &mut fields.container);
        if !self.wire_player_is(actor, fields.player)
            || !matches!(fields.container,
                ContainerId::PlayerInventory { player } | ContainerId::InventoryContainer { player, .. }
                if player == actor)
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || !self.positions.contains_key(&actor)
        {
            return;
        }
        let Ok(items) = self.inventory.items_in(&fields.container) else {
            return;
        };
        let Some(item) = items.iter().find(|item| item.id() == fields.item) else {
            return;
        };
        // Pairing is an independent stock SyncItemFields mutation. Preserve
        // authoritative item state and resolve carried bags through inventory.
        let info = self.inventory.catalog().info(item.registry_id());
        let pairing_allowed = info.is_some_and(|info| {
            info.script.remote_controller || info.script.weapon.throwable.remote
        });
        let user_fields = fields
            .user_fields(info.is_some_and(|info| info.script.sharpness.is_some()))
            .ok();
        let mut changed = item.clone();
        // CombatManager rolls damageCheck on the owner. Stock packet 149
        // carries absolute condition and head condition, sometimes twice for
        // one strike. Accept only downward steps on the held weapon. Never
        // import ammunition, repairs or an increase from this client path.
        if user_fields.is_some()
            && self.hands.get(&actor).is_some_and(|h| h.0 == item.id() || h.1 == item.id())
        {
            if let Some(info) = info.filter(|info| info.script.kind == "weapon") {
                let current = item.condition().unwrap_or(info.script.condition_max);
                let mut next = current;
                if current > 0 && fields.condition == i32::from(current - 1) {
                    next -= 1;
                }
                if let Some(mut attrs) = item.weapon_attributes() {
                    if let Some((_, value)) = attrs.iter_mut().find(|(id, _)| *id == 1) {
                        let head = i32::from_be_bytes(*value);
                        if head > 0 && fields.head_condition == head - 1 {
                            *value = fields.head_condition.to_be_bytes();
                            if fields.head_condition == 0 {
                                next = 0;
                            }
                            let Some(updated) = changed.with_weapon_attributes(&attrs) else { return };
                            changed = updated;
                        }
                    }
                }
                if next != current && changed.set_condition(next).is_none() {
                    return;
                }
            }
        }
        // Stock applies the owning client's footwear wear from reduceCondition.
        // Accept a single decrement. The owner can unwear a broken shoe before
        // this packet arrives, so resolve the owned item rather than its worn slot.
        if let Some(info) = info.filter(|info| {
            info.script.body_location.as_deref().is_some_and(|location| {
                location.rsplit(':').next().is_some_and(|slot| slot.eq_ignore_ascii_case("Shoes"))
            })
        }) {
            let current = item.condition().unwrap_or(info.script.condition_max);
            if user_fields.is_some() && current > 0 && fields.condition == i32::from(current - 1) {
                if changed.set_condition(current - 1).is_none() {
                    return;
                }
            }
        }
        // The rename dialog sends 149 for the carried bag. Do not copy
        // unrelated fields or expose its private contents to observers.
        if user_fields.is_some() && info.is_some_and(|i| i.script.kind == "container") {
            if let Some(name) = fields.custom_name.as_deref().filter(|name| {
                !name.is_empty() && name.encode_utf16().count() <= 28 && !name.chars().any(char::is_control)
            }) {
                let mut data = changed.mod_data().unwrap_or_default();
                data.insert_str("customName", name);
                let Some(updated) = changed.with_custom_name(Some(name))
                    .and_then(|bag| bag.with_mod_data(&data)) else { return };
                changed = updated;
            }
        }
        if let Some(favorite) = user_fields
            .as_ref()
            .map(|state| state.favorite)
            .filter(|&favorite| item.favorite() != favorite)
        {
            let Some(updated) = changed.with_favorite_state(favorite) else { return };
            changed = updated;
        }
        if let Some(incoming) = user_fields.and_then(|state| state.mod_data) {
            let key = Self::ITEM_NO_RECIPES;
            let mut stored = changed.mod_data().unwrap_or_default();
            let mark = incoming.get_str(key).filter(|name| {
                Some(*name) != stored.get_str(key) && *name == self.character_full_name(actor)
            });
            let modified = if let Some(name) = mark {
                stored.insert_str(key, name);
                true
            } else if incoming.get_bool(key) == Some(false) && stored.get_bool(key) != Some(false) {
                stored.insert_bool(key, false);
                true
            } else {
                false
            };
            if modified {
                let Some(updated) = changed.with_mod_data(&stored) else {
                    return;
                };
                changed = updated;
            }
        }
        if pairing_allowed && fields.remote_control_id >= -1 && item.remote_control_id() != Some(fields.remote_control_id) {
            let Some(paired) = changed.with_remote_control_id(fields.remote_control_id) else { return; };
            changed = paired;
        }
        // Stock leaves already-updated carried items with their owning client.
        if &changed != item && self.inventory.apply_item_edits(&[ItemEdit {
            container: fields.container.clone(), remove: Some(fields.item), insert: Some(changed),
        }], Vec::new()).is_err() {
            return;
        }
        // Packet 25 selects the model. 149 completes or clears its hotbar
        // fields, without applying any unrelated client item values.
        if fields.container != (ContainerId::PlayerInventory { player: actor })
            || (!clearing
                && (!self.attachment_locations.contains(&update.model)
                    || !(1..=128).contains(&update.slot)
                    || !valid_slot_type(&update.slot_type)))
        {
            return;
        }
        let Some(old) = item.attachment() else {
            return;
        };
        if old == update
            || (!clearing
                && (old.model != update.model
                    || items
                        .iter()
                        .filter(|item| item.id() != fields.item)
                        .any(|item| {
                            item.attachment()
                                .is_some_and(|data| data.slot == update.slot)
                        })))
        {
            return;
        }
        let Ok(current) = self.inventory.items_in(&fields.container) else { return; };
        let Some(item) = current.iter().find(|item| item.id() == fields.item) else { return; };
        let Some(new) = item.with_attachment(&update) else {
            return;
        };
        if self
            .inventory
            .apply_item_edits(
                &[ItemEdit {
                    container: fields.container,
                    remove: Some(fields.item),
                    insert: Some(new),
                }],
                Vec::new(),
            )
            .is_ok()
        {
            if clearing {
                self.suppressed_hotbar_models.remove(&(actor, fields.item));
            }
            if clearing
                && self
                    .completed_hotbar_attach
                    .get(&actor)
                    .is_some_and(|(_, item)| *item == fields.item)
            {
                self.completed_hotbar_attach.remove(&actor);
            }
            self.refresh_attachment_models(actor);
            self.sync_carry_change(actor);
        }
    }

    pub(super) fn items_left_attachments(&mut self, actor: i16, ids: &[i32]) {
        self.suppressed_hotbar_models
            .retain(|(owner, item)| *owner != actor || !ids.contains(item));
        let Some(links) = self.player_attachments.get_mut(&actor) else {
            return;
        };
        let removed: Vec<_> = links
            .extract_if(.., |(_, id)| ids.contains(id))
            .map(|(location, _)| location)
            .collect();
        for location in removed {
            self.send_attachment(actor, &location, None);
        }
    }

    fn send_attachment(&mut self, actor: i16, location: &str, item: Option<&ItemRecord>) {
        let Some(&(x, y, _)) = self.positions.get(&actor) else {
            return;
        };
        let payload = encode_attachment(actor, location, item);
        for observer in self.zombie_connections().into_iter().filter(|conn| {
            conn.id != actor && conn.relevant_to(x, y, f32::from(conn.relevant_range) * 8.0)
        }) {
            if self.remote_players.contains(&(observer.id, actor)) {
                self.push(
                    Target::Player(observer.id),
                    PacketType::GameCharacterAttachedItem,
                    payload.clone(),
                );
            } else {
                // A new observer gets the same committed links in its profile.
                self.ensure_remote_player(observer.id, actor);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{
        fixtures,
        inventory::{Inventory, ItemCatalog, Move},
        loot::LootTables,
    };
    use nec_persist::{MemoryStore, SqliteStore, Store};
    use nec_proto::{
        health::SavedProfile,
        inventory::{ItemTransaction, TransactionState},
        lifecycle::PlayerDeath,
        timed_action::NetTimedAction,
        Reader,
    };

    const ACTOR: i16 = 1;
    const ROOT: ContainerId = ContainerId::PlayerInventory { player: ACTOR };
    const WIRE_ROOT: ContainerId = ContainerId::PlayerInventory { player: 0 };
    const AT: (f32, f32, f32) = (10.5, 10.5, 0.0);

    fn stock_game(store: Box<dyn Store>) -> Game {
        let media = nec_game::find_media_dir().unwrap();
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let mut game = Game::new(Inventory::new(
            Box::new(fixtures::FakeMap),
            store,
            ItemCatalog::from_scripts(&scripts),
            LootTables::default(),
            12,
        ));
        game.load_attachment_locations(Some(&media));
        game
    }

    fn join(game: &mut Game, id: i16, name: &str) {
        let desc = nec_proto::default_survivor_desc(name, "");
        game.prepare_character(id, name, 0, &[], &desc, &[])
            .unwrap();
        game.player_ready(id, AT);
    }

    fn give(game: &mut Game, name: &str, id: i32) -> ItemRecord {
        let registry = game.inventory.catalog().lookup(name).unwrap();
        let item = game.inventory.build_item(registry, id).unwrap();
        game.inventory.insert_item(&ROOT, item.clone()).unwrap();
        item
    }

    fn equip(game: &mut Game, main: i32, off: i32) {
        let mut body = 0i16.to_be_bytes().to_vec();
        body.extend(main.to_be_bytes());
        body.extend(off.to_be_bytes());
        game.on_equip(ACTOR, &body);
    }

    fn saved_hands(game: &Game) -> (i32, i32) {
        let key = Inventory::player_profile_key("carrier", 0);
        SavedProfile::decode(&game.inventory.store().get(&key).unwrap())
            .unwrap()
            .hands
    }

    fn submit_transfer(game: &mut Game, id: i8, entries: Vec<TransactionEntry>) -> u64 {
        let packet = ItemTransaction {
            id,
            player: 0,
            state: TransactionState::Request,
            entries,
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        game.outbox.clear();
        game.on_item_transaction("127.0.0.1:1".parse().unwrap(), ACTOR, &packet.encode());
        let reply = ItemTransaction::decode(&game.outbox.last().unwrap().payload).unwrap();
        assert_eq!(reply.state, TransactionState::Accept);
        reply.duration.unwrap() as u64
    }

    fn entry(item_id: i32, source: &ContainerId, destination: &ContainerId) -> TransactionEntry {
        TransactionEntry {
            item_id,
            source: source.clone(),
            destination: destination.clone(),
        }
    }

    fn tick_after(game: &mut Game, delay: u64) {
        game.skew_ms += delay + 1;
        game.advance_received_clock();
        game.outbox.clear();
        game.tick();
    }

    fn attach_request(actor_slot: u8, container: &ContainerId, id: i8, item: i32) -> Vec<u8> {
        use nec_proto::classes::{LuaTable, LuaValue};

        let mut body = vec![id as u8, 1, 0, 0];
        utf(&mut body, "ISAttachItemHotbar");
        utf(&mut body, "");
        body.extend(5i32.to_be_bytes());
        body.push(1);
        utf(&mut body, "character");
        body.extend([8, 0, 0, actor_slot]);
        body.push(1);
        utf(&mut body, "item");
        body.push(6);
        body.extend(container.encode());
        body.extend(item.to_be_bytes());
        body.push(1);
        utf(&mut body, "slot");
        body.push(1);
        utf(&mut body, "Holster Right");
        body.push(1);
        utf(&mut body, "slotIndex");
        body.push(2);
        body.extend(2.0f64.to_be_bytes());
        body.push(1);
        utf(&mut body, "slotDef");
        body.push(3); // ordinary Lua slot definition is a saved KahluaTableImpl
        let str = |text: &str| LuaValue::Str(text.to_owned());
        LuaTable(vec![
            (str("type"), str("HolsterRight")),
            (
                str("attachments"),
                LuaValue::Table(LuaTable(vec![(str("Holster"), str("Holster Right"))])),
            ),
        ])
        .write(&mut body);
        body
    }

    fn field_request(id: i32, slot: i32, slot_type: &str, model: &str) -> Vec<u8> {
        item_fields_request(&WIRE_ROOT, id, -1, slot, slot_type, model)
    }

    fn item_fields_request(container: &ContainerId, id: i32, pairing: i32, slot: i32, slot_type: &str, model: &str) -> Vec<u8> {
        let mut body = 0i16.to_be_bytes().to_vec();
        body.extend(container.encode());
        body.extend(id.to_be_bytes());
        body.extend([0; 60]);
        let offset = 2 + container.encode().len() + 4 + 8;
        body[offset..offset + 4].copy_from_slice(&pairing.to_be_bytes());
        body.extend(slot.to_be_bytes());
        utf(&mut body, slot_type);
        utf(&mut body, model);
        body.extend([0; 6]);
        body
    }

    #[test]
    fn held_weapon_wear_is_owner_only_monotonic_and_atomic() {
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_game(store);
        join(&mut game, ACTOR, "wearer");
        join(&mut game, 2, "other");
        let hammer = give(&mut game, "Base.Hammer", 200);
        let input = |condition: i32, head: i32| {
            let mut payload = field_request(200, -1, "", "");
            let offset = 2 + WIRE_ROOT.encode().len() + 4;
            payload[offset..offset+4].copy_from_slice(&condition.to_be_bytes());
            payload[offset+4..offset+8].copy_from_slice(&head.to_be_bytes());
            payload
        };
        let saved = |game: &mut Game| game.inventory.items_in(&ROOT).unwrap()[0].clone();
        let wear = input(9, 9);
        game.on_hotbar_fields(ACTOR, &wear);
        assert_eq!(saved(&mut game), hammer);
        equip(&mut game, 200, -1);
        game.on_hotbar_fields(2, &wear);
        fail();
        game.on_hotbar_fields(ACTOR, &wear);
        assert_eq!(saved(&mut game), hammer);
        game.on_hotbar_fields(ACTOR, &wear);
        let changed = saved(&mut game);
        assert_eq!(changed.condition(), Some(9));
        assert!(changed.weapon_attributes().unwrap().contains(&(1, 9i32.to_be_bytes())));
        for packet in [&wear, &input(10,10), &input(0,0)] {
            game.on_hotbar_fields(ACTOR, packet);
            assert_eq!(saved(&mut game), changed);
        }
        for head in (0..9).rev() {
            game.on_hotbar_fields(ACTOR, &input(9,head));
        }
        assert_eq!(saved(&mut game).condition(), Some(0));
    }

    #[test]
    fn stock_shoe_wear_updates_only_the_owned_item_and_survives_replay() {
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_game(store);
        join(&mut game, ACTOR, "wearer");
        join(&mut game, 2, "bystander");
        let boot = give(&mut game, "Base.Shoes_ArmyBoots", 200);
        let original = boot.condition().unwrap_or(30);
        let input = |condition: u8| {
            let mut payload = item_fields_request(&ROOT, boot.id(), -1, -1, "", "");
            let offset = 2 + ROOT.encode().len() + 4;
            payload[offset..offset + 4].copy_from_slice(&i32::from(condition).to_be_bytes());
            payload
        };
        let saved = |game: &mut Game| game.inventory.items_in(&ROOT).unwrap()[0].clone();
        let wear = input(original - 1);
        game.on_hotbar_fields(2, &wear);
        assert_eq!(saved(&mut game), boot);
        game.outbox.clear();
        fail();
        game.on_hotbar_fields(ACTOR, &wear);
        assert_eq!(saved(&mut game), boot);
        game.on_hotbar_fields(ACTOR, &wear);
        game.on_hotbar_fields(ACTOR, &wear);
        game.on_hotbar_fields(ACTOR, &input(original));
        game.on_hotbar_fields(ACTOR, &input(0));
        let mut expected = boot.clone();
        expected.set_condition(original - 1).unwrap();
        assert_eq!(saved(&mut game), expected);
        assert!(game.outbox.is_empty());
        game.on_hotbar_fields(ACTOR, &input(original - 2));
        assert_eq!(saved(&mut game).condition(), Some(original - 2));
    }

    #[test]
    fn captured_worn_bag_rename_preserves_contents_and_requires_the_owner() {
        let mut game = stock_game(Box::new(MemoryStore::new()));
        join(&mut game, ACTOR, "carrier");
        join(&mut game, 2, "other");
        let bag = give(&mut game, "Base.Bag_Schoolbag", 0x3b5d8247);
        let pocket = ContainerId::InventoryContainer { player: ACTOR, world_item_id: bag.id() };
        let pencil = game.inventory.catalog().lookup("Base.Pencil").unwrap();
        let marker = game.inventory.build_item(pencil, 100).unwrap();
        game.inventory.insert_item(&pocket, marker.clone()).unwrap();
        game.complete_wear(ACTOR, bag.id()).unwrap();
        let bag = game.inventory.items_in(&ROOT).unwrap().remove(0);
        let capture = concat!(
            "00000700003b5d82470000000a00000000ffffffff0000000100000000000000000000000000000000000000",
            "000000ff00000000000000000000003f800000000000000100074461797061636b00ffffffff000000000001",
            "0000000100000a637573746f6d4e616d650000074461797061636b00000000",
        );
        let payload: Vec<_> = (0..capture.len()).step_by(2)
            .map(|index| u8::from_str_radix(&capture[index..index + 2], 16).unwrap()).collect();
        game.on_hotbar_fields(2, &payload);
        game.on_hotbar_fields(ACTOR, &payload[..payload.len() - 1]);
        assert_eq!(game.inventory.items_in(&ROOT).unwrap(), [bag.clone()]);
        game.on_hotbar_fields(ACTOR, &payload);
        let mut data = bag.mod_data().unwrap_or_default();
        data.insert_str("customName", "Daypack");
        let expected = bag.with_custom_name(Some("Daypack")).unwrap().with_mod_data(&data).unwrap();
        assert_eq!(game.inventory.items_in(&ROOT).unwrap(), [expected]);
        assert_eq!(game.inventory.items_in(&pocket).unwrap(), [marker]);
    }

    #[test]
    fn captured_favorite_toggle_preserves_authoritative_fields_and_can_be_cleared() {
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_game(store);
        join(&mut game, ACTOR, "carrier");
        join(&mut game, 2, "other");
        let initial = give(&mut game, "Base.AdhesiveBandageBox", 0x8a_da_ef);
        // Frame 6125. The decoded text preview truncates the custom-name table.
        let capture = concat!(
            "0000070000008adaef0000000a00000000ffffffff0000000100000000000000000000000000000000000000000000",
            "ff00000000000000000000003f800000000000000000ffffffff000000000001000000010000",
            "0a637573746f6d4e616d65000018426f78206f662041646865736976652042616e646167657301000000"
        );
        let mut payload: Vec<_> = (0..capture.len()).step_by(2)
            .map(|index| u8::from_str_radix(&capture[index..index + 2], 16).unwrap()).collect();
        assert!(HotbarFields::decode(&payload).unwrap().favorite(false).unwrap());
        game.on_hotbar_fields(2, &payload);
        assert_eq!(game.inventory.items_in(&ROOT).unwrap(), [initial.clone()]);
        game.outbox.clear();
        fail();
        game.on_hotbar_fields(ACTOR, &payload);
        assert!(!game.inventory.items_in(&ROOT).unwrap()[0].favorite());
        game.on_hotbar_fields(ACTOR, &payload);
        assert_eq!(game.inventory.items_in(&ROOT).unwrap(), [initial.with_favorite().unwrap()]);
        assert!(game.outbox.is_empty());
        let favorite = payload.len() - 4;
        payload[favorite] = 0;
        game.on_hotbar_fields(ACTOR, &payload);
        let restored = game.inventory.items_in(&ROOT).unwrap().pop().unwrap();
        assert!(!restored.favorite());
        assert_eq!(restored.condition(), initial.condition());
        assert_eq!(restored.base_fields().unwrap().uses, initial.base_fields().unwrap().uses);
    }

    #[test]
    fn recipe_exclusion_sync_preserves_other_data_and_uses_the_character_name() {
        use nec_proto::classes::LuaTable;

        let mut game = stock_game(Box::new(MemoryStore::new()));
        join(&mut game, ACTOR, "carrier");
        join(&mut game, 2, "other");
        game.descriptors
            .insert(ACTOR, nec_proto::default_survivor_desc("Main", "Cook"));
        game.descriptors
            .insert(2, nec_proto::default_survivor_desc("Other", "Cook"));
        let id = 100;
        let initial = give(&mut game, "Base.AdhesiveBandageBox", id);
        let mut stored = LuaTable::default();
        stored.insert_str("addedPoisonBy", "Existing Cook");
        let original = initial.with_mod_data(&stored).unwrap();
        game.inventory
            .apply_item_edits(
                &[ItemEdit {
                    container: ROOT.clone(),
                    remove: Some(id),
                    insert: Some(original.clone()),
                }],
                Vec::new(),
            )
            .unwrap();
        let request = |data: &LuaTable| {
            let mut packet = field_request(id, -1, "", "");
            packet.truncate(packet.len() - 5);
            packet.push(1);
            data.write(&mut packet);
            packet.extend([0; 4]);
            packet
        };
        let mut changed = LuaTable::default();
        changed.insert_str("addedPoisonBy", "Changed Cook");
        changed.insert_str(Game::ITEM_NO_RECIPES, "Other Cook");
        game.on_hotbar_fields(ACTOR, &request(&changed));
        assert_eq!(game.inventory.items_in(&ROOT).unwrap(), [original]);

        changed.insert_str(Game::ITEM_NO_RECIPES, "Main Cook");
        game.on_hotbar_fields(ACTOR, &request(&changed));
        let marked = game.inventory.items_in(&ROOT).unwrap().pop().unwrap();
        assert!(game.item_excluded_from_recipes(ACTOR, &marked));
        assert!(!game.item_excluded_from_recipes(2, &marked));
        assert_eq!(
            marked.mod_data().unwrap().get_str("addedPoisonBy"),
            Some("Existing Cook")
        );

        changed.insert_bool(Game::ITEM_NO_RECIPES, false);
        game.on_hotbar_fields(2, &request(&changed));
        assert_eq!(game.inventory.items_in(&ROOT).unwrap(), [marked]);
        game.on_hotbar_fields(ACTOR, &request(&changed));
        let clear = game.inventory.items_in(&ROOT).unwrap().pop().unwrap();
        assert!(!game.item_excluded_from_recipes(ACTOR, &clear));
        let data = clear.mod_data().unwrap();
        assert_eq!(data.get_bool(Game::ITEM_NO_RECIPES), Some(false));
        assert_eq!(data.get_str("addedPoisonBy"), Some("Existing Cook"));
    }

    fn hand_action(game: &mut Game, id: i8, kind: &str, item: i32, primary: bool) {
        let mut body = vec![id as u8, 1, 0, 0];
        utf(&mut body, kind);
        utf(&mut body, "");
        body.extend(3i32.to_be_bytes());
        body.push(1);
        utf(&mut body, "item");
        body.push(6);
        body.extend(WIRE_ROOT.encode());
        body.extend(item.to_be_bytes());
        body.push(1);
        utf(&mut body, "maxTimeInit");
        body.push(2);
        body.extend(25.0f64.to_be_bytes());
        body.push(1);
        utf(&mut body, "primary");
        body.extend([5, u8::from(primary)]);
        game.on_net_timed_action("127.0.0.1:1".parse().unwrap(), ACTOR, &body);
        let accept = NetTimedAction::decode(&game.outbox.last().unwrap().payload).unwrap();
        assert_eq!(accept.duration, Some(500));
    }

    #[test]
    fn remote_pairing_retries_failed_save_and_survives_reload() {
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = stock_game(store);
        join(&mut game, ACTOR, "carrier");
        let original = give(&mut game, "Base.RemoteCraftedV1", 100);
        assert_eq!(original.remote_range(), Some(7));
        let pistol = give(&mut game, "Base.Pistol", 101);
        let request = |item, pairing| item_fields_request(&WIRE_ROOT, item, pairing, -1, "", "");
        fail();
        game.on_hotbar_fields(ACTOR, &request(100, 765));
        assert_eq!(game.own_inventory_item(ACTOR, &ROOT, 100).unwrap(), original);
        game.on_hotbar_fields(ACTOR, &request(100, 765));
        assert_eq!(game.own_inventory_item(ACTOR, &ROOT, 100).unwrap().remote_range(), Some(7));
        assert_eq!(game.own_inventory_item(ACTOR, &ROOT, 100).unwrap().remote_control_id(), Some(765));
        game.on_hotbar_fields(ACTOR, &request(101, 765));
        assert_eq!(game.own_inventory_item(ACTOR, &ROOT, 101).unwrap(), pistol);
        let mut game = Game::new(game.inventory);
        game.resume_profile(ACTOR, "carrier", 0).unwrap();
        game.player_ready(ACTOR, AT);
        assert_eq!(game.own_inventory_item(ACTOR, &ROOT, 100).unwrap().remote_range(), Some(7));
        assert_eq!(game.own_inventory_item(ACTOR, &ROOT, 100).unwrap().remote_control_id(), Some(765));
        game.on_hotbar_fields(ACTOR, &request(100, -1));
        assert_eq!(game.own_inventory_item(ACTOR, &ROOT, 100).unwrap().remote_control_id(), Some(-1));
    }

    #[test]
    fn carried_bag_accepts_remote_pairing_for_its_owner() {
        let mut game = stock_game(Box::new(MemoryStore::new()));
        join(&mut game, ACTOR, "carrier");
        join(&mut game, 2, "observer");
        let bag = give(&mut game, "Base.Bag_Schoolbag", 200);
        let pocket = ContainerId::InventoryContainer { player: ACTOR, world_item_id: bag.id() };
        let wire_pocket = ContainerId::InventoryContainer { player: 0, world_item_id: bag.id() };
        let registry = game.inventory.catalog().lookup("Base.RemoteCraftedV2").unwrap();
        let controller = game.inventory.build_item(registry, 100).unwrap();
        game.inventory.insert_item(&pocket, controller.clone()).unwrap();

        let request = |container, pairing| item_fields_request(container, 100, pairing, -1, "", "");
        game.on_hotbar_fields(2, &request(&pocket, 765));
        game.on_hotbar_fields(ACTOR, &request(&WIRE_ROOT, 765));
        assert_eq!(game.own_inventory_item(ACTOR, &pocket, 100), Some(controller.clone()));

        game.on_hotbar_fields(ACTOR, &request(&wire_pocket, 765));
        assert_eq!(game.own_inventory_item(ACTOR, &pocket, 100), controller.with_remote_control_id(765));
        game.on_hotbar_fields(ACTOR, &request(&wire_pocket, -1));
        assert_eq!(game.own_inventory_item(ACTOR, &pocket, 100), Some(controller));
    }

    #[test]
    fn secondary_light_uses_its_own_inventory_and_one_echo_per_connection() {
        let mut game = stock_game(Box::new(MemoryStore::new()));
        for owner in [4, 8] {
            let name = format!("owner{owner}");
            join(&mut game, owner, &name);
            game.prepare_character(owner + 1, &name, 1, &[], &[], &[]).unwrap();
            game.stage_local(owner, owner + 1, 1, AT);
            game.reserve_local(owner, 1, format!("other{owner}"), (AT.0, AT.1), 13).unwrap();
            game.enter_local(owner, 1, 13).unwrap();
        }
        let root = ContainerId::PlayerInventory { player: 5 };
        let registry = game.inventory.catalog().lookup("Base.Torch").unwrap();
        let item = game.inventory.build_item(registry, 123).unwrap();
        game.inventory.insert_item(&root, item).unwrap();
        game.outbox.clear();
        let peer = "127.0.0.1:1234".parse().unwrap();
        let mut request = [0, 0, 0, 0, 0, 123, 1, 0, 0, 0, 142];
        for slot in [0, 2, 5] {
            request[1] = slot;
            game.on_local_action_packet(peer, 4, PacketType::SyncItemActivated, &request);
        }
        assert!(game.outbox.is_empty());
        assert!(!game.own_inventory_item(5, &root, 123).unwrap().activated());
        request[1] = 1;
        game.on_local_action_packet(peer, 4, PacketType::SyncItemActivated, &request);
        assert!(game.own_inventory_item(5, &root, 123).unwrap().activated());
        assert_eq!(game.outbox.len(), 2);
        assert_eq!(game.outbox[0].target, Target::Player(5));
        assert_eq!(game.outbox[1].target, Target::Player(8));
        request[1] = 5;
        assert!(game.outbox.iter().all(|e| e.kind == PacketType::SyncItemActivated && e.payload == request));
    }

    #[test]
    fn stock_torch_stats_only_update_an_owned_light_and_reach_the_other_client() {
        check_torch_reports(false);
        check_torch_reports(true);
    }

    fn check_torch_reports(tick_first: bool) {
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_game(store);
        join(&mut game, ACTOR, "carrier");
        join(&mut game, 2, "other");
        // Stock 42.23.0, bagview frame 8037. The following field is
        // 141 * 0.007, which ItemStatsPacket truncates to 140 uses.
        let packet = [
            7, 0, 0, 0x6f, 0x4d, 0x96, 0xa2, 0, 0, 0, 10, 0, 0, 0, 141,
            0x3f, 0x7c, 0xac, 9, 0, 0x3f, 0x80, 0, 0, 0, 0,
        ];
        let torch = give(&mut game, "Base.Torch", 0x6f4d96a2);
        let current = |game: &mut Game| game.own_inventory_item(ACTOR, &ROOT, torch.id()).unwrap();
        game.on_light_stats(ACTOR, &packet);
        assert_eq!(current(&mut game), torch);
        game.complete_equip(ACTOR, torch.id(), true, false).unwrap();
        game.outbox.clear();
        let equipped = current(&mut game);
        game.on_light_stats(2, &packet);
        game.on_light_stats(ACTOR, &packet[..25]);
        for index in [0, 2, 6, 10, 14, 16, 19, 22, 24, 25] {
            let mut invalid = packet;
            invalid[index] ^= 1;
            game.on_light_stats(ACTOR, &invalid);
        }
        fail();
        game.on_light_stats(ACTOR, &packet);
        assert_eq!(current(&mut game), equipped);
        assert!(game.outbox.is_empty());
        game.on_light_stats(ACTOR, &packet);
        assert_eq!(current(&mut game), equipped.with_uses(140).unwrap());
        assert_eq!(game.outbox.len(), 1);
        let relay = &game.outbox[0];
        assert_eq!(relay.kind, PacketType::ItemStats);
        assert_eq!(relay.target, Target::Player(2));
        let mut expected = packet;
        expected[1..3].copy_from_slice(&ACTOR.to_be_bytes());
        assert_eq!(relay.payload, expected);
        let mut refill = packet;
        refill[14] = 142;
        refill[15..19].copy_from_slice(&(142.0_f32 * 0.007).to_be_bytes());
        game.on_light_stats(ACTOR, &refill);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(current(&mut game), equipped.with_uses(140).unwrap());
        // Stock frames 8100, 8103 and 8104 use the original integer on
        // deactivation. Without a fresh report another increment is refused.
        let mut toggle = vec![0, 0];
        toggle.extend(torch.id().to_be_bytes());
        toggle.push(0);
        toggle.extend(141_i32.to_be_bytes());
        game.on_item_activated(ACTOR, &toggle);
        assert_eq!(current(&mut game).base_fields().unwrap().uses, Some(141));
        assert!(!current(&mut game).activated());
        assert_eq!(game.outbox.len(), 3);
        assert_eq!(&game.outbox[2].payload[2..], &toggle[2..]);
        toggle[6] = 1;
        toggle[10] = 142;
        game.on_item_activated(ACTOR, &toggle);
        assert_eq!(current(&mut game).base_fields().unwrap().uses, Some(141));
        game.tick_equipped_lights();
        toggle[10] = 141;
        toggle[6] = 0;
        game.on_item_activated(ACTOR, &toggle);
        game.world_age += 0.2;
        game.tick_equipped_lights();
        toggle[6] = 1;
        game.on_item_activated(ACTOR, &toggle);
        let mut relit = packet;
        relit[14] = 140;
        relit[15..19].copy_from_slice(&0x3f7ae148_u32.to_be_bytes());
        game.on_light_stats(ACTOR, &relit);
        game.tick_equipped_lights();
        assert_eq!(current(&mut game).base_fields().unwrap().uses, Some(138));
        // The server reached minute 40 just before the second packet in
        // the live retest. The corresponding charge is 138 in either order.
        if tick_first {
            game.world_age += 0.2;
            game.tick_equipped_lights();
            assert_eq!(current(&mut game).base_fields().unwrap().uses, Some(137));
        }
        game.outbox.clear();
        game.on_light_stats(ACTOR, &relit);
        assert_eq!(game.outbox.len(), 1);
        if !tick_first {
            assert_eq!(current(&mut game).base_fields().unwrap().uses, Some(139));
            game.world_age += 0.2;
            game.tick_equipped_lights();
        }
        assert_eq!(current(&mut game).base_fields().unwrap().uses, Some(138));
        game.on_light_stats(ACTOR, &relit);
        assert_eq!(current(&mut game).base_fields().unwrap().uses, Some(138));
        game.world_age += 0.2;
        game.tick_equipped_lights();
        relit[14] = 139;
        relit[15..19].copy_from_slice(&(139.0_f32 * 0.007).to_be_bytes());
        game.outbox.clear();
        game.on_light_stats(ACTOR, &relit);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(current(&mut game).base_fields().unwrap().uses, Some(137));
    }

    #[test]
    fn equipped_light_remembers_its_own_last_active_ten_minute_bucket() {
        let mut game = stock_game(Box::new(MemoryStore::new()));
        join(&mut game, ACTOR, "carrier");
        let torch = give(&mut game, "Base.Torch", 100);
        let other = give(&mut game, "Base.Torch", 101);
        let uses = |game: &mut Game, id| {
            game.own_inventory_item(ACTOR, &ROOT, id).unwrap().base_fields().unwrap().uses.unwrap_or(1)
        };
        let toggle = |game: &mut Game, enabled: u8| {
            let mut request = vec![0, 0];
            request.extend(torch.id().to_be_bytes());
            request.push(enabled);
            request.extend(uses(game, torch.id()).to_be_bytes());
            game.on_item_activated(ACTOR, &request);
            game.tick_equipped_lights();
        };
        game.world_age = 2.01;
        game.complete_equip(ACTOR, torch.id(), true, false).unwrap();
        game.tick_equipped_lights();
        let full = uses(&mut game, torch.id());
        game.world_age = 2.18;
        game.tick_equipped_lights();
        assert_eq!(uses(&mut game, torch.id()), full - 1);
        toggle(&mut game, 0);
        game.world_age = 2.53;
        game.tick_equipped_lights();
        assert_eq!(uses(&mut game, torch.id()), full - 1);
        // Stock skips inactive intervals but uses one charge on relighting
        // in a different minute bucket. A second light starts independently.
        game.complete_equip(ACTOR, other.id(), false, false).unwrap();
        game.tick_equipped_lights();
        toggle(&mut game, 1);
        assert_eq!(uses(&mut game, torch.id()), full - 2);
        assert_eq!(uses(&mut game, other.id()), full);
        toggle(&mut game, 0);
        toggle(&mut game, 1);
        assert_eq!(uses(&mut game, torch.id()), full - 2);
        game.world_age += 1.0; // Same minute of the hour.
        game.tick_equipped_lights();
        assert_eq!(uses(&mut game, torch.id()), full - 2);
        assert_eq!(uses(&mut game, other.id()), full);
        game.world_age += 0.17;
        game.tick_equipped_lights();
        assert_eq!(uses(&mut game, torch.id()), full - 3);
        assert_eq!(uses(&mut game, other.id()), full - 1);
    }

    #[test]
    fn stock_torch_activation_preserves_charge_and_only_relays_committed_state() {
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_game(store);
        join(&mut game, ACTOR, "carrier");
        join(&mut game, 2, "other");
        let torch = give(&mut game, "Base.Torch", 0x144cf153);
        let hammer = give(&mut game, "Base.Hammer", 100);
        let current = |game: &mut Game| game.own_inventory_item(ACTOR, &ROOT, torch.id()).unwrap();
        game.complete_equip(ACTOR, torch.id(), true, false).unwrap();
        assert!(current(&mut game).activated());
        let targets = game.outbox.iter()
            .filter(|out| out.kind == PacketType::SyncItemActivated)
            .map(|out| &out.target).collect::<Vec<_>>();
        assert_eq!(targets, [&Target::Player(ACTOR)]);
        game.outbox.clear();
        // Stock frame 2312, local slot zero, 142 uses remaining.
        let mut request = [0, 0, 0x14, 0x4c, 0xf1, 0x53, 0, 0, 0, 0, 142];
        game.on_item_activated(2, &request);
        game.on_item_activated(ACTOR, &request[..10]);
        fail();
        game.on_item_activated(ACTOR, &request);
        assert!(current(&mut game).activated());
        assert!(game.outbox.is_empty());
        game.on_item_activated(ACTOR, &request);
        assert!(!current(&mut game).activated());
        assert_eq!(game.outbox.len(), 2);
        for id in [ACTOR, 2] {
            assert!(game.outbox.iter().any(|out| out.kind == PacketType::SyncItemActivated
                && out.target == Target::Player(id)
                && out.payload[..2] == ACTOR.to_be_bytes() && out.payload[2..] == request[2..]));
        }
        request[6] = 1;
        request[10] = 2;
        game.on_item_activated(ACTOR, &request);
        request[10] = 142;
        game.on_item_activated(ACTOR, &request);
        game.world_age = 2.0;
        game.light_interval = None;
        game.tick_equipped_lights();
        assert_eq!(current(&mut game).base_fields().unwrap().uses, Some(2));
        game.world_age += 1.0 / 6.0;
        game.tick_equipped_lights();
        game.tick_equipped_lights();
        assert_eq!(current(&mut game).base_fields().unwrap().uses.unwrap_or(1), 1);
        game.world_age += 0.18;
        game.tick_equipped_lights();
        assert_eq!(current(&mut game).base_fields().unwrap().uses, Some(0));
        assert!(!current(&mut game).activated());
        game.on_item_activated(ACTOR, &request);
        assert!(!current(&mut game).activated());
        request[2..6].copy_from_slice(&hammer.id().to_be_bytes());
        game.on_item_activated(ACTOR, &request);
        assert_eq!(game.own_inventory_item(ACTOR, &ROOT, hammer.id()), Some(hammer));
    }

    #[test]
    fn timed_equip_keeps_a_handgun_with_an_offhand_item_but_not_an_offhand_weapon() {
        let mut game = stock_game(Box::new(MemoryStore::new()));
        join(&mut game, ACTOR, "carrier");
        give(&mut game, "Base.Pistol", 100);
        give(&mut game, "Base.Hammer", 101);
        give(&mut game, "Base.Bullets9mm", 102);

        equip(&mut game, 100, -1);
        hand_action(&mut game, 1, "ISEquipWeaponAction", 101, false);
        tick_after(&mut game, 500);
        assert_eq!(saved_hands(&game), (-1, 101));

        hand_action(&mut game, 2, "ISEquipWeaponAction", 100, true);
        tick_after(&mut game, 500);
        assert_eq!(saved_hands(&game), (100, -1));

        hand_action(&mut game, 3, "ISEquipWeaponAction", 102, false);
        tick_after(&mut game, 500);
        assert_eq!(saved_hands(&game), (100, 102));
    }

    #[test]
    fn draw_model_and_durable_hotbar_slot_survive_both_packet_orders_and_restart() {
        let db = std::env::temp_dir().join(format!("necrod-hotbar-draw-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let mut game = stock_game(Box::new(SqliteStore::open(&db).unwrap()));
        join(&mut game, ACTOR, "carrier");
        join(&mut game, 2, "observer");
        game.remote_players.insert((2, ACTOR));
        let pistol = give(&mut game, "Base.Pistol", 100);
        let mut weapon = pistol.weapon().unwrap();
        weapon.contains_clip = true;
        weapon.round_chambered = true;
        let loaded = pistol
            .with_weapon(&weapon)
            .unwrap()
            .with_current_ammo_count(3)
            .unwrap();
        game.inventory.remove_item(&ROOT, 100).unwrap();
        game.inventory.insert_item(&ROOT, loaded).unwrap();
        let add = request(ACTOR, "Holster Right", 100);
        let hide = request(ACTOR, "Holster Right", -1);
        let fields = field_request(100, 2, "HolsterRight", "Holster Right");
        let clear = field_request(100, -1, "", "");
        game.on_attach_item(ACTOR, &add);
        game.on_hotbar_fields(ACTOR, &fields);
        let assigned = game.own_inventory_item(ACTOR, &ROOT, 100).unwrap();
        let check_state = |game: &mut Game, hands: (i32, i32), on_holster: bool, weight: f32| {
            assert_eq!(game.hands[&ACTOR], hands);
            assert_eq!(
                game.own_inventory_item(ACTOR, &ROOT, 100).unwrap(),
                assigned
            );
            assert_eq!(!game.player_attachments[&ACTOR].is_empty(), on_holster);
            let actual =
                game.inventory
                    .player_carry_weight(ACTOR, |id| id == hands.0 || id == hands.1, 0.3);
            assert!((actual - weight).abs() < 1e-6);
        };
        check_state(&mut game, (-1, -1), true, 1.246);

        hand_action(&mut game, 1, "ISEquipWeaponAction", 100, true);
        game.outbox.clear();
        game.on_attach_item(ACTOR, &hide);
        check_state(&mut game, (-1, -1), false, 1.246);
        assert!(game.outbox.iter().any(|out| {
            out.target == Target::Player(2) && out.kind == PacketType::GameCharacterAttachedItem
        }));
        // An unrelated refresh cannot put the pistol back on the model.
        game.on_hotbar_fields(ACTOR, &fields);
        game.refresh_attachment_models(ACTOR);
        check_state(&mut game, (-1, -1), false, 1.246);
        let cancel = NetTimedAction::reject(1, 0).encode();
        game.on_net_timed_action("127.0.0.1:1".parse().unwrap(), ACTOR, &cancel);
        check_state(&mut game, (-1, -1), true, 1.246);

        hand_action(&mut game, 2, "ISEquipWeaponAction", 100, true);
        game.on_attach_item(ACTOR, &hide);
        tick_after(&mut game, 500);
        check_state(&mut game, (100, -1), false, 0.534);
        assert_eq!(saved_hands(&game), (100, -1));
        drop(game);

        let mut game = stock_game(Box::new(SqliteStore::open(&db).unwrap()));
        game.resume_profile(ACTOR, "carrier", 0).unwrap();
        game.player_ready(ACTOR, AT);
        check_state(&mut game, (100, -1), false, 0.534);
        // The add packet from put-away can arrive before the hand clears.
        game.on_attach_item(ACTOR, &add);
        check_state(&mut game, (100, -1), false, 0.534);
        hand_action(&mut game, 3, "ISUnequipAction", 100, true);
        tick_after(&mut game, 500);
        check_state(&mut game, (-1, -1), true, 1.246);
        drop(game);

        let mut game = stock_game(Box::new(SqliteStore::open(&db).unwrap()));
        game.resume_profile(ACTOR, "carrier", 0).unwrap();
        game.player_ready(ACTOR, AT);
        check_state(&mut game, (-1, -1), true, 1.246);
        hand_action(&mut game, 4, "ISEquipWeaponAction", 100, false);
        tick_after(&mut game, 500);
        game.on_attach_item(ACTOR, &hide);
        check_state(&mut game, (-1, 100), false, 0.534);
        game.on_hotbar_fields(ACTOR, &clear);
        assert_eq!(saved_hands(&game), (-1, 100));
        assert_eq!(
            game.own_inventory_item(ACTOR, &ROOT, 100)
                .unwrap()
                .attachment(),
            Some(ItemAttachment::default())
        );
        equip(&mut game, -1, -1);

        game.on_attach_item(ACTOR, &add);
        game.on_hotbar_fields(ACTOR, &fields);
        game.on_attach_item(ACTOR, &hide);
        check_state(&mut game, (-1, -1), false, 1.246);
        game.on_hotbar_fields(ACTOR, &clear);
        assert_eq!(
            game.own_inventory_item(ACTOR, &ROOT, 100)
                .unwrap()
                .attachment(),
            Some(ItemAttachment::default())
        );
        assert!(game.player_attachments[&ACTOR].is_empty());

        game.on_attach_item(ACTOR, &add);
        assert_eq!(
            game.player_attachments[&ACTOR],
            [("Holster Right".into(), 100)]
        );
        game.on_attach_item(ACTOR, &hide);
        assert_eq!(
            game.own_inventory_item(ACTOR, &ROOT, 100)
                .unwrap()
                .attachment(),
            Some(ItemAttachment::default())
        );
        assert!(game.player_attachments[&ACTOR].is_empty());
        drop(game);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn held_inventory_transfers_commit_the_final_hands_and_cold_profile() {
        let db =
            std::env::temp_dir().join(format!("necrod-held-inventory-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let (store, fail) =
            fixtures::store_with_failure_injection(Box::new(SqliteStore::open(&db).unwrap()));
        let mut game = stock_game(store);
        join(&mut game, ACTOR, "carrier");
        join(&mut game, 2, "observer");
        game.remote_players.insert((2, ACTOR));
        let pistol = give(&mut game, "Base.Pistol", 100);
        let mut loaded = pistol.weapon().unwrap();
        loaded.round_chambered = true;
        loaded.contains_clip = true;
        let sight = give(&mut game, "Base.TritiumSights", 101);
        game.inventory.remove_item(&ROOT, sight.id()).unwrap();
        loaded.attachments.push(sight);
        let pistol = pistol
            .with_weapon(&loaded)
            .unwrap()
            .with_current_ammo_count(3)
            .unwrap();
        game.inventory.remove_item(&ROOT, 100).unwrap();
        game.inventory.insert_item(&ROOT, pistol.clone()).unwrap();
        let bag = give(&mut game, "Base.Bag_Schoolbag", 200);
        let secondary = give(&mut game, "Base.Sheet", 201);
        let ballast = ItemRecord::fresh_with(
            secondary.registry_id(),
            202,
            &nec_proto::item::BaseFields {
                weight: Some(10.0),
                ..Default::default()
            },
        );
        game.inventory.insert_item(&ROOT, ballast).unwrap();
        let pocket = ContainerId::InventoryContainer {
            player: 0,
            world_item_id: bag.id(),
        };
        equip(&mut game, pistol.id(), secondary.id());
        assert_eq!(saved_hands(&game), (100, 201));
        assert_eq!(game.reported_carry[&ACTOR], (12, 0));
        let outward = entry(100, &WIRE_ROOT, &pocket);
        let inward = entry(100, &pocket, &WIRE_ROOT);

        let delay = submit_transfer(&mut game, 1, vec![outward.clone(), inward.clone()]);
        tick_after(&mut game, delay);
        assert_eq!(
            saved_hands(&game),
            (100, 201),
            "final top-level placement keeps the hand"
        );
        assert!(game.outbox.iter().all(|out| out.kind != PacketType::Equip));

        let delay = submit_transfer(&mut game, 2, vec![outward.clone()]);
        let cancelled = [2, TransactionState::Reject as u8];
        game.on_item_transaction("127.0.0.1:1".parse().unwrap(), ACTOR, &cancelled);
        tick_after(&mut game, delay);
        assert_eq!(saved_hands(&game), (100, 201));

        let delay = submit_transfer(&mut game, 3, vec![outward.clone()]);
        game.skew_ms += delay + 1;
        game.advance_received_clock();
        game.outbox.clear();
        fail();
        game.tick_inventory_transfers(game.now_ms());
        assert_eq!(saved_hands(&game), (100, 201));
        assert!(game.own_inventory_item(ACTOR, &ROOT, 100).is_some());
        assert!(game.outbox.iter().all(|out| out.kind != PacketType::Equip));
        assert_eq!(
            ItemTransaction::decode(&game.outbox.last().unwrap().payload)
                .unwrap()
                .state,
            TransactionState::Reject
        );

        let delay = submit_transfer(&mut game, 4, vec![outward]);
        tick_after(&mut game, delay);
        assert_eq!(game.hands[&ACTOR], (-1, 201));
        assert_eq!(saved_hands(&game), (-1, 201));
        let changed = game
            .outbox
            .iter()
            .position(|out| out.kind == PacketType::Equip)
            .unwrap();
        let done = game
            .outbox
            .iter()
            .position(|out| out.kind == PacketType::ItemTransaction)
            .unwrap();
        assert!(changed < done);
        assert_eq!(game.outbox[changed].target, Target::Near);
        assert_eq!(game.outbox[changed].payload[2..4], [0, 1]);
        assert_eq!(game.reported_carry[&ACTOR], (12, 1));
        // The fixture is barefoot and the schoolbag is in inventory. Stock
        // applies the 0.85 run modifier to the base and 0.85 to the walk.
        let expected_walk = (0.65f32 * 0.925 * 0.85).to_be_bytes();
        for recipient in [ACTOR, 2] {
            let speed = game
                .outbox
                .iter()
                .rev()
                .find(|packet| {
                    packet.kind == PacketType::PlayerInjuries
                        && packet.target == Target::Player(recipient)
                })
                .unwrap();
            assert_eq!(&speed.payload[14..18], &expected_walk);
        }

        let delay = submit_transfer(&mut game, 5, vec![inward]);
        tick_after(&mut game, delay);
        assert_eq!(game.own_inventory_item(ACTOR, &ROOT, 100).unwrap(), pistol);
        game.on_attach_item(ACTOR, &request(ACTOR, "Holster Right", 100));
        game.on_hotbar_fields(
            ACTOR,
            &field_request(100, 2, "HolsterRight", "Holster Right"),
        );
        let before = game.own_inventory_item(ACTOR, &ROOT, 100).unwrap();
        let carried = |game: &Game| {
            let hands = game.hands[&ACTOR];
            game.inventory
                .player_carry_weight(ACTOR, |id| id == hands.0 || id == hands.1, 0.3)
        };
        let warm = carried(&game);
        drop(game);

        let mut game = stock_game(Box::new(SqliteStore::open(&db).unwrap()));
        game.resume_profile(ACTOR, "carrier", 0).unwrap();
        assert_eq!(game.hands[&ACTOR], (-1, 201));
        assert_eq!(game.own_inventory_item(ACTOR, &ROOT, 100).unwrap(), before);
        assert!((carried(&game) - warm).abs() < 1e-6);
        game.player_ready(ACTOR, AT);
        equip(&mut game, 100, 100);
        let floor = ContainerId::Floor {
            x: 10,
            y: 10,
            z: 0,
            squares: Vec::new(),
        };
        let delay = submit_transfer(&mut game, 6, vec![entry(100, &WIRE_ROOT, &floor)]);
        tick_after(&mut game, delay);
        assert_eq!(saved_hands(&game), (-1, -1));
        assert_eq!(game.inventory.items_in(&floor).unwrap()[0].id(), 100);
        let stale = game.hand_profile_write(ACTOR, (100, -1)).unwrap();
        game.inventory.store_mut().commit(&[stale]).unwrap();
        drop(game);
        let mut game = stock_game(Box::new(SqliteStore::open(&db).unwrap()));
        game.resume_profile(ACTOR, "carrier", 0).unwrap();
        assert_eq!(
            game.hands[&ACTOR],
            (-1, -1),
            "a stale dropped link is not restored"
        );
        drop(game);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn attach_connect_removes_only_the_original_grip_and_fields_preserve_a_draw() {
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_game(store);
        join(&mut game, ACTOR, "carrier");
        join(&mut game, 2, "observer");
        game.remote_players.insert((2, ACTOR));
        give(&mut game, "Base.Pistol", 100);
        give(&mut game, "Base.Sheet", 101);
        let send = |game: &mut Game, data: &[u8]| {
            game.outbox.clear();
            game.on_net_timed_action("127.0.0.1:1".parse().unwrap(), ACTOR, data);
            NetTimedAction::decode(&game.outbox.last().unwrap().payload).unwrap()
        };
        equip(&mut game, 101, 100);
        let wrong = attach_request(2, &WIRE_ROOT, 1, 100);
        assert_eq!(send(&mut game, &wrong).state, TransactionState::Reject);
        let attach = attach_request(0, &WIRE_ROOT, 2, 100);
        assert_eq!(send(&mut game, &attach).duration, Some(-1));
        assert_eq!(game.hands[&ACTOR], (101, 100));
        let due = game.timed[0].due_ms;
        assert_eq!(send(&mut game, &attach).duration, Some(-1));
        assert_eq!(
            game.timed[0].due_ms, due,
            "a repeat does not reschedule attachConnect"
        );
        tick_after(&mut game, ATTACH_CONNECT_MS);
        assert_eq!(saved_hands(&game), (101, -1));
        let equip_index = game
            .outbox
            .iter()
            .position(|out| out.kind == PacketType::Equip)
            .unwrap();
        let done_index = game
            .outbox
            .iter()
            .position(|out| out.kind == PacketType::NetTimedAction)
            .unwrap();
        assert!(equip_index < done_index);

        equip(&mut game, 100, 100);
        assert_eq!(send(&mut game, &attach).duration, Some(-1));
        tick_after(&mut game, ATTACH_CONNECT_MS);
        assert_eq!(
            saved_hands(&game),
            (100, 100),
            "a replay cannot clear a fresh draw"
        );
        game.on_attach_item(ACTOR, &request(ACTOR, "Holster Right", 100));
        let fields = field_request(100, 2, "HolsterRight", "Holster Right");
        game.on_hotbar_fields(ACTOR, &fields);
        game.on_attach_item(ACTOR, &request(ACTOR, "Holster Right", -1));
        game.on_hotbar_fields(ACTOR, &fields);
        assert_eq!(saved_hands(&game), (100, 100));
        assert_eq!(
            game.own_inventory_item(ACTOR, &ROOT, 100)
                .unwrap()
                .attachment()
                .unwrap()
                .slot,
            2
        );
        assert!(
            game.player_attachments[&ACTOR].is_empty(),
            "the held model is shown once"
        );
        game.on_hotbar_fields(ACTOR, &field_request(100, -1, "", ""));
        assert_eq!(saved_hands(&game), (100, 100), "detaching does not unequip");
        assert_eq!(
            game.own_inventory_item(ACTOR, &ROOT, 100)
                .unwrap()
                .attachment(),
            Some(ItemAttachment::default())
        );

        let attach = attach_request(0, &WIRE_ROOT, 3, 100);
        assert_eq!(send(&mut game, &attach).duration, Some(-1));
        equip(&mut game, -1, -1);
        equip(&mut game, 100, 100);
        tick_after(&mut game, ATTACH_CONNECT_MS);
        assert_eq!(
            saved_hands(&game),
            (100, 100),
            "a pending action does not clear a new grip"
        );
        let attach = attach_request(0, &WIRE_ROOT, 4, 100);
        assert_eq!(send(&mut game, &attach).duration, Some(-1));
        let cancel = NetTimedAction::reject(4, 0).encode();
        game.on_net_timed_action("127.0.0.1:1".parse().unwrap(), ACTOR, &cancel);
        tick_after(&mut game, ATTACH_CONNECT_MS);
        assert_eq!(saved_hands(&game), (100, 100));
        let attach = attach_request(0, &WIRE_ROOT, 5, 100);
        assert_eq!(send(&mut game, &attach).duration, Some(-1));
        let Effect::AttachHotbar(job) = game.timed.pop().unwrap().effect else {
            panic!("unexpected action");
        };
        game.outbox.clear();
        fail();
        assert!(game.complete_hotbar_attach(ACTOR, 5, job).is_err());
        assert_eq!(saved_hands(&game), (100, 100));
        assert!(game.outbox.is_empty());
        assert_eq!(send(&mut game, &attach).duration, Some(-1));
        tick_after(&mut game, ATTACH_CONNECT_MS);
        assert_eq!(
            saved_hands(&game),
            (-1, -1),
            "the same item leaves both hands"
        );
    }

    fn utf(out: &mut Vec<u8>, value: &str) {
        out.extend((value.len() as u16).to_be_bytes());
        out.extend(value.as_bytes());
    }

    fn request(player: i16, location: &str, item: i32) -> Vec<u8> {
        let mut out = vec![2];
        out.extend(player.to_be_bytes());
        utf(&mut out, location);
        let container = if item == -1 {
            ContainerId::Undefined
        } else {
            ContainerId::PlayerInventory { player }
        };
        out.extend(container.encode());
        out.extend(item.to_be_bytes());
        out
    }

    #[test]
    fn attachments_bind_ownership_and_survive_the_corpse_saved_order() {
        let mut fixture = fixtures::World::new();
        fixture.give_player(ItemRecord::plain(0, 0));
        fixture.give_player(ItemRecord::plain(2, 0));
        let item = fixture.give_player(ItemRecord::plain(0, 0));
        let mut game = Game::new(fixture.inventory);
        game.attachment_locations = vec!["Belt Right".into(), "Belt Left".into()];
        game.names.insert(1, "bob".into());
        game.positions.insert(1, (1.5, 0.5, 0.0));
        game.positions.insert(2, (2.5, 0.5, 0.0));
        game.positions.insert(3, (3.5, 0.5, 0.0));
        game.remote_players.insert((2, 1));
        game.remote_players.insert((3, 1));
        game.on_attach_item(1, &request(2, "Belt Right", item));
        game.on_attach_item(1, &request(1, "Belt Right", item + 1));
        game.on_attach_item(1, &request(1, "missing", item));
        assert!(game.outbox.is_empty());

        game.on_attach_item(1, &request(1, "Belt Right", item));
        game.on_attach_item(1, &request(1, "Belt Right", item)); // repeated animation notification
        assert_eq!(game.outbox.len(), 2);
        assert_eq!(game.outbox[0].kind, PacketType::GameCharacterAttachedItem);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        game.on_attach_item(1, &request(1, "Belt Left", item));
        assert_eq!(game.outbox.len(), 6); // old model cleared before new model for existing observers

        let container = ContainerId::PlayerInventory { player: 1 };
        let mut fields = 1_i16.to_be_bytes().to_vec();
        fields.extend(container.encode());
        fields.extend(item.to_be_bytes());
        fields.extend([0; 60]);
        fields.extend(3_i32.to_be_bytes());
        utf(&mut fields, "SmallBeltLeft");
        utf(&mut fields, "Belt Left");
        fields.extend([0; 6]);
        game.on_hotbar_fields(1, &fields);
        let saved = game.inventory.player_inventory(1).unwrap();
        let attached = saved
            .items
            .iter()
            .find(|record| record.id() == item)
            .unwrap();
        assert_eq!(
            attached.attachment().unwrap(),
            ItemAttachment {
                slot: 3,
                slot_type: "SmallBeltLeft".into(),
                model: "Belt Left".into()
            }
        );
        game.remote_players.remove(&(3, 1));
        game.outbox.clear();
        assert!(game.ensure_remote_player(3, 1));
        let profile = &game.outbox[0];
        assert_eq!(profile.kind, PacketType::ConnectedPlayer);
        let mut tail = 1_i32.to_be_bytes().to_vec();
        utf(&mut tail, "Belt Left");
        utf(&mut tail, "Base.Item0");
        tail.extend(item.to_be_bytes());
        tail.extend([0; 12]);
        assert!(profile.payload.ends_with(&tail));
        let mut payload = Reader::new(&profile.payload);
        assert_eq!(payload.i16().unwrap(), 1);

        game.outbox.clear();
        game.player_fall_on_front
            .insert(1, nec_proto::lifecycle::combat_fall_on_front(0x04));
        game.kill_player_by(1, (2, 1), 0.5);
        let packet = game
            .outbox
            .iter()
            .find(|event| event.kind == PacketType::PlayerDeath)
            .unwrap();
        let (death, body) = PlayerDeath::decode_with_inventory(&packet.payload).unwrap();
        assert!(death.fall_on_front);
        assert_eq!(body.attached, [("Belt Left".into(), 1)]);
        assert_eq!(body.container.items[1].id(), item);
        let (square, _, links) = game
            .inventory
            .corpse_at(1, 0, 0, death.object_id.unwrap())
            .unwrap();
        assert_eq!(links[1], [("Belt Left".into(), item)]);

        game.inventory.player_joined(2, "looter", 0);
        let destination = ContainerId::PlayerInventory { player: 2 };
        game.inventory
            .apply(
                &[Move {
                    item_id: item,
                    source: ContainerId::DeadBody {
                        x: square.x,
                        y: square.y,
                        z: square.z as i8,
                        index: square.index,
                    },
                    destination: destination.clone(),
                    offset: None,
                }],
                &[],
                true,
            )
            .unwrap();
        let looted = game.inventory.items_in(&destination).unwrap();
        assert_eq!(looted[0].attachment(), Some(ItemAttachment::default()));
    }
}
