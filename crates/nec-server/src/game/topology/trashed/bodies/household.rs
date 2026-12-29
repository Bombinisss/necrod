use super::*;
use nec_game::loot::Rng;

const DRINKS: [&str; 7] = [
    "Base.Whiskey",
    "Base.WhiskeyEmpty",
    "Base.Wine",
    "Base.WineEmpty",
    "Base.Wine2",
    "Base.Wine2Empty",
    "Base.WineBox",
];

impl Game {
    pub(in crate::game) fn household_body(
        &self,
        world: &nec_world::WorldMap,
        room: &nec_world::Room,
        drunk: bool,
        drops: &mut Vec<(At, String)>,
        rng: &mut Rng,
    ) -> io::Result<Option<Vec<u8>>> {
        let Some(at) = world.with_square_reads(|| self.leader_square(room, rng)) else {
            return Ok(None);
        };
        let (offset, dir) = self.story_body_pose(at, rng);
        let mut props = Vec::new();
        if drunk {
            for _ in 0..2 + rng.below(2) {
                drops.push((at, DRINKS[rng.below(7) as usize].into()));
            }
            props.push("Base.WhiskeyEmpty".into());
        } else {
            if rng.below(2) == 0 {
                for _ in 0..1 + rng.below(2) {
                    drops.push((at, "Base.Bleach".into()));
                }
                props.push("Base.Bleach".into());
            } else {
                drops.push((at, "Base.RatPoison".into()));
            }
            if rng.below(2) == 0 {
                if rng.below(2) == 0 {
                    drops.push((at, "Base.Note".into()));
                } else {
                    props.push("Base.Note".into());
                }
            }
        }
        let mut bytes = decision(&[Placement::Household {
            house_at: at,
            doorway: false,
            offset,
            angle: dir as f32 * std::f32::consts::FRAC_PI_4,
            props,
        }])?;
        bytes[0] = 0;
        Ok(Some(bytes))
    }
}

#[test]
fn household_props_and_saved_inventory() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    game.set_world(data.world.clone());
    game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
    game.live_population = std::sync::Arc::new(data.population.clone());
    let id = data.world.building_id_at(6714, 5491, 0).unwrap();
    let rooms = data.world.building_rooms(id);
    let room = &rooms
        .iter()
        .find(|(_, r)| r.name == "livingroom" || r.name == "kitchen")
        .unwrap()
        .1;
    for base in ["Base.Whiskey", "Base.Wine", "Base.Wine2"] {
        let empty = game
            .inventory
            .household_prop(&format!("{base}Empty"), 34)
            .unwrap();
        assert_eq!(
            Some(empty.registry_id()),
            game.inventory.catalog().lookup(base)
        );
        assert_eq!(
            nec_game::inventory::item_fluid(&empty, None)
                .unwrap()
                .amount(),
            0.
        );
        let full = game.inventory.household_prop(base, 35).unwrap();
        let info = game.inventory.catalog().info(full.registry_id()).unwrap();
        assert!(
            nec_game::inventory::item_fluid(&full, Some(&info.script))
                .unwrap()
                .amount()
                > 0.
        );
    }
    let mut seen = [false; 5];
    for seed in 1..128 {
        if seen == [true; 5] {
            break;
        }
        let mut drops = vec![];
        let drunk = seed % 2 == 0;
        let bytes = game
            .household_body(&data.world, room, drunk, &mut drops, &mut Rng::new(seed))
            .unwrap()
            .unwrap();
        let pending: Vec<Placement> = serde_json::from_slice(&bytes[1..]).unwrap();
        let Placement::Household {
            house_at: at,
            props,
            ..
        } = &pending[0]
        else {
            panic!()
        };
        assert!(drops.iter().all(|(site, _)| site == at));
        let branch = if drunk {
            assert_eq!(props, &["Base.WhiskeyEmpty"]);
            assert!((2..=3).contains(&drops.len()));
            0
        } else if drops[0].1 == "Base.Bleach" {
            1
        } else {
            2
        };
        seen[3] |= props.iter().any(|s| s == "Base.Note");
        seen[4] |= drops.iter().any(|(_, s)| s == "Base.Note");
        for name in drops.iter().map(|(_, n)| n).chain(props) {
            let item = game
                .inventory
                .household_prop(name, 34)
                .unwrap_or_else(|| panic!("{name}"));
            if name == "Base.Bleach" || name.ends_with("Empty") {
                assert_eq!(
                    nec_proto::fluid::FluidContainer::from_item(&item)
                        .unwrap()
                        .amount(),
                    0.
                );
            }
            if name == "Base.RatPoison" {
                let full = game.inventory.build_item(item.registry_id(), 34).unwrap();
                assert_eq!(
                    item.base_fields().unwrap().uses.unwrap(),
                    full.base_fields().unwrap().uses.unwrap() / 2
                );
            }
        }
        if seen[branch] {
            continue;
        }
        seen[branch] = true;
        let (x, y, z) = *at;
        let index = game.inventory.corpses_on(x, y, z);
        game.finish_story_bodies(id, "story-test", &bytes).unwrap();
        assert_eq!(game.inventory.store().meta("story-test"), Some(vec![0]));
        let saved = game
            .inventory
            .store()
            .get(&Key::CorpseInventory(nec_persist::CorpseSquare {
                x,
                y,
                z,
                index: index as i16,
            }))
            .unwrap();
        let items = nec_proto::item::ItemContainerData::decode(&saved).unwrap();
        for name in props {
            let expected = game.inventory.household_prop(name, 34).unwrap();
            assert!(items.items.iter().any(|i| {
                i.registry_id() == expected.registry_id()
                    && (!drunk
                        || nec_game::inventory::item_fluid(i, None)
                            .is_some_and(|f| f.amount() == 0.))
            }));
        }
    }
    assert_eq!(seen, [true; 5]);
}

