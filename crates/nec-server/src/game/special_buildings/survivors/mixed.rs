//! Household scenes with several groups in one or two rooms.
use super::*;

const SNACKS: &[&str] = &[
    "Base.Crisps",
    "Base.Crisps2",
    "Base.Crisps3",
    "Base.Pop",
    "Base.Pop2",
    "Base.Pop3",
];
const STAG: &[&str] = &[
    "Base.CigaretteSingle",
    "Base.Whiskey",
    "Base.Wine",
    "Base.Wine2",
    "Base.WineBox",
    "Base.Cigar",
    "Base.Cigar",
];
const STUDENT: &[&str] = &[
    "Base.CigaretteSingle",
    "Base.Whiskey",
    "Base.Wine",
    "Base.Wine2",
    "Base.WineBox",
    "Base.CigaretteRollingPapers",
];

fn clothes(sites: &[Site], female: bool, drops: &mut Drops, rng: &mut Rng) {
    if sites.is_empty() {
        return;
    }
    let at = &[sites[rng.below(sites.len() as u32) as usize]];
    let pants: &[&str] = if female {
        &[
            "Base.Skirt_Knees",
            "Base.Skirt_Long",
            "Base.Skirt_Short",
            "Base.Skirt_Normal",
        ]
    } else {
        &[
            "Base.TrousersMesh_DenimLight",
            "Base.Trousers_DefaultTEXTURE_TINT",
            "Base.Trousers_Denim",
        ]
    };
    for pool in [
        &["Base.Shoes_Random", "Base.Shoes_TrainerTINT"][..],
        &[
            "Base.Shirt_FormalWhite",
            "Base.Shirt_FormalWhite_ShortSleeve",
            "Base.Tshirt_DefaultTEXTURE_TINT",
            "Base.Tshirt_PoloTINT",
            "Base.Tshirt_WhiteLongSleeveTINT",
            "Base.Tshirt_WhiteTINT",
        ],
        pants,
    ] {
        scatter(drops, at, pool, 1, 1, rng);
    }
}

fn guests<'a>(
    game: &'a Game,
    room: &Room,
    sites: &[Site],
    count: u32,
    actors: &mut Vec<Actor<'a>>,
    rng: &mut Rng,
) {
    if sites.is_empty() {
        return;
    }
    let pop = &game.live_population;
    for _ in 0..count {
        // VirtualZombieManager assigns the persistent ID before addZombies
        // changes the descriptor. Only a named outfit replaces that ID.
        let female = rng.below(2) == 0;
        let names = if female {
            &pop.table.female
        } else {
            &pop.table.male
        };
        let name = (0..20)
            .find_map(|_| {
                let entry = pop.outfits.pick(Some(&room.name), rng)?;
                (names.binary_search(&entry.name).is_ok()
                    && entry
                        .gender
                        .as_ref()
                        .is_none_or(|s| (s == "female") == female))
                .then_some(entry.name.as_str())
            })
            .unwrap_or("Generic01");
        actors.push((
            sites[rng.below(sites.len() as u32) as usize],
            name,
            Some(if female { 100 } else { 0 }),
        ));
    }
}

fn pair(scene: Scene, rng: &mut Rng) -> [bool; 2] {
    if scene == BedroomZed {
        let male = rng.below(7) == 0;
        let female = rng.below(7) == 0;
        if male {
            return [false; 2];
        }
        if female {
            return [true; 2];
        }
    }
    [false, true]
}

impl Game {
    pub(super) fn mixed_household(
        &self,
        scene: Scene,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        drops: &mut Drops,
        rng: &mut Rng,
    ) -> io::Result<Vec<u8>> {
        let room = |name: &str| {
            rooms
                .iter()
                .map(|(_, r)| r)
                .find(|r| r.name.eq_ignore_ascii_case(name))
        };
        let mut actors = Vec::new();
        let mut bedroom = None;
        if matches!(scene, StudentNight | BedroomZed) {
            let kids = self.child_rooms(world, id);
            bedroom = rooms
                .iter()
                .find(|(i, r)| r.name.eq_ignore_ascii_case("bedroom") && !kids.contains(i))
                .map(|(_, r)| r);
            if let Some(bed) = bedroom {
                let sites = actor_sites(self, world, bed).0;
                if !sites.is_empty() {
                    for female in pair(scene, rng) {
                        actors.push((
                            sites[rng.below(sites.len() as u32) as usize],
                            "Naked",
                            Some(if female { 100 } else { 0 }),
                        ));
                        clothes(&sites, female, drops, rng);
                    }
                }
            } else if scene == BedroomZed {
                // addZombies(null room) retries any room of area six. Its caller
                // still passes null to the clothing helper, so no drops follow.
                let choices: Vec<_> = rooms
                    .iter()
                    .map(|(_, r)| r)
                    .filter(|r| r.name != "emptyoutside")
                    .collect();
                if !choices.is_empty() {
                    for female in pair(scene, rng) {
                        let mut r = choices[0];
                        for _ in 0..22 {
                            r = choices[rng.below(choices.len() as u32) as usize];
                            if r.rectangles.iter().map(|&(_, _, w, h)| w * h).sum::<i32>() >= 6 {
                                break;
                            }
                        }
                        let sites = actor_sites(self, world, r).0;
                        if !sites.is_empty() {
                            actors.push((
                                sites[rng.below(sites.len() as u32) as usize],
                                "Naked",
                                Some(if female { 100 } else { 0 }),
                            ));
                        }
                    }
                }
            }
        }
        let main = match scene {
            BedroomZed => None,
            PokerNight => room("kitchen"),
            _ => room("livingroom").or_else(|| room("kitchen")),
        };
        if let Some(main) = main {
            let sites = actor_sites(self, world, main).0;
            if !sites.is_empty() {
                let (n, extra) = match scene {
                    PokerNight => (3 + rng.below(2), Some(("PokerDealer", 0))),
                    HenDo => (5 + rng.below(2), Some(("Naked", 0))),
                    StagDo => (
                        5 + rng.below(2),
                        Some((
                            [
                                "NakedVeil",
                                "StripperBlack",
                                "StripperNaked",
                                "StripperPink",
                            ][rng.below(4) as usize],
                            100,
                        )),
                    ),
                    StudentNight => (2 + rng.below(3), None),
                    _ => unreachable!(),
                };
                guests(self, main, &sites, n, &mut actors, rng);
                if let Some((name, female)) = extra {
                    actors.push((
                        sites[rng.below(sites.len() as u32) as usize],
                        name,
                        Some(female),
                    ));
                }
                match scene {
                    PokerNight => {
                        scatter(drops, &sites, &self.clutter.poker, 3, 6, rng);
                        scatter(drops, &sites, &["Base.Money"], 8, 12, rng);
                        scatter(drops, &sites, &["Base.CardDeck"], 1, 1, rng);
                    }
                    HenDo => {
                        scatter(drops, &sites, &self.clutter.hen_snacks, 3, 6, rng);
                        scatter(drops, &sites, &self.clutter.hen_drinks, 2, 5, rng);
                    }
                    StagDo | StudentNight if scene == StagDo || bedroom.is_some() => {
                        scatter(drops, &sites, SNACKS, 3, 6, rng);
                        scatter(
                            drops,
                            &sites,
                            if scene == StagDo { STAG } else { STUDENT },
                            2,
                            5,
                            rng,
                        );
                    }
                    _ => {}
                }
            }
        }
        if self.sandbox.zombies.stock_options().0 == 6 {
            actors.clear()
        }
        self.survivor_members(&actors, rng)
    }
}

