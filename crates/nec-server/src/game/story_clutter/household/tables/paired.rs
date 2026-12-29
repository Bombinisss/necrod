//! Paired RBTS scenes. The second surface can be in a different chunk.
use super::{Placement, Scene};
use nec_game::loot::Rng;
use nec_world::{ChunkSquare, TileTable, WorldMap};

fn same_grid(tiles: &TileTable, id: i32, other: i32, dx: i32, dy: i32) -> bool {
    let Some(a) = tiles.moveable_by_id(id).filter(|m| m.grid.is_some()) else {
        return false;
    };
    let Some(b) = tiles.moveable_by_id(other).filter(|m| m.grid.is_some()) else {
        return false;
    };
    let position = |m: &nec_world::MoveableTile| -> Option<(i32, i32)> {
        let mut parts = m.get("SpriteGridPos")?.split(',');
        Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
    };
    ["GroupName", "CustomName", "Facing"]
        .iter()
        .all(|key| a.get(key) == b.get(key))
        && tiles.name_of(id).map(|p| p.0) == tiles.name_of(other).map(|p| p.0)
        && position(a).is_some_and(|(x, y)| position(b) == Some((x + dx, y + dy)))
}

pub(super) fn neighbor(
    world: &WorldMap,
    sq: &ChunkSquare,
    x: i32,
    y: i32,
    id: i32,
) -> Option<((i32, i32), f32)> {
    let tiles = world.tiles();
    let mut candidates = Vec::new();
    let mut grid = false;
    for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
        let Some(next) = world.square(x + dx, y + dy, sq.z) else {
            continue;
        };
        let edge = if dx + dy > 0 { &next } else { sq };
        let axis = usize::from(dx != 0);
        let blocked = edge.sprites.iter().any(|&s| {
            let v = tiles.vision(s);
            v.collide[axis] || v.door[axis] || v.cuts[axis]
        });
        for &s in &next.sprites {
            let member = same_grid(tiles, id, s, dx, dy);
            grid |= member;
            if blocked || tiles.containers_of(s).is_some_and(|c| c.primary.is_some()) {
                continue;
            }
            if let Some((height, _)) = tiles.story_table(s) {
                let wall = next
                    .sprites
                    .iter()
                    .any(|&v| tiles.vision(v).cuts.contains(&true));
                candidates.push((member, wall, (x + dx, y + dy), height));
            }
        }
    }
    let (_, wall, xy, h) = candidates.into_iter().find(|c| !grid || c.0)?;
    (!wall).then_some((xy, h))
}

type Point = (f32, f32);
type Square = (i32, i32);

