//! RBShopLooted has an independent inclusive chance even with MaximumLooted zero.
use super::*;
use crate::game::stashes::encounters::actor_sites;
use nec_world::{BuildingId, Room, WorldMap};

fn listed(name: &str) -> bool {
    matches!(
        name,
        "conveniencestore"
            | "warehouse"
            | "medclinic"
            | "grocery"
            | "zippeestore"
            | "gigamart"
            | "fossoil"
            | "spiffo_dining"
            | "pizzawhirled"
            | "bookstore"
            | "grocers"
            | "library"
            | "toolstore"
            | "bar"
            | "pharmacy"
            | "gunstore"
            | "mechanic"
            | "bakery"
            | "aesthetic"
            | "clothesstore"
            | "restaurant"
            | "poststorage"
            | "generalstore"
            | "furniturestore"
            | "fishingstorage"
            | "cornerstore"
            | "housewarestore"
            | "shoestore"
            | "sportstore"
            | "giftstore"
            | "candystore"
            | "toystore"
            | "electronicsstore"
            | "sewingstore"
            | "medical"
            | "medicaloffice"
            | "jewelrystore"
            | "musicstore"
            | "departmentstore"
            | "gasstore"
            | "gardenstore"
            | "farmstorage"
            | "hunting"
            | "camping"
            | "butcher"
            | "optometrist"
            | "knoxbutcher"
    )
}

impl Game {
    pub(in crate::game::topology::trashed) fn prepare_looted_shop(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        bounds: (i32, i32, i32, i32),
    ) -> io::Result<()> {
        self.shop_pass(world, id, rooms, bounds, 0x6a62)
    }

