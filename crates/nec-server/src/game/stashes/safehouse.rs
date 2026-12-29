//! RBSafehouse is a randomized residential scene, independent of player claims.
use super::*;
use nec_game::loot::Rng;
use nec_world::{Room, WorldMap};

fn loot_room(days: f64) -> &'static str {
    if days >= 90. {
        "SafehouseLoot_Late"
    } else if days >= 10. {
        "SafehouseLoot_Mid"
    } else {
        "SafehouseLoot"
    }
}

impl Game {
    pub(in crate::game) fn random_safehouse(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        bounds: (i32, i32, i32, i32),
        marker: &str,
        mut writes: Vec<StoreWrite>,
        rng: &mut Rng,
    ) -> io::Result<()> {
        let table = loot_room(
            self.world_age / 24.
                + 30. * f64::from(self.sandbox.time_since_apocalypse.saturating_sub(1)),
        );
        let mean = rng.below(8) == 0;
        let trash = mean || rng.below(2) == 0;
        let mut placed = StashFurniture::default();
        let mut boards = boards::Changes::default();
        let excluded = self.story_child_rooms(world, id);
        let eligible: Vec<_> = rooms
            .iter()
            .filter(|(index, _)| !excluded.contains(index))
            .cloned()
            .collect();
        let mut sites =
            world.with_square_reads(|| self.stash_storage_sites(world, id, &eligible, &[table]))?;
        sites.retain(|_| rng.below(100) <= 70);
        world.with_square_reads(|| {
            boards.stage(
                self,
                world,
                bounds,
                (bounds.0, bounds.1),
                100,
                &mut placed,
                &mut writes,
            )
        })?;
        let litter = if trash {
            self.safehouse_litter(world, bounds, rng, &mut placed.squares, boards.added.len())
        } else {
            Vec::new()
        };
        let (packets, cursor, progress) =
            world.with_square_reads(|| self.safehouse_occupants(world, rooms, mean, rng))?;
        writes.push(StoreWrite::put(
            Key::Meta(marker.to_owned()),
            progress.clone(),
        ));
        for packet in &packets {
            self.assign_key_before_exploration(packet, Some(id));
        }
        let edits = self
            .commit_population_with(packets, writes, |game, writes| {
                game.commit_topology_records(
                    placed.squares.into_iter().collect(),
                    &[],
                    writes,
                    None,
                    |inventory, records, _| {
                        inventory.commit_safehouse_storage(&sites, table, records)
                    },
                )
            })
            .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        boards.publish(self);
        self.publish_litter(litter);
        self.publish_stash_storage(&edits);
        self.finish_story_bodies(id, marker, &progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::topology::Form;
    use nec_game::population::{ZombieCount, ZombiePopulation};
    #[test]
    fn safehouse_age_switches_at_ten_and_ninety_days() {
        for (age, table) in [
            (0., "SafehouseLoot"),
            (9.999, "SafehouseLoot"),
            (10., "SafehouseLoot_Mid"),
            (89.999, "SafehouseLoot_Mid"),
            (90., "SafehouseLoot_Late"),
        ] {
            assert_eq!(loot_room(age), table);
        }
    }

    #[test]
    fn safehouse_returns_with_same_barricades_inventory_and_population() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let at = (8021, 10158, 0);
        let id = world.building_id_at(at.0, at.1, 0).unwrap();
        let bounds = world.building_bounds(id).unwrap();
        let rooms = world.building_rooms(id);
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 52649515));
        let init = |g: &mut Game| {
            g.set_world(world.clone());
            g.set_outfits(data.outfit_items.clone(), data.population.table.clone());
            g.live_population = std::sync::Arc::new(data.population.clone());
            g.set_zombie_seed(52649515);
            g.sandbox.survivor_house_chance = 7;
            g.sandbox.maximum_looted = 0;
            g.sandbox.zombies = ZombiePopulation::Stock {
                selection: ZombieCount::Normal,
                multiplier: 0.,
            };
            g.positions.insert(1, (8001., 10158., 0.));
            g.load_topology(None).unwrap();
        };
        init(&mut game);
        assert_eq!(
            game.house_roll(id).0,
            crate::game::special_buildings::Story::Safehouse
        );
        for name in ["empty", "derelict"] {
            let mut ineligible = rooms.clone();
            let mut room = rooms[0].clone();
            room.1.name = name.into();
            ineligible.push(room);
            game.prepare_special_building(world, id, &ineligible, bounds, name)
                .unwrap();
            assert!(game.inventory.store().meta(&visit(id)).is_none());
        }
        nec_game::building_keys::lock_id(game.inventory.store_mut(), id, 52649515).unwrap();
        fail();
        assert!(game
            .prepare_special_building(world, id, &rooms, bounds, &marker)
            .is_err());
        assert!(game.inventory.store().meta(&marker).is_none());
        assert!(game.zombies.len() == 0);
        game.prepare_trashed_building(id, at).unwrap();
        assert_eq!(game.inventory.store().meta(&marker).unwrap(), [0]);
        assert_eq!(game.inventory.store().meta(&visit(id)).unwrap(), [1]);
        assert!((2..=8).contains(&game.zombies.len()));
        let snap = |g: &mut Game| {
            let mut saved = Vec::new();
            let mut boards = 0;
            let mut bodies = 0;
            for x in bounds.0 - 1..=bounds.2 + 1 {
                for y in bounds.1 - 1..=bounds.3 + 1 {
                    for z in -1..=2 {
                        bodies += g.inventory.corpses_on(x, y, z);
                        for obj in g.object_rows((x, y, z)) {
                            if let Form::Barricade { planks, .. } = &obj.form {
                                assert!(world.square(x, y, z).unwrap().room.is_none());
                                assert!((1..=3)
                                    .contains(&planks.iter().filter(|&&hp| hp == 1000).count()));
                                boards += 1;
                            }
                            saved.push(((x, y, z), obj.id, serde_json::to_vec(obj).unwrap()));
                        }
                    }
                }
            }
            assert_eq!(boards, 9);
            assert!(bodies <= 2);
            let sites = g
                .stash_storage_sites(world, id, &rooms, &["SafehouseLoot"])
                .unwrap();
            let containers = g
                .inventory
                .explore_map_storage(&sites)
                .unwrap()
                .into_iter()
                .map(|(_, items)| items[0].encode())
                .collect::<Vec<_>>();
            assert!(!containers.is_empty());
            (saved, containers, g.zombies.len(), bodies)
        };
        let expected = snap(&mut game);
        game.prepare_trashed_building(id, at).unwrap();
        assert_eq!(snap(&mut game), expected);
        let mut fresh = Game::new(game.inventory);
        init(&mut fresh);
        fresh.load_ordinary_zombies().unwrap();
        fresh.prepare_trashed_building(id, at).unwrap();
        assert_eq!(snap(&mut fresh), expected);
        let mut outfits = std::collections::BTreeSet::new();
        let mut attempts = [false; 3];
        world.with_square_reads(|| {
            for seed in 1..=256 {
                let (actors, _, pending) = fresh
                    .safehouse_occupants(world, &rooms, true, &mut Rng::new(seed))
                    .unwrap();
                assert!(actors.len() <= 8);
                for actor in actors {
                    let index = nec_game::outfit_table::unpack(actor.outfit_id).1;
                    outfits.insert(data.population.table.name_at(index as usize).unwrap());
                }
                let count = if pending.len() == 1 {
                    0
                } else {
                    let list: Vec<serde_json::Value> =
                        serde_json::from_slice(&pending[1..]).unwrap();
                    assert!(list.iter().all(|body| body["safehouse"] == true));
                    list.len()
                };
                attempts[count] = true;
            }
        });
        assert!(attempts.into_iter().all(|found| found));
        for name in [
            "Bandit",
            "Evacuee",
            "Survivalist",
            "Survivalist02",
            "Survivalist03",
            "Survivalist04",
            "Survivalist05",
        ] {
            assert!(outfits.contains(name), "{name}");
        }
        fresh.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::None,
            multiplier: 1.,
        };
        let (actors, _, pending) = fresh
            .safehouse_occupants(world, &rooms, true, &mut Rng::new(1))
            .unwrap();
        assert!(actors.is_empty());
        assert_eq!(pending, [0]);
    }
}