impl Game {
    pub(in crate::game) fn scientist_household(
        &self,
        world: &nec_world::WorldMap,
        id: nec_world::BuildingId,
        rooms: &[(usize, nec_world::Room)],
        skeleton: bool,
        drops: &mut Vec<(At, String)>,
        rng: &mut Rng,
    ) -> io::Result<Vec<u8>> {
        use crate::game::stashes::encounters::actor_sites;
        let kids = self.child_rooms(world, id);
        let names = if skeleton {
            ["bedroom", "kitchen", "livingroom"]
        } else {
            ["kitchen", "livingroom", "bedroom"]
        };
        let Some(room) = names.iter().find_map(|name| {
            rooms
                .iter()
                .find(|(i, r)| {
                    r.name.eq_ignore_ascii_case(name) && (*name != "bedroom" || !kids.contains(i))
                })
                .map(|(_, r)| r)
        }) else {
            return Ok(vec![0]);
        };
        let mut pending = Vec::new();
        let enabled = self.sandbox.zombies.stock_options().0 != 6;
        world.with_square_reads(|| {
            let (actors, free) = actor_sites(self, world, room);
            if enabled && !actors.is_empty() {
                let at = actors[rng.below(actors.len() as u32) as usize];
                if let Some(mut member) = self.member(at, false, false, "MadScientist", rng) {
                    member.blood = 8;
                    pending.push(Placement::Member(member));
                    let random = |sites: &[At], rng: &mut Rng| {
                        sites.get(rng.below(sites.len() as u32) as usize).copied()
                    };
                    let bag = if skeleton {
                        random(&free, rng)
                    } else {
                        let choices: Vec<_> = rooms
                            .iter()
                            .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
                            .collect();
                        let other = &choices[rng.below(choices.len() as u32) as usize].1;
                        random(&actor_sites(self, world, other).1, rng)
                    };
                    if let Some(at) = bag {
                        drops.push((at, "Base.Bag_DoctorBag".into()));
                    }
                    if skeleton {
                        if let Some(at) = random(&free, rng) {
                            drops.push((at, "Base.Fleshing_Tool".into()));
                        }
                    }
                }
            }
            if enabled || skeleton {
                for _ in 0..3 + rng.below(4) {
                    let Some(at) = self.leader_square(room, rng) else {
                        break;
                    };
                    let (offset, dir) = self.story_body_pose(at, rng);
                    let angle = dir as f32 * std::f32::consts::FRAC_PI_4;
                    pending.push(Placement::SceneMarks {
                        mark_at: at,
                        count: 7 + rng.below(5),
                    });
                    pending.push(if skeleton {
                        Placement::Skeleton {
                            bones_at: at,
                            devoured: false,
                            offset,
                            angle,
                        }
                    } else {
                        Placement::RandomBody {
                            at,
                            offset,
                            angle,
                            safehouse: false,
                            room_body: true,
                        }
                    });
                }
            }
        });
        let mut bytes = decision(&pending)?;
        bytes[0] = 0;
        Ok(bytes)
    }
}
#[test]
fn scientist_scenes_keep_body_kind_actor_and_floor_marks() {
    let data =
        nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
    let world = &data.world;
    let id = world.building_id_at(6714, 5491, 0).unwrap();
    let rooms = world.building_rooms(id);
    for skeleton in [false, true] {
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
        game.set_world(world.clone());
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = std::sync::Arc::new(data.population.clone());
        let mut drops = vec![];
        let bytes = game
            .scientist_household(world, id, &rooms, skeleton, &mut drops, &mut Rng::new(204))
            .unwrap();
        let rows: Vec<Placement> = serde_json::from_slice(&bytes[1..]).unwrap();
        assert!((3..=6).contains(&(rows.len() / 2)));
        assert!(matches!(rows[0], Placement::Member(_)));
        assert_eq!(drops.len(), if skeleton { 2 } else { 1 });
        for (_, name) in &drops {
            let item = game
                .inventory
                .household_prop(name, 57)
                .unwrap_or_else(|| panic!("{name}"));
            if name == "Base.Bag_DoctorBag" {
                let bag =
                    game.inventory
                        .fill_story_bag_from(item, [6714., 5491., 0.], "Bag_BurglarBag");
                assert!(!bag.bag().unwrap().contents.items.is_empty());
            }
        }
        let start = game.next_zombie_id;
        game.finish_story_bodies(id, "scientist", &bytes).unwrap();
        assert_eq!(game.inventory.store().meta("scientist"), Some(vec![0]));
        assert_eq!(game.next_zombie_id, start + 1);
        for row in rows {
            let (x, y, z) = match row {
                Placement::Skeleton { bones_at, .. } if skeleton => bones_at,
                Placement::RandomBody { at, .. } if !skeleton => at,
                Placement::SceneMarks { count, .. } => {
                    assert!((7..=11).contains(&count));
                    continue;
                }
                Placement::Member(_) => continue,
                _ => panic!(),
            };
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
            assert_eq!(
                nec_proto::lifecycle::DeadBody::saved_human(&data)
                    .unwrap()
                    .unwrap()
                    .skeleton,
                skeleton
            );
            assert!(!game.floor_blood_splats(x / 8, y / 8).is_empty());
        }
    }
}

