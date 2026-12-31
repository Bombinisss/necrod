//! Dedicated StashSystem encounter draws use the zombie selector, independent
//! of the outdoor population multiplier. Room choices are sampled without replacement.
use super::Game;
use nec_game::loot::Rng;
use nec_proto::zombie::ZombiePacket;
use nec_world::{Room, WorldMap};
use std::collections::{HashMap, HashSet};

type At = (i32, i32, i32);

fn count(area: usize, chance: u32, selection: u8, rng: &mut Rng) -> usize {
    if selection == 6 || chance == 0 {
        return 0;
    }
    let rolled = (0..area).filter(|_| rng.below(100) < chance).count();
    let adjusted = match selection {
        1..=3 => rolled + usize::from(5 - selection),
        5 => rolled.saturating_sub(4),
        _ => rolled,
    };
    adjusted.min(area / 2).max(1)
}

#[derive(Clone, Copy, Default)]
struct Tile {
    free: bool,
    stairs: bool,
    walls: [bool; 2],
}

pub(in crate::game) struct Floor<'a> {
    game: &'a Game,
    world: &'a WorldMap,
    cache: HashMap<At, Option<Tile>>,
}

impl<'a> Floor<'a> {
    pub(in crate::game) fn new(game: &'a Game, world: &'a WorldMap) -> Self {
        Self { game, world, cache: HashMap::new() }
    }

    fn tile(&mut self, at @ (x, y, z): At) -> Option<Tile> {
        let world = self.world;
        let game = self.game;
        *self.cache.entry(at).or_insert_with(|| {
            let sq = world.square(x, y, z)?;
            let tiles = world.tiles();
            let mut tile = Tile::default();
            let (mut floor, mut solid, mut stairs) = (false, false, false);
            for s in sq
                .sprites
                .into_iter()
                .enumerate()
                .map(|(i, s)| game.fires.burnt_sprite(at, i).unwrap_or(s))
                .chain(game.object_rows(at).iter().map(|o| o.sprite))
            {
                floor |= tiles.is_floor(s);
                stairs |= tiles.is_stair(s);
                solid |= tiles.blocks_foot_traffic(s);
                let edges = tiles.population_edges(s);
                for i in 0..2 {
                    tile.walls[i] |= edges.collide[i] && !edges.aperture[i] && !edges.hoppable[i];
                }
            }
            tile.stairs = stairs;
            tile.free = stairs || (floor && !solid);
            Some(tile)
        })
    }

    // VirtualZombieManager.canSpawnAt excludes enclosed one-tile-wide
    // passages. A missing neighbor ends the search without sealing that end.
    fn blocked(&mut self, at: At, axis: usize, step: i32) -> Option<bool> {
        let other = shift(at, axis, step);
        let here = self.tile(at)?;
        let there = self.tile(other)?;
        Some(
            !there.free
                || if step > 0 {
                    there.walls[axis]
                } else {
                    here.walls[axis]
                },
        )
    }

    fn closed_end(&mut self, mut at: At, axis: usize, step: i32) -> bool {
        loop {
            if self.blocked(at, 1 - axis, -1) != Some(true)
                || self.blocked(at, 1 - axis, 1) != Some(true)
            {
                return false;
            }
            match self.blocked(at, axis, step) {
                None => return false,
                Some(true) => return true,
                Some(false) => at = shift(at, axis, step),
            }
        }
    }

    fn spawn_site(&mut self, at: At) -> bool {
        self.eligible(at) && self.tile(at).is_some_and(|tile| !tile.stairs)
    }

    pub(in crate::game) fn eligible(&mut self, at: At) -> bool {
        self.tile(at).is_some_and(|t| t.free)
            && !(0..2).any(|axis| self.closed_end(at, axis, -1) && self.closed_end(at, axis, 1))
    }
}

fn shift((x, y, z): At, axis: usize, step: i32) -> At {
    if axis == 0 {
        (x, y + step, z)
    } else {
        (x + step, y, z)
    }
}

pub(in crate::game) fn eating_site(game: &Game, world: &WorldMap, body: At, actor: At) -> bool {
    let mut floor = Floor::new(game, world);
    floor.spawn_site(actor)
        && (body == actor || game.eating_edge_open(body, actor))
}

pub(in crate::game) fn actor_sites(game: &Game, world: &WorldMap, room: &Room) -> (Vec<At>, Vec<At>) {
    let mut floor = Floor::new(game, world);
    let mut sites = Vec::new();
    let mut free = Vec::new();
    for &(a, b, w, h) in &room.rectangles {
        for x in a..a + w {
            for y in b..b + h {
                let at = (x, y, room.level);
                if floor.tile(at).is_some_and(|t| t.free) {
                    free.push(at);
                }
                if floor.spawn_site(at) {
                    sites.push(at);
                }
            }
        }
    }
    (sites, free)
}

