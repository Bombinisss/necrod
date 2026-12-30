//! ISEquipHeavyItem takes one inventory record into both hands. The floor
//! path receives an item reference even when stock Lua loses its container.
use super::{
    Game, PacketType, Target,
    animals::trapping::Release,
    topology::{At, position_square},
};
use nec_game::inventory::{ItemEdit, Reject};
use nec_persist::StoreWrite;
use nec_proto::inventory::{self, ContainerId};
use nec_proto::item::ItemRecord;
use nec_proto::timed_action::{Argument, arguments};

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Job {
    source: ContainerId,
    item: i32,
}

// Drop and Place enqueue a second action that needs the item in inventory.
pub(super) fn placement_follows(bytes: &[u8]) -> bool {
    arguments(bytes).is_ok_and(|args| {
        matches!(Argument::named(&args, "reason"), Some(Argument::Text(reason))
            if matches!(reason.as_str(), "drop" | "place"))
    })
}

impl Game {
    pub(super) fn finish_unequip_action(
        &mut self,
        actor: i16,
        id: i32,
        placement_follows: bool,
    ) -> Result<(), Reject> {
        let hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        if placement_follows || (hands.0 != id && hands.1 != id) {
            return self.complete_unequip(actor, id);
        }
        let Some(item) = self
            .heavy_hand_items(actor)
            .into_iter()
            .find(|i| i.id() == id)
        else {
            return self.complete_unequip(actor, id);
        };
        let clear = |held| if held == id { -1 } else { held };
        let after = (clear(hands.0), clear(hands.1));
        let mut writes = vec![self.hand_profile_write(actor, after)?];
        let mut edits = Vec::new();
        let mut releases = Vec::new();
        let drops = self
            .stage_heavy_hand_drops(actor, vec![item], &mut edits, &mut writes, &mut releases)
            .map_err(Reject::Unsupported)?;
        let mut changes = self.inventory.commit_item_edits(&edits, writes)?;
        self.set_hotbar_aware_hands(actor, after);
        self.send_equip(actor, Target::Near);
        changes.retain(|edit| matches!(edit.container, ContainerId::PlayerInventory { .. }));
        self.publish_item_edits(actor, changes);
        for release in releases {
            self.publish_caught_animal_release(release);
        }
        if let Some((square, first, items)) = drops {
            self.tell_topology_drops(square, first, items);
        }
        self.refresh_attachment_models(actor);
        self.sync_carry_change(actor);
        Ok(())
    }

    pub(super) fn heavy_hand_items(&mut self, actor: i16) -> Vec<ItemRecord> {
        let root = ContainerId::PlayerInventory { player: actor };
        let (primary, secondary) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let mut drops = Vec::new();
        for id in [Some(primary), (secondary != primary).then_some(secondary)]
            .into_iter()
            .flatten()
            .filter(|id| *id >= 0)
        {
            let Some(item) = self.own_inventory_item(actor, &root, id) else {
                continue;
            };
            let heavy = self
                .inventory
                .catalog()
                .info(item.registry_id())
                .is_some_and(|info| {
                    matches!(
                        info.full_type.as_str(),
                        "Base.Animal"
                            | "Base.CorpseAnimal"
                            | "Base.CorpseMale"
                            | "Base.CorpseFemale"
                            | "Base.Generator"
                    ) || info.script.tags.iter().any(|tag| tag == "base:heavyitem")
                });
            if heavy {
                drops.push(item);
            }
        }
        drops
    }

