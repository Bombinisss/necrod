//! RBSWATStation display records on authored furniture.
use super::*;

pub(super) struct Display {
    pub name: &'static str,
    pub position: (f32, f32, f32),
    pub rotation: [f32; 3],
}

fn shelf_item(rng: &mut Rng) -> &'static str {
    match rng.below(180) {
        0..40 => "Base.AssaultRifle",
        40..120 => "Base.JS3T_Shotgun",
        _ => "Base.MSR7T_Rifle",
    }
}

fn locker_item(rng: &mut Rng) -> &'static str {
    match rng.below(240) {
        0..20 => "Base.Bag_AmmoBox",
        20..40 => "Base.Bag_AmmoBox_45",
        40..100 => "Base.Bag_AmmoBox_308",
        100..160 => "Base.Bag_AmmoBox_9mm",
        _ => "Base.Bag_AmmoBox_ShotgunShells",
    }
}

fn uniforms(out: &mut Vec<Display>, oak: bool, vertical: bool) {
    let (a, b, z) = match (oak, vertical) {
        (true, true) => ((0.64, 0.28), (0.32, 0.28), 0.33),
        (true, false) => ((0.42, 0.68), (0.48, 0.4), 0.33),
        (false, true) => ((0.62, 0.32), (0.32, 0.38), 0.25),
        (false, false) => ((0.32, 0.64), (0.38, 0.32), 0.25),
    };
    for (name, (x, y), angle) in [
        ("Base.Vest_BulletSWAT", a, if vertical { 270. } else { 0. }),
        ("Base.Hat_SWAT", b, if vertical { 0. } else { 90. }),
    ] {
        for offset in [0., 0.36] {
            out.push(Display {
                name,
                position: if vertical {
                    (x, y + offset, z)
                } else {
                    (x + offset, y, z)
                },
                rotation: [0., 0., angle],
            });
        }
    }
}

pub(super) fn display(sq: &ChunkSquare, world: &WorldMap, rng: &mut Rng) -> Vec<Display> {
    let mut out = vec![];
    if sq.room.as_deref() != Some("policeswat") {
        return out;
    }
    let tiles = world.tiles();
    let blocked = sq.sprites.iter().any(|&s| {
        tiles
            .moveable_by_id(s)
            .and_then(|m| m.get("CustomName"))
            .is_some_and(|name| {
                ["Lamp", "Radio", "Phone"]
                    .iter()
                    .any(|&tag| name.contains(tag))
            })
    });
    for &s in &sq.sprites {
        let Some(m) = tiles.moveable_by_id(s) else {
            continue;
        };
        let facing = m.get("Facing").unwrap_or("");
        let east = facing == "E";
        let group = m.get("GroupName");
        if m.get("CustomName").is_some_and(|n| n.contains("Gun")) {
            let (x, y, rotation) = if east {
                (0.12, 0.56, [90., 90., 180.])
            } else {
                (0.56, 0.12, [270., 0., 0.])
            };
            let mut height = 0.48;
            for _ in 0..4 {
                if rng.below(100) < 20 {
                    out.push(Display {
                        name: shelf_item(rng),
                        position: (x, y, height),
                        rotation,
                    });
                    height += 0.08;
                }
            }
            continue;
        }
        if blocked {
            continue;
        }
        if group.is_some_and(|g| g.contains("Oak")) && rng.below(5) == 0 {
            uniforms(&mut out, true, facing == "S");
            continue;
        }
        if group.is_some_and(|g| g.contains("Smooth")) {
            if rng.below(5) == 0 {
                uniforms(&mut out, false, east);
                continue;
            }
            if rng.below(4) == 0 {
                let (p, q, a, b) = if east {
                    ((0.64, 0.52, 0.25), (0.32, 0.56, 0.25), 270., 0.)
                } else {
                    ((0.54, 0.72, 0.25), (0.52, 0.4, 0.25), 0., 90.)
                };
                out.push(Display {
                    name: shelf_item(rng),
                    position: p,
                    rotation: [0., 0., a],
                });
                out.push(Display {
                    name: "Base.Bag_SWAT",
                    position: q,
                    rotation: [0., 0., b],
                });
                continue;
            }
        }
        if tiles.containers_of(s).and_then(|c| c.primary.as_deref()) == Some("locker")
            && group.is_none_or(|g| g.contains("Green"))
        {
            let (mut x, mut y, angle) = match facing {
                "E" => (0.34, 0.2, 90.),
                "W" => (0.82, 0.2, 270.),
                "N" => (0.2, 0.82, 0.),
                _ => (0.2, 0.34, 180.),
            };
            for _ in 0..=rng.below(6) {
                out.push(Display {
                    name: locker_item(rng),
                    position: (x, y, 0.52),
                    rotation: [0., 0., angle],
                });
                if matches!(facing, "W" | "E") {
                    y += 0.14;
                } else {
                    x += 0.14;
                }
            }
        }
    }
    out
}