impl Game {
    pub(in crate::game) fn hockey_scene(
        &self,
        world: &nec_world::WorldMap,
        rooms: &[(usize, nec_world::Room)],
        rng: &mut Rng,
    ) -> io::Result<Vec<u8>> {
        let rooms: Vec<_> = rooms
            .iter()
            .map(|(_, r)| r)
            .filter(|r| r.name != "emptyoutside")
            .collect();
        if self.sandbox.zombies.stock_options().0 == 6 || rooms.is_empty() {
            return Ok(vec![0]);
        }
        let mut pending = Vec::new();
        let find = |name: &str| rooms.iter().find(|r| r.name == name);
        if let Some(room) = find("livingroom").or_else(|| find("kitchen")) {
            let sites = crate::game::stashes::encounters::actor_sites(self, world, room).0;
            if let Some(&at) = sites.get(rng.below(sites.len() as u32) as usize) {
                if let Some(mut actor) = self.member(at, false, false, "HockeyPsycho", rng) {
                    actor.hockey = true;
                    pending.push(Placement::Member(actor));
                }
            }
        }
        world.with_square_reads(|| {
            for _ in 0..10 {
                let mut room = rooms[rng.below(rooms.len() as u32) as usize];
                for _ in 0..21 {
                    if room
                        .rectangles
                        .iter()
                        .map(|&(_, _, w, h)| w * h)
                        .sum::<i32>()
                        >= 2
                    {
                        break;
                    }
                    room = rooms[rng.below(rooms.len() as u32) as usize];
                }
                let Some(at) = self.leader_square(room, rng) else {
                    continue;
                };
                let (offset, dir) = self.story_body_pose(at, rng);
                pending.push(Placement::Trails {
                    trails_at: at,
                    seed: rng.next_u64(),
                });
                pending.push(Placement::Marked {
                    marked_at: at,
                    offset,
                    angle: dir as f32 * std::f32::consts::FRAC_PI_4,
                    count: 5 + rng.below(15) as u8,
                });
            }
        });
        let mut bytes = decision(&pending)?;
        bytes[0] = 0;
        Ok(bytes)
    }

