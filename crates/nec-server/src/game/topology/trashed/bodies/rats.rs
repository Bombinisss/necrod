use super::*;
use crate::game::stashes::encounters::actor_sites;
use nec_game::loot::Rng;
use nec_world::{BuildingId, Room, WorldMap};

fn count(area: u32, rng: &mut Rng) -> u32 {
    let max = area.clamp(1, 21);
    let min = (max / 2).clamp(1, 9);
    min + rng.below(max - min)
}

impl Game {
    pub(in crate::game) fn devoured_household(
        &self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        drops: &mut Vec<(At, String)>,
        rng: &mut Rng,
    ) -> io::Result<Vec<u8>> {
        let kids = self.child_rooms(world, id);
        let names = ["kitchen", "livingroom", "bedroom"];
        let pick = names[rng.below(3) as usize];
        let Some(room) = std::iter::once(pick).chain(names).find_map(|name| {
            rooms
                .iter()
                .find(|(i, r)| {
                    r.name.eq_ignore_ascii_case(name) && (name != "bedroom" || !kids.contains(i))
                })
                .map(|(_, r)| r)
        }) else {
            return Ok(vec![0]);
        };
        let lab = rooms
            .iter()
            .any(|(_, r)| r.name.eq_ignore_ascii_case("laboratory"));
        let mut pending = Vec::new();
        world.with_square_reads(|| {
            let area = room
                .rectangles
                .iter()
                .map(|&(_, _, w, h)| (w * h) as u32)
                .sum();
            let free = actor_sites(self, world, room).1;
            let mut used = HashSet::new();
            for _ in 0..count(area, rng) {
                let Some(&at) = free.get(rng.below(free.len() as u32) as usize) else {
                    break;
                };
                if used.contains(&at) || !self.vermin_free(at) {
                    continue;
                }
                let white = lab && rng.below(3) != 0;
                let female = rng.below(2) == 0;
                let seed = rng.next_u64();
                let wander_now = rng.below(3) == 0;
                pending.push(Placement::Rat {
                    rat_at: at,
                    dead: false,
                    white,
                    female,
                    seed,
                    wander_now,
                });
                if !wander_now {
                    used.insert(at);
                }
            }
            for _ in 0..count(area, rng) {
                if let Some(&at) = free.get(rng.below(free.len() as u32) as usize) {
                    drops.push((at, "Base.Dung_Rat".into()));
                }
            }
            for _ in 0..1 + rng.below(3) {
                let Some(at) = self.leader_square(room, rng) else {
                    break;
                };
                let (offset, dir) = self.story_body_pose(at, rng);
                pending.push(Placement::SceneMarks {
                    mark_at: at,
                    count: 7 + rng.below(5),
                });
                pending.push(Placement::Skeleton {
                    bones_at: at,
                    offset,
                    angle: dir as f32 * std::f32::consts::FRAC_PI_4,
                    devoured: true,
                });
            }
        });
        let mut bytes = decision(&pending)?;
        bytes[0] = 0;
        Ok(bytes)
    }
}

