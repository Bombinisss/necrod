use super::*;
// PersistentOutfits.pickOutfit resolves the mixed Bandit stages on
// every spawn, while PrivateMilitia has no age variants.
fn raid_outfit(militia: bool, day: u32, rng: &mut Rng) -> &'static str {
    if militia {
        return "PrivateMilitia";
    }
    let count = match day {
        0..=9 => return "Bandit",
        10..=29 => 1,
        30..=89 => 2,
        _ => 3,
    };
    ["Bandit_Early", "Bandit_Mid", "Bandit_Late"][rng.below(count) as usize]
}

impl Game {
    pub(in crate::game) fn place_raiders(
        &mut self,
        id: BuildingId,
        seed: u64,
        site: Option<(i32, i32, bool)>,
        actors: Vec<(i32, i32, i32)>,
        militia: bool,
        progress: StoreWrite,
    ) -> io::Result<()> {
        let mut rng = Rng::new(seed);
        let mut writes = vec![progress];
        let car = self.story_vehicle("Base.VanSeats", "raid", site, id, &mut rng, &mut writes)?;
        let mut cursor = self.next_zombie_id;
        let mut ids = HashSet::new();
        let mut packets = vec![];
        let day = (self.world_age / 24.) as u32
            + 30 * u32::from(self.sandbox.time_since_apocalypse.saturating_sub(1));
        let table = &self.live_population.table;
        for (x, y, z) in actors {
            let online = self
                .allocate_population_id(&mut cursor, &mut ids)
                .ok_or_else(|| io::Error::other("no raid actor slot"))?;
            let mut p =
                self.live_population
                    .zombie_at(&self.sandbox, online, (x, y), None, &mut rng);
            p.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
            p.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
            p.z = (z != 0).then_some(z as i8);
            p.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
            let outfit = raid_outfit(militia, day, &mut rng);
            let female = table.female.iter().any(|name| name == outfit) && rng.below(2) == 0;
            p.outfit_id = table
                .id(
                    outfit,
                    female,
                    nec_game::outfit_table::pick_variant(&mut rng),
                )
                .ok_or_else(|| io::Error::other(format!("missing {outfit}")))?;
            packets.push(p);
        }
        if let (Some(saved), Some(p)) = (&car, packets.first()) {
            self.raid_carrier_key(saved, p.id, &mut rng)?;
        }
        for p in &packets {
            self.assign_key_before_exploration(p, Some(id));
        }
        self.commit_population_batch(packets, writes)
            .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        self.publish_story_vehicle(car);
        Ok(())
    }
}
#[test]
fn raid_outfit_stages_follow_the_world_age() {
    let mut rng = Rng::new(439);
    for (day, count) in [(9, 0), (10, 1), (29, 1), (30, 2), (89, 2), (90, 3)] {
        let names: HashSet<_> = (0..100)
            .map(|_| raid_outfit(false, day, &mut rng))
            .collect();
        assert_eq!(names.contains("Bandit"), count == 0);
        assert_eq!(names.contains("Bandit_Early"), count >= 1);
        assert_eq!(names.contains("Bandit_Mid"), count >= 2);
        assert_eq!(names.contains("Bandit_Late"), count == 3);
        assert_eq!(raid_outfit(true, day, &mut rng), "PrivateMilitia");
    }
}

