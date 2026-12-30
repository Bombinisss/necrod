//! Native 3D placement and dropping an item through a vehicle door.
use super::{inventory, ContainerId, Game, PacketType, Reject, Target};
use nec_game::inventory::ItemEdit;
use nec_proto::item::ItemRecord;
use nec_proto::timed_action::{arguments, Argument, DURATION_UNIT_MS};

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Job {
    item: i32,
    at: (i32, i32, i8),
    offset: (f32, f32, f32),
    rotation: f32,
    door: Option<(i16, String)>,
    pub duration: i64,
}

fn placement_duration(weight: f32, timing: nec_game::transaction::TransferTiming) -> i64 {
    // ISDropWorldItemAction:getDuration returns one tick for instant
    // actions. Transaction.getDuration returns zero for a normal transfer.
    if timing.instant {
        return DURATION_UNIT_MS as i64;
    }
    let units = 5.0 * f64::from(weight.min(3.0)) * f64::from(timing.multiplier());
    (units * DURATION_UNIT_MS as f64) as i64
}

impl Game {
    pub(super) fn transfer_timing(&self, actor: i16) -> nec_game::transaction::TransferTiming {
        let catalog = self.inventory.catalog();
        let gloves = self
            .worn_garments
            .get(&actor)
            .into_iter()
            .flatten()
            .any(|g| {
                catalog
                    .lookup(&g.item_type)
                    .and_then(|id| catalog.info(id))
                    .is_some_and(|info| {
                        info.script
                            .tags
                            .iter()
                            .any(|tag| tag == "base:awkwardgloves")
                    })
            });
        nec_game::transaction::TransferTiming {
            instant: self.instant_actions_enabled(actor),
            dextrous: self.player_has_trait(actor, "dextrous"),
            all_thumbs: self.player_has_trait(actor, "allthumbs"),
            awkward_gloves: gloves,
        }
    }