    pub(super) fn story_trails(
        &mut self,
        (x, y, z): At,
        seed: u64,
        progress: StoreWrite,
    ) -> io::Result<()> {
        // IsoZombieGiblets are transient. Sample the resulting floor marks
        // during flight instead of persisting an animation object.
        let mut rng = Rng::new(seed);
        let mut marks = vec![];
        for _ in 0..3 {
            let dir = rng.below(8);
            for _ in 0..15 {
                let speed = rng.below(2500) as f32 / 1000. - 0.5;
                let (dx, dy) = match dir {
                    0 => (0., speed),
                    2 => (speed, 0.),
                    4 => (0., -speed),
                    6 => (-speed, 0.),
                    _ => (0., 0.),
                };
                for frame in 0..6 {
                    if rng.below(12) == 0 {
                        let t = frame as f32 / 6.;
                        marks.push((
                            [x as f32 + dx * t, y as f32 + dy * t, z as f32],
                            rng.below(8) as u8,
                            None,
                        ));
                    }
                }
            }
        }
        self.commit_floor_marks(marks.into_iter(), vec![progress])
    }
}
#[test]
fn hockey_group_uses_one_actor_and_up_to_ten_pairs() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    game.set_world(world.clone());
    game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
    game.live_population = std::sync::Arc::new(data.population.clone());
    let id = world.building_id_at(6714, 5491, 0).unwrap();
    let bytes = game
        .hockey_scene(world, &world.building_rooms(id), &mut Rng::new(204))
        .unwrap();
    let rows: Vec<Placement> = serde_json::from_slice(&bytes[1..]).unwrap();
    assert!(matches!(rows[0],Placement::Member(ref m) if m.hockey));
    assert!((1..=10).contains(&(rows.len() / 2)));
    for pair in rows[1..].chunks(2) {
        assert!(
            matches!(pair,[Placement::Trails{trails_at,..},Placement::Marked{marked_at,count:5..=19,..}] if trails_at==marked_at)
        );
    }
    let start = game.inventory.next_corpse_id().unwrap();
    let actor = game.next_zombie_id + 1;
    game.finish_story_bodies(id, "hockey-test", &bytes).unwrap();
    assert_eq!(
        game.inventory.next_corpse_id().unwrap() - start,
        (rows.len() / 2) as i16
    );
    assert_eq!(game.next_zombie_id, actor);
    let (female, idx, _) =
        nec_game::outfit_table::unpack(game.zombies.packet(actor).unwrap().outfit_id);
    assert!(!female);
    assert_eq!(
        game.live_population.table.name_at(idx as usize).unwrap(),
        "HockeyPsycho"
    );
}
