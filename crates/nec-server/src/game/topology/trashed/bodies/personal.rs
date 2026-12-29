use super::*;
use crate::game::{special_buildings::survivors::Scene, stashes::encounters::actor_sites};
use nec_game::loot::Rng;
use nec_world::{BuildingId, Room, WorldMap};

// Static item identifiers from RandomizedBuildingBase.init.
const STOCK_PAIRS: [(&str, &str); 6] = [
    ("Base.Shotgun", "Base.ShotgunShellsBox"),
    ("Base.Pistol", "Base.Bullets9mmBox"),
    ("Base.Pistol2", "Base.Bullets45Box"),
    ("Base.Pistol3", "Base.Bullets44Box"),
    ("Base.VarmintRifle", "Base.556Box"),
    ("Base.HuntingRifle", "Base.308Box"),
];

fn props(rng: &mut Rng) -> Vec<String> {
    let mut list = vec![STOCK_PAIRS[rng.below(6) as usize].0.to_owned()];
    for _ in 0..1 + rng.below(3) {
        let (a, b) = STOCK_PAIRS[rng.below(6) as usize];
        list.extend([a.to_owned(), b.to_owned()]);
    }
    list
}

fn bathroom_prop(rng: &mut Rng) -> &'static str {
    match (rng.below(5), rng.below(100)) {
        (0, 0..=19) => "Base.VarmintRifle",
        (0, 20..=49) => "Base.Shotgun",
        (0, 50..=84) => "Base.HuntingRifle",
        (0, _) => "Base.AssaultRifle2",
        (_, 0..=19) => "Base.Revolver_Short",
        (_, 20..=39) => "Base.Pistol",
        (_, 40..=64) => "Base.Pistol2",
        (_, 65..=84) => "Base.Revolver",
        (_, 85..=94) => "Base.Revolver_Long",
        _ => "Base.Pistol3",
    }
}

impl Game {
    pub(in crate::game) fn personal_inventory(
        &mut self,
        props: &[String],
        rng: &mut Rng,
    ) -> Option<Vec<nec_proto::item::ItemRecord>> {
        let (first, extras) = props.split_first()?;
        let mut items = Vec::with_capacity(props.len());
        // Keep the saved placement format (item, box) while matching the
        // container insertion order of addRandomRangedWeapon (box, item).
        if extras.len() % 2 != 0 {
            return None;
        }
        for (name, boxed) in std::iter::once((first, None))
            .chain(extras.chunks_exact(2).map(|p| (&p[0], Some(&p[1]))))
        {
            let uid = self.inventory.allocate_container_id();
            let item = self.inventory.household_prop(name, uid)?;
            let script = &self.inventory.catalog().info(item.registry_id())?.script;
            let mut state = item.weapon()?;
            state.contains_clip = script.weapon.magazine_type.is_some();
            let max = script.max_ammo?;
            let low = (max - 8).max(0);
            let count = low + rng.below((max - 2 - low).max(0) as u32) as i32;
            let mut item = item.with_weapon(&state)?.with_current_ammo_count(count)?;
            if let Some(boxed) = boxed {
                let box_id = self.inventory.allocate_container_id();
                items.push(self.inventory.household_prop(boxed, box_id)?);
                item = self.inventory.story_upgrades(item, rng.next_u64());
            }
            items.push(item);
        }
        Some(items)
    }

    // RDSGunmanInBathroom updates the container before assigning the hand
    // item. That assignment appends it to the persistent inventory.
    pub(in crate::game) fn bathroom_inventory(
        &mut self,
        name: &str,
        rng: &mut Rng,
    ) -> Option<Vec<nec_proto::item::ItemRecord>> {
        let uid = self.inventory.allocate_container_id();
        let item = self.inventory.household_prop(name, uid)?;
        let catalog = self.inventory.catalog();
        let script = &catalog.info(item.registry_id())?.script;
        let capacity = script.max_ammo?;
        let boxed = catalog.lookup(script.weapon.ammo_box.as_deref()?)?;
        let magazine = catalog.magazine_registry(script);
        let mut state = item.weapon()?;
        state.contains_clip = magazine.is_some();
        state.round_chambered = !matches!(
            name,
            "Base.Shotgun" | "Base.HuntingRifle" | "Base.VarmintRifle"
        ) && !name.starts_with("Base.Revolver");
        // HandWeapon.save does not persist the transient spent-round flag.
        state.blood_level = 0.5 + rng.below(1 << 23) as f32 / (1 << 24) as f32;
        let item = item
            .with_weapon(&state)?
            .with_current_ammo_count(capacity - 1 - i32::from(state.round_chambered))?;
        let mut items = Vec::new();
        if rng.below(100) >= 60 {
            let uid = self.inventory.allocate_container_id();
            items.push(self.inventory.build_item(boxed, uid)?);
        }
        if rng.below(100) >= 60 {
            if let Some(reg) = magazine {
                let max = self.inventory.catalog().info(reg)?.script.max_ammo?;
                for _ in 0..=rng.below(3) {
                    let uid = self.inventory.allocate_container_id();
                    items.push(
                        self.inventory
                            .build_item(reg, uid)?
                            .with_current_ammo_count(max)?,
                    );
                }
            } else {
                let uid = self.inventory.allocate_container_id();
                items.push(self.inventory.build_item(boxed, uid)?);
            }
        }
        items.push(item);
        Some(items)
    }

