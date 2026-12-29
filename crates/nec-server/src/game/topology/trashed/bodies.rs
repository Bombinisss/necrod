//! RBTrashed rolls exterior squares and one extra-free square per room.
//! Keep unfinished placements with the building decision. Each saved corpse
//! advances that list in its own inventory transaction, including its IDs.
use super::*;

use crate::game::StoryBodyKind;
mod bathroom;
mod group;
mod household;
mod personal;
mod raid;
mod rats;
mod safehouse;
mod shop;
use group::Member;

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Placement {
    Incidental(At),
    RaidLoot {
        raid_loot: u64,
    },
    Raiders {
        raid_seed: u64,
        site: Option<(i32, i32, bool)>,
        actors: Vec<At>,
        militia: bool,
    },
    Patrol {
        patrol_seed: u64,
        escape: bool,
        site: Option<(i32, i32, bool)>,
    },
    FireCrew {
        crew_seed: u64,
        vehicle_site: Option<(i32, i32, bool)>,
    },
    BurntHouse {
        burnt_seed: u64,
    },
    Trails {
        trails_at: At,
        seed: u64,
    },
    SceneMarks {
        mark_at: At,
        count: u32,
    },
    Marked {
        marked_at: At,
        offset: [f32; 2],
        angle: f32,
        count: u8,
    },
    Skeleton {
        bones_at: At,
        offset: [f32; 2],
        angle: f32,
        #[serde(default)]
        devoured: bool,
    },
    RatStorage {
        rat_room: usize,
        seed: u64,
        factor: u32,
    },
    Rat {
        rat_at: At,
        #[serde(default)]
        wander_now: bool,
        white: bool,
        female: bool,
        seed: u64,
        #[serde(default)]
        dead: bool,
    },
    BurntBody {
        burnt_at: At,
        offset: [f32; 2],
        angle: f32,
    },
    Member(Member),
    Personal {
        personal_at: At,
        offset: [f32; 2],
        angle: f32,
        human: bool,
        bathroom: bool,
        props: Vec<String>,
    },
    Household {
        house_at: At,
        #[serde(default)]
        doorway: bool,
        offset: [f32; 2],
        angle: f32,
        props: Vec<String>,
    },
    // Keep an unambiguous key. Existing untagged group members also
    // have at, offset and angle, plus their outfit and leader flag.
    RandomBody {
        #[serde(default)]
        safehouse: bool,
        #[serde(default)]
        room_body: bool,
        #[serde(rename = "shop_at")]
        at: At,
        offset: [f32; 2],
        angle: f32,
    },
}

fn decision(pending: &[Placement]) -> io::Result<Vec<u8>> {
    let mut bytes = vec![1];
    if !pending.is_empty() {
        serde_json::to_writer(&mut bytes, pending)?;
    }
    Ok(bytes)
}

impl Game {
    pub(super) fn plan_story_bodies(
        &self,
        id: nec_world::BuildingId,
        rooms: &[(usize, nec_world::Room)],
        chance: u32,
        exterior: Vec<At>,
        objects: &BTreeMap<At, Vec<Object>>,
        edits: &[ItemEdit],
    ) -> io::Result<Vec<u8>> {
        let mut pending = Vec::new();
        let salt = id.index as i16
            ^ (id.cell.0 as i16).rotate_left(5)
            ^ (id.cell.1 as i16).rotate_left(10);
        let threshold = factor(0, chance);
        for at in exterior {
            if self.aperture_rng(at, 0x6c00 ^ salt).below(10000) <= threshold
                && self.generator_consumer_exterior(at)
                && self.corpse_area_clear(at)
            {
                pending.push(Placement::Incidental(at));
            }
        }
        let drops: HashSet<_> = edits
            .iter()
            .filter_map(|edit| match &edit.container {
                ContainerId::Floor { x, y, z, .. } if edit.insert.is_some() => {
                    Some((*x, *y, i32::from(*z)))
                }
                _ => None,
            })
            .collect();
        // This roll is separate from the room's container pass, including
        // child rooms. Pick first, then test the NW area, without rerolling.
        for (index, room) in rooms {
            if room.name.eq_ignore_ascii_case("emptyoutside") {
                continue;
            }
            let Some(&(x, y, _, _)) = room.rectangles.first() else {
                continue;
            };
            let z = room.level;
            let mut rng = self.aperture_rng((x, y, z), 0x6d00 ^ salt ^ *index as i16);
            if rng.below(1000) > threshold {
                continue;
            }
            let choices = self.extra_free_tiles(room, objects, &drops);
            if let Some(&at) = choices.get(rng.below(choices.len() as u32) as usize) {
                if self.corpse_area_clear(at) {
                    pending.push(Placement::Incidental(at));
                }
            }
        }
        self.plan_group(id, rooms, objects, &drops, &mut pending);
        decision(&pending)
    }