    pub(in crate::game) fn shop_pass(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        bounds: (i32, i32, i32, i32),
        stream: i16,
    ) -> io::Result<()> {
        let mut rng = self.aperture_rng((bounds.0, bounds.1, 0), stream);
        if rng.below(100) > 2 {
            return Ok(());
        }
        let marker = format!("story:shop:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        if let Some(bytes) = self.inventory.store().try_meta(&marker)? {
            return self.finish_story_bodies(id, &marker, &bytes);
        }
        let inside: Vec<_> = rooms
            .iter()
            .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
            .collect();
        if !(2..=500).contains(&inside.len()) {
            return Ok(());
        }
        let Some((_, room)) = inside
            .iter()
            .copied()
            .find(|(_, r)| listed(&r.name) || self.inventory.is_shop_room(&r.name))
        else {
            return Ok(());
        };
        if self.loaded_before_join(rooms)
            || self.is_registered_spawn_building(id)
            || self.is_stash_building(world, bounds)?
            || self.positions.values().any(|&(x, y, z)| {
                world.building_id_at(x.floor() as i32, y.floor() as i32, z.floor() as i32)
                    == Some(id)
            })
            || inside.iter().any(|(i, _)| {
                self.inventory
                    .store()
                    .meta(&room_visit(id.cell, *i))
                    .is_some()
            })
        {
            return Ok(());
        }
        let mut writes = vec![StoreWrite::put(Self::building_alarm_key(id), vec![1])];
        for (index, _) in inside {
            writes.push(StoreWrite::put(
                Key::Meta(room_visit(id.cell, *index)),
                vec![1],
            ));
        }
        let mut pending = Vec::new();
        let mut packets = Vec::new();
        let mut cursor = self.next_zombie_id;
        let mut ids = HashSet::new();
        if self.sandbox.zombies.stock_options().0 != 6 {
            let (_, free) = world.with_square_reads(|| actor_sites(self, world, room));
            let outfit = if rng.below(3) == 0 {
                "PrivateMilitia"
            } else {
                "Bandit_Early"
            };
            let n = 3 + rng.below(5);
            // Each of the first group draws separately. The last call creates two on one square.
            for i in 0..=n {
                let Some(&(x, y, z)) = free.get(rng.below(free.len() as u32) as usize) else {
                    break;
                };
                if world
                    .square(x, y, z)
                    .is_some_and(|sq| sq.sprites.iter().any(|&s| world.tiles().is_water_tile(s)))
                {
                    continue;
                }
                let (kind, count) = if i == n { ("Police", 2) } else { (outfit, 1) };
                for _ in 0..count {
                    let online = self
                        .allocate_population_id(&mut cursor, &mut ids)
                        .ok_or_else(|| io::Error::other("no shop actor slot"))?;
                    let mut packet = self.live_population.zombie_at(
                        &self.sandbox,
                        online,
                        (x, y),
                        Some(&room.name),
                        &mut rng,
                    );
                    packet.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
                    packet.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
                    packet.z = (z != 0).then_some(z as i8);
                    packet.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
                    packet.outfit_id = self
                        .live_population
                        .table
                        .id(
                            kind,
                            rng.below(2) == 0,
                            nec_game::outfit_table::pick_variant(&mut rng),
                        )
                        .ok_or_else(|| io::Error::other(format!("unknown shop outfit {kind}")))?;
                    packets.push(packet);
                }
            }
            world.with_square_reads(|| {
                for _ in 0..3 + rng.below(5) {
                    let Some(at) = self.leader_square(room, &mut rng) else {
                        break;
                    };
                    let (offset, dir) = self.story_body_pose(at, &mut rng);
                    pending.push(Placement::RandomBody {
                        room_body: false,
                        safehouse: false,
                        at,
                        offset,
                        angle: dir as f32 * std::f32::consts::FRAC_PI_4,
                    });
                }
            });
        }
        let bytes = decision(&pending)?;
        writes.push(StoreWrite::put(Key::Meta(marker.clone()), bytes.clone()));
        for packet in &packets {
            self.assign_key_before_exploration(packet, Some(id));
        }
        self.commit_population_batch(packets, writes)
            .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        self.finish_story_bodies(id, &marker, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::population::{ZombieCount, ZombiePopulation};

    #[test]
    fn shop_roll_boundary_and_disabled_population() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let id = world.building_id_at(7337, 8222, 0).unwrap();
        let rooms = world.building_rooms(id);
        let b = world.building_bounds(id).unwrap();
        for (seed, draw) in [(150, 0), (18, 1), (188, 2), (41, 3), (120, 99)] {
            let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
            game.set_world(world.clone());
            game.set_zombie_seed(seed);
            game.positions.insert(1, (7317., 8222., 0.));
            game.sandbox.zombies = ZombiePopulation::Stock {
                selection: ZombieCount::None,
                multiplier: 1.,
            };
            assert_eq!(game.aperture_rng((b.0, b.1, 0), 0x6a62).below(100), draw);
            game.prepare_looted_shop(world, id, &rooms, b).unwrap();
            assert_eq!(
                game.inventory
                    .store()
                    .get(&Game::building_alarm_key(id))
                    .is_some(),
                draw <= 2
            );
            assert_eq!(game.zombies.len(), 0);
            for (index, r) in &rooms {
                if !r.name.eq_ignore_ascii_case("emptyoutside") {
                    assert_eq!(
                        game.inventory
                            .store()
                            .meta(&room_visit(id.cell, *index))
                            .is_some(),
                        draw <= 2
                    );
                }
            }
        }
    }

    #[test]
    fn looted_shop_checks_occupancy_roll_and_restores_without_duplicates() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 17));
        game.set_world(world.clone());
        game.set_zombie_seed(52649515);
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = std::sync::Arc::new(data.population.clone());
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 0.,
        };
        let mut saved = Vec::new();
        for (x, y, roll) in [(7337, 8222, 0), (10607, 9634, 2), (13945, 2234, 1)] {
            let id = world.building_id_at(x, y, 0).unwrap();
            let rooms = world.building_rooms(id);
            let b = world.building_bounds(id).unwrap();
            let marker = format!("story:shop:{}:{}:{}", id.cell.0, id.cell.1, id.index);
            assert_eq!(game.aperture_rng((b.0, b.1, 0), 0x6a62).below(100), roll);
            game.positions.insert(1, (x as f32, y as f32, 0.));
            game.prepare_looted_shop(world, id, &rooms, b).unwrap();
            assert!(game.inventory.store().meta(&marker).is_none());
            game.positions.insert(1, ((x - 20) as f32, y as f32, 0.));
            if roll == 0 {
                nec_game::building_keys::lock_id(game.inventory.store_mut(), id, 52649515).unwrap();
                fail();
                assert!(game.prepare_looted_shop(world, id, &rooms, b).is_err());
                assert_eq!(game.zombies.len(), 0);
                assert!(game.inventory.store().meta(&marker).is_none());
            }
            if roll == 2 {
                assert!(game.is_stash_building(world, b).unwrap());
            }
            let before = game.zombies.len();
            game.prepare_trashed_building(id, (x, y, 0)).unwrap();
            assert!(!game.is_stash_building(world, b).unwrap());
            assert_eq!(game.inventory.store().meta(&marker), Some(vec![1]));
            assert!(game
                .inventory
                .store()
                .get(&Game::building_alarm_key(id))
                .is_some());
            assert!((5..=9).contains(&(game.zombies.len() - before)));
            let mut police = Vec::new();
            for (&online, (outfit, _)) in &game.zombie_appearances {
                let p = game.zombies.packet(online).unwrap();
                if world.building_id_at(p.x as i32, p.y as i32, 0) != Some(id) {
                    continue;
                }
                let (_, index, _) = nec_game::outfit_table::unpack(*outfit);
                match data.population.table.name_at(index as usize).unwrap() {
                    "Police" => police.push((p.x as i32, p.y as i32)),
                    "PrivateMilitia" | "Bandit_Early" => {}
                    other => panic!("unexpected {other}"),
                }
            }
            assert_eq!(police.len(), 2);
            assert_eq!(police[0], police[1]);
            let mut bodies = 0;
            for i in b.0..=b.2 {
                for j in b.1..=b.3 {
                    bodies += game.inventory.corpses_on(i, j, 0);
                }
            }
            assert!((3..=7).contains(&bodies), "{bodies}");
            saved.push((id, b, bodies));
        }
        let count = game.zombies.len();
        let mut cold = Game::new(game.inventory);
        cold.set_world(world.clone());
        cold.set_zombie_seed(52649515);
        assert_eq!(cold.load_ordinary_zombies().unwrap(), count);
        for (id, b, expected) in saved {
            cold.prepare_looted_shop(world, id, &world.building_rooms(id), b)
                .unwrap();
            let mut bodies = 0;
            for i in b.0..=b.2 {
                for j in b.1..=b.3 {
                    bodies += cold.inventory.corpses_on(i, j, 0);
                }
            }
            assert_eq!(bodies, expected);
            assert_eq!(cold.zombies.len(), count);
        }
    }
}