#[test]
fn devoured_room_persists_rats_and_skeletons() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    let world = &data.world;
    game.set_world(world.clone());
    game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
    game.live_population = std::sync::Arc::new(data.population.clone());
    game.load_animals(
        Some(&media),
        "Muldraugh, KY",
        crate::game::animals::AnimalRules::default(),
    )
    .unwrap();
    let id = world.building_id_at(6714, 5491, 0).unwrap();
    let mut drops = vec![];
    let bytes = game
        .devoured_household(
            world,
            id,
            &world.building_rooms(id),
            &mut drops,
            &mut Rng::new(204),
        )
        .unwrap();
    let rows: Vec<Placement> = serde_json::from_slice(&bytes[1..]).unwrap();
    assert!(!drops.is_empty());
    assert!(drops.iter().all(|(_, n)| n == "Base.Dung_Rat"));
    let rats = rows
        .iter()
        .filter(|r| matches!(r, Placement::Rat { white: false, .. }))
        .count();
    assert!((1..=20).contains(&rats));
    let start = game.sensor_animal_positions().count();
    game.finish_story_bodies(id, "rats-test", &bytes).unwrap();
    assert_eq!(game.inventory.store().meta("rats-test"), Some(vec![0]));
    assert_eq!(game.sensor_animal_positions().count(), start + rats);
    let mut bodies = 0;
    for row in rows {
        if let Placement::Skeleton {
            bones_at: (x, y, z),
            ..
        } = row
        {
            let data = game
                .inventory
                .store()
                .get(&Key::CorpseAppearance(nec_persist::CorpseSquare {
                    x,
                    y,
                    z,
                    index: 0,
                }))
                .unwrap();
            let body = nec_proto::lifecycle::DeadBody::saved_human(&data)
                .unwrap()
                .unwrap();
            assert!(body.skeleton);
            assert_eq!(body.skin_texture_index, 2);
            bodies += 1;
        }
    }
    assert!((1..=3).contains(&bodies));
}

fn pick_free(free: &[At], rng: &mut Rng) -> Option<At> {
    free.get(rng.below(free.len() as u32) as usize).copied()
}

impl Game {
    pub(in crate::game) fn infested_household(
        &self,
        world: &WorldMap,
        rooms: &[(usize, Room)],
        king: bool,
        drops: &mut Vec<(At, String)>,
        rng: &mut Rng,
    ) -> io::Result<Vec<u8>> {
        let factor = self.sandbox.current_rat_index(self.world_age).min(90);
        let lab = rooms
            .iter()
            .any(|(_, r)| r.name.eq_ignore_ascii_case("laboratory"));
        let mut pending = Vec::new();
        let mut passes = vec![];
        if king {
            let names = ["kitchen", "livingroom", "bedroom"];
            let Some((i, room)) = std::iter::once(names[rng.below(3) as usize])
                .chain(names)
                .find_map(|name| {
                    rooms
                        .iter()
                        .find(|(_, r)| r.name.eq_ignore_ascii_case(name))
                })
            else {
                return Ok(vec![0]);
            };
            let free = actor_sites(self, world, room).1;
            let area = room
                .rectangles
                .iter()
                .map(|&(_, _, w, h)| (w * h) as u32)
                .sum();
            if let Some(at) = pick_free(&free, rng) {
                drops.push((at, "Base.RatKing".into()));
            }
            for _ in 0..count(area, rng) {
                if let Some(at) = pick_free(&free, rng).filter(|at| self.vermin_free(*at)) {
                    pending.push(Placement::Rat {
                        rat_at: at,
                        white: false,
                        female: rng.below(2) == 0,
                        seed: rng.next_u64(),
                        dead: true,
                        wander_now: false,
                    });
                }
            }
            for _ in 0..count(area, rng) {
                if let Some(at) = pick_free(&free, rng) {
                    drops.push((at, "Base.Dung_Rat".into()));
                }
            }
            passes.push((*i, room));
        }
        if factor > 0 {
            passes.extend(
                rooms
                    .iter()
                    .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
                    .map(|(i, r)| (*i, r)),
            );
            for (i, room) in passes {
                pending.push(Placement::RatStorage {
                    rat_room: i,
                    seed: rng.next_u64(),
                    factor,
                });
                let area = room
                    .rectangles
                    .iter()
                    .map(|&(_, _, w, h)| (w * h) as u32)
                    .sum::<u32>();
                let max = (area / 3).min(factor).clamp(1, 10);
                let min = (max / 2).max(1);
                let free = actor_sites(self, world, room).1;
                if rng.below(100) < factor {
                    let mut used = HashSet::new();
                    for _ in 0..min + rng.below(max - min) {
                        if let Some(at) = pick_free(&free, rng)
                            .filter(|at| !used.contains(at) && self.vermin_free(*at))
                        {
                            let white = lab && rng.below(3) != 0;
                            let female = rng.below(2) == 0;
                            let seed = rng.next_u64();
                            let wander_now = rng.below(3) == 0;
                            pending.push(Placement::Rat {
                                rat_at: at,
                                white,
                                female,
                                seed,
                                dead: false,
                                wander_now,
                            });
                            if !wander_now {
                                used.insert(at);
                            }
                        }
                    }
                }
                for _ in 0..min + rng.below(max - min) {
                    if let Some(at) = pick_free(&free, rng) {
                        drops.push((at, "Base.Dung_Rat".into()));
                    }
                }
                if rng.below(200) < factor {
                    if let Some(at) = pick_free(&free, rng).filter(|at| self.vermin_free(*at)) {
                        pending.push(Placement::Rat {
                            rat_at: at,
                            white: lab && rng.below(3) != 0,
                            female: rng.below(2) == 0,
                            seed: rng.next_u64(),
                            dead: true,
                            wander_now: false,
                        });
                    }
                }
            }
        }
        pending.reverse();
        let mut bytes = decision(&pending)?;
        bytes[0] = 0;
        Ok(bytes)
    }