    fn extra_free_tiles(
        &self,
        room: &nec_world::Room,
        objects: &BTreeMap<At, Vec<Object>>,
        drops: &HashSet<At>,
    ) -> Vec<At> {
        let world = self.map.as_ref().unwrap();
        let tiles = world.tiles();
        let z = room.level;
        let mut choices = Vec::new();
        for &(a, b, w, h) in &room.rectangles {
            for x in a..a + w {
                for y in b..b + h {
                    let at = (x, y, z);
                    let Some(site) = world.square(x, y, z) else {
                        continue;
                    };
                    if site.sprites.len() != 1
                        || !tiles.supports_standing(&site.sprites)
                        || tiles.is_stair(site.sprites[0])
                        || tiles.blocks_foot_traffic(site.sprites[0])
                        || self.services.has_safehouse_at(x, y)
                        || drops.contains(&at)
                        || objects.contains_key(&at)
                        || !self.object_rows(at).is_empty()
                        || self
                            .inventory
                            .store()
                            .get(&Key::FloorItems { x, y, z })
                            .is_some()
                    {
                        continue;
                    }
                    choices.push(at);
                }
            }
        }
        choices
    }

    // Persist the draw with the burn pass, then resolve spawn squares against
    // the committed rubble and cleared apertures. Retrying never rerolls the house.
    pub(in crate::game) fn fire_crew_decision(
        &mut self,
        world: &nec_world::WorldMap,
        id: nec_world::BuildingId,
        seed: u64,
    ) -> io::Result<Vec<u8>> {
        // A retry must not discover a road that streamed in after the house.
        let mut bytes = decision(&[Placement::FireCrew {
            crew_seed: seed,
            vehicle_site: self.fire_vehicle_site(world, id)?,
        }])?;
        bytes[0] = 0;
        Ok(bytes)
    }

    pub(in crate::game) fn burnt_body_decision(&self, seed: u64) -> io::Result<Vec<u8>> {
        if self.sandbox.zombies.stock_options().0 == 6 {
            return Ok(vec![0]);
        }
        let mut bytes = decision(&[Placement::BurntHouse { burnt_seed: seed }])?;
        bytes[0] = 0;
        Ok(bytes)
    }