struct Setting {
    square: Square,
    height: f32,
    items: Vec<Placement>,
}
impl Setting {
    fn add(&mut self, name: &'static str, (u, v): Point, angle: u32) {
        self.items.push(Placement {
            square: self.square,
            drop: (name, (u, v, self.height), Some(angle)),
            cooked: false,
        });
    }
    fn random(&mut self, name: &'static str, pos: Point, rng: &mut Rng) {
        self.add(name, pos, rng.below(360));
    }
}
fn pick(names: &[&'static str], rng: &mut Rng) -> &'static str {
    names[rng.below(names.len() as u32) as usize]
}

pub(super) fn layout(
    scene: Scene,
    first: Square,
    second: Square,
    h: f32,
    h2: f32,
    rng: &mut Rng,
) -> Vec<Placement> {
    let horizontal = first.1 == second.1;
    let setting = |square| Setting {
        square,
        height: h,
        items: vec![],
    };
    let (mut a, mut b) = (setting(first), setting(second));
    if scene == Scene::Dinner {
        dinner(&mut a, &mut b, horizontal, h2, rng);
    } else {
        bowls(&mut a, &mut b, horizontal, scene == Scene::Breakfast, rng);
    }
    a.items.extend(b.items);
    a.items
}

fn bowls(a: &mut Setting, b: &mut Setting, horizontal: bool, breakfast: bool, rng: &mut Rng) {
    let settings = if horizontal {
        [
            (
                (0.6875, if breakfast { 0.7437 } else { 0.8437 }),
                (0.3359, if breakfast { 0.8765 } else { 0.9765 }),
                260,
                15,
            ),
            ((0.6719, 0.4531), (0.375, 0.2656), 75, 20),
            (
                (0.6484, if breakfast { 0.7353 } else { 0.8353 }),
                (0.8468, if breakfast { 0.7906 } else { 0.8906 }),
                260,
                15,
            ),
            ((0.5859, 0.3941), (0.7965, 0.2343), 75, 20),
        ]
    } else {
        [
            ((0.906, 0.718), (0.945, 0.336), 165, 20),
            ((0.406, 0.562), (0.265, 0.299), 0, 15),
            ((0.929, 0.726), (0.976, 0.46), 165, 20),
            ((0.382, 0.78), (0.273, 0.82), 0, 15),
        ]
    };
    for (i, (bowl, spoon, start, width)) in settings.into_iter().enumerate() {
        if i >= 2 && rng.below(100) >= [70, 50][i - 2] {
            continue;
        }
        let table = if i < 2 { &mut *a } else { &mut *b };
        let food = if breakfast {
            if rng.below(8) < 3 {
                "Base.CerealBowl"
            } else {
                "Base.Bowl"
            }
        } else {
            pick(&["Base.SoupBowl", "Base.Bowl"], rng)
        };
        table.add(food, bowl, 0);
        if rng.below(3) == 0 {
            table.add("Base.Spoon", spoon, start + rng.below(width));
        }
    }
    if breakfast {
        let extra = pick(
            &["Base.Orange", "Base.Banana", "Base.Apple", "Base.Coffee2"],
            rng,
        );
        if horizontal {
            b.random("Base.Cereal", (0.3281, 0.6406), rng);
            a.random("Base.Milk", (0.96, 0.694), rng);
            b.random(extra, (0.6328, 0.6484), rng);
        } else {
            b.random("Base.Cereal", (0.7, 0.273), rng);
            b.random("Base.Milk", (0.648, 0.539), rng);
            a.random(extra, (0.703, 0.765), rng);
        }
    } else {
        let pot = pick(&["Base.PotOfSoup", "Base.PotOfStew"], rng);
        if horizontal {
            b.add(pot, (0.289, 0.585), 0);
            b.add("Base.Spoon", (0.132, 0.835), rng.below(35));
        } else {
            b.add(pot, (0.679, 0.289), 0);
            b.add("Base.Spoon", (0.937, 0.187), 85 + rng.below(25));
        }
        if rng.below(3) == 0 {
            a.add(
                "Base.Salad",
                if horizontal {
                    (0.992, 0.726)
                } else {
                    (0.679, 0.882)
                },
                0,
            );
        }
    }
}

fn dinner(a: &mut Setting, b: &mut Setting, horizontal: bool, h2: f32, rng: &mut Rng) {
    // Main course, glass, knife, fork. Each place setting has its own orientation.
    let settings = if horizontal {
        [
            (
                (0.6875, 0.8437),
                (0.406, 0.656),
                (0.3359, 0.9765),
                (0.851, 0.96265),
            ),
            (
                (0.5519, 0.4531),
                (0.523, 0.57),
                (0.305, 0.2656),
                (0.704, 0.265),
            ),
            (
                (0.6484, 0.8353),
                (0.429, 0.632),
                (0.851, 0.96265),
                (0.234, 0.92),
            ),
            ((0.5859, 0.3941), (0.71, 0.539), (0.851, 0.3), (0.195, 0.21)),
        ]
    } else {
        [
            (
                (0.343, 0.562),
                (0.469, 0.469),
                (0.281, 0.843),
                (0.234, 0.298),
            ),
            (
                (0.867, 0.695),
                (0.648, 0.383),
                (0.945, 0.304),
                (0.945, 0.96),
            ),
            ((0.35, 0.617), (0.46, 0.476), (0.265, 0.828), (0.25, 0.34)),
            ((0.89, 0.6), (0.648, 0.638), (0.937, 0.281), (0.945, 0.835)),
        ]
    };
    for (i, (main, glass, knife, fork)) in settings.into_iter().enumerate() {
        if i >= 2 && rng.below(100) >= [70, 50][i - 2] {
            continue;
        }
        let table = if i < 2 { &mut *a } else { &mut *b };
        let (plate, width, cutlery, range) = match (horizontal, i % 2) {
            (true, 0) => (80, 25, 260, 15),
            (true, _) => (240, 45, 75, 20),
            (false, 0) => (0, 15, 0, 15),
            (false, _) => (165, 20, 165, 20),
        };
        let food = if rng.below(4) == 0 {
            "Base.TVDinner"
        } else {
            table.add("Base.Plate", main, plate + rng.below(width));
            pick(
                &[
                    "Base.Chicken",
                    "Base.PorkChop",
                    "Base.Steak",
                    "Base.Salmon",
                    "Base.Pizza",
                    "Base.MuttonChop",
                    "Base.FishFillet",
                ],
                rng,
            )
        };
        table.items.push(Placement {
            square: table.square,
            drop: (
                food,
                (main.0, main.1, table.height + 0.01),
                Some(plate + rng.below(width)),
            ),
            cooked: true,
        });
        table.add(
            pick(&["Base.GlassWine", "Base.GlassTumbler"], rng),
            glass,
            rng.below(15),
        );
        table.add(
            if rng.below(3) == 0 {
                "Base.KitchenKnife"
            } else {
                "Base.ButterKnife"
            },
            knife,
            cutlery + rng.below(range),
        );
        let height = table.height;
        if !horizontal && i >= 2 {
            table.height = h2;
        }
        table.add("Base.Fork", fork, cutlery + rng.below(range));
        table.height = height;
    }
    if rng.below(2) == 0 {
        a.random(
            pick(&["Base.Salt", "Base.Pepper"], rng),
            if horizontal {
                (0.984, 0.734)
            } else {
                (0.656, 0.718)
            },
            rng,
        );
    }
    if let Some(&sauce) =
        ["Base.Mustard", "Base.Ketchup", "Base.Marinara"].get(rng.below(5) as usize)
    {
        b.random(
            sauce,
            if horizontal {
                (0.46, 0.664)
            } else {
                (0.61, 0.328)
            },
            rng,
        );
    }
    b.random(
        pick(
            &[
                "Base.Wine",
                "Base.Wine2",
                "Base.WaterBottle",
                "Base.BeerBottle",
            ],
            rng,
        ),
        if horizontal {
            (0.228, 0.593)
        } else {
            (0.468, 0.09)
        },
        rng,
    );
    if rng.below(3) == 0 {
        let bottle = pick(
            &[
                "Base.WineEmpty",
                "Base.Wine2Empty",
                "Base.WaterBottleEmpty",
                "Base.BeerEmpty",
                "Base.BeerCan",
            ],
            rng,
        );
        if horizontal {
            a.random(bottle, (0.96, 0.6), rng);
        } else {
            b.random(bottle, (0.851, 0.15), rng);
        }
    }
}

#[test]
fn paired_layouts_use_real_neighbors_and_installed_items() {
    use Scene::*;
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 82);
    let world = &data.world;
    let mut missing = std::collections::BTreeSet::new();
    for (x, y, other) in [
        (13432, 1790, (13431, 1790)),
        (13408, 1759, (13409, 1759)),
        (13650, 2250, (13651, 2250)),
        (13410, 1934, (13410, 1935)),
        (13410, 1935, (13410, 1934)),
    ] {
        let sq = world.square(x, y, 0).unwrap();
        let id = *sq
            .sprites
            .iter()
            .find(|&&id| world.tiles().story_table(id).is_some())
            .unwrap();
        let h = world.tiles().story_table(id).unwrap().0;
        let (second, h2) = neighbor(world, &sq, x, y, id).unwrap();
        assert_eq!(other, second);
        for scene in [Breakfast, Dinner, Soup] {
            for seed in 1..=128 {
                let items = layout(scene, (x, y), other, h, h2, &mut Rng::new(seed));
                let count = |name| items.iter().filter(|p| p.drop.0 == name).count();
                assert!(items.iter().any(|p| p.square == other));
                match scene {
                    Dinner => {
                        let n = items.iter().filter(|p| p.cooked).count();
                        assert!((2..=4).contains(&n));
                        assert_eq!(n, count("Base.Fork"));
                        assert_eq!(n, count("Base.Plate") + count("Base.TVDinner"));
                    }
                    Soup => assert_eq!(count("Base.PotOfSoup") + count("Base.PotOfStew"), 1),
                    Breakfast => {
                        assert_eq!(count("Base.Cereal"), 1);
                        assert_eq!(count("Base.Milk"), 1);
                    }
                    _ => unreachable!(),
                }
                for p in items {
                    let Some(item) = super::super::story_item(&inv, p.drop.0, 1, p.cooked) else {
                        missing.insert(p.drop.0);
                        continue;
                    };
                    if inv.catalog().lookup(p.drop.0).is_none() {
                        assert_eq!(
                            nec_proto::fluid::FluidContainer::from_item(&item)
                                .unwrap()
                                .amount(),
                            0.
                        );
                    }
                    if p.cooked {
                        assert_eq!(p.drop.1 .2, h + 0.01);
                        assert!(item.food().unwrap().cooked, "{}", p.drop.0);
                    }
                }
            }
        }
    }
    assert!(missing.is_empty(), "{missing:?}");
}

#[test]
fn paired_breakfast_across_chunk_boundary_is_atomic_and_does_not_repeat() {
    use super::super::Clutter;
    use super::super::Game;
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 82));
    game.set_world(world.clone());
    game.clutter = Clutter::load(&media).unwrap();
    game.sandbox.survivor_house_chance = 2;
    let (x, y) = (13432, 1790);
    let (wx, wy) = (x / 8, y / 8);
    let chunk = world.chunk(wx - 1, wy).unwrap();
    let id = world.building_id_at(x, y, 0).unwrap();
    let marker = format!("story:table:{}:{}:{}", id.cell.0, id.cell.1, id.index);
    let seed = (1..10000)
        .find(|&seed| {
            game.set_zombie_seed(seed);
            super::building(world, id, seed).is_some_and(|(z, p)| {
                z == 0
                    && p.iter()
                        .any(|v| v.square == (x - 1, y) && v.drop.0 == "Base.Cereal")
            }) && game.house_roll(id).0 == crate::game::special_buildings::Story::Basic
        })
        .unwrap();
    game.set_zombie_seed(seed);
    assert!(game.basic_house(world, id).unwrap());
    fail();
    assert!(game.prepare_house_items(wx - 1, wy, &chunk).is_err());
    assert!(game.inventory.store().meta(&marker).is_none());
    for cx in [wx - 1, wx] {
        assert!(game.inventory.floor_items_in_chunk(cx, wy).is_empty());
    }
    game.prepare_house_items(wx - 1, wy, &chunk).unwrap();
    assert!(game.inventory.store().meta(&marker).is_some());
    let read = |game: &Game, xx: i32| {
        game.inventory
            .floor_items_in_chunk(xx / 8, wy)
            .into_iter()
            .find(|((u, v, z), _)| i32::from(*u) == xx % 8 && i32::from(*v) == y % 8 && *z == 0)
            .unwrap()
            .1
    };
    let first = read(&game, x);
    let second = read(&game, x - 1);
    assert!(first.iter().any(|v| v.offset.0 == 0.96));
    assert!(second.iter().any(|v| v.offset.0 == 0.3281));
    game.prepare_house_items(wx, wy, &world.chunk(wx, wy).unwrap())
        .unwrap();
    game.prepare_house_items(wx - 1, wy, &chunk).unwrap();
    assert_eq!(first, read(&game, x));
    assert_eq!(second, read(&game, x - 1));
}