impl Game {
    pub(super) fn stash_encounters(
        &self,
        world: &WorldMap,
        rooms: &[(usize, Room)],
        names: &[String],
    ) -> (Vec<ZombiePacket>, i16) {
        let selection = self.sandbox.zombies.stock_options().0;
        let mut cursor = self.next_zombie_id;
        let mut packets = Vec::new();
        let mut ids = HashSet::new();
        if selection == 6 {
            return (packets, cursor);
        }
        let mut floor = Floor::new(self, world);
        for name in names {
            let stash = &world.stashes()[name];
            if stash.zombies == 0 {
                continue;
            }
            let mut rng = self.aperture_rng((stash.target.0, stash.target.1, 0), 0x6a56);
            for (_, room) in rooms {
                if room.name.eq_ignore_ascii_case("emptyoutside") {
                    continue;
                }
                let area = room
                    .rectangles
                    .iter()
                    .map(|&(_, _, w, h)| (w * h) as usize)
                    .sum();
                let wanted = count(area, stash.zombies, selection, &mut rng);
                let mut choices = Vec::new();
                for &(a, b, w, h) in &room.rectangles {
                    for x in a..a + w {
                        for y in b..b + h {
                            let at = (x, y, room.level);
                            if floor.eligible(at) {
                                choices.push(at);
                            }
                        }
                    }
                }
                // A dedicated server has no local viewers. Every unseen
                // square receives the same weight in bestchoices.
                choices.sort_unstable();
                choices.dedup();
                for _ in 0..wanted.min(choices.len()) {
                    let Some(id) = self.allocate_population_id(&mut cursor, &mut ids) else {
                        return (packets, cursor);
                    };
                    let (x, y, z) = choices.swap_remove(rng.below(choices.len() as u32) as usize);
                    let mut zed = self.live_population.zombie_at(
                        &self.sandbox,
                        id,
                        (x, y),
                        Some(&room.name),
                        &mut rng,
                    );
                    zed.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
                    zed.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
                    zed.z = (z != 0).then_some(z as i8);
                    zed.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
                    packets.push(zed);
                }
            }
        }
        (packets, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::population::{ZombieCount, ZombiePopulation};

    #[test]
    fn stock_room_count_uses_selector_then_half_area_cap_and_minimum() {
        let mut rng = Rng::new(61);
        for selection in 1..=5 {
            assert_eq!(count(1, 1, selection, &mut rng), 1);
            assert_eq!(count(43, 100, selection, &mut rng), 21);
            assert_eq!(count(40, 0, selection, &mut rng), 0);
        }
        assert_eq!(count(30, 100, 6, &mut rng), 0);
        let draws = (1..=5)
            .map(|selection| count(1000, 20, selection, &mut Rng::new(123)))
            .collect::<Vec<_>>();
        let base = draws[3];
        assert_eq!(draws, [base + 4, base + 3, base + 2, base, base - 4]);
    }

    #[test]
    fn room_encounters_are_committed_once_with_the_stash() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 52649515));
        let world = data.world.clone();
        game.set_world(world.clone());
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.live_population = std::sync::Arc::new(data.population.clone());
        let at = (10686, 9909, 0);
        let id = world.building_id_at(at.0, at.1, 0).unwrap();
        let rooms = world.building_rooms(id);
        let names = ["MulStashMap9".to_string()];
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::None,
            multiplier: 1.0,
        };
        assert!(game.stash_encounters(&world, &rooms, &names).0.is_empty());
        game.sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 0.0,
        };
        assert!(game
            .stash_encounters(&world, &rooms, &["WpStashMap16".to_string()])
            .0
            .is_empty());
        game.queue_stash(&names[0]).unwrap();
        assert_eq!(game.zombies.len(), 0);
        game.positions.insert(1, (10686., 9909., 0.));
        // The ordinary key lottery can initialize a building lock separately.
        // Fail the encounter transaction itself, after lock initialization.
        nec_game::building_keys::lock_id(game.inventory.store_mut(), id, game.zombie_seed).unwrap();
        fail();
        assert!(game.process_building_stashes(id, at).is_err());
        assert_eq!(game.zombies.len(), 0);
        assert!(game.zombie_appearances.is_empty());
        assert_eq!(
            game.inventory.store().meta("stash:read:MulStashMap9"),
            Some(vec![0])
        );
        assert!(game
            .inventory
            .store()
            .get(&Game::building_alarm_key(id))
            .is_none());
        game.process_building_stashes(id, at).unwrap();
        let ids = game.zombies.ordinary_ids();
        let mut occupied = HashSet::new();
        let mut seen = HashSet::new();
        for online in &ids {
            let z = game.zombies.packet(*online).unwrap();
            let pos = (
                z.x.floor() as i32,
                z.y.floor() as i32,
                i32::from(z.z.unwrap_or(0)),
            );
            assert_eq!(world.building_id_at(pos.0, pos.1, pos.2), Some(id));
            assert!(occupied.insert(pos));
            seen.insert(world.room_id_at(pos.0, pos.1, pos.2).unwrap());
            for coord in [z.x, z.y] {
                assert!((0.199..=0.701).contains(&coord.fract()));
            }
        }
        assert_eq!(seen.len(), 4);
        assert!(game
            .inventory
            .store()
            .get(&Game::building_alarm_key(id))
            .is_some());
        game.queue_stash(&names[0]).unwrap();
        assert_eq!(game.zombies.len(), ids.len());
        let mut cold = Game::new(game.inventory);
        cold.set_world(world);
        assert_eq!(cold.load_ordinary_zombies().unwrap(), ids.len());
        cold.positions.insert(1, (10686., 9909., 0.));
        cold.queue_stash(&names[0]).unwrap();
        assert_eq!(cold.zombies.len(), ids.len());
    }
}
