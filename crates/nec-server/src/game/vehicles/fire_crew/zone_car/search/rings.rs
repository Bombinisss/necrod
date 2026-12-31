//! VirtualZombieManager.spawnBuildingKeyOnZombie, after the house key roll.
//! A vehicle selected here and its carrier must be saved together.
use super::*;
use nec_proto::zombie::ZombiePacket;

impl Game {
    // Match the dedicated server's active 64-tile cells, not historical
    // per-player chunk requests or the entire persistent vehicle index.
    pub(in crate::game::vehicles) fn loaded_car_ids(&self) -> Vec<i16> {
        self.vehicles
            .live
            .iter()
            .filter_map(|(&id, car)| {
                let [x, y, _] = car.tile();
                self.server_cell_loaded(x, y).then_some(id)
            })
            .collect()
    }
}

impl Vehicles {
    fn ring_car(
        &self,
        zombie: &ZombiePacket,
        outfit: &str,
        cars: &[i16],
        rng: &mut Rng,
        writes: &[StoreWrite],
    ) -> Option<i16> {
        if cars.is_empty() {
            return None;
        }
        // IsoGameCharacter.getNearVehicle returns the first in chunk order,
        // not necessarily the nearest. Runtime ID breaks ties in one chunk.
        let near = cars
            .iter()
            .map(|&id| (id, &self.live[&id]))
            .filter(|(_, car)| {
                let [x, y, z] = car.position();
                z.floor() as i32 == i32::from(zombie.z.unwrap_or(0))
                    && (x - zombie.x).powi(2) + (y - zombie.y).powi(2) < 16.
            })
            .min_by_key(|(id, car)| {
                let (x, y) = car.chunk();
                (y, x, *id)
            });
        let eligible = |car: &Live, rng: &mut Rng| {
            let v = &car.saved;
            if v.moved || v.key_spawned {
                return false;
            }
            let key = Key::Meta(format!("{RECORD_PREFIX}{}", v.durable));
            if writes.iter().any(|w| w.key == key) {
                return false;
            }
            let Some(script) = self.content.scripts.get(&v.script) else {
                return false;
            };
            let model = v.script.strip_prefix("Base.").unwrap_or(&v.script);
            compatible(outfit, model, v.skin as i32, &script.zombie_types, rng)
        };
        // Stock repeats the compatibility test (including its random draws).
        // NeverSpawnKey vetoes the final choice only. No retry on failure.
        let (id, car) = near
            .filter(|(_, car)| eligible(car, rng))
            .unwrap_or_else(|| {
                let id = cars[rng.below(cars.len() as u32) as usize];
                (id, &self.live[&id])
            });
        let script = self.content.scripts.get(&car.saved.script)?;
        (!script.never_spawn_key && eligible(car, rng)).then_some(id)
    }
}

impl Game {
    pub(in crate::game) fn stage_zombie_car_key(
        &mut self,
        zombie: &ZombiePacket,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<Option<(i16, ItemRecord)>, &'static str> {
        let Some(ring) = self.zombie_keys.get(&zombie.id) else {
            return Ok(None);
        };
        let Some(mut bag) = ring.bag() else {
            return Ok(None);
        };
        let [house] = bag.contents.items.as_slice() else {
            return Ok(None);
        };
        if Some(house.registry_id()) != self.inventory.catalog().lookup("Base.Key1") {
            return Ok(None);
        }
        let chance = nec_game::building_keys::threshold(self.sandbox.loot_rates.key());
        if self.key_rng.below(100) as f32 >= chance {
            return Ok(None);
        }
        let (_, i, _) = nec_game::outfit_table::unpack(zombie.outfit_id);
        let Some(name) = self.live_population.table.name_at(i as usize) else {
            return Ok(None);
        };
        let Some(id) = self.vehicles.ring_car(
            zombie,
            name,
            &self.loaded_car_ids(),
            &mut self.key_rng,
            writes,
        ) else {
            return Ok(None);
        };
        let ring = ring.clone();
        let mut saved = self.vehicles.live[&id].saved.clone();
        // Stock also applies keyNamerVehicle to the house key, retaining its lock.
        let label = self
            .inventory
            .catalog()
            .display_name("Base.Key1")
            .unwrap_or("Key");
        let title = format!("{label} - {}", self.key_vehicle_name(&saved));
        bag.contents.items[0] = house
            .with_display_name(&title)
            .ok_or("building key label")?;
        bag.contents.items.push(
            self.create_vehicle_key(&saved)
                .map_err(|_| "car key creation")?,
        );
        let updated = ring.with_bag(&bag).ok_or("building ring encoding")?;
        saved.moved = true;
        saved.key_spawned = true;
        writes.push(saved.write().map_err(|_| "building ring vehicle record")?);
        Ok(Some((id, updated)))
    }

