use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, mpsc};

use nec_game::{loot::Rng, population::Population};
use nec_world::{PopulationCollisionChanges, PopulationRoute};
use serde::{Deserialize, Serialize};

use super::{
    Coord, Game, SIDE, STOCK_RESPAWN_BATCH, chunk_at, chunk_index, stock_interval_elapsed,
};

const WAVE_CHUNKS: i32 = 5;
const ANCHOR_ATTEMPTS: usize = 20;
const ORIGIN_ATTEMPTS: usize = 100;
const COLLISION_CHUNKS_PER_TICK: usize = 64;

struct PathRequest {
    map: Arc<nec_world::WorldMap>,
    origins: Arc<[[i32; 4]]>,
    collision: Arc<PopulationCollisionChanges>,
    anchor: Coord,
    seed: u64,
    result: mpsc::Sender<(bool, HashSet<Coord>)>,
}

struct PendingPath {
    anchor: Coord,
    collision: Arc<PopulationCollisionChanges>,
    result: mpsc::Receiver<(bool, HashSet<Coord>)>,
}

#[derive(Default)]
pub(super) struct OriginPaths {
    requests: Option<mpsc::SyncSender<PathRequest>>,
    pending: HashMap<Coord, PendingPath>,
    collision: Arc<PopulationCollisionChanges>,
    dirty_chunks: BTreeSet<Coord>,
}

enum PathStatus {
    New,
    Pending,
    Ready(Coord),
    Failed(Coord),
}

impl OriginPaths {
    pub(super) fn invalidate_chunk(&mut self, (x, y): Coord) {
        // South and east edges are stored on the neighboring square by stock.
        if [x, y]
            .into_iter()
            .all(|v| (i32::MIN / 8 + 1..i32::MAX / 8 - 1).contains(&v))
        {
            self.dirty_chunks.extend([(x, y), (x + 1, y), (x, y + 1)]);
        }
    }

    pub(super) fn cancel(&mut self, cell: Coord) {
        self.pending.remove(&cell);
    }

    fn poll(&mut self, cell: Coord) -> PathStatus {
        let Some(pending) = self.pending.get(&cell) else {
            return PathStatus::New;
        };
        let result = match pending.result.try_recv() {
            Ok((reachable, cells))
                if self.collision.agrees_in_cells(&pending.collision, &cells) =>
            {
                if reachable {
                    PathStatus::Ready(pending.anchor)
                } else {
                    PathStatus::Failed(pending.anchor)
                }
            }
            Ok(_) => PathStatus::New,
            Err(mpsc::TryRecvError::Empty) => return PathStatus::Pending,
            Err(mpsc::TryRecvError::Disconnected) => PathStatus::New,
        };
        self.pending.remove(&cell);
        result
    }

