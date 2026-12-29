use super::{At, ContainerId, Game, ItemEdit, ItemRecord, PacketType};
use crate::game::{medical::consumption::item_stats, Target};
use nec_proto::services::{put_f32, put_i32};
use std::collections::HashSet;

fn swap((x, y, z): At, item: &ItemRecord) -> Vec<u8> {
    let mut bytes = vec![3]; // IsoWorldInventoryObject, identified by item ID.
    for v in [x, y, z] {
        put_f32(&mut bytes, v as f32);
    }
    put_i32(&mut bytes, item.id());
    bytes.push(39); // IsoObjectChange.SWAP_ITEM
    put_i32(&mut bytes, item.as_bytes().len() as i32);
    bytes.extend(item.as_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_persist::MemoryStore;

    #[test]
    fn nested_bag_and_built_crate_resume_drying_after_sqlite_reopen() {
        use crate::game::topology::{Form, Object};
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let save = std::env::temp_dir().join(format!(
            "necrod-drying-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let at = (10745, 9412, 0);
        let open = || {
            let store = nec_persist::SqliteStore::open_server(&save).unwrap();
            let mut game = Game::new(data.inventory(Box::new(store), 82));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            let desc = nec_proto::player::default_survivor_desc("Dry", "Test");
            game.prepare_character(1, "dry", 0, &[], &desc, &[])
                .unwrap();
            game.player_ready(1, (10745.5, 9412.5, 0.0));
            game.loaded_server_cells.insert((at.0 / 64, at.1 / 64));
            let (wx, wy) = (at.0 / 8, at.1 / 8);
            game.dynamic_chunk_objects(wx, wy, &data.world.chunk(wx, wy).unwrap());
            game.animal_chunk(1, wx, wy);
            assert!(game.has_streamed_recipient(at));
            game
        };
        let mut game = open();
        let site = game.site(at).unwrap();
        let storage = ContainerId::ObjectContainer {
            x: at.0,
            y: at.1,
            z: at.2 as i8,
            index: site.sprites.len() as i16,
            container_index: 0,
        };
        let row = Object {
            id: 1,
            name: "Wood_Crate_Lvl1".into(),
            sprite: site.sprites[0],
            health: 100,
            max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: false,
                frame: false,
                door: false,
                open: false,
                open_sprite: None,
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: true,
            },
        };
        game.commit_topology(at, vec![row], &[], vec![]).unwrap();
        let inner = ContainerId::InventoryContainer {
            player: 1,
            world_item_id: 310,
        };
        let wet = game
            .inventory
            .catalog()
            .lookup("Base.DishClothWet")
            .unwrap();
        let dry = game.inventory.catalog().lookup("Base.DishCloth").unwrap();
        let bag = game
            .inventory
            .catalog()
            .lookup("Base.Bag_Schoolbag")
            .unwrap();
        let cloth = |id| {
            game.inventory
                .build_item(wet, id)
                .unwrap()
                .with_favorite()
                .unwrap()
                .with_wet_cooldown(420.0)
                .unwrap()
        };
        let mut item = cloth(320);
        let other = cloth(321);
        for id in [310, 311] {
            let record = game.inventory.build_item(bag, id).unwrap();
            let mut tail = record.bag().unwrap();
            tail.contents.items.push(item);
            item = record.with_bag(&tail).unwrap();
        }
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 1 }, item)
            .unwrap();
        game.inventory.insert_item(&storage, other).unwrap();
        for now in [0, 5000, 10000] {
            game.tick_towel_drying(now);
        }
        game.inventory.store_mut().flush().unwrap();
        drop(game);
        let mut game = open();
        assert_eq!(
            game.inventory
                .wet_storage_items(&game.loaded_server_cells)
                .len(),
            1
        );
        assert_eq!(game.inventory.carried_wet_containers(1).len(), 1);
        game.outbox.clear();
        for now in [0, 5000] {
            game.tick_towel_drying(now);
        }
        for (loc, id) in [(&inner, 320), (&storage, 321)] {
            let items = game.inventory.items_in(loc).unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].id(), id);
            assert_eq!(
                items[0].item_stats_fields().unwrap().wet_cooldown,
                Some(180.0)
            );
            assert!(game
                .outbox
                .iter()
                .any(|e| e.kind == PacketType::ItemStats && e.payload.starts_with(&loc.encode())));
        }
        for now in [10000, 15000] {
            game.tick_towel_drying(now);
        }
        let dry_ids = |game: &mut Game| {
            [&inner, &storage].map(|loc| {
                let items = game.inventory.items_in(loc).unwrap();
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].registry_id(), dry);
                assert!(items[0].favorite());
                assert!(![320, 321].contains(&items[0].id()));
                items[0].id()
            })
        };
        let ids = dry_ids(&mut game);
        assert_ne!(ids[0], ids[1]);
        game.inventory.store_mut().flush().unwrap();
        drop(game);
        let mut game = open();
        assert_eq!(dry_ids(&mut game), ids);
        drop(game);
        std::fs::remove_file(save).unwrap();
    }

    #[test]
    fn carried_dishcloth_drains_in_rain_and_replaces_once_for_owner() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        let desc = nec_proto::player::default_survivor_desc("Dry", "Test");
        game.prepare_character(1, "dry", 0, &[], &desc, &[])
            .unwrap();
        game.player_ready(1, (10760.5, 9426.5, 0.0));
        let owner = ContainerId::PlayerInventory { player: 1 };
        let reg = game
            .inventory
            .catalog()
            .lookup("Base.DishClothWet")
            .unwrap();
        let item = game
            .inventory
            .build_item(reg, 201)
            .unwrap()
            .with_favorite()
            .unwrap()
            .with_wet_cooldown(400.0)
            .unwrap();
        game.inventory.insert_item(&owner, item).unwrap();
        game.farm_weather_fixture(1.0, false, false);
        game.outbox.clear();
        game.tick_towel_drying(0);
        game.tick_towel_drying(5000);
        assert!(game
            .outbox
            .iter()
            .any(|e| e.kind == PacketType::ItemStats
                && e.payload.ends_with(&400.0_f32.to_be_bytes())));
        game.tick_towel_drying(10000);
        let (_, wet) = game.inventory.carried_wet_containers(1).pop().unwrap();
        assert_eq!(wet.len(), 1);
        assert_eq!(
            wet[0].item_stats_fields().unwrap().wet_cooldown,
            Some(160.0)
        );
        assert!(game.outbox.iter().any(|e| e.kind == PacketType::ItemStats
            && matches!(e.target, Target::Player(1))
            && e.payload.ends_with(&160.0_f32.to_be_bytes())));
        game.tick_towel_drying(15000);
        game.tick_towel_drying(20000);
        let reg = game.inventory.catalog().lookup("Base.DishCloth").unwrap();
        let items = game.inventory.items_in(&owner).unwrap();
        assert!(!items.iter().any(|i| i.id() == 201));
        assert_eq!(
            items
                .iter()
                .filter(|i| i.registry_id() == reg && i.favorite())
                .count(),
            1
        );
        assert_eq!(
            game.outbox
                .iter()
                .filter(|e| e.kind == PacketType::ReplaceInventoryItemInContainer
                    && matches!(e.target, Target::Player(1)))
                .count(),
            1
        );
    }

    #[test]
    fn wet_contents_dry_inside_carried_and_ground_bags_and_an_authored_counter() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        let desc = nec_proto::player::default_survivor_desc("Dry", "Test");
        game.prepare_character(1, "dry", 0, &[], &desc, &[])
            .unwrap();
        game.player_ready(1, (10621.5, 9442.5, 0.0));
        let owner = ContainerId::PlayerInventory { player: 1 };
        let held = ContainerId::InventoryContainer {
            player: 1,
            world_item_id: 310,
        };
        let dropped = ContainerId::WorldObject {
            x: 10621,
            y: 9442,
            z: 0,
            world_item_id: 311,
        };
        let counter = ContainerId::ObjectContainer {
            x: 10621,
            y: 9441,
            z: 0,
            index: 1,
            container_index: 0,
        };
        let wet = game
            .inventory
            .catalog()
            .lookup("Base.DishClothWet")
            .unwrap();
        let dry = game.inventory.catalog().lookup("Base.DishCloth").unwrap();
        let bag = game
            .inventory
            .catalog()
            .lookup("Base.Bag_Schoolbag")
            .unwrap();
        for id in [310, 311, 312] {
            let item = game
                .inventory
                .build_item(wet, id + 10)
                .unwrap()
                .with_wet_cooldown(420.0)
                .unwrap();
            if id == 312 {
                game.inventory.insert_item(&counter, item).unwrap();
                continue;
            }
            let record = game.inventory.build_item(bag, id).unwrap();
            let mut tail = record.bag().unwrap();
            tail.contents.items.push(item);
            let record = record.with_bag(&tail).unwrap();
            if id == 310 {
                game.inventory.insert_item(&owner, record).unwrap();
            } else {
                game.inventory
                    .drop_on_ground(10621, 9442, 0, record, (0.2, 0.3, 0.0))
                    .unwrap();
            }
        }
        game.loaded_server_cells.insert((10621 / 64, 9441 / 64));
        game.farm_weather_fixture(1.0, false, false);
        for now in [0, 5000, 10000] {
            game.tick_towel_drying(now);
        }
        for loc in [&held, &dropped, &counter] {
            let items = game.inventory.items_in(loc).unwrap();
            let cloth = items.iter().find(|i| i.registry_id() == wet).unwrap();
            assert_eq!(cloth.item_stats_fields().unwrap().wet_cooldown, Some(180.0));
        }
        game.tick_towel_drying(15000);
        game.tick_towel_drying(20000);
        for loc in [&held, &dropped, &counter] {
            let items = game.inventory.items_in(loc).unwrap();
            assert!(!items.iter().any(|i| i.registry_id() == wet));
            assert_eq!(
                items
                    .iter()
                    .filter(|i| i.registry_id() == dry && !(320..=322).contains(&i.id()))
                    .count(),
                1
            );
        }
        assert!(game
            .inventory
            .wet_storage_items(&game.loaded_server_cells)
            .is_empty());
        assert!(game.inventory.carried_wet_containers(1).is_empty());
    }

    #[test]
    fn towel_clock_follows_native_drop_and_pickup() {
        use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        let desc = nec_proto::player::default_survivor_desc("Dry", "Test");
        game.prepare_character(1, "dry", 0, &[], &desc, &[])
            .unwrap();
        game.player_ready(1, (10760.5, 9426.5, 0.0));
        game.loaded_server_cells.insert((10760 / 64, 9426 / 64));
        let owner = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor {
            x: 10760,
            y: 9426,
            z: 0,
            squares: vec![],
        };
        let reg = game
            .inventory
            .catalog()
            .lookup("Base.BathTowelWet")
            .unwrap();
        let item = game.inventory.build_item(reg, 201).unwrap();
        game.inventory.insert_item(&owner, item).unwrap();
        game.farm_weather_fixture(1.0, false, false);
        game.tick_towel_drying(0);
        game.tick_towel_drying(5000);
        for (id, source, destination, expected) in [
            (1, owner.clone(), floor.clone(), 10720.0),
            (2, floor, owner, 10480.0),
        ] {
            let request = ItemTransaction {
                id,
                state: TransactionState::Request,
                player: 1,
                entries: vec![TransactionEntry {
                    item_id: 201,
                    source,
                    destination: destination.clone(),
                }],
                extra: None,
                direction: None,
                offset: None,
                duration: None,
            };
            game.on_item_transaction("127.0.0.1:16262".parse().unwrap(), 1, &request.encode());
            game.tick_inventory_transfers(10_000 * id as u64);
            game.tick_towel_drying(5000 * (id as u64 + 1));
            let items = game.inventory.items_in(&destination).unwrap();
            let towel = items.iter().find(|i| i.id() == 201).unwrap();
            assert_eq!(
                towel.item_stats_fields().unwrap().wet_cooldown,
                Some(expected)
            );
        }
    }

    #[test]
    fn loose_towel_timer_rain_snow_expiry_and_saved_identity() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        let at = (10760, 9426, 0);
        assert!(game.exposed_collector_square(at).is_some());
        for (id, name) in [(12, "Base.BathTowelWet"), (13, "Base.DishClothWet")] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let mut item = game
                .inventory
                .build_item(reg, id)
                .unwrap()
                .with_favorite()
                .unwrap();
            item.set_world_rotation([1.0, 2.0, 90.0]).unwrap();
            let item = item.with_wet_cooldown(500.0).unwrap();
            game.inventory
                .drop_on_ground(at.0, at.1, at.2, item, (0.25, 0.75, 0.0))
                .unwrap();
        }
        let check = |game: &Game, value: f32| {
            let items = game.inventory.floor_items_at(at);
            assert_eq!(items.len(), 2);
            for item in items {
                let saved = item
                    .record
                    .item_stats_fields()
                    .unwrap()
                    .wet_cooldown
                    .unwrap();
                assert!((saved - value).abs() < 0.001);
            }
        };
        game.farm_weather_fixture(1.0, false, false);
        game.tick_towel_drying(0);
        game.tick_towel_drying(5000);
        check(&game, 500.0_f32);
        game.loaded_server_cells.insert((at.0 / 64, at.1 / 64));
        game.tick_towel_drying(10000);
        check(&game, 500.0);
        game.tick_towel_drying(15000);
        check(&game, 1220.0);
        game.farm_weather_fixture(1.0, true, false);
        game.tick_towel_drying(21000);
        check(&game, 932.0);
        game.farm_weather_fixture(0.0, false, true);
        for now in [26000, 31000, 36000] {
            game.tick_towel_drying(now);
        }
        check(&game, 212.0);
        game.farm_weather_fixture(1.0, false, false);
        game.tick_towel_drying(41000);
        assert_eq!(game.inventory.wet_floor_sites().count(), 0);
        let saved = game.inventory.floor_items_at(at);
        assert_eq!(saved.len(), 2);
        for (id, name) in [(12, "Base.BathTowel"), (13, "Base.DishCloth")] {
            let floor = saved.iter().find(|f| f.record.id() == id).unwrap();
            assert_eq!(floor.offset, (0.25, 0.75, 0.0));
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let mut expected = game
                .inventory
                .build_item(reg, id)
                .unwrap()
                .with_favorite()
                .unwrap();
            expected.set_world_rotation([1.0, 2.0, 90.0]).unwrap();
            assert_eq!(floor.record, expected);
        }
    }
}