#[test]
fn raid_changes_house_and_links_optional_van() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    for van in [true, false] {
        let mut game =
            Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 52649515));
        game.set_world(world.clone());
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = Arc::new(data.population.clone());
        game.set_vehicle_content(content.clone(), VehicleRules::default())
            .unwrap();
        game.load_foraging(Some(&media), "Muldraugh, KY", "", 52649515)
            .unwrap();
        game.positions.insert(1, (12291., 2017., 0.));
        let id = world.building_id_at(12311, 2017, 0).unwrap();
        if van {
            let mut rooms = world.building_rooms(id);
            for (_, room) in &mut rooms {
                if room.name == "livingroom" {
                    room.rectangles.clear();
                }
            }
            let bytes = game
                .raid_plan(world, id, &rooms, &mut Rng::new(72))
                .unwrap();
            let pending: serde_json::Value = serde_json::from_slice(&bytes[1..]).unwrap();
            assert_eq!(pending.as_array().unwrap().len(), 2);
            assert!(pending[0]["actors"].as_array().unwrap().is_empty());
        }
        let start = game.next_zombie_id;
        let bytes = (1..128)
            .find_map(|seed| {
                let bytes = game
                    .raid_plan(world, id, &world.building_rooms(id), &mut Rng::new(seed))
                    .unwrap();
                let text = std::str::from_utf8(&bytes[1..]).unwrap();
                (text.contains("\"site\":null") != van && text.contains("\"militia\":true") == van)
                    .then_some(bytes)
            })
            .unwrap();
        let corpse = game.inventory.next_corpse_id().unwrap();
        game.finish_story_bodies(id, "raid-test", &bytes).unwrap();
        assert_eq!(game.inventory.store().meta("raid-test"), Some(vec![0]));
        assert_eq!(game.vehicles.live.len(), usize::from(van));
        assert_eq!(game.story_keys.len(), usize::from(van));
        assert!(game.inventory.next_corpse_id().unwrap() - corpse >= 2);
        assert!(game.next_zombie_id - start >= 2);
        if van {
            let saved = game.vehicles.live[&1].saved.clone();
            let mut rng = Rng::new(518);
            let mut seen = [false; 3];
            for _ in 0..96 {
                let key = &game.story_keys[&(start + 1)][0];
                if let Some(bag) = key.bag() {
                    let items = bag.contents.items;
                    assert_eq!(items[0].key().unwrap().key_id, saved.key_id);
                    if items.len() == 2 {
                        assert!(items[1].key().is_some());
                    }
                    seen[items.len()] = true;
                } else {
                    assert_eq!(key.key().unwrap().key_id, saved.key_id);
                    seen[0] = true;
                }
                game.story_keys.remove(&(start + 1));
                game.raid_carrier_key(&saved, start + 1, &mut rng).unwrap();
            }
            assert_eq!(seen, [true; 3]);
        }
        for actor in start + 1..=game.next_zombie_id {
            let p = game.zombies.packet(actor).unwrap();
            let (_, idx, _) = nec_game::outfit_table::unpack(p.outfit_id);
            assert_eq!(
                game.live_population.table.name_at(idx as usize).unwrap(),
                if van { "PrivateMilitia" } else { "Bandit" }
            );
        }
        if van {
            let saved = game.vehicles.live[&1].saved.clone();
            let mut rng = Rng::new(518);
            for _ in 0..96 {
                if game.story_keys[&(start + 1)][0].bag().is_some() {
                    break;
                }
                game.story_keys.remove(&(start + 1));
                game.raid_carrier_key(&saved, start + 1, &mut rng).unwrap();
            }
            assert!(game.story_keys[&(start + 1)][0].bag().is_some());
            let (&actor, key) = game.story_keys.iter().next().unwrap();
            let key = key[0].clone();
            let p = game.zombies.packet(actor).unwrap();
            let pos = (p.x, p.y, p.z.unwrap_or(0));
            let corpse = game.inventory.next_corpse_id().unwrap();
            game.zombie_died(actor, pos, 1, 0.);
            let (_, contents, _) = game
                .inventory
                .corpse_at(
                    pos.0 as i32,
                    pos.1 as i32,
                    i32::from(pos.2),
                    (corpse, nec_proto::lifecycle::DEAD_BODY_TYPE),
                )
                .unwrap();
            assert_eq!(contents.items.iter().filter(|v| **v == key).count(), 1);
            assert!(game.story_keys.is_empty());
        }
    }
}
