//! RBBasic rolls once per candidate until one valid scene wins for the house.
mod paired;
use super::DropSpec;

use nec_game::loot::Rng;
use nec_world::{ChunkSquare, WorldMap};

pub(super) struct Placement {
    pub square: (i32, i32),
    pub drop: DropSpec<'static>,
    pub cooked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Scene {
    Breakfast,
    Dinner,
    Soup,
    Sewing,
    Electronics,
    Preparation,
    Butcher,
    Sandwich,
    Drink,
}

fn draw(ticket: u32) -> Scene {
    use Scene::*;
    match ticket {
        0..=9 => Breakfast,
        10..=19 => Dinner,
        20..=29 => Soup,
        30..=34 => Sewing,
        35..=39 => Electronics,
        40..=47 => Preparation,
        48..=50 => Butcher,
        51..=60 => Sandwich,
        61..=67 => Drink,
        _ => unreachable!(),
    }
}

// Decide for the whole building before streaming either half. Otherwise the
// client that first sees a chunk boundary can miss an already-sent partner.
pub(super) fn building(
    world: &WorldMap,
    id: nec_world::BuildingId,
    seed: u64,
) -> Option<(i32, Vec<Placement>)> {
    let mut sites = Vec::new();
    for (_, room) in world.building_rooms(id) {
        if !matches!(
            room.name.as_str(),
            "livingroom" | "hall" | "kitchen" | "bedroom"
        ) {
            continue;
        }
        for (x, y, w, h) in room.rectangles {
            for u in x..x + w {
                for v in y..y + h {
                    sites.push((u, v, room.level));
                }
            }
        }
    }
    sites.sort_unstable();
    sites.dedup();
    let mut rng = Rng::new(
        seed ^ 0x7461626c65
            ^ ((id.cell.0 as u64) << 32)
            ^ id.cell.1 as u64
            ^ (id.index as u64).wrapping_mul(0x9e3779b97f4a7c15),
    );
    world.with_square_reads(|| {
        for (x, y, z) in sites {
            let Some(sq) = world.square(x, y, z) else {
                continue;
            };
            if sq.sprites.len() < 2 || world.building_id_at(x, y, z) != Some(id) {
                continue;
            }
            if let Some(items) = select(world, &sq, x, y, &mut rng) {
                return Some((z, items));
            }
        }
        None
    })
}

fn select(
    world: &WorldMap,
    sq: &ChunkSquare,
    x: i32,
    y: i32,
    rng: &mut Rng,
) -> Option<Vec<Placement>> {
    use Scene::*;
    let room = sq.room.as_deref()?;
    if !matches!(room, "kitchen" | "hall" | "livingroom" | "bedroom") {
        return None;
    }
    let tiles = world.tiles();
    for &id in &sq.sprites {
        let Some((height, _)) = tiles.story_table(id) else {
            continue;
        };
        if tiles.containers_of(id).is_some_and(|c| c.primary.is_some()) || rng.below(10) != 0 {
            continue;
        }
        let scene = draw(rng.below(68));
        if room == "bedroom" && !matches!(scene, Sewing | Electronics) {
            continue;
        }
        if matches!(
            scene,
            Breakfast | Dinner | Soup | Butcher | Preparation | Sandwich
        ) && sq
            .sprites
            .iter()
            .any(|&s| tiles.vision(s).cuts.contains(&true))
        {
            continue;
        }
        if !(-1..=1).any(|dx| {
            (-1..=1).any(|dy| {
                (dx != 0 || dy != 0)
                    && world
                        .square(x + dx, y + dy, sq.z)
                        .is_some_and(|other| tiles.is_walkable_floor(&other.sprites))
            })
        }) {
            continue;
        }
        if matches!(scene, Breakfast | Dinner | Soup) {
            let Some((other, h2)) = paired::neighbor(world, sq, x, y, id) else {
                continue;
            };
            return Some(paired::layout(scene, (x, y), other, height, h2, rng));
        }
        return Some(
            layout(scene, height, rng)
                .into_iter()
                .map(|drop| Placement {
                    square: (x, y),
                    drop,
                    cooked: false,
                })
                .collect(),
        );
    }
    None
}

fn layout(scene: Scene, h: f32, rng: &mut Rng) -> Vec<DropSpec<'static>> {
    use Scene::*;
    let mut items = Vec::new();
    let mut add =
        |name: &'static str, x: f32, y: f32, angle: u32| items.push((name, (x, y, h), Some(angle)));
    let pick =
        |names: &[&'static str], rng: &mut Rng| names[rng.below(names.len() as u32) as usize];
    match scene {
        Sandwich => {
            add("Base.Bread", 0.804, 0.726, 0);
            add("Base.BreadSlices", 0.546, 0.703, 0);
            add("Base.BreadKnife", 0.648, 0.414, rng.below(30));
            add("Base.PeanutButter", 0.453, 0.484, 0);
            add(
                pick(&["Base.JamFruit", "Base.JamMarmalade"], rng),
                0.351,
                0.836,
                0,
            );
        }
        Butcher => {
            let (whole, portion) = [
                ("Base.DeadBird", "Base.Smallbirdmeat"),
                ("Base.DeadSquirrel", "Base.Smallanimalmeat"),
                ("Base.BaitFish", "Base.FishFillet"),
                ("Base.DeadRabbit", "Base.Rabbitmeat"),
            ][rng.below(4) as usize];
            add(whole, 0.453, 0.64, 1);
            add(portion, 0.835, 0.851, 0);
            add("Base.KitchenKnife", 0.742, 0.445, 0);
        }
        Preparation => {
            let meat = pick(
                &[
                    "Base.Steak",
                    "Base.MuttonChop",
                    "Base.Smallbirdmeat",
                    "Base.Chicken",
                ],
                rng,
            );
            add("Base.BakingTray", 0.695, 0.648, 1);
            add(meat, 0.531, 0.625, 0);
            add(meat, 0.836, 0.627, 0);
            add(pick(&["Base.Pepper", "Base.Salt"], rng), 0.492, 0.94, 0);
            add("Base.KitchenKnife", 0.492, 0.29, 1);
            add(
                pick(
                    &[
                        "Base.BellPepper",
                        "Base.Broccoli",
                        "Base.Carrots",
                        "Base.Tomato",
                    ],
                    rng,
                ),
                0.77,
                0.97,
                70,
            );
        }
        Electronics => {
            add(
                pick(
                    &[
                        "Base.ElectronicsMag2",
                        "Base.ElectronicsMag3",
                        "Base.ElectronicsMag5",
                        "Base.ElectronicsMag1",
                    ],
                    rng,
                ),
                0.36,
                0.789,
                0,
            );
            add("Base.ElectronicsScrap", 0.71, 0.82, 0);
            add("Base.Screwdriver", 0.36, 0.421, 0);
            add(
                pick(
                    &[
                        "Base.Torch",
                        "Base.Remote",
                        "Base.VideoGame",
                        "Base.CordlessPhone",
                        "Base.Headphones",
                        "Base.HairDryer",
                        "Base.HomeAlarm",
                        "Base.CDplayer",
                    ],
                    rng,
                ),
                0.695,
                0.43,
                0,
            );
        }
        Drink => {
            // Stock checks Next(70) < 100. All seven cups and both singles are unconditional.
            for (x, y) in [
                (0.539, 0.742),
                (0.734, 0.797),
                (0.554, 0.57),
                (0.695, 0.336),
                (0.875, 0.687),
                (0.476, 0.273),
                (0.843, 0.531),
            ] {
                add("Base.PlasticCup", x, y, rng.below(360));
            }
            if rng.below(3) == 0 {
                add(
                    pick(
                        &[
                            "Base.Crisps2",
                            "Base.Crisps3",
                            "Base.Crisps4",
                            "Base.Crisps",
                        ],
                        rng,
                    ),
                    0.87,
                    0.86,
                    rng.below(360),
                );
            }
            add("Base.CigaretteSingle", 0.406, 0.843, rng.below(360));
            add("Base.CigaretteSingle", 0.578, 0.953, rng.below(360));
        }
        Sewing if rng.below(2) == 0 => {
            let socks = ["Base.Socks_Ankle", "Base.Socks_Long"];
            add(pick(&socks, rng), 0.476, 0.767, 0);
            add(pick(&socks, rng), 0.656, 0.775, 0);
            if rng.below(3) == 0 {
                add(pick(&socks, rng), 0.437, 0.469, 0);
            }
            add("Base.SewingKit", 0.835, 0.476, 75 + rng.below(20));
            for (name, x, y) in [
                ("Base.Scissors", 0.945, 0.586),
                ("Base.Thread", 0.899, 0.914),
                ("Base.Needle", 0.945, 0.586),
            ] {
                if rng.below(2) == 0 {
                    add(name, x, y, 75 + rng.below(20));
                }
            }
        }
        Sewing => {
            add("Base.KnittingNeedles", 0.531, 0.625, 0);
            add(
                pick(
                    &[
                        "Base.Jumper_TankTopDiamondTINT",
                        "Base.Jumper_PoloNeck",
                        "Base.Jumper_VNeck",
                        "Base.Jumper_RoundNeck",
                    ],
                    rng,
                ),
                0.687,
                0.687,
                0,
            );
            add("Base.Yarn", 0.633, 0.96, 0);
            add("Base.RippedSheets", 0.875, 0.91, 1);
        }
        Breakfast | Dinner | Soup => unreachable!(),
    }
    items
}

#[test]
fn single_table_layouts_follow_the_installed_catalog_and_weighted_draw() {
    use Scene::*;
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 82);
    let mut missing = std::collections::BTreeSet::new();
    let mut counted = std::collections::HashSet::new();
    for (scene, n) in [
        (Breakfast, 10),
        (Dinner, 10),
        (Soup, 10),
        (Sewing, 5),
        (Electronics, 5),
        (Preparation, 8),
        (Butcher, 3),
        (Sandwich, 10),
        (Drink, 7),
    ] {
        assert_eq!((0..68).filter(|&t| draw(t) == scene).count(), n);
        if matches!(scene, Breakfast | Dinner | Soup) {
            continue;
        }
        for seed in 1..=256 {
            let items = layout(scene, 0.375, &mut Rng::new(seed));
            for &(name, (x, y, h), angle) in &items {
                assert!(
                    x > 0.0 && x < 1.0 && y > 0.0 && y < 1.0 && h == 0.375 && angle.unwrap() < 360
                );
                if inv.catalog().lookup(name).is_none() {
                    missing.insert(name);
                }
            }
            match scene {
                Sandwich => assert_eq!(items.len(), 5),
                Electronics => assert_eq!(
                    items[1],
                    ("Base.ElectronicsScrap", (0.71, 0.82, 0.375), Some(0))
                ),
                Preparation => {
                    assert_eq!(items.len(), 6);
                    assert_eq!(items[1].0, items[2].0);
                }
                Butcher => assert_eq!(items.len(), 3),
                Drink => assert_eq!(items.iter().filter(|v| v.0 == "Base.PlasticCup").count(), 7),
                Sewing => {
                    counted.insert(items.iter().any(|v| v.0 == "Base.SewingKit"));
                }
                _ => unreachable!(),
            }
        }
    }
    assert_eq!(counted.len(), 2);
    assert!(missing.is_empty(), "{missing:?}");
}
