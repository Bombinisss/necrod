use super::{At, Game, ItemEdit};
use nec_game::inventory::{fertile_floor_egg, floor_egg_hour_write, ItemCatalog};
use nec_proto::animal::AnimalGene;
use nec_proto::classes::FoodTail;
use nec_proto::inventory::{encode_remove_item_from_square, ContainerId};
use nec_proto::item::ItemRecord;
use nec_proto::PacketType;

const SQUARES_PER_PASS: usize = 64;

fn floor_container((x, y, z): At) -> ContainerId {
    ContainerId::Floor {
        x,
        y,
        z: z as i8,
        squares: Vec::new(),
    }
}

impl Game {
    pub(in crate::game::animals) fn tick_floor_incubation(&mut self) {
        for at in self.inventory.poll_floor_incubation(SQUARES_PER_PASS) {
            // Re-read each wrapper when staging its edit. A prior hatch on
            // the same square changes the index of later world objects.
            let eggs: Vec<_> = self
                .inventory
                .floor_items_at(at)
                .into_iter()
                .filter_map(|item| self.fertile_egg(&item.record).map(|_| item.record.id()))
                .collect();
            if eggs.is_empty() {
                self.inventory.forget_floor_incubation(at);
            }
            for id in eggs {
                if let Err(error) = self.incubate_floor_egg(at, id) {
                    eprintln!("m8: could not incubate floor egg {id} at {at:?}: {error}");
                }
            }
        }
    }

    pub(super) fn fertile_egg(&self, item: &ItemRecord) -> Option<FoodTail> {
        let food = fertile_floor_egg(self.inventory.catalog(), item)?;
        let fertility = food.fertilized.as_ref()?;
        let child = self.animals.species.get(&fertility.animal_hatch)?;
        ((child.breed == fertility.animal_hatch_breed || child.breeds.contains_key(&fertility.animal_hatch_breed))).then_some(food)
    }

    fn incubate_floor_egg(&mut self, at: At, id: i32) -> Result<(), &'static str> {
        let (x, y, z) = at;
        let Some((position, wrapper)) = self
            .inventory
            .floor_items_at(at)
            .into_iter()
            .enumerate()
            .find(|(_, wrapper)| wrapper.record.id() == id)
        else {
            return Ok(());
        };
        let item = wrapper.record;
        let Some(mut food) = self.fertile_egg(&item) else {
            return Ok(());
        };
        let fertility = food.fertilized.as_mut().ok_or("missing egg state")?;
        let hour = self.world_age.floor() as i64;
        let tracked = self.inventory.floor_egg_hour(at, id);
        let previous_hour = tracked.unwrap_or(hour);
        let old_elapsed = fertility.fertilized_time;
        let advanced = hour
            .saturating_sub(previous_hour)
            .clamp(0, i64::from(i32::MAX)) as i32;
        fertility.fertilized_time = old_elapsed
            .saturating_add(advanced)
            .min(fertility.time_to_hatch);
        if fertility.fertilized_time >= fertility.time_to_hatch && self.supports_ground_newborn(at)
        {
            if let Some((child_id, index)) = self.animals.next.checked_add(1).zip(
                self.inventory
                    .ground_objects(x, y, z)
                    .and_then(|prefix| i16::try_from(prefix + position).ok()),
            ) {
                let mut child = self.newborn_animal(
                    child_id,
                    fertility.animal_hatch.clone(),
                    at,
                    self.world_age,
                );
                child.breed = Some(fertility.animal_hatch_breed.clone());
                child.genome = fertility.genome.iter().map(AnimalGene::encode).collect();
                child.mother = Some(fertility.mother_id);
                // Inventory closes floor ownership and deletes the hour
                // marker in the same transaction as the child and cursor.
                self.commit_animal(
                    child_id,
                    child,
                    &[ItemEdit {
                        container: floor_container(at),
                        remove: Some(id),
                        insert: None,
                    }],
                    Vec::new(),
                )?;
                self.announce_streamed_floor_item(
                    at,
                    PacketType::RemoveItemFromSquare,
                    encode_remove_item_from_square(x, y, z as i8, index),
                );
                self.animals.next_relevance = 0;
                return Ok(());
            }
        }