    pub(super) fn rat_storage(
        &mut self,
        id: BuildingId,
        room_id: usize,
        seed: u64,
        factor: u32,
        progress: StoreWrite,
    ) -> io::Result<()> {
        let world = self
            .map
            .clone()
            .ok_or_else(|| io::Error::other("missing infestation map"))?;
        let rooms = world.building_rooms(id);
        let room = &rooms
            .iter()
            .find(|(i, _)| *i == room_id)
            .ok_or_else(|| io::Error::other("infested room no longer present"))?
            .1;
        let mut rng = Rng::new(seed);
        let mut edits = vec![];
        let mut offsets = HashMap::new();
        let mut explored = vec![];
        let mut sites = vec![];
        let mut destinations = HashMap::new();
        let mut bounds = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for &(x, y, w, h) in &room.rectangles {
            bounds = (
                bounds.0.min(x - 1),
                bounds.1.min(y - 1),
                bounds.2.max(x + w),
                bounds.3.max(y + h),
            );
        }
        let (a, b, c, d) = bounds;
        for cx in a.div_euclid(8)..=c.div_euclid(8) {
            for cy in b.div_euclid(8)..=d.div_euclid(8) {
                let Some(chunk) = world.chunk(cx, cy) else {
                    continue;
                };
                for sq in chunk.squares {
                    let (x, y, z) = (cx * 8 + i32::from(sq.x), cy * 8 + i32::from(sq.y), sq.z);
                    if !(a..=c).contains(&x) || !(b..=d).contains(&y) || !(-32..31).contains(&z) {
                        continue;
                    }
                    for (i, &sprite) in sq.sprites.iter().enumerate() {
                        if world.tiles().containers_of(sprite).is_some()
                            && self.fires.burnt_sprite((x, y, z), i).is_none()
                        {
                            sites.push((x, y, z, i as i16));
                        }
                    }
                }
            }
        }
        sites.sort_unstable();
        let last = self.last_story_cell(&rooms);
        let earlier: Vec<_> = sites
            .iter()
            .copied()
            .filter(|&(x, y, z, _)| Some(super::super::storage::cell((x, y, z))) != last)
            .collect();
        self.inventory
            .explore_map_storage(&earlier)
            .map_err(|e| io::Error::other(format!("{e:?}")))?;
        for (x, y, z, index) in sites {
            let slots = match self.inventory.object_containers(x, y, z, index) {
                Ok(s) => s,
                Err(nec_game::inventory::Reject::NoSuchContainer(_)) => continue,
                Err(e) => return Err(io::Error::other(format!("{e:?}"))),
            };
            let Some(data) = slots.into_iter().next() else {
                continue;
            };
            let container = ContainerId::ObjectContainer {
                x,
                y,
                z: z as i8,
                index,
                container_index: 0,
            };
            let mut dung = 0;
            if !matches!(data.kind.as_str(), "fridge" | "freezer") {
                explored.push(container.clone());
                for mut item in data.items {
                    if rng.below(100) >= factor {
                        continue;
                    }
                    let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
                        continue;
                    };
                    if !matches!(
                        info.script.kind.as_str(),
                        "food" | "clothing" | "alarmclockclothing"
                    ) || matches!(info.full_type.as_str(), "Base.DeadRat" | "Base.Dung_Rat")
                    {
                        continue;
                    }
                    let Some((cell, idx)) = world.room_id_at(x, y, z) else {
                        continue;
                    };
                    let choices = destinations.entry((cell, idx)).or_insert_with(|| {
                        world
                            .building_id_at(x, y, z)
                            .and_then(|owner| {
                                world
                                    .building_rooms(owner)
                                    .into_iter()
                                    .find(|(i, _)| *i == idx)
                            })
                            .map(|(_, room)| actor_sites(self, &world, &room).1)
                            .unwrap_or_default()
                    });
                    let Some(at) = pick_free(choices, &mut rng) else {
                        continue;
                    };
                    super::super::storage::distress_item(self, &mut item, &mut rng, true);
                    let uid = item.id();
                    edits.push(ItemEdit {
                        container: container.clone(),
                        remove: Some(uid),
                        insert: None,
                    });
                    let dest = if rng.below(2) == 0 {
                        offsets.insert(
                            uid,
                            (
                                0.2 + rng.below(600) as f32 / 1000.,
                                0.2 + rng.below(600) as f32 / 1000.,
                                0.,
                            ),
                        );
                        ContainerId::Floor {
                            x: at.0,
                            y: at.1,
                            z: at.2 as i8,
                            squares: vec![],
                        }
                    } else {
                        offsets.insert(uid, (0., 0., 0.));
                        container.clone()
                    };
                    edits.push(ItemEdit {
                        container: dest,
                        remove: None,
                        insert: Some(item),
                    });
                    if rng.below(2) == 0 {
                        dung += 1;
                    }
                }
            }
            if rng.below(100) < factor {
                dung += 1;
            }
            let dead = usize::from(rng.below(200) < factor);
            for name in std::iter::repeat_n("Base.Dung_Rat", dung)
                .chain(std::iter::repeat_n("Base.DeadRat", dead))
            {
                let uid = self.inventory.allocate_container_id();
                if let Some(item) = self.inventory.household_prop(name, uid) {
                    offsets.insert(uid, (0., 0., 0.));
                    edits.push(ItemEdit {
                        container: container.clone(),
                        remove: None,
                        insert: Some(item),
                    });
                }
            }
        }
        self.inventory
            .commit_debris(&explored, &edits, vec![progress], &offsets)
            .map_err(|e| io::Error::other(format!("{e:?}")))?;
        self.publish_story_edits(&edits, &offsets);
        self.publish_stash_storage(&edits);
        Ok(())
    }
}