    pub(in crate::game) fn publish_vehicle_key_claim(&mut self, id: i16) {
        let car = self
            .vehicles
            .live
            .get_mut(&id)
            .expect("committed ring vehicle");
        car.saved.moved = true;
        car.saved.key_spawned = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_persist::SqliteStore;

    #[test]
    fn zombie_vehicle_ring_claim_and_carrier_are_one_transaction() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        let path = std::env::temp_dir().join(format!("necrod-ring-{}.db", crate::server_nanos()));
        let db = || Box::new(SqliteStore::open(&path).unwrap());
        let open = |store: Box<dyn nec_persist::Store>| {
            let mut game = Game::new(data.inventory(store, 523));
            game.set_world(data.world.clone());
            game.set_sandbox(
                data.population
                    .sandbox
                    .clone()
                    .overridden_by("KeyLootNew = 4,"),
            );
            game.key_names = data.key_names.clone();
            game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
            game.live_population = Arc::new(data.population.clone());
            game.set_vehicle_content(content.clone(), VehicleRules::default())
                .unwrap();
            game.load_ordinary_zombies().unwrap();
            game
        };
        let row = Key::Meta(format!("{RECORD_PREFIX}1"));
        let (store, fail) = nec_game::fixtures::store_with_commit_failure_on(db(), row.clone());
        let mut game = open(store);
        let mut rng = Rng::new(782);
        for id in 1..=2 {
            let at = Spawn {
                script: "Base.CarNormal".into(),
                position: [11524.5 + 256. * (id - 1) as f32, 9606.5, 0.],
                key: format!("ring-{id}"),
                facing_east: true,
            };
            let saved = sample(
                &at,
                id,
                &content.scripts[&at.script],
                &mut game.inventory,
                VehicleRules::default(),
                Some(&mut rng),
            );
            game.inventory
                .store_mut()
                .commit(&[saved.write().unwrap()])
                .unwrap();
            game.vehicles.add(saved, &mut game.inventory).unwrap();
        }
        let mut group = Outdoor::default();
        for _ in 0..2 {
            group
                .actor(&game, (11524, 9606, 0), "OfficeWorker", 0, &mut rng)
                .unwrap();
        }
        let z = &group.packets[0];
        let choose = |g: &Game, rng: &mut Rng| {
            g.vehicles
                .ring_car(z, "OfficeWorker", &g.loaded_car_ids(), rng, &[])
        };
        assert_eq!(choose(&game, &mut rng), None);
        game.positions.insert(1, (11524.5, 9606.5, 0.));
        game.positions.insert(2, (11780.5, 9606.5, 0.));
        for _ in 0..100 {
            assert_eq!(choose(&game, &mut rng), Some(1));
        }
        game.vehicles.live.get_mut(&1).unwrap().saved.moved = true;
        let fallback = (0..100_000)
            .filter(|_| choose(&game, &mut rng) == Some(2))
            .count();
        eprintln!("ring fallback {fallback}/100000");
        assert!((49_000..51_000).contains(&fallback));
        game.vehicles.live.get_mut(&1).unwrap().saved.moved = false;
        game.positions.remove(&2);
        assert_eq!(game.loaded_car_ids(), vec![1]);
        let house = game.inventory.mint_building_key(57, true, None).unwrap();
        game.zombie_keys.insert(z.id, house);
        for rate in [0., 0.4, 4.] {
            game.set_sandbox(
                data.population
                    .sandbox
                    .clone()
                    .overridden_by(&format!("KeyLootNew = {rate},")),
            );
            let mut selected = 0;
            for _ in 0..1000 {
                let mut writes = vec![];
                if game.stage_zombie_car_key(z, &mut writes).unwrap().is_some() {
                    selected += 1;
                    assert_eq!(writes.len(), 1);
                }
            }
            eprintln!("ring roll {rate} {selected}/1000");
            if rate == 0. {
                assert_eq!(selected, 0)
            } else if rate == 0.4 {
                assert!((145..255).contains(&selected))
            } else {
                assert!((850..950).contains(&selected))
            }
        }
        let seed = (0..100)
            .find(|&seed| {
                let mut rng = Rng::new(seed);
                rng.below(100) < 90 && rng.below(100) < 90
            })
            .unwrap();
        let spawn = |g: &mut Game| {
            g.key_rng = Rng::new(seed);
            for packet in &group.packets {
                let ring = g
                    .inventory
                    .mint_building_key(57, true, Some("House"))
                    .unwrap();
                g.zombie_keys.insert(packet.id, ring);
            }
            g.commit_population_batch(group.packets.clone(), vec![])
        };
        let original = game.inventory.store().get(&row).unwrap();
        fail();
        assert!(spawn(&mut game).is_err());
        assert_eq!(game.inventory.store().get(&row), Some(original));
        assert!(game.zombie_keys.is_empty() && game.zombies.is_empty());
        assert!(!game.vehicles.live[&1].saved.key_spawned && !game.vehicles.live[&1].saved.moved);
        assert_eq!(spawn(&mut game).unwrap(), 2);
        let ring = game.zombie_keys[&z.id].clone();
        assert_eq!(
            game.zombie_keys[&group.packets[1].id]
                .bag()
                .unwrap()
                .contents
                .items
                .len(),
            1
        );
        let items = ring.bag().unwrap().contents.items;
        assert_eq!(items.len(), 2);
        let car = &game.vehicles.live[&1].saved;
        assert!(car.moved && car.key_spawned);
        assert_eq!(items[0].key().unwrap().key_id, 57);
        assert!(items[0]
            .saved_display_name()
            .unwrap()
            .ends_with(game.key_vehicle_name(car)));
        assert_eq!(items[1].key().unwrap().key_id, car.key_id);
        let style = game.vehicle_key_style(car);
        assert_eq!(items[1].saved_display_name(), Some(style.name.as_str()));
        assert_eq!(items[1].packed_rgb(), Some(style.tint));
        drop(game);
        let mut game = open(db());
        let car = &game.vehicles.live[&1].saved;
        assert!(car.moved && car.key_spawned);
        assert!(!game.vehicles.live[&2].saved.key_spawned);
        let actor = *game
            .zombie_keys
            .iter()
            .find(|(_, key)| **key == ring)
            .unwrap()
            .0;
        let corpse = game.inventory.next_corpse_id().unwrap();
        game.zombie_died(actor, (z.x, z.y, 0), 1, 0.);
        drop(game);
        let game = open(db());
        assert_eq!(game.zombies.len(), 1);
        let (_, inventory, _) = game
            .inventory
            .corpse_at(
                z.x as i32,
                z.y as i32,
                0,
                (corpse, nec_proto::lifecycle::DEAD_BODY_TYPE),
            )
            .unwrap();
        assert_eq!(inventory.items.iter().filter(|i| **i == ring).count(), 1);
        drop(game);
        std::fs::remove_file(path).unwrap();
    }
}