    pub(in crate::game) fn personal_scene(
        &self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        scene: Scene,
        drops: &mut Vec<(At, String)>,
        rng: &mut Rng,
    ) -> io::Result<Vec<u8>> {
        if self.sandbox.zombies.stock_options().0 == 6 {
            return Ok(vec![0]);
        }
        let mut rows = vec![];
        let find = |name: &str| rooms.iter().find(|(_, r)| r.name == name).map(|p| &p.1);
        let human = scene == Scene::SuicidePact;
        let bathroom = scene == Scene::GunmanInBathroom;
        let room = if bathroom {
            find("bathroom")
        } else {
            find("livingroom").or_else(|| find("kitchen"))
        };
        for n in 0..if human { 2 } else { 1 } {
            let mut props = vec![];
            let at = if scene == Scene::Gunslinger {
                // BuildingDef chooses one free square, then the Java guard
                // accepts an absent room or a child room. Do not retry.
                let kids = self.child_rooms(world, id);
                let sites: Vec<_> = rooms
                    .iter()
                    .filter(|(_, r)| r.name != "emptyoutside")
                    .flat_map(|(_, r)| actor_sites(self, world, r).1)
                    .collect();
                let Some(&at) = sites.get(rng.below(sites.len() as u32) as usize) else {
                    break;
                };
                if world
                    .room_id_at(at.0, at.1, at.2)
                    .is_some_and(|(_, idx)| !kids.contains(&idx))
                {
                    break;
                }
                props = self::props(rng);
                at
            } else {
                let Some(at) = room.and_then(|r| self.leader_square(r, rng)) else {
                    break;
                };
                if bathroom {
                    props.push(bathroom_prop(rng).into());
                } else if n == 0 {
                    props.push("Base.Pistol".into());
                } else if rng.below(2) == 0 {
                    if rng.below(2) == 0 {
                        drops.push((at, "Base.Note".into()));
                    } else {
                        props.push("Base.Note".into());
                    }
                }
                at
            };
            let (offset, dir) = self.story_body_pose(at, rng);
            rows.push(Placement::Personal {
                personal_at: at,
                offset,
                angle: dir as f32 * std::f32::consts::FRAC_PI_4,
                human,
                bathroom,
                props,
            });
            if human {
                rows.push(Placement::SceneMarks {
                    mark_at: at,
                    count: 4,
                });
            }
        }
        rows.reverse();
        let mut bytes = decision(&rows)?;
        bytes[0] = 0;
        Ok(bytes)
    }
}
#[test]
fn personal_props_retain_the_box_order_and_unique_nested_ids() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    let mut rng = Rng::new(72);
    for (name, boxed) in STOCK_PAIRS {
        let mut lengths = HashSet::new();
        for n in 1..=64 {
            let count = 1 + n % 3;
            let mut list = vec![name.to_owned()];
            for _ in 0..count {
                list.extend([name.to_owned(), boxed.to_owned()]);
            }
            let rows = game.personal_inventory(&list, &mut rng).unwrap();
            let catalog = game.inventory.catalog();
            let mut ids = HashSet::new();
            assert_eq!(rows.len(), 1 + 2 * count);
            for (i, item) in rows.iter().enumerate() {
                assert!(ids.insert(item.id()));
                let info = catalog.info(item.registry_id()).unwrap();
                if i % 2 == 1 {
                    assert_eq!(info.full_type, boxed);
                    continue;
                }
                assert_eq!(info.full_type, name);
                let state = item.weapon().unwrap();
                let max = info.script.max_ammo.unwrap();
                assert!(((max - 8).max(0)..max - 2).contains(&item.current_ammo_count().unwrap()));
                assert_eq!(
                    state.contains_clip,
                    info.script.weapon.magazine_type.is_some()
                );
                assert_eq!(state.attachments.is_empty(), i == 0);
                if i != 0 {
                    lengths.insert(state.attachments.len());
                }
                let mut slots = HashSet::new();
                for part in state.attachments {
                    assert!(ids.insert(part.id()));
                    assert!(slots.insert(catalog.part_script(&part).unwrap().slot.clone()));
                }
            }
        }
        assert!(
            lengths.contains(&1) && lengths.len() > 1,
            "{name} {lengths:?}"
        );
    }
}