#[test]
fn king_repeats_selected_room_and_keeps_carcasses_separate() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let id = world.building_id_at(6714, 5491, 0).unwrap();
    let rooms = world.building_rooms(id);
    for king in [false, true] {
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
        game.set_world(world.clone());
        game.load_animals(
            Some(&media),
            "Muldraugh, KY",
            crate::game::animals::AnimalRules::default(),
        )
        .unwrap();
        let mut drops = vec![];
        assert_eq!(game.sandbox.current_rat_index(0.), 1);
        game.sandbox.maximum_rat_index = 0;
        let first = game
            .infested_household(world, &rooms, king, &mut drops, &mut Rng::new(204))
            .unwrap();
        if !king {
            assert_eq!(first, vec![0]);
        }
        game.sandbox.maximum_rat_index = 50;
        game.sandbox.days_until_maximum_rat_index = 0;
        drops.clear();
        let bytes = game
            .infested_household(world, &rooms, king, &mut drops, &mut Rng::new(257))
            .unwrap();
        let rows: Vec<Placement> = serde_json::from_slice(&bytes[1..]).unwrap();
        let mut passes = vec![];
        let mut bodies = HashMap::new();
        let mut living = 0;
        for row in rows {
            match row {
                Placement::RatStorage { rat_room, .. } => passes.push(rat_room),
                Placement::Rat {
                    rat_at, dead: true, ..
                } => *bodies.entry(rat_at).or_insert(0) += 1,
                Placement::Rat { dead: false, .. } => living += 1,
                _ => panic!(),
            }
        }
        let unique = passes.iter().collect::<HashSet<_>>();
        assert_eq!(
            unique.len(),
            rooms
                .iter()
                .filter(|(_, r)| r.name != "emptyoutside")
                .count()
        );
        assert_eq!(passes.len() - unique.len(), usize::from(king));
        assert_eq!(
            drops.iter().filter(|(_, n)| n == "Base.RatKing").count(),
            usize::from(king)
        );
        assert!(drops
            .iter()
            .all(|(_, n)| game.inventory.household_prop(n, 34).is_some()));
        if king {
            assert!(!bodies.is_empty());
            for &(x, y, z) in bodies.keys() {
                for actor in [1, 2] {
                    game.positions.insert(actor, (x as f32, y as f32, z as f32));
                }
                game.animal_chunk(1, x / 8, y / 8);
            }
            game.outbox.clear();
        }
        let start = game.sensor_animal_positions().count();
        game.finish_story_bodies(id, "rats-test", &bytes).unwrap();
        assert_eq!(game.inventory.store().meta("rats-test"), Some(vec![0]));
        assert_eq!(game.sensor_animal_positions().count(), start + living);
        if king {
            let notices = game.outbox.iter()
                .filter(|m| m.kind == nec_proto::PacketType::AddCorpseToMap)
                .collect::<Vec<_>>();
            assert_eq!(notices.len(), bodies.values().sum::<usize>());
            assert!(notices.iter().all(|m| matches!(m.target, crate::game::Target::Player(1))));
        }
        for ((x, y, z), n) in bodies {
            assert_eq!(game.inventory.corpses_on(x, y, z), n);
        }
    }
}

