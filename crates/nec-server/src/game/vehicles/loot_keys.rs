//! ItemPickerJava.spawnLootCarKey chooses once from all loaded cars, before
//! applying the model and movement checks. An existing parked key is allowed.
use super::*;
use crate::game::animals::cell_active;
use nec_game::inventory::{CarPicker, LootCar, Reject};

fn good_key(script: &str) -> bool {
    // getScriptName returns the module-qualified script. Stock compares
    // the three trailer names literally, unlike its substring damage tests.
    !script.contains("Burnt")
        && !script.contains("Smashed")
        && !matches!(script, "TrailerAdvert" | "TrailerCover" | "Trailer")
}

type Site = (i32, i32, i32, i16);

impl Game {
    pub(in crate::game) fn explore_storage_with_cars(
        &mut self,
        sites: &[Site],
    ) -> Result<Vec<(Site, Vec<ItemContainerData>)>, Reject> {
        self.with_loot_cars(|inv, pick, _| inv.explore_with_cars(sites, pick))
    }

    pub(in crate::game) fn with_loot_cars<T>(
        &mut self,
        f: impl FnOnce(
            &mut Inventory,
            &mut CarPicker<'_>,
            Option<&nec_game::outfit_table::OutfitTable>,
        ) -> Result<T, Reject>,
    ) -> Result<T, Reject> {
        let (result, claimed) = self.stage_loot_cars(&[], f)?;
        for id in claimed {
            self.publish_vehicle_key_claim(id);
        }
        Ok(result)
    }

    fn reserved_cars(writes: &[StoreWrite]) -> Vec<i32> {
        writes
            .iter()
            .filter_map(|write| match &write.key {
                Key::Meta(name) => name.strip_prefix(RECORD_PREFIX)?.parse::<i32>().ok(),
                _ => None,
            })
            .collect::<Vec<_>>()
    }