#[test]
fn bathroom_instance_data_and_independent_secondary_rolls() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    let mut rng = Rng::new(499);
    let types: HashSet<_> = (0..1024).map(|_| bathroom_prop(&mut rng)).collect();
    assert_eq!(types.len(), 10);
    for name in types {
        let mut outcomes = HashSet::new();
        for _ in 0..256 {
            let mut rows = game.bathroom_inventory(name, &mut rng).expect(name);
            let unique: HashSet<_> = rows.iter().map(|r| r.id()).collect();
            assert_eq!(unique.len(), rows.len());
            let main = rows.pop().unwrap();
            let catalog = game.inventory.catalog();
            let def = &catalog.info(main.registry_id()).unwrap().script;
            let magazine = catalog.magazine_registry(def);
            let state = main.weapon().unwrap();
            assert_eq!(state.contains_clip, magazine.is_some());
            assert_eq!(state.round_chambered, magazine.is_some());
            assert!((0.5..1.).contains(&state.blood_level));
            assert_eq!(
                main.current_ammo_count(),
                Some(def.max_ammo.unwrap() - if magazine.is_some() { 2 } else { 1 })
            );
            let mut boxes = 0;
            let mut clips = 0;
            for it in rows {
                if Some(it.registry_id()) == magazine {
                    clips += 1;
                    let cap = catalog
                        .info(it.registry_id())
                        .unwrap()
                        .script
                        .max_ammo
                        .unwrap();
                    assert_eq!(it.current_ammo_count(), Some(cap));
                } else {
                    boxes += 1;
                    assert_eq!(
                        Some(it.registry_id()),
                        catalog.lookup(def.weapon.ammo_box.as_deref().unwrap())
                    );
                }
            }
            outcomes.insert((boxes, clips));
        }
        let expected = if name.starts_with("Base.Pistol") || name == "Base.AssaultRifle2" {
            (0..=1).flat_map(|b| (0..=3).map(move |c| (b, c))).collect()
        } else {
            HashSet::from([(0, 0), (1, 0), (2, 0)])
        };
        assert_eq!(outcomes, expected, "{name}");
    }
}

#[test]
fn paired_humans_bathroom_and_conditional_house_props() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    let world = &data.world;
    game.set_world(world.clone());
    game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
    game.live_population = std::sync::Arc::new(data.population.clone());
    let mut rng = Rng::new(322);
    let mut types = HashSet::new();
    for _ in 0..1024 {
        types.insert(bathroom_prop(&mut rng));
        let list = props(&mut rng);
        assert!(matches!(list.len(), 3 | 5 | 7));
        for n in list {
            assert!(game.inventory.catalog().lookup(&n).is_some(), "{n}");
        }
    }
    assert_eq!(types.len(), 10);
    for name in types {
        assert!(game.inventory.household_prop(name, 1).is_some(), "{name}");
    }
    game.positions.insert(1, (8244., 11557., 0.));
    let owner = world.building_id_at(8234, 11547, 1).unwrap();
    let house = world.building_rooms(owner);
    let kids = game.child_rooms(world, owner);
    let mut cases = [false; 2];
    world.with_square_reads(|| {
        for seed in 1..128 {
            let bytes = game
                .personal_scene(
                    world,
                    owner,
                    &house,
                    Scene::Gunslinger,
                    &mut vec![],
                    &mut Rng::new(seed),
                )
                .unwrap();
            if bytes.len() == 1 {
                cases[0] = true;
            } else {
                let rows: Vec<Placement> = serde_json::from_slice(&bytes[1..]).unwrap();
                let Placement::Personal {
                    personal_at: (x, y, z),
                    ..
                } = rows[0]
                else {
                    panic!()
                };
                assert!(kids.contains(&world.room_id_at(x, y, z).unwrap().1));
                cases[1] = true;
            }
            if cases == [true; 2] {
                break;
            }
        }
    });
    assert_eq!(cases, [true; 2]);
    let id = world.building_id_at(6714, 5491, 0).unwrap();
    let rooms = world.building_rooms(id);
    for scene in [Scene::SuicidePact, Scene::GunmanInBathroom] {
        let mut drops = vec![];
        let bytes = game
            .personal_scene(world, id, &rooms, scene, &mut drops, &mut rng)
            .unwrap();
        let rows: Vec<Placement> = serde_json::from_slice(&bytes[1..]).unwrap();
        let start = game.inventory.next_corpse_id().unwrap();
        game.finish_story_bodies(id, "personal-test", &bytes)
            .unwrap();
        assert_eq!(
            game.inventory.next_corpse_id().unwrap() - start,
            if scene == Scene::SuicidePact { 2 } else { 1 }
        );
        for row in rows {
            if let Placement::Personal {
                personal_at: (x, y, z),
                human,
                ..
            } = row
            {
                let saved = game
                    .inventory
                    .store()
                    .get(&Key::CorpseAppearance(nec_persist::CorpseSquare {
                        x,
                        y,
                        z,
                        index: 0,
                    }))
                    .unwrap();
                let body = nec_proto::lifecycle::DeadBody::saved_human(&saved)
                    .unwrap()
                    .unwrap();
                assert_eq!(body.was_zombie, !human);
                if human {
                    assert!(!body.fake_dead);
                    assert!(body
                        .visual
                        .windows(b"ZedDmg_HEAD_Bullet".len())
                        .any(|s| s == b"ZedDmg_HEAD_Bullet"));
                } else {
                    assert_eq!(
                        world.square(x, y, z).unwrap().room.as_deref(),
                        Some("bathroom")
                    );
                }
            }
        }
    }
}