#[test]
fn streamed_rat_shelf_refreshes_when_debris_crosses_seven() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    game.set_world(world.clone());
    game.storage_overlays =
        nec_game::tile_overlays::ContainerOverlays::load(&media, world.tiles()).unwrap();
    let at = (7445, 8320, 0);
    let (x, y, z) = at;
    let sq = world.square(x, y, z).unwrap();
    let index = sq
        .sprites
        .iter()
        .position(|&s| {
            world
                .tiles()
                .containers_of(s)
                .and_then(|v| v.primary.as_deref())
                == Some("shelves")
        })
        .unwrap();
    let shelf = ContainerId::ObjectContainer {
        x,
        y,
        z: 0,
        index: index as i16,
        container_index: 0,
    };
    let site = (x, y, z, index as i16);
    game.inventory.explore_map_storage(&[site]).unwrap();
    let mut slots = game
        .inventory
        .object_containers(x, y, z, index as i16)
        .unwrap();
    for item in slots.remove(0).items {
        game.inventory.remove_item(&shelf, item.id()).unwrap();
    }
    let paper = game.inventory.catalog().lookup("Base.SheetPaper2").unwrap();
    for uid in 4100..4106 {
        let item = game.inventory.build_item(paper, uid).unwrap();
        game.inventory.insert_item(&shelf, item).unwrap();
    }
    assert_eq!(game.inventory.primary_item_count(site), Some(6));
    game.positions.insert(1, (7442., 8324., 0.));
    game.animal_chunk(1, x / 8, y / 8);
    let id = world.building_id_at(x, y, z).unwrap();
    let (_, room) = world.room_id_at(x, y, z).unwrap();
    let full = crate::game::drying::overlay_packet(at, index, "books&misc_01_61");
    let mut crossed = false;
    for seed in 1..=16 {
        game.outbox.clear();
        game.rat_storage(
            id,
            room,
            seed,
            50,
            StoreWrite::put(Key::Meta("shelf-test".into()), vec![0]),
        )
        .unwrap();
        let count = game
            .inventory
            .primary_item_count((x, y, z, index as i16))
            .unwrap();
        let sent = game
            .outbox
            .iter()
            .filter(|m| m.kind == nec_proto::PacketType::UpdateOverlaySprite && m.payload == full)
            .count();
        assert_eq!(sent, usize::from(count >= 7 && !crossed));
        if crossed {
            return;
        }
        crossed = count >= 7;
    }
    panic!("expected a full shelf and a subsequent pass");
}

