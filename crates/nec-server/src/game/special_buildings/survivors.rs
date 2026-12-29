//! RBBasic's nested 25% roll. Weights belong to the eligible entries only.
//! The dedicated server's HashMap iteration order is not a seed contract.
mod garage;
mod mixed;
use super::*;
type Actor<'a> = (Site, &'a str, Option<u32>);
use crate::game::stashes::encounters::actor_sites;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::game) enum Scene {
    Bleach,
    Gunslinger,
    GunmanInBathroom,
    ZombieLockedBathroom,
    DeadDrunk,
    SpecificProfession,
    ZombiesEating,
    BanditRaid,
    BandPractice,
    BathroomZed,
    BedroomZed,
    FootballNight,
    HenDo,
    StagDo,
    StudentNight,
    PokerNight,
    SuicidePact,
    PrisonEscape,
    PrisonEscapeWithPolice,
    SkeletonPsycho,
    CorpsePsycho,
    PoliceAtHouse,
    HouseParty,
    TinFoilHat,
    HockeyPsycho,
    DevouredByRats,
    RPGNight,
    RatKing,
    RatInfested,
    ResourceGarage,
    Grouchos,
}
use Scene::*;

// Scene, weight, earliest day, latest day (zero means unlimited).
const POOL: [(Scene, u32, u8, u8); 31] = [
    (Bleach, 10, 60, 0),
    (Gunslinger, 5, 0, 0),
    (GunmanInBathroom, 5, 0, 0),
    (ZombieLockedBathroom, 5, 0, 0),
    (DeadDrunk, 10, 0, 0),
    (SpecificProfession, 0, 0, 0),
    (ZombiesEating, 7, 0, 60),
    (BanditRaid, 1, 30, 0),
    (BandPractice, 10, 0, 60),
    (BathroomZed, 12, 0, 0),
    (BedroomZed, 7, 0, 0),
    (FootballNight, 5, 0, 60),
    (HenDo, 2, 0, 60),
    (StagDo, 2, 0, 60),
    (StudentNight, 4, 0, 60),
    (PokerNight, 4, 0, 60),
    (SuicidePact, 7, 60, 0),
    (PrisonEscape, 3, 0, 90),
    (PrisonEscapeWithPolice, 2, 0, 90),
    (SkeletonPsycho, 1, 120, 0),
    (CorpsePsycho, 1, 120, 0),
    (PoliceAtHouse, 4, 0, 0),
    (HouseParty, 4, 0, 0),
    (TinFoilHat, 2, 0, 0),
    (HockeyPsycho, 1, 0, 0),
    (DevouredByRats, 1, 30, 0),
    (RPGNight, 1, 0, 30),
    (RatKing, 1, 0, 0),
    // Stock's dynamic override checks "Rat Infested House", not this entry's name.
    (RatInfested, 1, 0, 0),
    (ResourceGarage, 10, 0, 0),
    (Grouchos, 1, 0, 30),
];

impl Scene {
    fn unique(self) -> bool {
        matches!(
            self,
            PrisonEscape
                | PrisonEscapeWithPolice
                | SkeletonPsycho
                | CorpsePsycho
                | TinFoilHat
                | HockeyPsycho
                | DevouredByRats
                | RPGNight
                | RatKing
                | Grouchos
        )
    }
    fn rat(self) -> bool {
        matches!(self, DevouredByRats | RatKing | RatInfested)
    }
    fn key(self) -> String {
        format!("story:rds:unique:{self:?}")
    }
}

struct Context {
    day: f32,
    rats: bool,
    zombies: bool,
    rural: bool,
    king_roll: bool,
    rooms: usize,
    living: bool,
    kitchen: bool,
    bedroom: bool,
    garage: bool,
    farm: bool,
}
impl Context {
    fn allows(&self, s: Scene) -> bool {
        if !self.rats && s.rat() {
            return false;
        }
        match s {
            ZombiesEating => self.zombies,
            RatKing | BanditRaid => {
                self.rooms <= 100
                    && (self.kitchen || self.bedroom)
                    && (s != RatKing || self.king_roll)
            }
            BandPractice => self.garage,
            ResourceGarage => self.rural && (self.garage || self.farm),
            FootballNight | HenDo | StagDo | HouseParty | RPGNight | Grouchos => self.living,
            PokerNight => self.kitchen,
            _ => true,
        }
    }
    fn pool(
        &self,
        mut used: impl FnMut(Scene) -> io::Result<bool>,
    ) -> io::Result<Vec<(Scene, u32)>> {
        let mut result = Vec::new();
        for (s, w, min, max) in POOL {
            if w > 0
                && self.day >= min as f32
                && (max == 0 || self.day <= max as f32)
                && self.allows(s)
                && (!s.unique() || !used(s)?)
            {
                result.push((s, w));
            }
        }
        Ok(result)
    }
}

