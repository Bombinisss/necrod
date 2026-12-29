use super::*;

impl Game {
    pub(in crate::game) fn place_patrol(
        &mut self,
        id: BuildingId,
        seed: u64,
        escape: bool,
        site: Option<(i32, i32, bool)>,
        without_car: StoreWrite,
        with_car: StoreWrite,
    ) -> io::Result<bool> {
        let world = self
            .map
            .clone()
            .ok_or_else(|| io::Error::other("missing patrol map"))?;
        let mut rng = Rng::new(seed);
        let mut writes = vec![];
        let scene = if escape {
            "escape-patrol"
        } else {
            "house-patrol"
        };
        let content = self.vehicles.content.clone();
        let models = site
            .map(|(x, y, _)| content.patrol_models(x, y))
            .unwrap_or_default();
        let model = models
            .get(rng.below(models.len() as u32) as usize)
            .map(String::as_str)
            .unwrap_or("Base.CarLightsPolice");
        let car = self.story_vehicle(model, scene, site, id, &mut rng, &mut writes)?;
        // Stock draws a single roadside outfit for the whole group.
        let roadside_outfit = car
            .as_ref()
            .and_then(|v| content.scripts.get(&v.script))
            .and_then(|s| {
                s.zombie_types
                    .get(rng.below(s.zombie_types.len() as u32) as usize)
            })
            .map(String::as_str)
            .unwrap_or("Police");
        let mut cursor = self.next_zombie_id;
        let mut ids = HashSet::new();
        let mut packets = vec![];
        let mut carriers = vec![];
        let rooms = world.building_rooms(id);
        let find = |name: &str| {
            rooms
                .iter()
                .find(|(_, r)| r.name.eq_ignore_ascii_case(name))
        };
        let target = find("livingroom").or_else(|| find("kitchen"));
        if self.sandbox.zombies.stock_options().0 != 6 {
            let sites = target
                .map(|(_, room)| actor_sites(self, &world, room).0)
                .unwrap_or_default();
            let roadside = car.as_ref().map(|saved| {
                (
                    saved.position[0].floor() as i32 - 2,
                    saved.position[1].floor() as i32 - 2,
                    0,
                )
            });
            let counts = [
                2 + rng.below(2),
                1 + u32::from(escape) + rng.below(2),
                2 + u32::from(escape),
            ];
            for (group, count) in counts.into_iter().enumerate() {
                for _ in 0..count {
                    let pos = if group == 2 {
                        roadside.filter(|&(x, y, z)| world.square(x, y, z).is_some())
                    } else {
                        sites.get(rng.below(sites.len() as u32) as usize).copied()
                    };
                    let Some((x, y, z)) = pos else { break };
                    let online = self
                        .allocate_population_id(&mut cursor, &mut ids)
                        .ok_or_else(|| io::Error::other("no patrol actor slot"))?;
                    let room = if group == 2 {
                        None
                    } else {
                        target.map(|(_, r)| r.name.as_str())
                    };
                    let mut p = self.live_population.zombie_at(
                        &self.sandbox,
                        online,
                        (x, y),
                        room,
                        &mut rng,
                    );
                    p.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
                    p.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
                    p.z = (z != 0).then_some(z as i8);
                    p.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
                    if group == 0 && !escape {
                        let (_, idx, variant) = nec_game::outfit_table::unpack(p.outfit_id);
                        p.outfit_id = nec_game::outfit_table::pack(idx, false, variant);
                    } else {
                        let outfit = if group == 0 {
                            "InmateEscaped"
                        } else if group == 2 {
                            roadside_outfit
                        } else {
                            "Police"
                        };
                        p.outfit_id = self
                            .live_population
                            .table
                            .id(
                                outfit,
                                group != 0 && rng.below(2) == 0,
                                nec_game::outfit_table::pick_variant(&mut rng),
                            )
                            .ok_or_else(|| io::Error::other(format!("missing {outfit}")))?;
                    }
                    if group == 1 || group == 2 && !carriers.is_empty() {
                        carriers.push(online);
                    }
                    packets.push(p);
                }
            }
        }
        if let Some(saved) = car.as_ref().filter(|_| !carriers.is_empty()) {
            self.give_story_key(saved, carriers[rng.below(carriers.len() as u32) as usize])?;
        }
        for p in &packets {
            self.assign_key_before_exploration(p, Some(id));
        }
        let spawned = car.is_some();
        writes.push(if spawned { with_car } else { without_car });
        self.commit_population_batch(packets, writes)
            .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        self.publish_story_vehicle(car);
        Ok(spawned)
    }
}