#[test]
fn station_displays_cover_the_installed_room_and_persist_once() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 82));
    game.set_world(data.world.clone());
    game.clutter = Clutter::load(&media).unwrap();
    let world = &data.world;
    let id = world.building_id_at(12984, 1381, 0).unwrap();
    let key = Pass::Station.key(id);
    let mut squares = Vec::new();
    for cy in 172..=174 {
        let chunk = world.chunk(1623, cy).unwrap();
        for sq in chunk.squares {
            if sq.room.as_deref() == Some("policeswat") {
                squares.push(sq);
            }
        }
    }
    assert_eq!(squares.len(), 108);
    let mut names = std::collections::BTreeSet::new();
    for seed in 1..=128 {
        let mut rng = Rng::new(seed);
        for sq in &squares {
            for d in display(sq, world, &mut rng) {
                assert!(
                    game.inventory.catalog().lookup(d.name).is_some(),
                    "{}",
                    d.name
                );
                names.insert(d.name);
            }
        }
    }
    assert_eq!(names.len(), 11, "{names:?}");
    // An occupied table cannot get a display even on a successful roll.
    let mut surface = squares
        .iter()
        .find(|sq| {
            (1..=128).any(|seed| {
                display(sq, world, &mut Rng::new(seed))
                    .iter()
                    .any(|item| item.name == "Base.Bag_SWAT")
            })
        })
        .unwrap()
        .clone();
    assert!((1..=128).any(|seed| !display(&surface, world, &mut Rng::new(seed)).is_empty()));
    let lamp = (0..100)
        .filter_map(|i| world.tiles().sprite_id(&format!("lighting_indoor_01_{i}")))
        .find(|&id| {
            world
                .tiles()
                .moveable_by_id(id)
                .and_then(|m| m.get("CustomName"))
                .is_some_and(|name| name.contains("Lamp"))
        })
        .unwrap();
    surface.sprites.push(lamp);
    // Stock puts a shelf on this same square. A lamp suppresses the
    // table roll, but leaves the independent shelf display intact.
    let remaining: Vec<_> = (1..=128)
        .flat_map(|seed| display(&surface, world, &mut Rng::new(seed)))
        .collect();
    assert!(!remaining.is_empty());
    assert!(remaining.iter().all(|d| d.position.2 >= 0.48));
    assert!(Pass::room("swatlocker").is_none());
    game.positions.insert(1, (12980., 1388., 0.));
    game.set_zombie_seed(52664194);
    let first = world.chunk(1623, 172).unwrap();
    let read = |game: &Game| {
        (172..=174)
            .map(|cy| game.inventory.floor_items_in_chunk(1623, cy))
            .collect::<Vec<_>>()
    };
    fail();
    assert!(game.prepare_building_items(1623, 172, &first).is_err());
    assert!(game.inventory.store().meta(&key).is_none());
    assert!(read(&game).iter().all(|v| v.is_empty()));
    game.prepare_building_items(1623, 172, &first).unwrap();
    let before = read(&game);
    let mut heights = std::collections::BTreeSet::new();
    for (i, chunk) in before.iter().enumerate() {
        for ((x, y, z), items) in chunk {
            let sq = world
                .square(
                    12984 + i32::from(*x),
                    1376 + 8 * i as i32 + i32::from(*y),
                    i32::from(*z),
                )
                .unwrap();
            assert_eq!(sq.room.as_deref(), Some("policeswat"));
            for item in items {
                heights.insert((item.offset.2 * 100.).round() as i32);
            }
        }
    }
    assert!(
        [25, 33, 48, 52, 56].iter().all(|h| heights.contains(h)),
        "{heights:?}"
    );
    assert_eq!(game.inventory.store().meta(&key), Some(vec![1]));
    for cy in 172..=174 {
        game.prepare_building_items(1623, cy, &world.chunk(1623, cy).unwrap())
            .unwrap();
    }
    assert_eq!(before, read(&game));
}