    fn burnt_skeletons(&self, id: nec_world::BuildingId, seed: u64) -> io::Result<Vec<Placement>> {
        let world = self
            .map
            .as_ref()
            .ok_or_else(|| io::Error::other("missing burnt house map"))?;
        let mut rng = nec_game::loot::Rng::new(seed);
        let rooms: Vec<_> = world
            .building_rooms(id)
            .into_iter()
            .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
            .collect();
        if rooms.is_empty() {
            return Ok(Vec::new());
        }
        let mut placements = Vec::new();
        world.with_square_reads(|| {
            for _ in 0..3 + rng.below(4) {
                // BuildingDef.getRandomRoom(6,false) tries once, then up to 21 redraws.
                let mut room = &rooms[rng.below(rooms.len() as u32) as usize].1;
                for _ in 0..21 {
                    if room
                        .rectangles
                        .iter()
                        .map(|&(_, _, w, h)| w * h)
                        .sum::<i32>()
                        >= 6
                    {
                        break;
                    }
                    room = &rooms[rng.below(rooms.len() as u32) as usize].1;
                }
                let (sites, _) = crate::game::stashes::encounters::actor_sites(self, world, room);
                let Some(&at) = sites.get(rng.below(sites.len() as u32) as usize) else {
                    break;
                };
                placements.push(Placement::BurntBody {
                    burnt_at: at,
                    offset: [
                        rng.below(1000) as f32 / 1000.,
                        rng.below(1000) as f32 / 1000.,
                    ],
                    angle: rng.below(8) as f32 * std::f32::consts::FRAC_PI_4,
                });
            }
        });
        Ok(placements)
    }
    pub(in crate::game) fn patrol_decision(
        &mut self,
        world: &nec_world::WorldMap,
        id: nec_world::BuildingId,
        escape: bool,
        patrol_seed: u64,
    ) -> io::Result<Vec<u8>> {
        let site = self.fire_vehicle_site(world, id)?;
        let mut bytes = decision(&[Placement::Patrol {
            patrol_seed,
            escape,
            site,
        }])?;
        bytes[0] = 0;
        Ok(bytes)
    }