fn pick(pool: &[(Scene, u32)], mut ticket: u32) -> Option<Scene> {
    for &(scene, weight) in pool {
        if ticket < weight {
            return Some(scene);
        }
        ticket -= weight;
    }
    None
}

type Site = (i32, i32, i32);
type Drops = Vec<(Site, String)>;

fn scatter<T: AsRef<str>>(
    items: &mut Drops,
    sites: &[Site],
    pool: &[T],
    min: u32,
    max: u32,
    rng: &mut Rng,
) {
    if sites.is_empty() || pool.is_empty() {
        return;
    }
    let count = if min == max {
        min
    } else {
        min + rng.below(max - min + 1)
    };
    for _ in 0..count {
        let at = sites[rng.below(sites.len() as u32) as usize];
        let name = pool[rng.below(pool.len() as u32) as usize].as_ref();
        items.push((at, name.to_owned()));
    }
}

impl Scene {
    fn drops(
        self,
        clutter: &crate::game::story_clutter::Clutter,
        sites: &[Site],
        items: &mut Drops,
        rng: &mut Rng,
    ) {
        match self {
            BandPractice if !sites.is_empty() => {
                let one = &[sites[rng.below(sites.len() as u32) as usize]];
                let count = 1 + u32::from(rng.below(4) == 0) + u32::from(rng.below(4) == 0);
                scatter(
                    items,
                    one,
                    &[
                        "Base.GuitarAcoustic",
                        "Base.GuitarElectric",
                        "Base.GuitarElectric",
                        "Base.GuitarElectric",
                        "Base.GuitarElectricBass",
                        "Base.GuitarElectricBass",
                        "Base.GuitarElectricBass",
                        "Base.Harmonica",
                        "Base.Microphone",
                        "Base.Bag_ProtectiveCaseBulky_Audio",
                        "Base.Speaker",
                    ],
                    count,
                    count,
                    rng,
                );
            }
            BathroomZed => scatter(
                items,
                sites,
                &[
                    "Base.BathTowel",
                    "Base.Razor",
                    "Base.Lipstick",
                    "Base.Comb",
                    "Base.Hairspray2",
                    "Base.Toothbrush",
                    "Base.Cologne",
                    "Base.Perfume",
                    "Base.HairDryer",
                    "Base.StraightRazor",
                ],
                2,
                4,
                rng,
            ),
            HouseParty => scatter(items, sites, &clutter.party, 4, 6, rng),
            FootballNight => {
                scatter(items, sites, &clutter.football_snacks, 3, 6, rng);
                scatter(items, sites, &clutter.football_drinks, 2, 5, rng);
            }
            RPGNight => {
                scatter(
                    items,
                    sites,
                    &[
                        "Base.Calculator",
                        "Base.Eraser",
                        "Base.Crisps",
                        "Base.Crisps2",
                        "Base.Crisps3",
                        "Base.Pop",
                        "Base.Pop2",
                        "Base.Pop3",
                        "Base.Magazine_Gaming",
                        "Base.RPGmanual",
                        "Base.ComicBook",
                        "Base.Hat_Wizard",
                        "Base.Paperback_Fantasy",
                    ],
                    8,
                    12,
                    rng,
                );
                scatter(
                    items,
                    sites,
                    &[
                        "Base.Dice_00",
                        "Base.Dice_10",
                        "Base.Dice_12",
                        "Base.Dice_20",
                        "Base.Dice_4",
                        "Base.Dice_6",
                        "Base.Dice_8",
                        "Base.DiceBag",
                    ],
                    8,
                    12,
                    rng,
                );
                scatter(
                    items,
                    sites,
                    &[
                        "Base.Notebook",
                        "Base.SheetPaper2",
                        "Base.GraphPaper",
                        "Base.Journal",
                        "Base.Note",
                    ],
                    4,
                    5,
                    rng,
                );
                scatter(items, sites, &["Base.RPGmanual"], 1, 1, rng);
                scatter(items, sites, &["Base.DiceBag"], 1, 1, rng);
                scatter(items, sites, &["Base.Pencil"], 4, 5, rng);
            }
            _ => {}
        }
    }
}