#[cfg(test)]
#[test]
fn mixed_groups_and_room_specific_clutter() {
    let data =
        nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
    game.set_world(data.world.clone());
    game.set_spawn_buildings(&data);
    game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
    game.live_population = std::sync::Arc::new(data.population.clone());
    game.sandbox.zombies = nec_game::population::ZombiePopulation::Stock {
        selection: nec_game::population::ZombieCount::Normal,
        multiplier: 0.,
    };
    game.sandbox.maximum_rat_index = 0;
    game.sandbox.survivor_house_chance = 2;
    game.set_zombie_seed(52665000);
    game.positions.insert(1, (8280., 11652., 0.));
    game.clutter =
        crate::game::story_clutter::Clutter::load(&nec_game::find_media_dir().unwrap()).unwrap();
    let world = &data.world;
    for (x, y, scene, actors, items) in [
        (2732, 6251, BedroomZed, 2..=2, 6..=6),
        (2581, 13857, HenDo, 6..=7, 5..=11),
        (5765, 5269, StagDo, 6..=7, 5..=11),
        (4262, 5770, PokerNight, 4..=5, 12..=19),
        (3121, 14569, StudentNight, 4..=6, 5..=11),
    ] {
        let id = world.building_id_at(x, y, 0).unwrap();
        let rooms = world.building_rooms(id);
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        assert!(game.basic_house(world, id).unwrap(), "{scene:?}");
        let start = game.next_zombie_id;
        game.prepare_special_building(
            world,
            id,
            &rooms,
            world.building_bounds(id).unwrap(),
            &marker,
        )
        .unwrap();
        let end = game.next_zombie_id;
        assert!(
            actors.contains(&(end - start)),
            "{scene:?} actors {}",
            end - start
        );
        let mut guests = vec![];
        for actor in start + 1..=end {
            let p = game.zombies.packet(actor).unwrap();
            let (female, index, _) = nec_game::outfit_table::unpack(p.outfit_id);
            let name = data.population.table.name_at(index as usize).unwrap();
            guests.push((name, female));
            let expected = if scene == StudentNight && name == "Naked" {
                (3121, 14566)
            } else {
                (x, y)
            };
            assert_eq!(
                world.room_id_at(p.x as i32, p.y as i32, 0),
                world.room_id_at(expected.0, expected.1, 0),
                "{scene:?}"
            );
        }
        match scene {
            BedroomZed => assert!(guests.iter().all(|v| v.0 == "Naked")),
            StudentNight => {
                assert!(guests.contains(&("Naked", true)) && guests.contains(&("Naked", false)))
            }
            PokerNight => assert!(guests.contains(&("PokerDealer", false))),
            HenDo => assert!(guests.contains(&("Naked", false))),
            StagDo => assert!(guests.iter().any(|&(n, f)| f
                && matches!(
                    n,
                    "NakedVeil" | "StripperBlack" | "StripperNaked" | "StripperPink"
                ))),
            _ => unreachable!(),
        }
        let count = |x: i32, y: i32| {
            let mut count = 0;
            for cx in x / 8 - 2..=x / 8 + 2 {
                for cy in y / 8 - 2..=y / 8 + 2 {
                    for ((a, b, z), v) in game.inventory.floor_items_in_chunk(cx, cy) {
                        if z == 0
                            && world.room_id_at(cx * 8 + i32::from(a), cy * 8 + i32::from(b), 0)
                                == world.room_id_at(x, y, 0)
                        {
                            count += v.len();
                        }
                    }
                }
            }
            count
        };
        assert!(
            items.contains(&count(x, y)),
            "{scene:?} drops {}",
            count(x, y)
        );
        if scene == StudentNight {
            assert_eq!(count(3121, 14566), 6);
        }
    }
}