    pub(in crate::game) fn finish_story_bodies(
        &mut self,
        id: nec_world::BuildingId,
        marker: &str,
        bytes: &[u8],
    ) -> io::Result<()> {
        if bytes.len() <= 1 {
            return Ok(());
        }
        let mut pending: Vec<Placement> = serde_json::from_slice(&bytes[1..])?;
        while let Some(placement) = pending.pop() {
            // Store each eater's target with the same write that publishes
            // the body. A retry must not bind to a replacement on that tile.
            if let Placement::RandomBody { room_body: true, .. } = &placement {
                let mut adjacent = pending.iter_mut().rev();
                while let Some(Placement::Member(m)) = adjacent.next() {
                    if !m.eating { break; }
                    m.meal = self.inventory.next_corpse_id();
                }
            }
            let mut next = decision(&pending)?;
            next[0] = bytes[0];
            let progress = StoreWrite::put(Key::Meta(marker.to_owned()), next);
            let at = match placement {
                Placement::RaidLoot { raid_loot } => {
                    let world = self
                        .map
                        .clone()
                        .ok_or_else(|| io::Error::other("missing raid map"))?;
                    let rooms = world.building_rooms(id);
                    let bounds = world
                        .building_bounds(id)
                        .ok_or_else(|| io::Error::other("missing raid bounds"))?;
                    self.loot_scene(
                        &world,
                        &rooms,
                        bounds,
                        vec![progress],
                        &mut nec_game::loot::Rng::new(raid_loot),
                        true,
                    )?;
                    continue;
                }
                Placement::Raiders {
                    raid_seed,
                    site,
                    actors,
                    militia,
                } => {
                    self.place_raiders(id, raid_seed, site, actors, militia, progress)?;
                    continue;
                }
                Placement::Patrol {
                    patrol_seed,
                    escape,
                    site,
                } => {
                    let mut extra = vec![];
                    if !escape && site.is_some() && self.sandbox.zombies.stock_options().0 != 6 {
                        let map = self
                            .map
                            .as_ref()
                            .ok_or_else(|| io::Error::other("missing patrol map"))?;
                        let rooms = map.building_rooms(id);
                        let find = |name: &str| {
                            rooms
                                .iter()
                                .find(|(_, r)| r.name.eq_ignore_ascii_case(name))
                        };
                        if let Some((_, room)) = find("livingroom").or_else(|| find("kitchen")) {
                            let mut rng = nec_game::loot::Rng::new(patrol_seed ^ 0x7f31);
                            for _ in 0..2 {
                                let Some(at) = self.leader_square(room, &mut rng) else {
                                    continue;
                                };
                                let (offset, dir) = self.story_body_pose(at, &mut rng);
                                extra.push(Placement::Marked {
                                    marked_at: at,
                                    offset,
                                    angle: dir as f32 * std::f32::consts::FRAC_PI_4,
                                    count: 7 + rng.below(3) as u8,
                                });
                            }
                        }
                    }
                    // Commit the car, actors, key owner and remaining work together.
                    let start = pending.len();
                    pending.extend(extra);
                    let mut follow = decision(&pending)?;
                    follow[0] = bytes[0];
                    let with_car = StoreWrite::put(Key::Meta(marker.to_owned()), follow);
                    if !self.place_patrol(id, patrol_seed, escape, site, progress, with_car)? {
                        pending.truncate(start);
                    }
                    continue;
                }
                Placement::FireCrew {
                    crew_seed,
                    vehicle_site,
                } => {
                    self.place_fire_crew(id, crew_seed, vehicle_site, progress)?;
                    continue;
                }
                Placement::BurntHouse { burnt_seed } => {
                    let bodies = self.burnt_skeletons(id, burnt_seed)?;
                    if bodies.is_empty() {
                        self.inventory.store_mut().commit(&[progress])?;
                    } else {
                        pending.extend(bodies.into_iter().rev());
                    }
                    continue;
                }
                Placement::BurntBody {
                    burnt_at,
                    offset,
                    angle,
                } => {
                    let mut rng = self.aperture_rng(burnt_at, 0x6e60 ^ pending.len() as i16);
                    self.place_story_body(
                        burnt_at,
                        true,
                        &mut rng,
                        Some((Some(id), progress)),
                        None,
                        Some((offset, angle, StoryBodyKind::Burnt)),
                        None,
                    )
                    .map_err(io::Error::other)?;
                    continue;
                }
                Placement::Personal {
                    personal_at: at,
                    offset,
                    angle,
                    human,
                    bathroom,
                    props,
                } => {
                    let mut rng = self.aperture_rng(at, 0x6e55 ^ pending.len() as i16);
                    let kind = if human {
                        StoryBodyKind::Human
                    } else if bathroom {
                        StoryBodyKind::Bathroom((5 + rng.below(5)) as u8)
                    } else {
                        StoryBodyKind::Personal
                    };
                    self.place_story_body(
                        at,
                        false,
                        &mut rng,
                        Some((Some(id), progress)),
                        None,
                        Some((offset, angle, kind)),
                        Some(&props),
                    )
                    .map_err(io::Error::other)?;
                    continue;
                }
                Placement::Household {
                    house_at: at,
                    offset,
                    angle,
                    props,
                    doorway,
                } => {
                    let mut rng = self.aperture_rng(at, 0x6e50 ^ pending.len() as i16);
                    self.place_story_body(
                        at,
                        false,
                        &mut rng,
                        Some((Some(id), progress)),
                        None,
                        Some((
                            offset,
                            angle,
                            if doorway {
                                StoryBodyKind::Shop
                            } else {
                                StoryBodyKind::Room
                            },
                        )),
                        Some(&props),
                    )
                    .map_err(io::Error::other)?;
                    continue;
                }
                Placement::Marked {
                    marked_at: at,
                    offset,
                    angle,
                    count,
                } => {
                    let mut rng = self.aperture_rng(at, 0x6e54 ^ pending.len() as i16);
                    self.place_story_body(
                        at,
                        false,
                        &mut rng,
                        Some((Some(id), progress)),
                        None,
                        Some((offset, angle, StoryBodyKind::Marked(count))),
                        None,
                    )
                    .map_err(io::Error::other)?;
                    continue;
                }
                Placement::Trails { trails_at, seed } => {
                    self.story_trails(trails_at, seed, progress)?;
                    continue;
                }
                Placement::SceneMarks { mark_at: at, count } => {
                    let mut rng = self.aperture_rng(at, 0x6e52 ^ pending.len() as i16);
                    self.commit_floor_marks(
                        (0..count).map(|_| {
                            let x = at.0 as f32 + rng.below(1000) as f32 / 1000. - 0.5;
                            let y = at.1 as f32 + rng.below(1000) as f32 / 1000. - 0.5;
                            ([x, y, at.2 as f32], rng.below(8) as u8, None)
                        }),
                        vec![progress],
                    )?;
                    continue;
                }
                Placement::RatStorage {
                    rat_room,
                    seed,
                    factor,
                } => {
                    self.rat_storage(id, rat_room, seed, factor, progress)?;
                    continue;
                }
                Placement::Rat {
                    rat_at,
                    wander_now,
                    white,
                    female,
                    seed,
                    dead,
                } => {
                    self.place_house_rat(rat_at, white, female, seed, dead, wander_now, progress)
                        .map_err(io::Error::other)?;
                    continue;
                }
                Placement::Skeleton {
                    bones_at: at,
                    offset,
                    angle,
                    devoured,
                } => {
                    let mut rng = self.aperture_rng(at, 0x6e53 ^ pending.len() as i16);
                    self.place_story_body(
                        at,
                        true,
                        &mut rng,
                        Some((Some(id), progress)),
                        None,
                        Some((
                            offset,
                            angle,
                            if devoured {
                                StoryBodyKind::Devoured
                            } else {
                                StoryBodyKind::Skeleton
                            },
                        )),
                        None,
                    )
                    .map_err(io::Error::other)?;
                    continue;
                }
                Placement::Member(member) => {
                    self.place_group_member(id, member, progress)
                        .map_err(io::Error::other)?;
                    continue;
                }
                Placement::RandomBody {
                    at,
                    offset,
                    angle,
                    safehouse,
                    room_body,
                } => {
                    let mut rng = self.aperture_rng(at, 0x6e40 ^ pending.len() as i16);
                    self.place_story_body(
                        at,
                        false,
                        &mut rng,
                        Some((Some(id), progress)),
                        None,
                        Some((
                            offset,
                            angle,
                            if safehouse {
                                StoryBodyKind::Safehouse
                            } else if room_body {
                                StoryBodyKind::Room
                            } else {
                                StoryBodyKind::Shop
                            },
                        )),
                        None,
                    )
                    .map_err(io::Error::other)?;
                    continue;
                }
                Placement::Incidental(at) => at,
            };
            let mut rng = self.aperture_rng(at, 0x6e00 ^ pending.len() as i16);
            let skeleton =
                rng.below(15u32.saturating_sub(self.sandbox.time_since_apocalypse.into())) == 0;
            self.place_incidental_body(at, skeleton, &mut rng, Some((id, progress)))
                .map_err(io::Error::other)?;
        }
        Ok(())
    }
}