impl Game {
    pub(in crate::game) fn survivor_plan(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
        rooms: &[(usize, Room)],
        origin: (i32, i32),
        records: &mut Vec<StoreWrite>,
        drops: &mut Drops,
    ) -> io::Result<(Vec<u8>, Option<Scene>)> {
        let mut rng = self.aperture_rng((id.cell.0, id.cell.1, id.index as i32), 0x7264);
        if rng.below(100) >= 25 {
            return Ok((vec![0], None));
        }
        // RBBasic clears the alarm after the survivor roll, including
        // houses whose patrol could not find a road.
        records.push(StoreWrite::put(Self::building_alarm_key(id), vec![1]));
        for (index, r) in rooms {
            if !r.name.eq_ignore_ascii_case("emptyoutside") {
                records.push(StoreWrite::put(
                    Key::Meta(room_visit(id.cell, *index)),
                    vec![1],
                ));
            }
        }
        let room = |name: &str| {
            rooms
                .iter()
                .map(|(_, r)| r)
                .find(|r| r.name.eq_ignore_ascii_case(name))
        };
        let large = |names: &[&str]| {
            rooms.iter().any(|(_, r)| {
                names.contains(&r.name.as_str())
                    && r.rectangles.iter().map(|&(_, _, w, h)| w * h).sum::<i32>() >= 9
            })
        };
        let ctx = Context {
            day: (self.world_age / 24.
                + 30. * f64::from(self.sandbox.time_since_apocalypse.saturating_sub(1)))
                as f32,
            rats: self.sandbox.maximum_rat_index > 0,
            zombies: self.sandbox.zombies.stock_options().0 != 6,
            rural: self.rural_square(origin.0, origin.1),
            king_roll: rng.below(100) == 0,
            rooms: rooms
                .iter()
                .filter(|(_, r)| !r.name.eq_ignore_ascii_case("emptyoutside"))
                .count(),
            living: room("livingroom").is_some(),
            kitchen: room("kitchen").is_some(),
            bedroom: room("bedroom").is_some(),
            garage: large(&["garage", "garagestorage", "shed"]),
            farm: large(&["farmstorage"]),
        };
        let pool = ctx.pool(|s| Ok(self.inventory.store().try_meta(&s.key())?.is_some()))?;
        let total = pool.iter().map(|v| v.1).sum();
        let Some(scene) = pick(&pool, rng.below(total)) else {
            return Ok((vec![0], None));
        };
        let bytes = if matches!(scene, SuicidePact | Gunslinger | GunmanInBathroom) {
            self.personal_scene(world, id, rooms, scene, drops, &mut rng)?
        } else if scene == BanditRaid {
            self.raid_plan(world, id, rooms, &mut rng)?
        } else if scene == HockeyPsycho {
            self.hockey_scene(world, rooms, &mut rng)?
        } else if matches!(scene, PoliceAtHouse | PrisonEscapeWithPolice) {
            self.patrol_decision(world, id, scene == PrisonEscapeWithPolice, rng.next_u64())?
        } else if matches!(scene, RatInfested | RatKing) {
            self.infested_household(world, rooms, scene == RatKing, drops, &mut rng)?
        } else if scene == DevouredByRats {
            self.devoured_household(world, id, rooms, drops, &mut rng)?
        } else if matches!(scene, SkeletonPsycho | CorpsePsycho) {
            self.scientist_household(world, id, rooms, scene == SkeletonPsycho, drops, &mut rng)?
        } else if scene == ZombiesEating {
            let Some(bytes) =
                self.eating_household(world, room("livingroom"), room("kitchen"), &mut rng)?
            else {
                return Ok((vec![0], None));
            };
            bytes
        } else if matches!(scene, Bleach | DeadDrunk) {
            let Some(target) = room("livingroom")
                .or_else(|| room("kitchen"))
                .filter(|_| ctx.zombies)
            else {
                return Ok((vec![0], None));
            };
            let Some(bytes) =
                self.household_body(world, target, scene == DeadDrunk, drops, &mut rng)?
            else {
                return Ok((vec![0], None));
            };
            bytes
        } else if matches!(scene, ResourceGarage | ZombieLockedBathroom) {
            vec![0]
        } else if matches!(
            scene,
            HenDo | StagDo | StudentNight | BedroomZed | PokerNight
        ) {
            self.mixed_household(scene, world, id, rooms, drops, &mut rng)?
        } else {
            let female_chance = match scene {
                BandPractice => Some(20),
                PrisonEscape => Some(0),
                FootballNight | RPGNight => Some(10),
                _ => None,
            };
            let living = room("livingroom");
            let (target, name, count) = match scene {
                Grouchos => (
                    living,
                    if rng.below(2) == 0 {
                        "Groucho"
                    } else {
                        "Groucho_Tshirt"
                    },
                    4 + rng.below(2),
                ),
                TinFoilHat => (
                    living.or_else(|| room("kitchen")),
                    "TinFoilHat",
                    2 + rng.below(3),
                ),
                PrisonEscape => (
                    living.or_else(|| room("kitchen")),
                    "InmateEscaped",
                    2 + rng.below(2),
                ),
                BandPractice => (
                    room("garagestorage")
                        .or_else(|| room("shed"))
                        .or_else(|| room("garage")),
                    "Rocker",
                    2 + rng.below(2),
                ),
                HouseParty => (living, "Party", 5 + rng.below(3)),
                FootballNight => (living, "SportsFan", 3 + rng.below(3)),
                RPGNight => (living, "Hobbyist", 4 + rng.below(2)),
                BathroomZed => {
                    let bath = room("bathroom");
                    let count = if bath.is_some_and(|r| {
                        r.rectangles.iter().map(|&(_, _, w, h)| w * h).sum::<i32>() > 6
                    }) {
                        1 + rng.below(2)
                    } else {
                        1
                    };
                    (
                        bath,
                        if rng.below(2) == 0 {
                            "Bathrobe"
                        } else {
                            "Naked"
                        },
                        count,
                    )
                }
                // Preserve the other entries' weights without substituting a different scene.
                _ => return Ok((vec![0], None)),
            };
            let mut actors = Vec::new();
            if let Some(target) = target {
                let sites = actor_sites(self, world, target).0;
                scene.drops(&self.clutter, &sites, drops, &mut rng);
                if ctx.zombies && !sites.is_empty() {
                    for _ in 0..count {
                        actors.push((
                            sites[rng.below(sites.len() as u32) as usize],
                            name,
                            female_chance,
                        ));
                    }
                }
            }

            self.survivor_members(&actors, &mut rng)?
        };
        if scene.unique() {
            records.push(StoreWrite::put(Key::Meta(scene.key()), vec![1]));
        }
        Ok((bytes, Some(scene)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn context(day: f32) -> Context {
        Context {
            day,
            rats: true,
            zombies: true,
            rural: true,
            king_roll: true,
            rooms: 10,
            living: true,
            kitchen: true,
            bedroom: true,
            garage: true,
            farm: false,
        }
    }

    #[test]
    fn escape_roll_marks_the_building_even_without_a_loaded_road() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 17));
        game.set_world(data.world.clone());
        game.sandbox.maximum_rat_index = 0;
        game.sandbox.time_since_apocalypse = 2;
        game.set_zombie_seed(53031007);
        let id = data.world.building_id_at(12311, 2017, 0).unwrap();
        let rooms = data.world.building_rooms(id);
        let mut writes = Vec::new();
        let (_, chosen) = game.survivor_plan(&data.world, id, &rooms, (12311,2017),
            &mut writes, &mut Vec::new()).unwrap();
        assert_eq!(chosen, Some(PrisonEscapeWithPolice));
        assert!(writes.iter().any(|w| w.key == Game::building_alarm_key(id)));
        for (idx, r) in rooms {
            if r.name != "emptyoutside" {
                assert!(writes.iter().any(|w| w.key == Key::Meta(room_visit(id.cell, idx))));
            }
        }
    }