    pub(super) fn prepare_item_placement(
        &mut self,
        actor: i16,
        bytes: &[u8],
        from_vehicle: bool,
    ) -> Result<Job, &'static str> {
        let args = arguments(bytes).map_err(|_| "invalid placement arguments")?;
        let named = |key| Argument::named(&args, key);
        let Some(Argument::Item(ContainerId::PlayerInventory { player }, id)) = named("item")
        else {
            return Err("placement requires a main inventory item");
        };
        if !self.wire_player_is(actor, *player) {
            return Err("wrong placement owner");
        }
        let Some(Argument::Square(x, y, z)) = named(if from_vehicle { "dropSquare" } else { "sq" }) else {
            return Err("missing placement square");
        };
        let number = |key, min, max| {
            named(key)
                .and_then(Argument::number)
                .filter(|v| (min..=max).contains(v))
                .map(|v| v as f32)
                .ok_or("invalid placement coordinate")
        };
        let (door, offset, rotation) = if from_vehicle {
            let (Some(Argument::Vehicle(vehicle)), Some(Argument::Part(id, name))) =
                (named("vehicle"), named("door")) else {
                return Err("missing vehicle door");
            };
            if vehicle != id {
                return Err("door belongs to a different vehicle");
            }
            // Lua chooses the heading on the server. IsoWorldInventoryObject
            // randomizes each zero horizontal offset to a thousandth of a tile.
            let mut rng = nec_game::loot::Rng::new(crate::server_nanos() as u64 ^ *id as u64);
            (Some((*vehicle, name.clone())),
             (rng.below(1000) as f32 / 1000.0, rng.below(1000) as f32 / 1000.0, 0.0),
             rng.below(360) as f32)
        } else {
            (None, (
                number("xoffset", 0.0, 1.0)?,
                number("yoffset", 0.0, 1.0)?,
                number("zoffset", 0.0, 1.0)?,
            ), number("rotation", -360.0, 360.0)?)
        };
        let mut job = Job {
            item: *id,
            at: (*x, *y, *z),
            door,
            offset,
            rotation,
            duration: 0,
        };
        let (item, _, _) = self
            .placement_item(actor, &job)
            .map_err(|_| "item cannot be placed here")?;
        let catalog = self.inventory.catalog();
        job.duration = placement_duration(catalog.weight(&item), self.transfer_timing(actor));
        Ok(job)
    }

    fn placement_item(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<(ItemRecord, ContainerId, i32), Reject> {
        let (x, y, z) = job.at;
        let at = (x, y, i32::from(z));
        let reachable = match &job.door {
            Some((id, door)) => self.passenger_drop_square(actor, *id, door) == Some(job.at),
            None => self.can_reach_ignition_tile(actor, at),
        };
        if self.dead.contains(&actor)
            || !reachable
            || !self.house_interaction_allowed(actor, x, y)
        {
            return Err(Reject::Unsupported("unreachable placement square"));
        }
        if self
            .hands
            .get(&actor)
            .is_some_and(|&(a, b)| a == job.item || b == job.item)
            || self
                .worn_garments
                .get(&actor)
                .is_some_and(|w| w.iter().any(|g| g.item_id == job.item))
        {
            return Err(Reject::Unsupported("unequip before placing"));
        }
        let source = ContainerId::PlayerInventory { player: actor };
        let item = self
            .own_inventory_item(actor, &source, job.item)
            .ok_or(Reject::NotInSource)?;
        // Generators have their own handler. Do not silently turn special
        // objects such as radios into inert world inventory items.
        if !self
            .inventory
            .catalog()
            .info(item.registry_id())
            .is_some_and(|info| info.script.kind == "normal"
                || (job.door.is_some() && matches!(info.script.kind.as_str(),
                    "weapon" | "food" | "clothing" | "literature" | "drainable" | "container")))
        {
            return Err(Reject::Unsupported("unsupported placement item type"));
        }
        let floor = ContainerId::Floor {
            x,
            y,
            z,
            squares: Vec::new(),
        };
        let objects = self
            .inventory
            .ground_objects(x, y, at.2)
            .ok_or(Reject::NotOnTheFloor)?;
        let existing = self.inventory.items_in(&floor)?;
        let catalog = self.inventory.catalog();
        let weight = existing
            .iter()
            .map(|record| catalog.weight(record))
            .sum::<f32>();
        if weight + catalog.weight(&item) > 50.0 {
            return Err(Reject::NoRoom);
        }
        Ok((item, floor, (objects + existing.len()) as i32))
    }

    pub(super) fn finish_item_placement(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        let (mut item, floor, index) = self.placement_item(actor, &job)?;
        item.set_world_z_rotation(job.rotation)
            .ok_or(Reject::Unsupported("invalid item layout"))?;
        let source = ContainerId::PlayerInventory { player: actor };
        let edits = [
            ItemEdit {
                container: source.clone(),
                remove: Some(job.item),
                insert: None,
            },
            ItemEdit {
                container: floor,
                remove: None,
                insert: Some(item.clone()),
            },
        ];
        self.inventory.commit_placed_item(&edits, job.offset)?;
        self.push(
            Target::Player(actor),
            PacketType::RemoveInventoryItemFromContainer,
            inventory::encode_remove_items(&source, &[job.item]),
        );
        let (x, y, z) = job.at;
        let mut item = item;
        self.inventory.catalog().materialize_ground_fluid(&mut item);
        self.push(
            Target::Near,
            PacketType::AddItemToMap,
            nec_proto::world_item::AddItemToMap {
                object: nec_proto::world_item::WorldItemObject {
                    drop_time: self.inventory.world_hours(),
                    bits: 1,
                    ..nec_proto::world_item::WorldItemObject::dropped(item, job.offset)
                },
                x, y, z: i32::from(z),
                object_index: index,
                is_special_object: false,
                is_world_object: true,
            }.encode(),
        );
        self.transferred_attachment_links(actor, &[job.item]);
        self.sync_carry_change(actor);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::Effect;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;
    use nec_proto::inventory::TransactionState;
    use nec_proto::services::{put_i32, put_utf};
    use nec_proto::timed_action::NetTimedAction;
    use nec_proto::world_item::AddItemToMap;
    use std::path::Path;

    fn request(slot: i16, xoff: f64) -> Vec<u8> {
        let mut bytes = vec![5, 1, 0, 0];
        put_utf(&mut bytes, "ISDropWorldItemAction");
        put_utf(&mut bytes, "");
        put_i32(&mut bytes, 8);
        bytes.push(1);
        put_utf(&mut bytes, "character");
        bytes.extend([8, 0, 0, 0, 1]);
        put_utf(&mut bytes, "item");
        bytes.push(6);
        bytes.extend(ContainerId::PlayerInventory { player: slot }.encode());
        put_i32(&mut bytes, 11);
        bytes.push(1);
        put_utf(&mut bytes, "sq");
        bytes.push(13);
        put_i32(&mut bytes, 7447);
        put_i32(&mut bytes, 8320);
        bytes.push(0);
        for (key, value) in [
            ("xoffset", xoff),
            ("yoffset", 0.55),
            ("zoffset", 0.25),
            ("rotation", 0.0),
        ] {
            bytes.push(1);
            put_utf(&mut bytes, key);
            bytes.push(2);
            bytes.extend(value.to_be_bytes());
        }
        bytes.push(1);
        put_utf(&mut bytes, "isMultiple");
        bytes.extend([5, 0]);
        bytes
    }

    #[test]
    fn item_placement_duration_keeps_one_instant_tick_and_caps_weight() {
        use nec_game::transaction::TransferTiming;
        let normal = TransferTiming::default();
        assert_eq!(placement_duration(1.5, normal), 150);
        assert_eq!(placement_duration(8.0, normal), 300);
        assert_eq!(placement_duration(1.5, TransferTiming { instant: true, ..normal }), 20);
        assert_eq!(placement_duration(1.5, TransferTiming { dextrous: true, ..normal }), 75);
        assert_eq!(placement_duration(1.5, TransferTiming {
            all_thumbs: true, awkward_gloves: true, ..normal
        }), 300);
    }

    #[test]
    fn item_placement_checks_reach_and_commits_the_pillow_before_publication() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.set_world(data.world.clone());
        game.prepare_character(1, "sleeper", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let actor = (7446.5, 8320.5, 0.0);
        game.positions.insert(1, actor);
        let registry = game.inventory.catalog().lookup("Base.Pillow").unwrap();
        let pillow = game.inventory.build_item(registry, 11).unwrap();
        let source = ContainerId::PlayerInventory { player: 1 };
        game.inventory.insert_item(&source, pillow).unwrap();
        let peer = "127.0.0.1:49123".parse().unwrap();
        let reply = |g: &Game| {
            NetTimedAction::decode(
                &g.outbox
                    .iter()
                    .rev()
                    .find(|p| p.kind == PacketType::NetTimedAction)
                    .unwrap()
                    .payload,
            )
            .unwrap()
        };
        for bad in [request(4, 0.45), request(0, -0.5), request(0, f64::NAN)] {
            game.on_net_timed_action(peer, 1, &bad);
            assert_eq!(reply(&game).state, TransactionState::Reject);
        }
        let wire = request(0, 0.45);
        game.on_net_timed_action(peer, 1, &wire);
        assert_eq!(reply(&game), NetTimedAction::accept(5, 1, 100));
        let Effect::PlaceItem(job) = game.timed[0].effect.clone() else {
            unreachable!()
        };
        game.positions.insert(1, (7447.5, 8321.5, 0.0)); // wall across the adjacent square
        game.skew_ms += 150;
        game.tick();
        assert_eq!(reply(&game).state, TransactionState::Reject);
        game.positions.insert(1, actor);
        game.outbox.clear();
        fail();
        assert!(game.finish_item_placement(1, job).is_err());
        assert!(game.outbox.is_empty());
        assert!(game.own_inventory_item(1, &source, 11).is_some());
        game.on_net_timed_action(peer, 1, &wire);
        game.skew_ms += 150;
        game.tick();
        assert_eq!(reply(&game).state, TransactionState::Done);
        assert!(game.own_inventory_item(1, &source, 11).is_none());
        let add = game
            .outbox
            .iter()
            .find(|p| p.kind == PacketType::AddItemToMap)
            .unwrap();
        assert_eq!(add.target, Target::Near);
        let map = AddItemToMap::decode(&add.payload).unwrap();
        assert_eq!((map.x, map.y, map.z), (7447, 8320, 0));
        assert_eq!(map.object.item.id(), 11);
        let saved = game.inventory.floor_items_in_chunk(7447 / 8, 8320 / 8);
        let floor = &saved.iter().find(|(at, _)| *at == (7, 0, 0)).unwrap().1;
        assert_eq!(floor.len(), 1);
        assert!(floor[0].ignore_remove_sandbox);
        assert_eq!(map.object.bits & 1, 1);
        assert_eq!(floor[0].offset, (0.45, 0.55, 0.25));
        assert_eq!(floor[0].record, map.object.item);
        game.on_net_timed_action(peer, 1, &wire);
        assert_eq!(reply(&game).state, TransactionState::Reject);
    }
}