#[test]
fn resume_only_pending_bodies_and_notify_streamed_chunks() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    game.set_world(data.world.clone());
    let at = (8211, 11601, 1);
    let id = data.world.building_id_at(at.0, at.1, at.2).unwrap();
    let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
    game.positions.insert(1, (8211., 11601., 1.));
    game.animal_chunk(1, at.0 / 8, at.1 / 8);
    game.outbox.clear();
    assert!(game.corpse_area_clear(at));
    let first = StoreWrite::put(
        Key::Meta(marker.clone()),
        decision(&[Placement::Incidental(at)]).unwrap(),
    );
    game.place_incidental_body(
        (8232, 11557, 0),
        true,
        &mut nec_game::loot::Rng::new(44),
        Some((id, first)),
    )
    .unwrap();
    let saved = game
        .inventory
        .store()
        .get(&Key::CorpseAppearance(nec_persist::CorpseSquare {
            x: 8232,
            y: 11557,
            z: 0,
            index: 0,
        }))
        .unwrap();
    let body = nec_proto::lifecycle::DeadBody::saved_human(&saved)
        .unwrap()
        .unwrap();
    assert!(body.skeleton);
    assert_eq!(body.skin_texture_index, 1);
    assert_eq!(game.inventory.corpses_on(at.0, at.1, 1), 0);
    for _ in 0..2 {
        game.prepare_trashed_building(id, at).unwrap();
        assert_eq!(game.inventory.store().meta(&marker), Some(vec![1]));
        assert_eq!(game.inventory.corpses_on(at.0, at.1, 1), 1);
        assert_eq!(game.inventory.corpses_on(8232, 11557, 0), 1);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|p| p.kind == PacketType::AddCorpseToMap)
                .count(),
            1
        );
    }
}