    #[test]
    fn stock_rosters_and_ticket_ranges() {
        assert_eq!(POOL.iter().map(|v| v.1).sum::<u32>(), 129);
        assert_eq!(POOL.iter().filter(|v| v.0.unique()).count(), 10);
        for (day, total, count) in [(0.08333333, 108, 24), (180.08333, 88, 19)] {
            let pool = context(day).pool(|_| Ok(false)).unwrap();
            assert_eq!(pool.len(), count);
            assert_eq!(pool.iter().map(|v| v.1).sum::<u32>(), total);
            for (scene, n) in &pool {
                assert_eq!(
                    (0..total)
                        .filter(|&t| pick(&pool, t) == Some(*scene))
                        .count(),
                    *n as usize
                );
            }
            assert_eq!(pick(&pool, total), None);
        }
        let has = |day, scene| {
            context(day)
                .pool(|_| Ok(false))
                .unwrap()
                .iter()
                .any(|v| v.0 == scene)
        };
        assert!(has(60., Bleach) && has(60., ZombiesEating));
        assert!(!has(59.99, Bleach) && !has(60.01, ZombiesEating));
        assert!(has(30., Grouchos) && has(30., BanditRaid));
        assert!(has(90., PrisonEscape) && !has(90.01, PrisonEscape));
        assert!(has(120., SkeletonPsycho) && !has(119.99, SkeletonPsycho));
    }