#[test]
fn patrol_car_officers_and_fallback() {
    use nec_game::population::{ZombieCount, ZombiePopulation};
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let content = Arc::new(VehicleContent::load(&media, "Muldraugh, KY"));
    let city = content.patrol_models(13503, 2430);
    assert_eq!(city.len(), 3);
    assert!(city
        .iter()
        .any(|m| m == "Base.ModernCarLightsCityLouisvillePD"));
    assert_eq!(
        content.scripts["Base.CarLightsKST"].zombie_types,
        ["PoliceState"]
    );
    for (escape, road) in [(true, true), (false, true), (false, false)] {
        let mut game =
            Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 52649515));
        game.set_world(world.clone());
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = Arc::new(data.population.clone());
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 0.,
        };
        game.set_vehicle_content(content.clone(), VehicleRules::default())
            .unwrap();
        game.load_foraging(Some(&media), "Muldraugh, KY", "", 52649515)
            .unwrap();
        game.positions.insert(1, (12291., 2017., 0.));
        let id = world.building_id_at(12311, 2017, 0).unwrap();
        let start = game.next_zombie_id;
        let corpse = game.inventory.next_corpse_id().unwrap();
        if road {
            let bytes = game.patrol_decision(world, id, escape, 31).unwrap();
            game.finish_story_bodies(id, "p-test", &bytes).unwrap();
        } else {
            let progress = || StoreWrite::put(Key::Meta("p-test".into()), vec![0]);
            assert!(!game
                .place_patrol(id, 31, escape, None, progress(), progress())
                .unwrap());
        }
        assert_eq!(game.inventory.store().meta("p-test"), Some(vec![0]));
        assert_eq!(
            game.inventory.next_corpse_id().unwrap() - corpse,
            if road && !escape { 2 } else { 0 }
        );
        assert_eq!(game.vehicles.live.len(), usize::from(road));
        assert_eq!(game.story_keys.len(), usize::from(road));
        let mut outside = 0;
        let mut inmates = 0;
        for actor in start + 1..=game.next_zombie_id {
            let p = game.zombies.packet(actor).unwrap();
            let (_, idx, _) = nec_game::outfit_table::unpack(p.outfit_id);
            let name = game.live_population.table.name_at(idx as usize).unwrap();
            if name == "InmateEscaped" {
                inmates += 1;
            }
            let mut expected = "Police";
            if let Some(car) = game.vehicles.live.get(&1) {
                let saved = &car.saved;
                if p.x as i32 == saved.position[0] as i32 - 2
                    && p.y as i32 == saved.position[1] as i32 - 2
                {
                    outside += 1;
                    let models =
                        content.patrol_models(saved.position[0] as i32, saved.position[1] as i32);
                    assert!(models.contains(&saved.script));
                    expected = &content.scripts[&saved.script].zombie_types[0];
                    assert_eq!(name, expected);
                }
            }
            if game.story_keys.contains_key(&actor) {
                assert_eq!(name, expected);
            }
        }
        assert_eq!(
            outside,
            if !road {
                0
            } else if escape {
                3
            } else {
                2
            }
        );
        if escape {
            assert!((2..=3).contains(&inmates));
        }
        if road {
            let saved = &game.vehicles.live[&1].saved;
            assert_eq!(
                game.story_keys
                    .values()
                    .flatten()
                    .next()
                    .unwrap()
                    .key()
                    .unwrap()
                    .key_id,
                saved.key_id
            );
            if escape {
                assert!(!saved.alarms);
            }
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