#[test]
fn rosewood_second_route_randomizes_both_room_and_exterior_positions() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    let world = &data.world;
    game.set_world(world.clone());
    game.positions.insert(1, (7958., 11537., 0.));
    let mut counts = [0usize; 65];
    let mut kinds = [0; 3];
    // Six selected definitions in the live comparison. Isolate placement
    // eligibility from unrelated floor clutter and loot rolls.
    for (cy, index) in [(44, 32), (44, 33), (44, 34), (45, 15), (45, 17), (45, 18)] {
        let id = nec_world::BuildingId {
            cell: (31, cy),
            index,
        };
        let rooms = world.building_rooms(id);
        let room = &rooms[0].1;
        let (x, y, _, _) = room.rectangles[0];
        let (a, b, c, d) = world.building_bounds_at(x, y, room.level).unwrap();
        world.with_square_reads(|| {
            let mut exterior = Vec::new();
            for x in a - 1..=c + 1 {
                for y in b - 1..=d + 1 {
                    if world.square(x, y, 0).is_some_and(|s| s.room.is_none()) {
                        exterior.push((x, y, 0));
                    }
                }
            }
            for (i, n) in counts.iter_mut().enumerate() {
                game.set_zombie_seed(if i == 0 { 52649515 } else { i as u64 });
                let result = game
                    .plan_story_bodies(id, &rooms, 100, exterior.clone(), &BTreeMap::new(), &[])
                    .unwrap();
                if result.len() == 1 {
                    continue;
                }
                let pending: Vec<Placement> = serde_json::from_slice(&result[1..]).unwrap();
                for placement in pending {
                    let Placement::Incidental(at) = placement else {
                        continue;
                    };
                    assert!(game.corpse_area_clear(at));
                    if (at.0 - 7958).abs() > 55
                        || (at.1 - 11537).abs() > 55
                        || !(-1..=2).contains(&at.2)
                    {
                        continue;
                    }
                    *n += 1;
                    if world.room_id_at(at.0, at.1, at.2).is_none() {
                        assert_eq!(at.2, 0);
                        kinds[0] += 1;
                    } else {
                        kinds[1] += 1;
                        if at.2 > 0 {
                            kinds[2] += 1;
                        }
                    }
                }
            }
        });
    }
    println!(
        "uncluttered route: live seed {}, min {}, max {}, exterior, indoor, upstairs {kinds:?}",
        counts[0],
        counts.iter().min().unwrap(),
        counts.iter().max().unwrap()
    );
    assert!(kinds.iter().all(|n| *n > 0));
    assert!(counts.contains(&0));
    assert!(counts.iter().any(|n| *n >= 4));
}

#[test]
fn incidental_upstairs_keys_use_the_room_lock_and_stay_in_the_body() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    game.set_zombie_seed(17);
    game.set_world(data.world.clone());
    game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
    data.population.outfits = nec_game::population::Outfits::parse(
        "table.insert(ZombiesZoneDefinition.Default, {name = 'Security', chance = 100})",
    );
    game.set_sandbox(
        data.population
            .sandbox
            .clone()
            .overridden_by("KeyLootNew = 1.1,"),
    );
    game.live_population = std::sync::Arc::new(data.population.clone());
    let at = (8211, 11601, 1);
    let id = data.world.building_id_at(at.0, at.1, at.2).unwrap();
    let lock = nec_game::building_keys::lock_id(game.inventory.store_mut(), id, 17).unwrap();
    let mut keys = HashSet::new();
    let mut rng = nec_game::loot::Rng::new(73);
    for _ in 0..24 {
        let next = game.inventory.next_corpse_id().unwrap();
        let write = StoreWrite::put(Key::Meta("test:incidental".to_string()), vec![1]);
        game.place_incidental_body(at, false, &mut rng, Some((id, write)))
            .unwrap();
        let (_, items, _) = game
            .inventory
            .corpse_at(
                at.0,
                at.1,
                at.2,
                (next, nec_proto::lifecycle::DEAD_BODY_TYPE),
            )
            .unwrap();
        for item in items.items {
            let nested = item.bag().map(|b| b.contents.items).unwrap_or_default();
            for key in std::iter::once(item).chain(nested) {
                if Some(key.registry_id()) == game.inventory.catalog().lookup("Base.Key1") {
                    assert_eq!(key.key().unwrap().key_id, lock);
                    assert!(keys.insert(key.id()));
                }
            }
        }
        assert!(!game.zombie_keys.contains_key(&-1));
    }
    assert!(!keys.is_empty() && keys.len() < 24);
}