    pub(super) fn stage_heavy_hand_drops(
        &mut self,
        actor: i16,
        items: Vec<ItemRecord>,
        edits: &mut Vec<ItemEdit>,
        writes: &mut Vec<StoreWrite>,
        releases: &mut Vec<Release>,
    ) -> Result<Option<(At, usize, Vec<ItemRecord>)>, &'static str> {
        let &(x, y, z) = self.positions.get(&actor).ok_or("missing drop position")?;
        let square = position_square([x, y, z]).ok_or("invalid drop position")?;
        let root = ContainerId::PlayerInventory { player: actor };
        let mut drops = Vec::new();
        for item in items {
            let id = item.id();
            edits.push(ItemEdit {
                container: root.clone(),
                remove: Some(id),
                insert: None,
            });
            if let Some(release) = self.stage_caught_animal_release(actor, square, &item)? {
                writes.push(release.write.clone());
                releases.push(release);
            } else {
                drops.push(item);
            }
        }
        if drops.is_empty() {
            return Ok(None);
        }
        let base = self
            .site(square)
            .ok_or("missing heavy item drop square")?
            .sprites
            .len();
        let first = self.append_topology_drops(
            square,
            base + self.object_rows(square).len(),
            &drops,
            edits,
        )?;
        Ok(Some((square, first, drops)))
    }

    pub(super) fn prepare_heavy_item(
        &mut self,
        actor: i16,
        bytes: &[u8],
    ) -> Result<Job, &'static str> {
        let args = arguments(bytes).map_err(|_| "invalid heavy item action")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong heavy item actor");
        }
        let Some(Argument::Item(source, id)) = Argument::named(&args, "item") else {
            return Err("missing heavy item");
        };
        let mut job = Job {
            source: source.clone(),
            item: *id,
        };
        self.resolve_container_player(actor, &mut job.source);
        self.heavy_source(actor, &job)
            .map_err(|_| "heavy item unavailable")?;
        Ok(job)
    }

    fn heavy_source(&mut self, actor: i16, job: &Job) -> Result<(ItemRecord, Option<i16>), Reject> {
        let source = &job.source;
        let reachable = match *source {
            ContainerId::PlayerInventory { player }
            | ContainerId::InventoryContainer { player, .. } => player == actor,
            ContainerId::Vehicle { .. } | ContainerId::ObjectInVehicle { .. } => self
                .vehicles
                .container_allowed(actor, self.positions.get(&actor).copied(), source),
            ContainerId::Floor {
                x,
                y,
                z,
                ref squares,
            } if squares.is_empty() => self.can_reach_ignition_tile(actor, (x, y, i32::from(z))),
            ContainerId::DeadBody { x, y, z, .. }
            | ContainerId::ObjectContainer { x, y, z, .. }
            | ContainerId::WorldObject { x, y, z, .. } => {
                self.can_reach_ignition_tile(actor, (x, y, i32::from(z)))
            }
            _ => false,
        };
        if !reachable
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || self
                .hands
                .get(&actor)
                .is_some_and(|&(a, b)| a == job.item || b == job.item)
            || !self.services.house_container_allowed(actor, source)
            || !self.trough_container_allowed(source)
            || !self.laundry_container_allowed(source)
            || !self.topology.container_allowed(source, self.map.as_deref())
        {
            return Err(Reject::Unsupported("heavy item access"));
        }
        let (index, item) = self
            .inventory
            .items_in(source)?
            .into_iter()
            .enumerate()
            .find(|(_, i)| i.id() == job.item)
            .ok_or(Reject::NotInSource)?;
        // InventoryItem.isForceDropHeavyItem. Human corpses have a separate
        // pickup protocol and must retain the body's linked contents.
        if !self
            .inventory
            .catalog()
            .info(item.registry_id())
            .is_some_and(|info| {
                matches!(
                    info.full_type.as_str(),
                    "Base.Generator" | "Base.Animal" | "Base.CorpseAnimal"
                ) || info.script.tags.iter().any(|tag| tag == "base:heavyitem")
            })
        {
            return Err(Reject::Unsupported("not a heavy item"));
        }
        let index = if let ContainerId::Floor { x, y, z, .. } = *source {
            let base = self
                .inventory
                .ground_objects(x, y, i32::from(z))
                .ok_or(Reject::NotOnTheFloor)?;
            Some(i16::try_from(base + index).map_err(|_| Reject::NotOnTheFloor)?)
        } else {
            None
        };
        Ok((item, index))
    }

    pub(super) fn finish_heavy_item(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        let (item, index) = self.heavy_source(actor, &job)?;
        let hands = (job.item, job.item);
        let mut writes = vec![self.hand_profile_write(actor, hands)?];
        let mut edits = Vec::new();
        let mut releases = Vec::new();
        let heavy = self.heavy_hand_items(actor);
        let drops = self
            .stage_heavy_hand_drops(actor, heavy, &mut edits, &mut writes, &mut releases)
            .map_err(Reject::Unsupported)?;
        let root = ContainerId::PlayerInventory { player: actor };
        // Already in the main inventory: only the grip changes. Do not send
        // an unnecessary remove/add pair that would invalidate the local item.
        let moving = job.source != root;
        if moving {
            edits.push(ItemEdit {
                container: job.source.clone(),
                remove: Some(job.item),
                insert: None,
            });
            edits.push(ItemEdit {
                container: root.clone(),
                remove: None,
                insert: Some(item),
            });
        }
        let mut edits = self.inventory.commit_item_edits(&edits, writes)?;
        for release in releases {
            self.publish_caught_animal_release(release);
        }
        if let Some((square, first, items)) = drops {
            self.tell_topology_drops(square, first, items);
        }
        if moving {
            match (&job.source, index) {
                (ContainerId::Floor { x, y, z, .. }, Some(index)) => {
                    self.push(
                        Target::Near,
                        PacketType::RemoveItemFromSquare,
                        inventory::encode_remove_item_from_square(*x, *y, *z, index),
                    );
                }
                (ContainerId::InventoryContainer { .. }, _) => {}
                _ => {
                    self.update_storage_overlay(&job.source, -1);
                    self.push(
                        Target::Near,
                        PacketType::RemoveInventoryItemFromContainer,
                        inventory::encode_remove_items(&job.source, &[job.item]),
                    );
                }
            }
        }
        edits.retain(|edit| {
            matches!(
                edit.container,
                ContainerId::PlayerInventory { .. } | ContainerId::InventoryContainer { .. }
            )
        });
        self.publish_item_edits(actor, edits);
        self.set_hotbar_aware_hands(actor, hands);
        self.send_equip(actor, Target::Near);
        self.sync_carry_change(actor);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{fixtures::store_with_failure_injection, inventory::Inventory};
    use nec_persist::MemoryStore;
    use nec_proto::health::SavedProfile;
    use std::path::Path;

    fn saved(game: &Game) -> (i32, i32) {
        let key = Inventory::player_profile_key("smith", 0);
        SavedProfile::decode(&game.inventory.store().get(&key).unwrap())
            .unwrap()
            .hands
    }

    #[test]
    fn heavy_item_keeps_one_record_and_both_hands_in_the_same_commit() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.set_world(data.world.clone());
        game.prepare_character(1, "smith", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let at = (7446.5, 8320.5, 0.0);
        assert!(game.player_ready(1, at));
        let root = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor {
            x: 7446,
            y: 8320,
            z: 0,
            squares: vec![],
        };
        for (src, id, kind) in [
            (&root, 11, "Base.IronBloom"),
            (&floor, 12, "Base.IronBloom"),
            (&root, 13, "Base.Pillow"),
        ] {
            let registry = game.inventory.catalog().lookup(kind).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(src, item).unwrap();
        }
        let carried = Job {
            source: root.clone(),
            item: 11,
        };
        let pickup = Job {
            source: floor.clone(),
            item: 12,
        };
        game.outbox.clear();
        assert!(game.finish_heavy_item(2, carried.clone()).is_err());
        assert!(
            game.finish_heavy_item(
                1,
                Job {
                    source: root.clone(),
                    item: 13
                }
            )
            .is_err()
        );
        fail();
        assert!(game.finish_heavy_item(1, carried.clone()).is_err());
        assert!(game.outbox.is_empty());
        game.finish_heavy_item(1, carried.clone()).unwrap();
        assert_eq!(saved(&game), (11, 11));
        assert_eq!(game.hands[&1], (11, 11));
        assert!(game.finish_heavy_item(1, carried).is_err());
        game.outbox.clear();
        for blocked in [
            (7450.5, 8320.5, 0.0),
            (7446.5, 8320.5, 1.0),
            (7446.5, 8321.5, 0.0),
        ] {
            game.positions.insert(1, blocked);
            assert!(
                game.finish_heavy_item(1, pickup.clone()).is_err(),
                "{blocked:?}"
            );
        }
        game.positions.insert(1, at);
        fail();
        assert!(game.finish_heavy_item(1, pickup.clone()).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(saved(&game), (11, 11));
        assert_eq!(game.inventory.items_in(&floor).unwrap()[0].id(), 12);
        game.finish_heavy_item(1, pickup.clone()).unwrap();
        assert_eq!(game.hands[&1], (12, 12));
        assert_eq!(saved(&game), (12, 12));
        assert!(
            game.outbox
                .iter()
                .any(|p| p.kind == PacketType::Equip && p.target == Target::Near)
        );
        assert!(game.finish_heavy_item(1, pickup).is_err());
        let dropped = game.inventory.items_in(&floor).unwrap();
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].id(), 11);
        let items = game.inventory.items_in(&root).unwrap();
        assert_eq!(items.iter().filter(|i| i.id() == 12).count(), 1);
        assert!(!items.iter().any(|i| i.id() == 11));
        // A queued placement clears the hands but still needs this exact record.
        game.finish_unequip_action(1, 12, true).unwrap();
        assert_eq!(saved(&game), (-1, -1));
        assert_eq!(game.inventory.items_in(&floor).unwrap().len(), 1);
        game.finish_heavy_item(
            1,
            Job {
                source: root.clone(),
                item: 12,
            },
        )
        .unwrap();
        game.outbox.clear();
        fail();
        assert!(game.finish_unequip_action(1, 12, false).is_err());
        assert_eq!(saved(&game), (12, 12));
        assert_eq!(game.hands[&1], (12, 12));
        assert!(game.outbox.is_empty());
        game.finish_unequip_action(1, 12, false).unwrap();
        assert_eq!(saved(&game), (-1, -1));
        assert_eq!(game.hands[&1], (-1, -1));
        assert!(game.own_inventory_item(1, &root, 12).is_none());
        assert_eq!(
            game.outbox
                .iter()
                .filter(|p| p.kind == PacketType::AddItemToMap)
                .count(),
            1
        );
        game.finish_unequip_action(1, 12, false).unwrap();
        let floor = game.inventory.items_in(&floor).unwrap();
        assert_eq!(
            floor.iter().map(|item| item.id()).collect::<Vec<_>>(),
            [11, 12]
        );
    }

    #[test]
    fn heavy_item_preserves_the_record_only_for_explicit_placement_reasons() {
        use nec_proto::services::put_utf;
        for reason in [None, Some("drop"), Some("place"), Some("other")] {
            let mut args = 1_i32.to_be_bytes().to_vec();
            args.push(1);
            put_utf(&mut args, "reason");
            if let Some(reason) = reason {
                args.push(1);
                put_utf(&mut args, reason);
            } else {
                args.push(27);
            }
            assert_eq!(
                placement_follows(&args),
                matches!(reason, Some("drop" | "place"))
            );
        }
    }
}