impl Game {
    fn dry_stored_items(
        &mut self,
        container: ContainerId,
        items: Vec<ItemRecord>,
        step: f32,
        previous: &HashSet<i32>,
    ) -> Result<(), super::Reject> {
        let mut edits = Vec::new();
        let mut packets = Vec::new();
        let mut replaced = Vec::new();
        for item in items {
            let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
                continue;
            };
            let script = &info.script;
            let Some(dry) = script.item_when_dry.as_ref() else {
                continue;
            };
            let Some(timer) = item
                .item_stats_fields()
                .and_then(|f| f.wet_cooldown)
                .or(script.wet_cooldown)
            else {
                continue;
            };
            self.active_wet_items.insert(item.id());
            let step = if previous.contains(&item.id()) {
                step
            } else {
                0.0
            };
            let next = if timer > step {
                let Some(new) = item.with_wet_cooldown(timer - step) else {
                    continue;
                };
                packets.push((PacketType::ItemStats, item_stats(&container, &new, script)));
                new
            } else {
                let (mut new, _) = self.laundry_replacement(&dry.clone())?;
                if item.favorite() {
                    let Some(favorite) = new.with_favorite() else {
                        continue;
                    };
                    new = favorite;
                }
                replaced.push(item.id());
                packets.push((
                    PacketType::ReplaceInventoryItemInContainer,
                    nec_proto::inventory::replace_item(&container, item.id(), &new),
                ));
                new
            };
            edits.push(ItemEdit {
                container: container.clone(),
                remove: Some(item.id()),
                insert: Some(next),
            });
        }
        if edits.is_empty() {
            return Ok(());
        }
        let player = match container {
            ContainerId::PlayerInventory { player }
            | ContainerId::InventoryContainer { player, .. } => player,
            ContainerId::WorldObject { x, y, z, .. }
            | ContainerId::ObjectContainer { x, y, z, .. } => {
                self.inventory.apply_item_edits(&edits, vec![])?;
                for (kind, bytes) in packets {
                    self.announce_streamed_floor_item((x, y, i32::from(z)), kind, bytes);
                }
                return Ok(());
            }
            _ => return Err(super::Reject::Unsupported("unknown wet item location")),
        };
        let hands = self.hands_after_edits(player, &edits);
        let changed = self.hands.get(&player).copied().unwrap_or((-1, -1)) != hands;
        let profile = changed
            .then(|| self.hand_profile_write(player, hands))
            .transpose()?;
        self.inventory
            .apply_item_edits(&edits, profile.into_iter().collect())?;
        for (kind, bytes) in packets {
            self.push(Target::Player(player), kind, bytes);
        }
        if changed {
            self.publish_edited_hands(player, hands);
        }
        if !replaced.is_empty() {
            self.transferred_attachment_links(player, &replaced);
            self.sync_carry_change(player);
        }
        Ok(())
    }

    pub(in crate::game) fn tick_towel_drying(&mut self, now: u64) {
        let last = *self.last_towel_update_ms.get_or_insert(now);
        let elapsed = now.saturating_sub(last);
        if elapsed < 5000 {
            return;
        }
        self.last_towel_update_ms = Some(now);
        // Stock's first update has zero delta. Keep the clock with the
        // item across a drop or pickup, and forget it after unloading.
        let previous = std::mem::take(&mut self.active_wet_items);
        let sites: Vec<_> = self
            .inventory
            .wet_floor_sites()
            .filter(|&(x, y, _)| {
                self.loaded_server_cells
                    .contains(&(x.div_euclid(64), y.div_euclid(64)))
            })
            .collect();
        // Dedicated InventoryItem.calculateTimeMultiplier caps wall time at six seconds.
        let step = elapsed.min(6000) as f32 * 0.001 * 0.8 * 60.0;
        let mut batches = self.inventory.wet_storage_items(&self.loaded_server_cells);
        for &player in self.positions.keys() {
            batches.extend(self.inventory.carried_wet_containers(player));
        }
        for (container, items) in batches {
            if self.laundry_container_allowed(&container) {
                if let Err(error) = self.dry_stored_items(container, items, step, &previous) {
                    eprintln!("laundry: stored item drying failed: {error:?}");
                }
            }
        }
        if sites.is_empty() {
            return;
        }
        let rain = self.thermal_weather().rain.unwrap_or_default();
        for at @ (x, y, z) in sites {
            let outside = rain > 0.0 && self.exposed_collector_square(at).is_some();
            let mut edits = Vec::new();
            let mut packets = Vec::new();
            for floor in self.inventory.loaded_floor_items(at) {
                let item = &floor.record;
                let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
                    continue;
                };
                let script = &info.script;
                let Some(dry) = script.item_when_dry.as_ref().filter(|_| script.wet) else {
                    continue;
                };
                let Some(timer) = item
                    .item_stats_fields()
                    .and_then(|f| f.wet_cooldown)
                    .or(script.wet_cooldown)
                else {
                    continue;
                };
                self.active_wet_items.insert(item.id());
                let step = if previous.contains(&item.id()) {
                    step
                } else {
                    0.0
                };
                let mut left = timer - step;
                // Stock replaces an expired towel before its rain handler runs.
                let next = if left <= 0.0 {
                    let Some(reg) = self.inventory.catalog().lookup(dry) else {
                        continue;
                    };
                    let Some(mut new) = self.inventory.build_item(reg, item.id()) else {
                        continue;
                    };
                    if item.favorite() {
                        let Some(favorite) = new.with_favorite() else {
                            continue;
                        };
                        new = favorite;
                    }
                    if new.copy_ground_transform(item).is_none() {
                        continue;
                    }
                    packets.push((PacketType::ObjectChange, swap(at, &new)));
                    new
                } else {
                    let container = ContainerId::Floor {
                        x,
                        y,
                        z: z as i8,
                        squares: vec![],
                    };
                    let soak = outside
                        && matches!(
                            info.full_type.as_str(),
                            "Base.BathTowelWet" | "Base.DishClothWet"
                        );
                    if soak {
                        left += rain * 4.0 * step;
                    }
                    let Some(new) = item.with_wet_cooldown(left) else {
                        continue;
                    };
                    if soak {
                        if let Some(intermediate) = item.with_wet_cooldown(timer - step) {
                            packets.push((
                                PacketType::ItemStats,
                                item_stats(&container, &intermediate, script),
                            ));
                        }
                    }
                    packets.push((PacketType::ItemStats, item_stats(&container, &new, script)));
                    new
                };
                edits.push(ItemEdit {
                    container: ContainerId::WorldObject {
                        x,
                        y,
                        z: z as i8,
                        world_item_id: item.id(),
                    },
                    remove: Some(item.id()),
                    insert: Some(next),
                });
            }
            if !edits.is_empty() && self.inventory.apply_item_edits(&edits, vec![]).is_ok() {
                for (kind, bytes) in packets {
                    self.announce_streamed_floor_item(at, kind, bytes);
                }
            }
        }
    }
}