#[test]
fn infested_cupboard_keeps_ids_across_floor_moves_and_skips_cold_food() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    game.set_world(world.clone());
    let mut pair = None;
    for (x, y) in [(6714, 5491), (8794, 11601), (12134, 2979), (12263, 3269)] {
        let id = world.building_id_at(x, y, 0).unwrap();
        for (i, r) in world.building_rooms(id) {
            if r.name != "kitchen" {
                continue;
            }
            let mut slots = [None, None];
            for &(a, b, w, h) in &r.rectangles {
                for x in a..a + w {
                    for y in b..b + h {
                        let z = r.level;
                        let Some(site) = world.square(x, y, z) else {
                            continue;
                        };
                        for (n, &sprite) in site.sprites.iter().enumerate() {
                            let Some(kind) = world
                                .tiles()
                                .containers_of(sprite)
                                .and_then(|s| s.primary.as_deref())
                            else {
                                continue;
                            };
                            slots[usize::from(kind == "fridge")] = Some((x, y, z, n as i16));
                        }
                    }
                }
            }
            if let [Some(a), Some(b)] = slots {
                pair = Some((id, i, a, b));
                break;
            }
        }
        if pair.is_some() {
            break;
        }
    }
    let (id, i, warm, cold) = pair.expect("installed kitchen");
    let apple = game.inventory.catalog().lookup("Base.Apple").unwrap();
    for ((x, y, z, index), range) in [(warm, 4100..4112), (cold, 4200..4201)] {
        for uid in range {
            let item = game.inventory.build_item(apple, uid).unwrap();
            game.inventory
                .insert_item(
                    &ContainerId::ObjectContainer {
                        x,
                        y,
                        z: z as i8,
                        index,
                        container_index: 0,
                    },
                    item,
                )
                .unwrap();
        }
    }
    game.rat_storage(
        id,
        i,
        43,
        90,
        StoreWrite::put(Key::Meta("storage-test".into()), vec![0]),
    )
    .unwrap();
    let (x, y, z, n) = cold;
    let chilled = game.inventory.object_containers(x, y, z, n).unwrap();
    let kept = chilled[0].items.iter().find(|it| it.id() == 4200).unwrap();
    let baseline = game
        .inventory
        .build_item(apple, 4200)
        .unwrap()
        .food()
        .unwrap()
        .hunger_change;
    assert_eq!(kept.food().unwrap().hunger_change, baseline);
    let (x, y, z, n) = warm;
    let mut warm = game.inventory.object_containers(x, y, z, n).unwrap();
    assert!(warm[0].explored);
    let mut items = std::mem::take(&mut warm[0].items);
    let before = items.len();
    let (a, b, c, d) = world.building_bounds(id).unwrap();
    for cx in a / 8..=c / 8 {
        for cy in b / 8..=d / 8 {
            for (_, floor) in game.inventory.floor_items_in_chunk(cx, cy) {
                items.extend(floor.into_iter().map(|f| f.record));
            }
        }
    }
    assert!(items.len() > before);
    items.retain(|i| (4100..4112).contains(&i.id()));
    assert_eq!(items.len(), 12);
    assert_eq!(
        items.iter().map(|i| i.id()).collect::<HashSet<_>>().len(),
        12
    );
    assert!(items
        .iter()
        .any(|i| i.food().unwrap().hunger_change > baseline));
}
