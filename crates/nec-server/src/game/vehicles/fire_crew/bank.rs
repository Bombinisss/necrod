//! RBHeatBreakAfternoon. The bank room, not residential suitability, controls selection.
use super::*;

impl Game {
    pub(in crate::game) fn bank_story(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        room: &nec_world::Room,
        marker: &str,
        rng: &mut Rng,
    ) -> io::Result<()> {
        let mut writes = vec![
            StoreWrite::put(Key::Meta(marker.to_owned()), vec![0]),
            StoreWrite::put(Self::building_alarm_key(id), vec![1]),
        ];
        let (sites, free) = world.with_square_reads(|| actor_sites(self, world, room));
        let mut edits = Vec::new();
        let mut offsets = HashMap::new();
        if !free.is_empty()
            && self
                .inventory
                .story_item_allowed(&self.sandbox, "Base.Bag_MoneyBag")
        {
            for i in 0..4 {
                if i != 0 && rng.below(2) != 0 {
                    continue;
                }
                let (x, y, z) = free[rng.below(free.len() as u32) as usize];
                let item = self
                    .inventory
                    .prefilled_story_bag("Base.Bag_MoneyBag", [x as f32, y as f32, z as f32])
                    .map_err(|e| io::Error::other(format!("bank story bag {e:?}")))?;
                let mut offset = || 0.2 + rng.below(600) as f32 / 1000.;
                offsets.insert(item.id(), (offset(), offset(), 0.));
                edits.push(ItemEdit {
                    container: ContainerId::Floor {
                        x,
                        y,
                        z: z as i8,
                        squares: Vec::new(),
                    },
                    remove: None,
                    insert: Some(item),
                });
            }
        }
        let site = self.fire_vehicle_site(world, id)?;
        let car = self.story_vehicle(
            "Base.StepVan_LouisvilleSWAT",
            "bank",
            site,
            id,
            rng,
            &mut writes,
        )?;
        let mut packets = Vec::new();
        let mut cursor = self.next_zombie_id;
        let mut ids = HashSet::new();
        if self.sandbox.zombies.stock_options().0 != 6 {
            let crew = if rng.below(2) == 0 {
                "BankRobber"
            } else {
                "BankRobberSuit"
            };
            let outside = car
                .as_ref()
                .map(|saved| {
                    (
                        saved.position[0].floor() as i32 - 2,
                        saved.position[1].floor() as i32 - 2,
                        0,
                    )
                })
                .filter(|&(x, y, z)| world.square(x, y, z).is_some());
            let mut carriers = Vec::new();
            for (name, count) in [
                (crew, 3 + rng.below(2)),
                ("Police", 2 + rng.below(2)),
                ("Police_SWAT", 3 + rng.below(3)),
            ] {
                let external = name == "Police_SWAT";
                for _ in 0..count {
                    let Some((x, y, z)) = (if external {
                        outside
                    } else {
                        sites.get(rng.below(sites.len() as u32) as usize).copied()
                    }) else {
                        break;
                    };
                    let online = self
                        .allocate_population_id(&mut cursor, &mut ids)
                        .ok_or_else(|| io::Error::other("no bank actor slot"))?;
                    let mut packet = self.live_population.zombie_at(
                        &self.sandbox,
                        online,
                        (x, y),
                        (!external).then_some("bank"),
                        rng,
                    );
                    packet.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
                    packet.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
                    packet.z = (z != 0).then_some(z as i8);
                    packet.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
                    packet.outfit_id = self
                        .live_population
                        .table
                        .id(
                            name,
                            name != crew && rng.below(2) == 0,
                            nec_game::outfit_table::pick_variant(rng),
                        )
                        .unwrap_or(0);
                    if external {
                        carriers.push(online);
                    }
                    packets.push(packet);
                }
            }
            if let Some(saved) = car.as_ref().filter(|_| !carriers.is_empty()) {
                self.give_story_key(saved, carriers[rng.below(carriers.len() as u32) as usize])?;
            }
        }
        for packet in &packets {
            self.assign_key_before_exploration(packet, Some(id));
        }
        self.commit_population_with(packets, writes, |game, writes| {
            game.inventory
                .commit_story_batch(&edits, writes, &offsets)
                .map_err(|_| "bank story save failed")
        })
        .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        self.publish_story_vehicle(car);
        self.publish_story_edits(&edits, &offsets);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::population::{ZombieCount, ZombiePopulation};
    #[test]
    fn bank_occupants_money_and_van_survive_retry_and_reload() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 52649904));
        let world = data.world.clone();
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = Arc::new(data.population.clone());
        game.set_world(world.clone());
        game.set_vehicle_content(content.clone(), VehicleRules::default())
            .unwrap();
        game.load_foraging(Some(&media), "Muldraugh, KY", "", 52649904)
            .unwrap();
        game.set_zombie_seed(52649904);
        game.sandbox.survivor_house_chance = 7;
        game.sandbox.maximum_looted = 0;
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 0.,
        };
        game.load_topology(None).unwrap();
        game.load_fires("FireSpread=false").unwrap();
        let at = (12620, 1565, 0);
        game.positions.insert(1, (12600., 1565., 0.));
        let id = world.building_id_at(at.0, at.1, 0).unwrap();
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        assert_eq!(
            game.house_roll(id).0,
            crate::game::special_buildings::Story::Bank
        );
        let rooms = world.building_rooms(id);
        let bounds = world.building_bounds(id).unwrap();
        let mut no_bank = rooms.clone();
        no_bank.retain(|(_, room)| room.name != "bank");
        game.prepare_special_building(&world, id, &no_bank, bounds, "notbank")
            .unwrap();
        assert!(game
            .inventory
            .store()
            .get(&Game::building_alarm_key(id))
            .is_none());
        assert_eq!(game.zombies.len(), 0);
        nec_game::building_keys::lock_id(game.inventory.store_mut(), id, 52649904).unwrap();
        fail();
        assert!(game
            .prepare_special_building(&world, id, &rooms, bounds, &marker)
            .is_err());
        assert!(game.inventory.store().meta(&marker).is_none());
        assert!(game.vehicles.live.is_empty() && game.story_keys.is_empty());
        assert_eq!(game.zombies.len(), 0);
        game.prepare_special_building(&world, id, &rooms, bounds, &marker)
            .unwrap();
        let count = game.zombies.len();
        assert_eq!(game.vehicles.live.len(), 1);
        assert!((8..=12).contains(&count));
        assert_eq!(game.story_keys.len(), 1);
        let car = &game.vehicles.live[&1].saved;
        assert_eq!(car.script, "Base.StepVan_LouisvilleSWAT");
        assert!(!car.alarms);
        let (&carrier, keys) = game.story_keys.iter().next().unwrap();
        let key = &keys[0];
        let mut groups = HashMap::new();
        for online in game.zombies.ordinary_ids() {
            let pkt = game.zombies.packet(online).unwrap();
            let index = (pkt.outfit_id >> 16) & 32767;
            if matches!(index, 14 | 186) {
                assert!(pkt.outfit_id > 0);
            }
            *groups.entry(index).or_insert(0) += 1;
        }
        assert_eq!(groups.len(), 3);
        assert!((3..=4).contains(groups.get(&14).or_else(|| groups.get(&186)).unwrap()));
        assert!((2..=3).contains(&groups[&100]));
        assert!((3..=5).contains(&groups[&102]));
        let identity = game.zombies.ordinary_identity(carrier).unwrap();
        let key_id = car.key_id;
        assert_eq!(key.key().unwrap().key_id, key_id);
        assert_eq!(
            (game.zombies.packet(carrier).unwrap().outfit_id >> 16) & 32767,
            102
        );
        assert!(game
            .inventory
            .store()
            .get(&Game::building_alarm_key(id))
            .is_some());
        let mut floors = Vec::new();
        let mut ids = HashSet::new();
        let mut bags = 0;
        for x in bounds.0 / 8..=bounds.2 / 8 {
            for y in bounds.1 / 8..=bounds.3 / 8 {
                let floor = game.inventory.floor_items_in_chunk(x, y);
                for (_, items) in &floor {
                    for it in items {
                        assert!(it.ignore_remove_sandbox);
                        assert!(ids.insert(it.record.id()));
                        assert!(
                            (0.2..0.8).contains(&it.offset.0) && (0.2..0.8).contains(&it.offset.1)
                        );
                        let bag = it.record.bag().unwrap();
                        assert!(!bag.contents.items.is_empty());
                        for item in bag.contents.items {
                            assert!(ids.insert(item.id()));
                        }
                        bags += 1;
                    }
                }
                floors.push((x, y, floor));
            }
        }
        assert!((1..=4).contains(&bags));
        let mut cold = Game::new(game.inventory);
        cold.set_world(world.clone());
        cold.set_vehicle_content(content, VehicleRules::default())
            .unwrap();
        assert_eq!(cold.load_ordinary_zombies().unwrap(), count);
        cold.prepare_trashed_building(id, at).unwrap();
        assert_eq!(cold.vehicles.live.len(), 1);
        assert_eq!(cold.story_keys.len(), 1);
        assert_eq!(
            cold.zombies
                .ordinary_identity(*cold.story_keys.keys().next().unwrap()),
            Some(identity)
        );
        assert_eq!(
            cold.story_keys
                .values()
                .flatten()
                .next()
                .unwrap()
                .key()
                .unwrap()
                .key_id,
            key_id
        );
        assert_eq!(cold.zombies.len(), count);
        cold.set_zombie_seed(52649904);
        cold.sandbox.survivor_house_chance = 7;
        cold.sandbox.maximum_looted = 0;
        cold.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::None,
            multiplier: 1.,
        };
        let other = world.building_id_at(10626, 9693, 0).unwrap();
        cold.prepare_special_building(
            &world,
            other,
            &world.building_rooms(other),
            world.building_bounds(other).unwrap(),
            "emptybank",
        )
        .unwrap();
        assert!(cold
            .inventory
            .store()
            .get(&Game::building_alarm_key(other))
            .is_some());
        assert_eq!(cold.zombies.len(), count);
        assert_eq!(cold.story_keys.len(), 1);
        for (x, y, floor) in floors {
            assert_eq!(floor, cold.inventory.floor_items_in_chunk(x, y));
        }
    }
}