    #[test]
    fn full_pool_filters_before_the_draw() {
        let mut ctx = context(30.);
        ctx.rats = false;
        ctx.living = false;
        ctx.kitchen = false;
        ctx.zombies = false;
        ctx.rooms = 101;
        ctx.garage = false;
        ctx.farm = true;
        let pool = ctx.pool(|s| Ok(s == TinFoilHat)).unwrap();
        assert!(pool.contains(&(ResourceGarage, 10)));
        for s in [
            RatInfested,
            RatKing,
            DevouredByRats,
            Grouchos,
            HouseParty,
            PokerNight,
            BandPractice,
            TinFoilHat,
            BanditRaid,
            ZombiesEating,
            SpecificProfession,
        ] {
            assert!(!pool.iter().any(|v| v.0 == s), "{s:?}");
        }
        ctx.rural = false;
        ctx.rats = true;
        assert!(ctx.allows(RatInfested));
        assert!(!ctx.allows(ResourceGarage));
        ctx.rooms = 100;
        assert!(ctx.allows(RatKing));
        ctx.king_roll = false;
        assert!(!ctx.allows(RatKing));
    }
}

#[cfg(test)]
#[test]
fn paired_houses_place_unique_groups_once() {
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
    game.set_zombie_seed(52664955);
    game.positions.insert(1, (8280., 11652., 0.));
    let world = &data.world;
    for (x, y, scene, range) in [
        (8284, 11660, Grouchos, 4..=5),
        (8242, 11715, TinFoilHat, 2..=4),
    ] {
        let id = world.building_id_at(x, y, 0).unwrap();
        let rooms = world.building_rooms(id);
        let marker = format!("story:trashed:32:45:{}", id.index);
        assert_eq!(game.house_roll(id).0, Story::Basic);
        assert!(game.basic_house(world, id).unwrap());
        let start = game.next_zombie_id;
        game.prepare_special_building(
            world,
            id,
            &rooms,
            world.building_bounds(id).unwrap(),
            &marker,
        )
        .unwrap();
        assert!(
            game.inventory.store().meta(&scene.key()).is_some(),
            "{scene:?} {id:?}"
        );
        let end = game.next_zombie_id;
        assert!(range.contains(&(end - start)), "{scene:?}: {}", end - start);
        let mut outfit = None;
        for actor in start + 1..=end {
            let p = game.zombies.packet(actor).unwrap();
            assert_eq!(
                world.room_id_at(p.x as i32, p.y as i32, 0),
                world.room_id_at(x, y, 0)
            );
            let name = data
                .population
                .table
                .name_at(nec_game::outfit_table::unpack(p.outfit_id).1 as usize)
                .unwrap();
            assert!(if scene == Grouchos {
                matches!(name, "Groucho" | "Groucho_Tshirt")
            } else {
                name == "TinFoilHat"
            });
            assert_eq!(*outfit.get_or_insert(name), name);
        }
        let saved = game.inventory.store().meta(&marker).unwrap();
        assert_eq!(saved, [0]);
        game.finish_story_bodies(id, &marker, &saved).unwrap();
        assert_eq!(game.next_zombie_id, end);
    }
}