#[test]
fn burnt_skeletons_resume_from_committed_rubble_and_remain_distinct_from_incidental_bodies() {
    use nec_game::fixtures::store_with_failure_injection;
    use nec_game::population::{ZombieCount, ZombiePopulation};
    use nec_persist::SqliteStore;
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let file = std::env::temp_dir().join(format!(
        "necrod-skeletons-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let open = || {
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) =
            store_with_failure_injection(Box::new(SqliteStore::open(&file).unwrap()));
        let mut game = Game::new(data.inventory(store, 52649515));
        game.set_world(data.world.clone());
        game.set_zombie_seed(52649515);
        game.sandbox.survivor_house_chance = 7;
        game.sandbox.maximum_looted = 0;
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 0.,
        };
        game.positions.insert(1, (7936., 11458., 0.));
        game.load_topology(None).unwrap();
        game.load_fires("FireSpread=false").unwrap();
        (game, fail, data.world)
    };
    let (mut game, fail, world) = open();
    let at = (7956, 11458, 0);
    let id = world.building_id_at(at.0, at.1, at.2).unwrap();
    let bounds = world.building_bounds(id).unwrap();
    let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
    let (story, mut rng) = game.house_roll(id);
    assert_eq!(story, crate::game::special_buildings::Story::Corpses);
    let seed = rng.next_u64();
    let plan = game.burnt_body_decision(seed).unwrap();
    game.burn_building_story(
        &world,
        bounds,
        60,
        &mut rng,
        vec![StoreWrite::put(Key::Meta(marker.clone()), plan.clone())],
    )
    .unwrap();
    let expected = game.burnt_skeletons(id, seed).unwrap();
    assert!((3..=6).contains(&expected.len()));
    let read = |g: &Game| {
        let mut out = BTreeMap::new();
        for cx in bounds.0 / 8..=bounds.2 / 8 {
            for cy in bounds.1 / 8..=bounds.3 / 8 {
                for rec in g.inventory.store().corpses_in_chunk(cx, cy) {
                    let body = nec_proto::lifecycle::DeadBody::saved_human(&rec.appearance)
                        .unwrap()
                        .unwrap();
                    assert!(body.skeleton && body.was_zombie && !body.fake_dead && !body.crawling);
                    assert_eq!(body.skin_texture_index, 0);
                    assert_eq!(body.persistent_outfit_id, 0);
                    out.insert(rec.square, (rec.appearance, rec.inventory));
                }
            }
        }
        out
    };
    fail();
    assert!(game.finish_story_bodies(id, &marker, &plan).is_err());
    assert_eq!(game.inventory.store().meta(&marker).unwrap(), plan);
    assert!(read(&game).is_empty());
    drop(game);
    let (mut recovered, _, _) = open();
    recovered.prepare_trashed_building(id, at).unwrap();
    let bodies = read(&recovered);
    assert_eq!(bodies.len(), expected.len());
    assert_eq!(recovered.inventory.store().meta(&marker).unwrap(), [0]);
    drop(recovered);
    let (mut reopened, _, _) = open();
    reopened.prepare_trashed_building(id, at).unwrap();
    assert_eq!(read(&reopened), bodies);
    reopened.sandbox.zombies = ZombiePopulation::Stock {
        selection: ZombieCount::None,
        multiplier: 1.,
    };
    assert_eq!(reopened.burnt_body_decision(seed).unwrap(), [0]);
    drop(reopened);
    std::fs::remove_file(file).unwrap();
}