    pub(in crate::game) fn commit_cache_with_cars<T>(
        &mut self,
        records: Vec<StoreWrite>,
        commit: impl FnOnce(&mut Inventory, Vec<StoreWrite>, &mut CarPicker<'_>) -> Result<T, Reject>,
    ) -> Result<T, Reject> {
        // Population staging can already have issued a key to a carrier.
        let reserved = Self::reserved_cars(&records);
        let (result, claimed) =
            self.stage_loot_cars(&reserved, |inv, pick, _| commit(inv, records, pick))?;
        for id in claimed {
            self.publish_vehicle_key_claim(id);
        }
        Ok(result)
    }

    pub(in crate::game) fn stage_scene_bags(
        &mut self,
        edits: &mut [nec_game::inventory::ItemEdit],
        fills: &HashMap<i32, nec_game::inventory::SceneBag>,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<HashSet<i16>, &'static str> {
        if fills.is_empty() {
            return Ok(HashSet::new());
        }
        let reserved = Self::reserved_cars(writes);
        let (_, claimed) = self
            .stage_loot_cars(&reserved, |inv, pick, _| {
                inv.fill_scene_bags(edits, fills, writes, pick)
            })
            .map_err(|_| "story bag vehicle key staging failed")?;
        Ok(claimed)
    }

    pub(super) fn fill_cargo_with_keys(
        &mut self,
        saved: &mut Saved,
        dist: &nec_game::loot::Distribution,
        rng: &mut nec_game::loot::Rng,
        data: &mut ItemContainerData,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        // Another part or car in this scene may already have claimed the
        // selected vehicle. Do not retry the draw or overwrite that row.
        let reserved = Self::reserved_cars(writes);
        let claims = saved.cargo_claims.get_or_insert_with(Default::default);
        let (_, claimed) = self.stage_loot_cars(&reserved, |inv, pick, _| {
            inv.fill_vehicle_loot_with_cars(dist, saved.position, rng, data, writes, pick, claims)
        })?;
        claims.vehicles.extend(claimed);
        Ok(())
    }

    fn stage_loot_cars<T>(
        &mut self,
        reserved: &[i32],
        f: impl FnOnce(
            &mut Inventory,
            &mut CarPicker<'_>,
            Option<&nec_game::outfit_table::OutfitTable>,
        ) -> Result<T, Reject>,
    ) -> Result<(T, HashSet<i16>), Reject> {
        let cars = &self.vehicles;
        let rate = self.sandbox.loot_rates.key();
        let mut claimed = HashSet::new();
        let mut pool = None;
        let mut pick = |rng: &mut nec_game::loot::Rng, indoors: bool| {
            let ids = pool.get_or_insert_with(|| {
                cars.live
                    .iter()
                    .filter_map(|(&id, live)| {
                        let [x, y, _] = live.tile();
                        cell_active(
                            &self.loaded_server_cells,
                            &self.positions,
                            &self.population_history.view_widths,
                            x,
                            y,
                        )
                        .then_some(id)
                    })
                    .collect::<Vec<_>>()
            });
            if ids.is_empty() {
                return Ok(None);
            }
            let id = ids[rng.below(ids.len() as u32) as usize];
            let v = &cars.live[&id].saved;
            if v.moved
                || reserved.contains(&v.durable)
                || !good_key(&v.script)
                || !claimed.insert(id)
            {
                return Ok(None);
            }
            let mut saved = v.clone();
            saved.moved = true;
            saved.key_spawned = true;
            let script = &cars.content.scripts[&saved.script];
            let model = script
                .car_model_name
                .as_deref()
                .unwrap_or_else(|| saved.script.rsplit('.').next().unwrap());
            let model = self
                .key_names
                .vehicle_name(model)
                .unwrap_or(model)
                .to_owned();
            // The reciprocal roll uses raw KeyLootNew, not the parking multiplier.
            let glove = ((rng.below(100) as f32) < rate
                && indoors
                && script
                    .parts
                    .iter()
                    .any(|p| p.name == "GloveBox" && p.container.is_some()))
            .then(|| {
                (
                    saved.durable,
                    fire_crew::zone_car::glove_ring(script, rate, rng),
                )
            });
            Ok(Some(LootCar {
                lock: v.key_id,
                model,
                tint: editor::key_tint(v.color()),
                record: saved.write().map_err(|e| Reject::Storage(e.to_string()))?,
                glove,
            }))
        };
        let result = f(
            &mut self.inventory,
            &mut pick,
            self.outfits.as_ref().map(|(_, table)| table),
        )?;
        Ok((result, claimed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{
        inventory::ContainerOpen,
        loot::{LootTables, Rng},
    };
    use nec_persist::SqliteStore;

    fn open_game(
        data: &nec_game::GameData,
        content: &Arc<VehicleContent>,
        store: Box<dyn nec_persist::Store>,
    ) -> Game {
        let mut game = Game::new(data.inventory(store, 4242));
        game.set_world(data.world.clone());
        game.key_names = data.key_names.clone();
        game.set_sandbox(
            data.population
                .sandbox
                .clone()
                .overridden_by("KeyLootNew = 4,"),
        );
        game.set_vehicle_content(content.clone(), VehicleRules::default())
            .unwrap();
        game
    }

    fn parked_car(game: &mut Game, content: &VehicleContent) -> (Spawn, ItemRecord, i32) {
        let spawn = Spawn {
            script: "Base.CarNormal".into(),
            key: "loot-test".into(),
            position: [10640., 10268., 0.],
            facing_east: true,
        };
        let mut car = sample(
            &spawn,
            1,
            &content.scripts[&spawn.script],
            &mut game.inventory,
            VehicleRules::default(),
            None,
        );
        let parked = game.create_vehicle_key(&car).unwrap();
        car.key_spawned = true;
        car.ignition = Some(parked.clone().into_bytes());
        let lock = car.key_id;
        game.inventory
            .store_mut()
            .commit(&[car.write().unwrap()])
            .unwrap();
        game.vehicles.add(car, &mut game.inventory).unwrap();
        (spawn, parked, lock)
    }

    #[test]
    fn loot_vehicle_key_story_body_uses_spawn_outfit_before_redressing() {
        use crate::game::StoryBodyKind;
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        let mut game = open_game(&data, &content, Box::new(nec_persist::MemoryStore::new()));
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = Arc::new(data.population.clone());
        let (_, _, lock) = parked_car(&mut game, &content);
        let saved = &mut game.vehicles.live.get_mut(&1).unwrap().saved;
        saved.ignition = None;
        saved.key_spawned = false;
        game.inventory
            .store_mut()
            .commit(&[saved.write().unwrap()])
            .unwrap();
        let at = (10639, 10267, 0);
        game.positions.insert(1, (10639., 10267., 0.));
        let room = game.site(at).unwrap().room;
        let costume = data.population.table.id("Inmate", false, 1).unwrap();
        assert!(!nec_game::building_keys::outfit_eligible("Inmate"));
        // Find an eligible natural spawn without forcing the outcome of the body roll.
        let seed = (1..=512)
            .find(|&seed| {
                let z = game.live_population.zombie_at(
                    &game.sandbox,
                    -1,
                    (at.0, at.1),
                    room.as_deref(),
                    &mut Rng::new(seed),
                );
                game.key_rng = Rng::new(seed);
                game.assign_key_before_exploration(&z, None);
                let result = game.stage_zombie_car_key(&z, &mut vec![]).unwrap();
                game.zombie_keys.remove(&z.id);
                result.is_some()
            })
            .expect("eligible initial outfit and ring");
        let id = game.inventory.next_corpse_id().unwrap();
        game.key_rng = Rng::new(seed);
        game.place_story_body(
            at,
            false,
            &mut Rng::new(seed),
            Some((
                None,
                StoreWrite::put(Key::Meta("test:body".into()), vec![1]),
            )),
            None,
            Some(([0.5, 0.5], 0., StoryBodyKind::Dressed(1, costume))),
            None,
        )
        .unwrap();
        assert!(game.vehicles.live[&1].saved.moved);
        let (square, items, _) = game
            .inventory
            .corpse_at(at.0, at.1, at.2, (id, nec_proto::lifecycle::DEAD_BODY_TYPE))
            .unwrap();
        let bytes = game
            .inventory
            .store()
            .get(&Key::CorpseAppearance(square))
            .unwrap();
        assert_eq!(
            nec_proto::lifecycle::DeadBody::saved_human(&bytes)
                .unwrap()
                .unwrap()
                .persistent_outfit_id,
            costume
        );
        let keys = items
            .items
            .iter()
            .filter_map(|i| i.bag())
            .flat_map(|b| b.contents.items)
            .filter(|item| item.key().is_some_and(|k| k.key_id == lock))
            .count();
        assert_eq!(keys, 1);
        assert!(game.zombie_keys.is_empty());
    }

    #[test]
    fn loot_vehicle_key_scene_bags_commit_once_with_the_floor_and_marker() {
        let media = nec_game::find_media_dir().unwrap();
        let mut data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        data.loot = LootTables::parse(
            "local distributionTable = {
            Briefcase = { rolls = 1, items = { 'KeyRing', 10000 } },
            KeyRing = { rolls = 2, items = { 'CarKey', 10000 } },
            Tacklebox = { rolls = 1, items = { 'CarKey', 10000 } } }",
            "",
        );
        let path =
            std::env::temp_dir().join(format!("necrod-scene-keys-{}.db", crate::server_nanos()));
        let db = || Box::new(SqliteStore::open(&path).unwrap());
        let target = Key::Meta(format!("{RECORD_PREFIX}1"));
        let (store, fail) = nec_game::fixtures::store_with_commit_failure_on(db(), target.clone());
        let mut game = open_game(&data, &content, store);
        let (_, parked, lock) = parked_car(&mut game, &content);
        game.positions.insert(1, (10639., 10267., 0.));
        let before = game.inventory.store().get(&target).unwrap();
        let marker = Key::Meta("test:scene-bags".into());
        let scene = |game: &mut Game| {
            let mut out = crate::game::outdoor::Outdoor::default();
            out.item(game, [10639.5, 10267.5], "Base.Briefcase");
            out.item(game, [10639.5, 10267.5], "Base.Tacklebox");
            assert_eq!(out.bag_fills.len(), 2);
            out.publish(game, "test:scene-bags", vec![])
        };
        let floor = |game: &Game| game.inventory.floor_items_in_chunk(10639 / 8, 10267 / 8);
        fail();
        assert!(scene(&mut game).is_err());
        assert_eq!(game.inventory.store().get(&target).unwrap(), before);
        assert!(game.inventory.store().get(&marker).is_none());
        assert!(floor(&game).is_empty());
        assert!(!game.vehicles.live[&1].saved.moved);
        scene(&mut game).unwrap();
        let verify = |game: &Game| {
            assert!(game.vehicles.live[&1].saved.moved);
            assert!(game.inventory.store().get(&marker).is_some());
            let items = floor(game).pop().unwrap().1;
            assert_eq!(items.len(), 2);
            let case = items[0].record.bag().unwrap().contents.items;
            assert_eq!(case.len(), 1);
            let ring = case[0].bag().unwrap().contents.items;
            assert_eq!(ring.len(), 1);
            assert_eq!(ring[0].key().unwrap().key_id, lock);
            assert_ne!(ring[0].id(), parked.id());
            assert!(items[1].record.bag().unwrap().contents.items.is_empty());
            ring[0].clone()
        };
        let key = verify(&game);
        drop(game);
        let game = open_game(&data, &content, db());
        assert_eq!(verify(&game), key);
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn loot_vehicle_key_house_floor_and_counter_share_one_picker() {
        let media = nec_game::find_media_dir().unwrap();
        let mut data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        data.loot = LootTables::parse(
            "local distributionTable = {
            TestHouse = { counter = { rolls = 1, items = { 'CarKey', 10000, 'Pen', 10000 } } },
            Handbag = { rolls = 1, items = { 'CarKey', 10000 } } }",
            "",
        );
        let mut game = open_game(&data, &content, Box::new(nec_persist::MemoryStore::new()));
        let (_, _, lock) = parked_car(&mut game, &content);
        game.positions.insert(1, (10639., 10267., 0.));
        let site = (12837, 3597, 0, 2);
        let id = game.inventory.allocate_container_id();
        let bag = game.inventory.story_prop("Base.Handbag", id).unwrap();
        let mut edits = vec![nec_game::inventory::ItemEdit {
            container: nec_proto::inventory::ContainerId::Floor {
                x: site.0,
                y: site.1,
                z: 0,
                squares: vec![],
            },
            remove: None,
            insert: Some(bag),
        }];
        game.commit_cache_topology(vec![], vec![], |inv, mut records, pick| {
            inv.fill_scene_bags(
                &mut edits,
                &HashMap::from([(
                    id,
                    nec_game::inventory::SceneBag::Ground([12837., 3597., 0.]),
                )]),
                &mut records,
                pick,
            )?;
            inv.commit_household_storage(
                &[site],
                Some("TestHouse"),
                &[],
                edits,
                records,
                &HashMap::from([(id, (0.5, 0.5, 0.))]),
                pick,
            )
        })
        .unwrap();
        let floor = game.inventory.floor_items_in_chunk(site.0 / 8, site.1 / 8);
        let keys = floor[0].1[0].record.bag().unwrap().contents.items;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key().unwrap().key_id, lock);
        let storage = game.explore_storage_with_cars(&[site]).unwrap();
        let items = &storage[0].1[0].items;
        assert_eq!(items.len(), 1);
        assert_eq!(
            Some(items[0].registry_id()),
            game.inventory.catalog().lookup("Base.Pen")
        );
        assert!(game.vehicles.live[&1].saved.moved);
    }

    #[test]
    fn loot_vehicle_key_cache_claim_retries_and_respects_pending_carriers() {
        let media = nec_game::find_media_dir().unwrap();
        let mut data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        data.loot = LootTables::parse(
            "local distributionTable = {
            GunCache1 = { counter = { rolls = 1, items = { 'KeyRing', 10000 } } },
            KeyRing = { rolls = 2, items = { 'CarKey', 10000 } } }",
            "",
        );
        let path =
            std::env::temp_dir().join(format!("necrod-stash-keys-{}.db", crate::server_nanos()));
        let db = || Box::new(SqliteStore::open(&path).unwrap());
        let target = Key::Meta(format!("{RECORD_PREFIX}1"));
        let (store, fail) = nec_game::fixtures::store_with_commit_failure_on(db(), target.clone());
        let mut game = open_game(&data, &content, store);
        let (_, parked, lock) = parked_car(&mut game, &content);
        game.positions.insert(1, (10639., 10267., 0.));
        let before = game.inventory.store().get(&target).unwrap();
        let marker = Key::Meta("test:stash".into());
        let site = (12837, 3597, 0, 2);
        let activate = |game: &mut Game| {
            game.commit_cache_topology(
                vec![],
                vec![StoreWrite::put(marker.clone(), vec![1])],
                |inv, writes, pick| {
                    inv.commit_stash_storage(
                        &[site],
                        &["GunCache1"],
                        &[],
                        vec![],
                        writes,
                        &HashMap::new(),
                        pick,
                    )
                },
            )
        };
        let row = game.vehicles.live[&1].saved.write().unwrap();
        game.commit_cache_with_cars(vec![row], |_, _, pick| {
            assert!(pick(&mut Rng::new(1), false)?.is_none());
            Ok(())
        })
        .unwrap();
        fail();
        assert!(activate(&mut game).is_err());
        assert_eq!(game.inventory.store().get(&target).unwrap(), before);
        assert!(game.inventory.store().get(&marker).is_none());
        assert!(!game.vehicles.live[&1].saved.moved);
        let edits = activate(&mut game).unwrap();
        let ring = edits.iter().find_map(|e| e.insert.clone()).unwrap();
        let keys = ring.bag().unwrap().contents.items;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key().unwrap().key_id, lock);
        assert_ne!(keys[0].id(), parked.id());
        assert!(game.vehicles.live[&1].saved.moved);
        drop(game);
        let mut game = open_game(&data, &content, db());
        assert_eq!(game.inventory.store().get(&marker), Some(vec![1]));
        assert!(game.vehicles.live[&1].saved.moved);
        let fills = game.explore_storage_with_cars(&[site]).unwrap();
        assert_eq!(fills[0].1[0].items, vec![ring]);
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn loot_vehicle_key_in_cargo_commits_with_the_new_car() {
        let media = nec_game::find_media_dir().unwrap();
        let mut data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        data.loot = LootTables::parse(
            "local distributionTable = { KeyRing_Clover = { rolls = 4, fillRand = 1, items = { 'CarKey', 10000 } } }", "");
        let path =
            std::env::temp_dir().join(format!("necrod-cargo-keys-{}.db", crate::server_nanos()));
        let db = || Box::new(SqliteStore::open(&path).unwrap());
        let open = |store| open_game(&data, &content, store);
        let row = Key::Meta(format!("{RECORD_PREFIX}1"));
        let (store, fail) = nec_game::fixtures::store_with_commit_failure_on(db(), row.clone());
        let mut game = open(store);
        let (spawn, parked, lock) = parked_car(&mut game, &content);

        game.positions.insert(1, (10639., 10267., 0.));
        let cargo_row = Key::Meta("m8:vehicle-container:2:TruckBed".into());
        let before = game.inventory.store().get(&row).unwrap();
        let dist = nec_game::loot::Distribution {
            rolls: 1.,
            items: vec![("KeyRing_Clover".into(), 10000.)],
            ..Default::default()
        };
        fail();
        for rejected in [true, false] {
            let donor = Spawn {
                key: "cargo-source".into(),
                position: [10647., 10268., 0.],
                script: spawn.script.clone(),
                facing_east: true,
            };
            let mut saved = sample(
                &donor,
                2,
                &content.scripts[&spawn.script],
                &mut game.inventory,
                VehicleRules::default(),
                None,
            );
            let mut writes = vec![];
            let mut rng = Rng::new(88);
            let mut trunk = ItemContainerData::new("TruckBed", 40);
            game.fill_cargo_with_keys(&mut saved, &dist, &mut rng, &mut trunk, &mut writes)
                .unwrap();
            let keys = trunk.items[0].bag().unwrap().contents.items;
            assert_eq!(keys.len(), 1);
            assert_eq!(keys[0].key().unwrap().key_id, lock);
            assert_ne!(keys[0].id(), parked.id());
            assert_eq!(keys[0].packed_rgb(), parked.packed_rgb());
            assert_eq!(keys[0].saved_display_name(), parked.saved_display_name());
            let mut second = ItemContainerData::new("GloveBox", 10);
            game.fill_cargo_with_keys(&mut saved, &dist, &mut rng, &mut second, &mut writes)
                .unwrap();
            assert!(second.items[0].bag().unwrap().contents.items.is_empty());
            assert_eq!(writes.iter().filter(|w| w.key == row).count(), 1);
            assert_eq!(saved.cargo_claims.as_ref().unwrap().vehicles, [1]);
            assert!(!game.vehicles.live[&1].saved.moved);
            writes.push(StoreWrite::put(cargo_row.clone(), trunk.encode()));
            writes.push(saved.write().unwrap());
            let result = crate::game::outdoor::Outdoor::default().commit_vehicle(&mut game, writes);
            if rejected {
                assert!(result.is_err());
                assert_eq!(game.inventory.store().get(&row).unwrap(), before);
                assert!(game.inventory.store().get(&cargo_row).is_none());
                assert!(!game.vehicles.live[&1].saved.moved);
            } else {
                result.unwrap();
                game.vehicles.add(saved, &mut game.inventory).unwrap();
                assert!(game.vehicles.live[&1].saved.moved);
                assert!(game.vehicles.live[&2].saved.cargo_claims.is_none());
            }
        }
        drop(game);
        let game = open(db());
        let cargo =
            ItemContainerData::decode(&game.inventory.store().get(&cargo_row).unwrap()).unwrap();
        let keys = cargo.items[0].bag().unwrap().contents.items;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key().unwrap().key_id, lock);
        assert!(game
            .vehicles
            .live
            .values()
            .any(|c| c.saved.key_id == lock && c.saved.moved));
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn loot_vehicle_key_binds_once_and_survives_reopen() {
        let media = nec_game::find_media_dir().unwrap();
        let mut data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        data.loot = LootTables::parse(
            "local distributionTable = { all = { all = { rolls = 4, items = { 'CarKey', 100 } } } }", "");
        let path =
            std::env::temp_dir().join(format!("necrod-loot-keys-{}.db", crate::server_nanos()));
        let db = || Box::new(SqliteStore::open(&path).unwrap());
        let open = |store| open_game(&data, &content, store);
        let row = Key::Meta(format!("{RECORD_PREFIX}1"));
        let (store, fail) = nec_game::fixtures::store_with_commit_failure_on(db(), row.clone());
        let mut game = open(store);
        let (_, parked, lock) = parked_car(&mut game, &content);
        let sites = [(10639, 10267, 0, 1), (10639, 10267, 0, 2)];
        assert!(good_key("Base.CarNormal"));
        assert!(!good_key("Base.CarNormalSmashedFront"));
        assert!(!good_key("Base.SmallCarBurnt"));
        for name in ["Trailer", "TrailerAdvert", "TrailerCover"] {
            assert!(!good_key(name));
            assert!(good_key(&format!("Base.{name}")));
        }
        let before = game.inventory.store().get(&row).unwrap();
        let mut rng = Rng::new(1);
        game.with_loot_cars(|_, pick, _| {
            assert!(pick(&mut rng, true)?.is_none());
            Ok(())
        })
        .unwrap();
        game.positions.insert(1, (10639., 10267., 0.));
        fail();
        assert!(game.explore_storage_with_cars(&sites).is_err());
        assert_eq!(game.inventory.store().get(&row), Some(before));
        assert!(!game.vehicles.live[&1].saved.moved);
        let fills = game.explore_storage_with_cars(&sites).unwrap();
        let keys = &fills[0].1[0].items;
        assert_eq!(keys.len(), 1);
        assert!(fills[1].1[0].items.is_empty());
        assert_ne!(keys[0].id(), parked.id());
        assert_eq!(keys[0].key().unwrap().key_id, lock);
        assert_eq!(keys[0].saved_display_name(), parked.saved_display_name());
        assert_eq!(keys[0].packed_rgb(), parked.packed_rgb());
        assert!(game.vehicles.live[&1].saved.moved);
        drop(game);
        let mut game = open(db());
        assert!(game.vehicles.live[&1].saved.moved);
        assert_eq!(game.explore_storage_with_cars(&sites).unwrap(), fills);
        let id = ContainerId::ObjectContainer {
            x: 10639,
            y: 10267,
            z: 0,
            index: 1,
            container_index: 0,
        };
        let reopened = game
            .with_loot_cars(|inv, pick, _| inv.begin_open_with_cars(&id, None, true, pick))
            .unwrap();
        assert!(matches!(reopened, ContainerOpen::Ready(items) if items == *keys));
        drop(game);
        std::fs::remove_file(path).unwrap();
    }
}