#[test]
fn soup_is_visible_when_the_serving_square_streams_first() {
    use super::super::{Clutter, Game};
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let world = &data.world;
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    game.set_world(world.clone());
    game.clutter = Clutter::load(&media).unwrap();
    game.sandbox.survivor_house_chance = 2;
    let (x, y) = (13408, 1824);
    let (wx, wy) = (x / 8, y / 8);
    game.set_zombie_seed(52664190);
    game.prepare_house_items(wx, wy - 1, &world.chunk(wx, wy - 1).unwrap())
        .unwrap();
    let read = |game: &Game, yy: i32| {
        game.inventory
            .floor_items_in_chunk(wx, yy / 8)
            .into_iter()
            .find(|((u, v, z), _)| i32::from(*u) == x % 8 && i32::from(*v) == yy % 8 && *z == 0)
            .unwrap()
            .1
    };
    let serving = read(&game, y - 1);
    let bowls = read(&game, y);
    assert!(serving.iter().any(|v| v.offset.0 == 0.679));
    assert!(bowls.iter().any(|v| v.offset.0 == 0.906));
    game.prepare_house_items(wx, wy, &world.chunk(wx, wy).unwrap())
        .unwrap();
    assert_eq!(serving, read(&game, y - 1));
    assert_eq!(bowls, read(&game, y));
}