        let elapsed_changed = fertility.fertilized_time != old_elapsed;
        let new_hour = hour.max(previous_hour);
        if !elapsed_changed && tracked == Some(new_hour) {
            return Ok(());
        }
        let writes = vec![floor_egg_hour_write(at, id, new_hour)];
        if !elapsed_changed {
            return self
                .inventory
                .apply_item_edits(&[], writes)
                .map_err(|_| "could not anchor floor egg hour");
        }
        let updated = item
            .with_food(&food)
            .ok_or("cannot encode incubating egg")?;
        let payload = food_item_stats(at, &updated, &food, self.inventory.catalog())
            .ok_or("cannot encode incubating egg ItemStats")?;
        self.inventory
            .apply_item_edits(
                &[ItemEdit {
                    container: ContainerId::WorldObject {
                        x,
                        y,
                        z: z as i8,
                        world_item_id: id,
                    },
                    remove: Some(id),
                    insert: Some(updated),
                }],
                writes,
            )
            .map_err(|_| "could not save floor egg progress")?;
        self.announce_streamed_floor_item(at, PacketType::ItemStats, payload);
        Ok(())
    }
}

fn food_item_stats(
    at: At,
    item: &ItemRecord,
    food: &FoodTail,
    catalog: &ItemCatalog,
) -> Option<Vec<u8>> {
    let default_name = match catalog.info(item.registry_id())?.full_type.as_str() {
        "Base.Egg" => "Egg",
        "Base.TurkeyEgg" => "Turkey Egg",
        _ => return None,
    };
    super::super::super::item_stats::food_item_stats(
        &floor_container(at),
        item,
        food,
        catalog,
        Some(default_name),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::services::{put_f32, put_i32, put_utf};
    use crate::game::animals::{animal_chunk_at, AnimalRules};
    use crate::game::Target;
    use nec_game::{fixtures::store_with_failure_injection, inventory::Move, GameData};
    use nec_persist::{SqliteStore, StoreWrite};
    use nec_proto::animal::AnimalAllele;
    use nec_proto::classes::Fertilized;
    use nec_proto::inventory::decode_remove_item_from_square;
    use nec_proto::Reader;
    use std::path::PathBuf;

    fn test_media() -> PathBuf {
        nec_game::find_media_dir().expect("stock media fixtures")
    }

    fn fertilized(item: &ItemRecord, threshold: i32, elapsed: i32) -> ItemRecord {
        let mut food = item.food().unwrap();
        let allele = |value, dominant| AnimalAllele {
            used: false,
            name: "fertility".into(),
            value,
            ratio: 0.0,
            dominant,
            disorder: String::new(),
        };
        food.fertilized = Some(Fertilized {
            time_to_hatch: threshold,
            fertilized_time: elapsed,
            animal_hatch: "chick".into(),
            animal_hatch_breed: "rhodeisland".into(),
            genome: vec![AnimalGene {
                id: 675,
                name: "fertility".into(),
                alleles: [allele(0.8, true), allele(0.93, false)],
            }],
            mother_id: 991,
        });
        item.with_food(&food).unwrap()
    }

    #[test]
    fn trailer_eggs_advance_once_for_two_observers_and_hatch_in_storage() {
        use crate::game::animals::{trailer::tests::shared_livestock_trailer, Place};
        let (mut game, vehicle, _, fail) = shared_livestock_trailer();
        let (container, observers) = game.visible_egg_containers().pop().unwrap();
        assert_eq!(observers.len(), 2);
        let ContainerId::Vehicle { part, .. } = container else { panic!() };
        let registry = game.inventory.catalog().lookup("Base.Egg").unwrap();
        let egg = fertilized(&game.inventory.build_item(registry, 241).unwrap(), 10, 8);
        game.inventory.apply_item_edits(&[ItemEdit {
            container: container.clone(),
            remove: None,
            insert: Some(egg),
        }], vec![]).unwrap();
        let contents = |game: &mut Game| {
            game.inventory.vehicle_contents(vehicle, part as usize).unwrap().items
        };
        game.outbox.clear();
        game.world_age = 4.1;
        game.tick_animals(0);
        game.world_age = 5.;
        game.tick_animals(300);
        game.tick_animals(600);
        let eggs = contents(&mut game);
        assert_eq!(eggs.len(), 1);
        assert_eq!(eggs[0].id(), 241);
        assert_eq!(eggs[0].food().unwrap().fertilized.unwrap().fertilized_time, 9);
        assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::ItemStats).count(), 2);
        game.outbox.clear();
        fail();
        game.tick_trailer_eggs();
        assert_eq!(contents(&mut game)[0].id(), 241);
        assert!(game.outbox.is_empty());
        game.world_age = 6.;
        game.tick_animals(900);
        game.tick_animals(1200);
        let items = contents(&mut game);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].registry_id(), game.inventory.catalog().lookup("Base.Animal").unwrap());
        let baby = game.animals.records.values().find(|r| r.place == Place::Item(items[0].id())).unwrap();
        assert_eq!(baby.kind, "chick");
        assert_eq!(baby.mother, Some(991));
        assert_eq!(baby.genome.len(), 1);
        assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::ReplaceInventoryItemInContainer).count(), 2);
    }

    #[test]
    fn floor_item_stats_writes_the_native_food_fields_and_fertile_elapsed() {
        let data = GameData::load(&test_media(), "Muldraugh, KY").unwrap();
        let catalog = data.items;
        let registry = catalog.lookup("Base.Egg").unwrap();
        let mut base = ItemRecord::plain(registry, 1234).into_bytes();
        base[7] = 64;
        put_i32(&mut base, 8 | 32 | 64 | 128 | 8192);
        put_utf(&mut base, "Nursery egg");
        put_i32(&mut base, 1);
        base.extend(catalog.lookup("Base.Salt").unwrap().to_be_bytes());
        put_f32(&mut base, 0.3);
        put_f32(&mut base, 9.5);
        let mut food = FoodTail {
            heat: Some(1.32),
            nutrition: Some([71.0, 5.78, 4.54, 0.37]),
            poison_power: Some(17),
            poison_detection_level: Some(3),
            spices: Some(vec!["Base.Salt".into()]),
            ..FoodTail::default()
        };
        FoodTail::default().write(&mut base);
        let mut item = ItemRecord::from_bytes(base).unwrap();
        item.set_condition(6).unwrap();
        food.fertilized = fertilized(&item, 504, 503).food().unwrap().fertilized;
        let item = item.with_food(&food).unwrap();
        assert_eq!(item.food().unwrap(), food);
        assert_eq!(item.item_stats_fields().unwrap().wet_cooldown, Some(9.5));

        let at = (10_764, 9_423, 0);
        let wire = food_item_stats(at, &item, &food, &catalog).unwrap();
        let mut read = Reader::new(&wire);
        assert_eq!(read.u8().unwrap(), 9);
        assert_eq!(
            (read.i32().unwrap(), read.i32().unwrap(), read.u8().unwrap()),
            (at.0, at.1, 0)
        );
        assert_eq!(read.u8().unwrap(), 0);
        assert_eq!(read.i32().unwrap(), 1234);
        assert_eq!(read.i32().unwrap(), 6);
        assert_eq!(read.i32().unwrap(), 1);
        assert_eq!(read.f32().unwrap(), 0.0);
        assert!(!read.bool().unwrap());
        assert_eq!(read.f32().unwrap(), 1.32);
        assert!(read.bool().unwrap());
        assert_eq!(read.i32().unwrap(), 0x03cc_0160);
        assert_eq!(read.f32().unwrap(), 4.0);
        assert_eq!(read.f32().unwrap(), 20.0);
        assert_eq!([0; 4].map(|_| read.f32().unwrap()), food.nutrition.unwrap());
        assert_eq!((read.u8().unwrap(), read.u8().unwrap()), (17, 3));
        assert_eq!(read.u8().unwrap(), 1);
        assert_eq!(read.utf().unwrap(), "Base.Salt");
        assert_eq!(read.u8().unwrap(), 1);
        assert_eq!(read.utf().unwrap(), "Base.Salt");
        assert_eq!(read.i32().unwrap(), 503);
        assert_eq!(read.utf().unwrap(), "Nursery egg");
        assert_eq!(read.f32().unwrap(), 0.3);
        // InventoryItem.load reads flag 8192 into the timer alone. Base.Egg
        // stays dry, so ItemStatsPacket omits the conditional timer float.
        assert!(!read.bool().unwrap());
        read.finish().unwrap();
    }

    #[test]
    fn ordinary_floor_items_keep_identity_and_hatch_atomically_on_world_time() {
        let media = test_media();
        let data = GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-floor-egg-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, 41));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
                .unwrap();
            (game, fail)
        };
        let (mut game, fail) = open();
        let at = (10_764, 9_423, 0);
        let (x, y, z) = at;
        let (wx, wy) = animal_chunk_at(x, y);
        game.prepare_character(1, "eggkeeper", 0, &[], &[], &[])
            .unwrap();
        for actor in 1..=3 {
            game.positions
                .insert(actor, (x as f32 + 0.5, y as f32 + 0.5, z as f32));
            if actor < 3 {
                game.note_animal_chunk(actor, wx, wy);
            }
        }
        let set_age = |game: &mut Game, hour| {
            game.world_age = hour;
            game.sample_carried_food_clock();
        };
        set_age(&mut game, 16.9);
        let egg = |game: &Game, id| {
            let registry = game.inventory.catalog().lookup("Base.Egg").unwrap();
            game.inventory.build_item(registry, id).unwrap()
        };
        let plain = egg(&game, 70);
        let real = fertilized(&egg(&game, 71), 4, 2);
        let mut invalid_food = real.food().unwrap();
        invalid_food.fertilized.as_mut().unwrap().animal_hatch_breed = "unknown".into();
        let invalid = egg(&game, 72).with_food(&invalid_food).unwrap();
        let nested = fertilized(&egg(&game, 73), 1, 1);
        let carried = fertilized(&egg(&game, 74), 1, 1);
        let bag_registry = game
            .inventory
            .catalog()
            .lookup("Base.Bag_Schoolbag")
            .unwrap();
        let bag = game.inventory.build_item(bag_registry, 75).unwrap();
        let mut bag_tail = bag.bag().unwrap();
        bag_tail.contents.items.push(nested);
        let bag = bag.with_bag(&bag_tail).unwrap();
        let offset = (0.25, 0.5, 0.0);
        for item in [&plain, &real, &invalid, &bag] {
            game.inventory
                .drop_on_ground(x, y, z, item.clone(), offset)
                .unwrap();
        }
        let player = ContainerId::PlayerInventory { player: 1 };
        game.inventory
            .insert_item(&player, carried.clone())
            .unwrap();
        let pickup = Move {
            item_id: real.id(),
            source: floor_container(at),
            destination: player.clone(),
            offset: None,
        };
        let drop_egg = Move {
            item_id: real.id(),
            source: player,
            destination: floor_container(at),
            offset: Some(offset),
        };
        assert_eq!(game.inventory.floor_egg_hour(at, real.id()), Some(16));
        assert_eq!(game.inventory.floor_egg_hour(at, 73), None);
        assert_eq!(game.inventory.floor_egg_hour(at, 74), None);
        fail();
        assert!(game.inventory.apply(&[pickup.clone()], &[], true).is_err());
        assert_eq!(game.inventory.floor_egg_hour(at, real.id()), Some(16));
        game.tick_animals(0);
        assert!(game.outbox.is_empty());
        set_age(&mut game, 17.1);
        game.tick_animals(400);
        assert!(game.animals.records.is_empty());
        let wrappers = game.inventory.floor_items_at(at);
        assert_eq!(
            wrappers
                .iter()
                .map(|item| item.record.id())
                .collect::<Vec<_>>(),
            [70, 71, 72, 75]
        );
        assert_eq!(wrappers[1].offset, offset);
        assert_eq!(
            wrappers[1]
                .record
                .food()
                .unwrap()
                .fertilized
                .unwrap()
                .fertilized_time,
            3
        );
        assert_eq!(game.inventory.floor_egg_hour(at, real.id()), Some(17));
        let progress: Vec<_> = game
            .outbox
            .iter()
            .filter(|out| out.kind == PacketType::ItemStats)
            .collect();
        assert_eq!(progress.len(), 2);
        assert!(progress.iter().any(|out| out.target == Target::Player(1)));
        assert!(progress.iter().any(|out| out.target == Target::Player(2)));
        game.outbox.clear();

        set_age(&mut game, 16.5);
        game.tick_animals(800);
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.floor_egg_hour(at, real.id()), Some(17));
        set_age(&mut game, 17.8);
        game.inventory.apply(&[pickup.clone()], &[], true).unwrap();
        assert_eq!(game.inventory.floor_egg_hour(at, real.id()), None);
        set_age(&mut game, 22.8);
        game.tick_animals(1_200);
        game.inventory.apply(&[drop_egg], &[], true).unwrap();
        assert_eq!(game.inventory.floor_egg_hour(at, real.id()), Some(22));
        game.tick_animals(1_600);
        assert!(game.animals.records.is_empty());

        set_age(&mut game, 25.2);
        fail();
        assert!(game.incubate_floor_egg(at, real.id()).is_err());
        assert!(game.animals.records.is_empty() && game.outbox.is_empty());
        assert_eq!(game.inventory.floor_egg_hour(at, real.id()), Some(22));
        let map = game.map.take();
        game.incubate_floor_egg(at, real.id()).unwrap();
        game.map = map;
        assert_eq!(game.inventory.floor_egg_hour(at, real.id()), Some(25));
        game.outbox.clear();
        let prefix = game.inventory.ground_objects(x, y, z).unwrap();
        game.tick_animals(2_000);
        assert_eq!(game.animals.records.len(), 1);
        let child = &game.animals.records[&1];
        assert_eq!((child.at(), child.mother), (at, Some(991)));
        let expected: Vec<_> = real
            .food()
            .unwrap()
            .fertilized
            .unwrap()
            .genome
            .iter()
            .map(AnimalGene::encode)
            .collect();
        assert_eq!(child.genome, expected);
        for out in game
            .outbox
            .iter()
            .filter(|out| out.kind == PacketType::RemoveItemFromSquare)
        {
            assert_eq!(
                decode_remove_item_from_square(&out.payload).unwrap(),
                (x, y, 0, prefix as i16 + 3)
            );
        }
        assert_eq!(
            game.outbox
                .iter()
                .filter(|out| out.kind == PacketType::RemoveItemFromSquare)
                .count(),
            2
        );
        assert!(game
            .outbox
            .iter()
            .any(|out| out.kind == PacketType::AnimalUpdateReliable));
        assert!(game.inventory.apply(&[pickup], &[], true).is_err());
        assert_eq!(game.inventory.floor_egg_hour(at, real.id()), None);
        let remaining: Vec<_> = game
            .inventory
            .floor_items_at(at)
            .into_iter()
            .map(|item| item.record)
            .collect();
        assert_eq!(remaining, [plain.clone(), invalid.clone(), bag]);

        // Simulate a pre-cursor save. A due, valid old egg starts on first
        // chunk materialization and can hatch even at the same world hour.
        let old = fertilized(&egg(&game, 76), 4, 4);
        game.inventory
            .drop_on_ground(x, y, z, old.clone(), offset)
            .unwrap();
        game.inventory
            .store_mut()
            .commit(&[StoreWrite::delete(
                floor_egg_hour_write(at, old.id(), 25).key,
            )])
            .unwrap();
        game.save_world_age();
        drop(game);
        let (mut reopened, _) = open();
        assert_eq!(reopened.animals.records[&1].genome, expected);
        assert_eq!(reopened.inventory.floor_egg_hour(at, real.id()), None);
        reopened.inventory.discover_floor_incubation(wx, wy);
        reopened.tick_animals(0);
        assert_eq!(reopened.animals.records.len(), 2);
        assert_eq!(reopened.animals.records[&2].genome, expected);
        assert!(reopened
            .inventory
            .floor_items_at(at)
            .iter()
            .all(|wrapper| wrapper.record.id() != old.id()));
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }
}