#[cfg(test)]
#[test]
fn household_groups_scatter_in_their_own_rooms() {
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
    game.set_zombie_seed(52664970);
    game.positions.insert(1, (8280., 11652., 0.));
    game.clutter =
        crate::game::story_clutter::Clutter::load(&nec_game::find_media_dir().unwrap()).unwrap();
    let world = &data.world;
    for (x, y, names, actors, items) in [
        (2588, 5744, "SportsFan", 3..=5, 5..=11),
        (2676, 14026, "Bathrobe|Naked", 1..=1, 2..=4),
        (2971, 14722, "Party", 5..=7, 4..=6),
        (4172, 11277, "InmateEscaped", 2..=3, 0..=0),
        (5760, 5235, "Hobbyist", 4..=5, 26..=36),
    ] {
        let id = world.building_id_at(x, y, 0).unwrap();
        let rooms = world.building_rooms(id);
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        assert!(game.basic_house(world, id).unwrap(), "{names}");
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
            "{names} actors {}",
            end - start
        );
        let room = world.room_id_at(x, y, 0);
        for actor in start + 1..=end {
            let p = game.zombies.packet(actor).unwrap();
            assert_eq!(world.room_id_at(p.x as i32, p.y as i32, 0), room);
            let (female, index, _) = nec_game::outfit_table::unpack(p.outfit_id);
            let name = data.population.table.name_at(index as usize).unwrap();
            assert!(names.split('|').any(|n| n == name), "{names} {name}");
            if name == "InmateEscaped" {
                assert!(!female);
            }
        }
        let mut count = 0;
        for cx in x / 8 - 2..=x / 8 + 2 {
            for cy in y / 8 - 2..=y / 8 + 2 {
                for ((a, b, z), v) in game.inventory.floor_items_in_chunk(cx, cy) {
                    if z == 0
                        && world.room_id_at(cx * 8 + i32::from(a), cy * 8 + i32::from(b), 0) == room
                    {
                        count += v.len();
                    }
                }
            }
        }
        assert!(items.contains(&count), "{names} drops {count}");
    }
}

#[cfg(test)]
#[test]
fn band_rehearsal_keeps_instruments_together() {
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
    game.set_zombie_seed(52665372);
    game.positions.insert(1, (8280., 11652., 0.));
    game.clutter =
        crate::game::story_clutter::Clutter::load(&nec_game::find_media_dir().unwrap()).unwrap();
    let world = &data.world;
    let mut counts = [false; 3];
    for seed in 0..256 {
        let mut drops = vec![];
        BandPractice.drops(
            &game.clutter,
            &[(1, 2, 0), (2, 3, 0)],
            &mut drops,
            &mut Rng::new(seed),
        );
        counts[drops.len() - 1] = true;
        for (at, name) in &drops {
            assert_eq!(*at, drops[0].0);
            assert!(game.inventory.catalog().lookup(name).is_some(), "{name}");
        }
    }
    assert_eq!(counts, [true; 3]);
    for (x, y) in [(6714, 5491), (8794, 11601), (12134, 2979), (12263, 3269)] {
        let id = world.building_id_at(x, y, 0).unwrap();
        let rooms = world.building_rooms(id);
        let marker = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        assert!(game.basic_house(world, id).unwrap(), "{id:?}");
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
            (2..=3).contains(&(end - start)),
            "{id:?} actors {}",
            end - start
        );
        let room = world.room_id_at(x, y, 0);
        for actor in start + 1..=end {
            let p = game.zombies.packet(actor).unwrap();
            assert_eq!(world.room_id_at(p.x as i32, p.y as i32, 0), room);
            let (_, index, _) = nec_game::outfit_table::unpack(p.outfit_id);
            assert_eq!(
                data.population.table.name_at(index as usize),
                Some("Rocker")
            );
        }
        let mut count = 0;
        for cx in x / 8 - 1..=x / 8 + 1 {
            for cy in y / 8 - 1..=y / 8 + 1 {
                for ((a, b, z), v) in game.inventory.floor_items_in_chunk(cx, cy) {
                    if z == 0
                        && world.room_id_at(cx * 8 + i32::from(a), cy * 8 + i32::from(b), 0) == room
                    {
                        assert_eq!(count, 0);
                        for item in &v {
                            let (ox, oy, oz) = item.offset;
                            assert!(ox < 0.5 && oy < 0.5 && oz == 0.);
                        }
                        count += v.len();
                    }
                }
            }
        }
        assert!((1..=3).contains(&count), "{id:?} drops {count}");
    }
}