    fn submit(
        &mut self,
        cell: Coord,
        map: Arc<nec_world::WorldMap>,
        origins: Arc<[[i32; 4]]>,
        anchor: Coord,
        seed: u64,
    ) {
        if self.requests.is_none() {
            let (requests, receive) = mpsc::sync_channel::<PathRequest>(8);
            let Ok(_) = std::thread::Builder::new()
                .name("zombie-respawn-path".into())
                .spawn(move || {
                    while let Ok(request) = receive.recv() {
                        let mut rng = Rng::new(request.seed);
                        let answer = match request.map.population_collision() {
                            Some(collision) => {
                                let mut route = collision.route(&request.collision);
                                let reachable = stock_origin(
                                    collision.bounds(),
                                    &request.origins,
                                    &mut route,
                                    &mut rng,
                                )
                                .is_some_and(|origin| route.connects(origin, request.anchor));
                                (reachable, route.visited_cells())
                            }
                            None => (true, HashSet::new()),
                        };
                        let _ = request.result.send(answer);
                    }
                })
            else {
                return;
            };
            self.requests = Some(requests);
        }
        let (send, receive) = mpsc::channel();
        let request = PathRequest {
            map,
            origins,
            collision: self.collision.clone(),
            anchor,
            seed,
            result: send,
        };
        match self.requests.as_ref().unwrap().try_send(request) {
            Ok(()) => {
                self.pending.insert(
                    cell,
                    PendingPath {
                        anchor,
                        collision: self.collision.clone(),
                        result: receive,
                    },
                );
            }
            Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.requests = None;
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Cycle {
    interval_budget: u32,
    total_budget: u32,
    placed: u32,
}

impl Cycle {
    fn new(target: u32, fraction: f64, elapsed: f64, interval: f64) -> Self {
        // 42.23 passes RespawnMultiplier unchanged to PopMan. The worker
        // divides by 100 before truncation. Even a zero budget can start
        // one minimum wave when the cell has a sufficient deficit.
        let interval_budget = (target as f32 * fraction as f32 / 100.0) as u32;
        let intervals = (elapsed as f32 / interval as f32) as u32;
        Self {
            interval_budget,
            total_budget: interval_budget.saturating_mul(intervals),
            placed: 0,
        }
    }

    fn wave_limit(&self, deficit: u32) -> u32 {
        deficit.min(STOCK_RESPAWN_BATCH.max(self.interval_budget / 36))
    }
}

fn wave_chunks((cx, cy): Coord, (wx, wy): Coord) -> impl Iterator<Item = Coord> {
    let min_x = cx * SIDE;
    let min_y = cy * SIDE;
    let x = (wx - WAVE_CHUNKS / 2).clamp(min_x, min_x + SIDE - WAVE_CHUNKS);
    let y = (wy - WAVE_CHUNKS / 2).clamp(min_y, min_y + SIDE - WAVE_CHUNKS);
    (x..x + WAVE_CHUNKS).flat_map(move |x| (y..y + WAVE_CHUNKS).map(move |y| (x, y)))
}

fn reachable_squares(floor: &HashMap<Coord, u8>, anchor: Coord) -> Vec<Coord> {
    let mut squares = vec![anchor];
    let mut seen = HashSet::from([anchor]);
    let mut cursor = 0;
    while let Some(&at) = squares.get(cursor) {
        cursor += 1;
        squares.extend(
            super::redistribution::walking_neighbors(floor, at).filter(|&p| seen.insert(p)),
        );
    }
    squares
}

fn stock_origin(
    ((x0, y0), (x1, y1)): (Coord, Coord),
    authored: &[[i32; 4]],
    route: &mut PopulationRoute<'_>,
    rng: &mut Rng,
) -> Option<Coord> {
    (0..ORIGIN_ATTEMPTS)
        .map(|_| {
            if !authored.is_empty() {
                let [x, y, w, h] = authored[rng.below(authored.len() as u32) as usize];
                return (
                    x + rng.below(w as u32) as i32,
                    y + rng.below(h as u32) as i32,
                );
            }
            match rng.below(4) {
                0 => (x0, y0 + rng.below((y1 - y0) as u32) as i32),
                1 => (x0 + rng.below((x1 - x0) as u32) as i32, y0),
                2 => (x1 - 1, y0 + rng.below((y1 - y0) as u32) as i32),
                _ => (x0 + rng.below((x1 - x0) as u32) as i32, y1 - 1),
            }
        })
        .find(|&at| route.is_walkable(at))
}

impl Game {
    pub(super) fn refresh_respawn_collision(&mut self) -> bool {
        if self.map.is_none() {
            return true;
        }
        for _ in 0..COLLISION_CHUNKS_PER_TICK {
            let Some(chunk) = self
                .population_history
                .respawn_paths
                .dirty_chunks
                .pop_first()
            else {
                break;
            };
            let flags = self.respawn_collision_chunk(chunk);
            Arc::make_mut(&mut self.population_history.respawn_paths.collision)
                .replace_chunk(chunk, flags);
        }
        self.population_history
            .respawn_paths
            .dirty_chunks
            .is_empty()
    }

    pub(super) fn respawn_stock_wave(
        &mut self,
        population: &Population,
        cell: Coord,
        target: u32,
        deficit: u32,
        counts: &HashMap<Coord, u32>,
        loaded: &BTreeSet<Coord>,
    ) -> Result<usize, &'static str> {
        let path = self.population_history.respawn_paths.poll(cell);
        if matches!(path, PathStatus::Pending) {
            return Ok(0);
        }
        let mut row = self.population_history.cells[&cell].clone();
        let quota = row
            .stock_quota
            .as_ref()
            .ok_or("missing stock respawn quota")?;
        let age = self.world_age;
        let timing = &self.population_config().population_timing;
        let initialized = row.initialized_at.unwrap_or(row.last_respawn);
        let rectangles: Vec<_> = self.population_view_rectangles().collect();
        let watched = |(x, y): Coord| {
            self.population_history.visible.contains(&(x, y))
                || rectangles
                    .iter()
                    .any(|&((x0, y0), (x1, y1))| x0 <= x && x < x1 && y0 <= y && y < y1)
        };
        let mut anchors: Vec<_> = quota
            .base
            .iter()
            .enumerate()
            .filter_map(|(index, &base)| {
                let index = index as u16;
                let chunk = chunk_at(cell, index);
                let seen = row
                    .last_seen
                    .get(&index)
                    .copied()
                    .unwrap_or(Some(initialized))?;
                let last_wave = row
                    .chunk_respawn_at
                    .get(&index)
                    .copied()
                    .unwrap_or(initialized);
                if base == 0
                    || watched(chunk)
                    || !stock_interval_elapsed(age, seen, timing.respawn_unseen_hours)
                    || (!row.debug_respawn && !stock_interval_elapsed(age, last_wave.min(age), timing.respawn_hours))
                {
                    return None;
                }
                let virtual_count = if loaded.contains(&chunk) {
                    0
                } else {
                    let living = counts.get(&chunk).copied().unwrap_or(0);
                    self.stock_virtual_chunk_count(chunk, quota.initial[usize::from(index)], living)
                };
                (virtual_count < timing.stock_respawn_chunk_target(base, age)).then_some(chunk)
            })
            .collect();
        let mut cycle = row.respawn_cycle.clone().unwrap_or_else(|| {
            Cycle::new(
                target,
                timing.respawn_multiplier,
                if row.debug_respawn { timing.respawn_hours } else { age - row.last_respawn },
                timing.respawn_hours,
            )
        });
        let mut rng = Rng::new(self.stock_cell_seed(cell) ^ age.to_bits());
        let mut cursor = self.next_zombie_id;
        let mut reserved = HashSet::new();
        let mut packets = Vec::new();
        let saved_anchor = match path {
            PathStatus::Ready(anchor) => {
                let chunk = (anchor.0.div_euclid(8), anchor.1.div_euclid(8));
                anchors.retain(|&candidate| candidate == chunk);
                Some(anchor)
            }
            PathStatus::Failed(anchor) => {
                let chunk = (anchor.0.div_euclid(8), anchor.1.div_euclid(8));
                row.chunk_respawn_at.insert(chunk_index(chunk), age);
                let writes = [row.write(cell), self.world_age_write()];
                self.inventory
                    .store_mut()
                    .commit(&writes)
                    .map_err(|_| "could not save respawn path failure")?;
                self.population_history.cells.insert(cell, row);
                return Ok(0);
            }
            _ => None,
        };
        let mut wave_start = None;
        while !anchors.is_empty() {
            let (wx, wy) = anchors.swap_remove(rng.below(anchors.len() as u32) as usize);
            row.chunk_respawn_at.insert(chunk_index((wx, wy)), age);
            let area: Vec<_> = wave_chunks(cell, (wx, wy)).collect();
            let mut floor =
                self.redistribution_walkable(area.iter().copied().filter(|&p| !watched(p)));
            floor.retain(|&(x, y), _| !self.spawn_refused(x, y, 0));
            let anchor = if let Some(anchor) = saved_anchor {
                floor.contains_key(&anchor).then_some(anchor)
            } else {
                (0..ANCHOR_ATTEMPTS)
                    .map(|_| (wx * 8 + rng.below(8) as i32, wy * 8 + rng.below(8) as i32))
                    .find(|square| floor.contains_key(square))
            };
            let Some(anchor) = anchor else { continue };
            if saved_anchor.is_none() {
                let Some(map) = self.map.clone() else {
                    return Ok(0);
                };
                self.population_history.respawn_paths.submit(
                    cell,
                    map,
                    population.spawn_origins.clone(),
                    anchor,
                    rng.next_u64(),
                );
                return Ok(0);
            }
            let squares = reachable_squares(&floor, anchor);
            let limit = cycle.wave_limit(deficit).min(squares.len() as u32);
            for _ in 0..limit {
                let Some(id) = self.allocate_population_id(&mut cursor, &mut reserved) else {
                    break;
                };
                let square = squares[rng.below(squares.len() as u32) as usize];
                // The native flood excludes rooms, so every replacement uses an exterior outfit.
                packets.push(population.zombie_at(&self.sandbox, id, square, None, &mut rng));
            }
            if packets.is_empty() {
                return Ok(0);
            }
            wave_start = area.first().copied();
            for chunk in area {
                row.chunk_respawn_at.insert(chunk_index(chunk), age);
            }
            break;
        }
        cycle.placed += packets.len() as u32;
        if packets.is_empty() || cycle.placed >= cycle.total_budget {
            row.last_respawn = age;
            row.debug_respawn = false;
            row.respawn_cycle = None;
        } else {
            row.respawn_cycle = Some(cycle);
        }
        let writes = vec![row.write(cell), self.world_age_write()];
        let count = if packets.is_empty() {
            self.inventory
                .store_mut()
                .commit(&writes)
                .map_err(|_| "could not save respawn stamps")?;
            0
        } else {
            for packet in &packets {
                self.assign_zombie_key(packet);
            }
            self.commit_population_batch(packets, writes)?
        };
        self.population_history.cells.insert(cell, row);
        if let Some(start) = wave_start {
            self.population_history.debug.record(start, age as f32);
        }
        self.next_zombie_id = cursor;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::temporal_population::{CellHistory, StockCellQuota};
    use nec_game::population::{ZombieCount, ZombiePopulation};
    use nec_world::CELL_CHUNKS;

    #[test]
    fn stock_unseen_clock_requires_the_first_float_past_the_deadline() {
        let deadline = 6.75_f32;
        assert!(!stock_interval_elapsed(6.75, 4.75, 2.0));
        assert!(!stock_interval_elapsed(6.75 + 1e-9, 4.75, 2.0));
        assert!(stock_interval_elapsed(f64::from(deadline.next_up()), 4.75, 2.0));
    }

    #[test]
    fn stock_wave_limit_uses_the_interval_budget_and_remaining_deficit() {
        let ordinary = Cycle::new(218, 0.1, 1.02, 1.0);
        assert_eq!(ordinary.total_budget, 0);
        assert_eq!(ordinary.wave_limit(218), 10);
        let cycle = Cycle::new(1_500, 1.0, 3.2, 1.0);
        assert_eq!(cycle.total_budget, 45);
        assert_eq!(cycle.wave_limit(100), 10);
        let dense = Cycle::new(50_000, 1.0, 2.0, 1.0);
        assert_eq!(dense.total_budget, 1_000);
        assert_eq!(dense.wave_limit(20), 13);
        assert_eq!(dense.wave_limit(11), 11);
        assert_eq!(Cycle::new(50, 0.0, 3.0, 1.0).wave_limit(50), 10);
    }

    #[test]
    fn stock_wave_spreads_across_a_clamped_area_and_persists_its_chunk_clocks() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let mut sandbox = data.population.sandbox.clone();
        sandbox.zombies = ZombiePopulation::Stock {
            selection: ZombieCount::Normal,
            multiplier: 1.0,
        };
        sandbox.population_timing.start_multiplier = 1.0;
        sandbox.population_timing.peak_multiplier = 1.0;
        sandbox.population_timing.respawn_hours = 1.0;
        sandbox.population_timing.respawn_unseen_hours = 1.0;
        sandbox.population_timing.respawn_multiplier = 0.0;
        game.set_sandbox(sandbox);
        let cell = (41, 40);
        let (index, anchor) = (0..(5 * SIDE) as u16)
            .map(|index| (index, chunk_at(cell, index)))
            .find(|&(_, chunk)| game.redistribution_walkable([chunk]).len() == 64)
            .expect("an open chunk near the cell border");
        let mut base = vec![0; CELL_CHUNKS * CELL_CHUNKS];
        base[usize::from(index)] = 100;
        let mut row = CellHistory::new(0.0);
        row.stock_quota = Some(StockCellQuota {
            initial: vec![0; base.len()],
            base,
            tiles: None,
        });
        game.population_history.cells.insert(cell, row);
        let area: BTreeSet<_> = wave_chunks(cell, anchor).collect();
        assert_eq!(area.len(), 25);
        assert_eq!(area.first().unwrap().0, cell.0 * SIDE);
        let protected = area.iter().copied().find(|&chunk| chunk != anchor).unwrap();
        game.reserve_population_view(7, ((protected.0 * 8) as f32, (protected.1 * 8) as f32), 1);
        game.world_age = 2.0;
        let mut population = data.population.clone();
        population.spawn_origins = Arc::from([[10499, 16127, 0, 0]]);
        let mut step = || {
            game.respawn_population_cell(&population, cell, &[], &HashMap::new(), &BTreeSet::new())
                .unwrap()
        };
        assert_eq!(step(), 0);
        let mut count = 0;
        for _ in 0..250 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            count = step();
            if count != 0 {
                break;
            }
        }
        assert_eq!(count, 10);
        let placed = game.zombies.population_by_chunk();
        assert!(
            placed
                .keys()
                .all(|chunk| area.contains(chunk) && *chunk != protected)
        );
        assert!(placed.keys().any(|&chunk| chunk != anchor));

        let mut restarted = Game::new(game.inventory);
        assert_eq!(restarted.load_ordinary_zombies().unwrap(), 10);
        restarted.load_population_history().unwrap();
        let row = &restarted.population_history.cells[&cell];
        assert_eq!(row.last_respawn, 2.0);
        assert_eq!(row.chunk_respawn_at.len(), 25);
        assert!(
            area.iter()
                .all(|&chunk| row.chunk_respawn_at[&chunk_index(chunk)] == 2.0)
        );
    }

    #[test]
    fn a_completed_route_is_discarded_when_its_collision_changes() {
        let mut paths = OriginPaths::default();
        let (sender, result) = mpsc::channel();
        let cell = (2, 0);
        paths.pending.insert(
            cell,
            PendingPath {
                anchor: (513, 4),
                collision: paths.collision.clone(),
                result,
            },
        );
        sender
            .send((true, HashSet::from([(0, 0), (1, 0), (2, 0)])))
            .unwrap();
        Arc::make_mut(&mut paths.collision).replace_chunk((40, 0), [1; 64]);
        assert!(matches!(paths.poll(cell), PathStatus::New));
    }
}
