use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io;

use nec_game::{
    loot::Rng,
    population::{Population, Sandbox, ZombiePopulation},
};
use nec_persist::{Key, StoreWrite};
use nec_world::CELL_CHUNKS;
use serde::{Deserialize, Serialize};

use super::Game;

mod debug;
mod redistribution;
mod respawn;

type Coord = (i32, i32);
const SIDE: i32 = CELL_CHUNKS as i32;
const SERVER_CELL_SIDE: i32 = 8;
const OFFSCREEN_CHUNKS_PER_TICK: usize = 16;
const STOCK_RESPAWN_BATCH: u32 = 10;
const PREFIX: &str = "zombie:population:v1:";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct CellHistory {
    last_respawn: f64,
    #[serde(default)]
    debug_respawn: bool,
    #[serde(default)]
    cleared_initial: bool,
    #[serde(default)]
    respawn_below_cutoff: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    chunk_respawn_at: BTreeMap<u16, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    respawn_cycle: Option<respawn::Cycle>,
    #[serde(default)]
    last_redistribution: Option<f64>,
    #[serde(default)]
    initialized_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stock_quota: Option<StockCellQuota>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reserved: Option<AllocationSettings>,
    // None marks chunks that were visible when this record was saved.
    last_seen: BTreeMap<u16, Option<f64>>,
}

impl CellHistory {
    fn write(&self, (cx, cy): Coord) -> StoreWrite {
        StoreWrite::put(
            Key::Meta(format!("{PREFIX}{cx},{cy}")),
            serde_json::to_vec(self).expect("finite population clocks"),
        )
    }

    fn new(age: f64) -> Self {
        Self {
            last_respawn: age,
            debug_respawn: false,
            cleared_initial: false,
            respawn_below_cutoff: false,
            chunk_respawn_at: BTreeMap::new(),
            respawn_cycle: None,
            last_redistribution: Some(age),
            initialized_at: Some(age),
            stock_quota: None,
            reserved: None,
            last_seen: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct StockCellQuota {
    base: Vec<u32>,
    initial: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tiles: Option<Vec<Vec<u8>>>,
}

// The dedicated worker allocates a ring of neighboring population cells
// before their chunks stream. Preserve only the inputs here. The first
// real chunk request will build the tile plan using the original world age.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct AllocationSettings {
    multiplier: f64,
    uniform: bool,
    noise: bool,
    start: f64,
    peak: f64,
    day: u16,
}

impl AllocationSettings {
    fn capture(config: &Sandbox) -> Self {
        let t = &config.population_timing;
        Self {
            multiplier: config.zombies.multiplier(),
            uniform: t.uniform_distribution,
            noise: t.voronoi_noise,
            start: t.start_multiplier,
            peak: t.peak_multiplier,
            day: t.peak_day,
        }
    }

    fn valid(&self) -> bool {
        [self.multiplier, self.start, self.peak]
            .iter()
            .all(|v| (0.0..=4.0).contains(v))
            && (1..=365).contains(&self.day)
    }

    fn restore(&self, current: &Sandbox) -> Sandbox {
        let mut s = current.clone();
        // The density calculation uses the effective multiplier. None at
        // a later restart must not delete an existing virtual population.
        s.zombies = ZombiePopulation::Stock {
            selection: nec_game::population::ZombieCount::Normal,
            multiplier: self.multiplier,
        };
        let t = &mut s.population_timing;
        t.uniform_distribution = self.uniform;
        t.voronoi_noise = self.noise;
        t.start_multiplier = self.start;
        t.peak_multiplier = self.peak;
        t.peak_day = self.day;
        s
    }
}

fn stock_initial_tile(mask: u64, rng: &mut Rng) -> Option<u8> {
    (0..100)
        .map(|_| (rng.below(8) + rng.below(8) * 8) as u8)
        .find(|&tile| mask & (1 << tile) != 0)
}

fn stock_allocations(base: &[u32], masks: &[u64], total: u32, seed: u64) -> Vec<Vec<u8>> {
    let base_total: u32 = base.iter().sum();
    let mut allocation = vec![Vec::new(); base.len()];
    if base_total == 0 || total == 0 || masks.iter().all(|&mask| mask == 0) {
        return allocation;
    }
    let mut candidates = Vec::new();
    let mut rng = Rng::new(seed);
    for (index, &quota) in base.iter().enumerate().filter(|&(_, quota)| *quota != 0) {
        let share = (quota as f32 / base_total as f32 * total as f32) as u32;
        let share = if total >= base_total {
            share.max(1)
        } else {
            share
        };
        allocation[index]
            .extend((0..share).filter_map(|_| stock_initial_tile(masks[index], &mut rng)));
        candidates.push(index);
    }
    let assigned: u32 = allocation.iter().map(|tiles| tiles.len() as u32).sum();
    for _ in assigned..total {
        for _ in 0..900 {
            let index = candidates[rng.below(candidates.len() as u32) as usize];
            if let Some(tile) = stock_initial_tile(masks[index], &mut rng) {
                allocation[index].push(tile);
                break;
            }
        }
    }
    allocation
}

#[derive(Default)]
pub(super) struct History {
    // Only the native worker's population fields are read from this snapshot.
    // Other systems, including the zombie lore used for new actors, stay live.
    worker: Option<Box<Sandbox>>,
    cells: BTreeMap<Coord, CellHistory>,
    centers: BTreeSet<Coord>,
    visible: BTreeSet<Coord>,
    served: BTreeSet<Coord>,
    pub(super) view_widths: BTreeMap<i16, u8>,
    pub(super) connect_areas: BTreeMap<i16, ((f32, f32), u8)>,
    next_check_ms: u64,
    last_redistribution_move_ms: Option<u64>,
    redistribution_routes: BTreeMap<u64, redistribution::StockRoute>,
    redistribution_grids: RefCell<HashMap<Coord, redistribution::RouteGrid>>,
    redistribution_geometry: u64,
    route_floors: HashMap<(Coord, Coord), HashMap<Coord, u8>>,
    respawn_paths: respawn::OriginPaths,
    quota_upgrades: VecDeque<Coord>,
    debug: debug::PopulationDebug,
}

fn cell_of((wx, wy): Coord) -> Coord {
    (wx.div_euclid(SIDE), wy.div_euclid(SIDE))
}

fn chunk_index((wx, wy): Coord) -> u16 {
    (wx.rem_euclid(SIDE) * SIDE + wy.rem_euclid(SIDE)) as u16
}

fn chunk_at((cx, cy): Coord, index: u16) -> Coord {
    let index = i32::from(index);
    (cx * SIDE + index / SIDE, cy * SIDE + index % SIDE)
}

impl Game {
    pub(super) fn invalidate_redistribution_collision(&mut self, (x, y, z): (i32, i32, i32)) {
        if z == 0 {
            let chunk = (x.div_euclid(8), y.div_euclid(8));
            let cell = cell_of(chunk);
            let history = &mut self.population_history;
            history.redistribution_grids.get_mut().remove(&cell);
            history.route_floors.clear();
            history.redistribution_geometry = history.redistribution_geometry.wrapping_add(1);
            history.respawn_paths.invalidate_chunk(chunk);
        }
    }

    pub(super) fn reset_redistribution_collision(&mut self) {
        let history = &mut self.population_history;
        history.redistribution_grids.get_mut().clear();
        history.route_floors.clear();
        history.respawn_paths = Default::default();
        history.redistribution_geometry = history.redistribution_geometry.wrapping_add(1);
    }
}

fn valid_age(age: f64) -> bool {
    age.is_finite() && age >= 0.0
}

fn stock_interval_elapsed(now: f64, since: f64, interval: f64) -> bool {
    now as f32 > since as f32 + interval as f32
}

fn respawn_quota(sandbox: &Sandbox, desired: u32) -> u32 {
    match sandbox.zombies {
        // Stock dedicated replaces ten per event even with a zero fraction.
        ZombiePopulation::Stock { .. } => STOCK_RESPAWN_BATCH,
        ZombiePopulation::Legacy(_) => {
            (f64::from(desired) * sandbox.population_timing.respawn_multiplier).ceil() as u32
        }
    }
}

impl Game {
    // GameServer.receiveSandboxOptions publishes the edit but does not call
    // ZombiePopulationManager.onConfigReloaded. Keep the process's original
    // worker configuration across edits, including unrelated later changes.
    pub(super) fn retain_population_config(&mut self) {
        if matches!(self.sandbox.zombies, ZombiePopulation::Stock { .. }) {
            self.population_history.worker.get_or_insert_with(|| Box::new(self.sandbox.clone()));
        }
    }

    pub(super) fn population_config(&self) -> &Sandbox {
        self.population_history.worker.as_deref().unwrap_or(&self.sandbox)
    }

    pub(super) fn reload_population_config(&mut self) {
        let Some(worker) = self.population_history.worker.as_mut() else { return };
        // MapCollisionData initializes the selector, disabled flag and distribution
        // once. IsoMetaGrid bakes the noise mask into the loaded terrain.
        // ReloadOptionsCommand only refreshes the advanced worker parameters.
        if let ZombiePopulation::Stock { multiplier, .. } = &mut worker.zombies {
            *multiplier = self.sandbox.zombies.stock_options().1;
        }
        let timing = &mut worker.population_timing;
        let next = &self.sandbox.population_timing;
        timing.start_multiplier = next.start_multiplier;
        timing.peak_multiplier = next.peak_multiplier;
        timing.peak_day = next.peak_day;
        timing.respawn_hours = next.respawn_hours;
        timing.respawn_unseen_hours = next.respawn_unseen_hours;
        timing.respawn_multiplier = next.respawn_multiplier;
        timing.redistribute_hours = next.redistribute_hours;
    }

    fn initial_population_age(&self, chunk: Coord) -> f64 {
        self.population_history
            .cells
            .get(&cell_of(chunk))
            .and_then(|row| row.initialized_at)
            .unwrap_or(self.world_age)
    }

    fn stock_cell_seed(&self, (x, y): Coord) -> u64 {
        self.zombie_seed ^ (u64::from(x as u32) << 32) ^ u64::from(y as u32)
    }

    // WorldGenParams.setSeedString sign-extends Java's hash into the Voronoi seed.
    // Keep stochastic allocation on the private simulation stream.
    pub(super) fn population_terrain_seed(&self) -> i64 {
        i64::from(nec_proto::inventory::java_string_hash(self.map_seed()))
    }

    fn build_stock_cell_quota(
        &self,
        sandbox: &Sandbox,
        cell: Coord,
        age: f64,
    ) -> Option<StockCellQuota> {
        let map = self.map.as_ref()?;
        let original = self.population_history.cells.get(&cell)
            .and_then(|row| row.reserved.as_ref())
            .map(|saved| saved.restore(sandbox));
        let sandbox = original.as_ref().unwrap_or(sandbox);
        let intensities = map.population_cell(cell.0, cell.1)?;
        let terrain = self.population_terrain_seed();
        let mut base: Vec<_> = intensities
            .into_iter()
            .enumerate()
            .map(|(index, intensity)| {
                let chunk = chunk_at(cell, index as u16);
                Population::stock_base_quota(sandbox, self.zombie_seed, terrain, chunk, intensity)
            })
            .collect();
        let candidates: Vec<_> = base
            .iter()
            .enumerate()
            .filter(|&(_, quota)| *quota > 0)
            .map(|(index, _)| chunk_at(cell, index as u16))
            .collect();
        let masks = if let Some(collision) = map.population_collision() {
            collision.initial_spawn_masks(&candidates)
        } else {
            self.initial_spawn_masks_from_terrain(&candidates)
        };
        let mut spawnable = vec![0; base.len()];
        for (chunk, (open, allowed)) in candidates.into_iter().zip(masks) {
            let index = usize::from(chunk_index(chunk));
            if open == 0 {
                base[index] = 0;
            }
            spawnable[index] = allowed;
        }
        let total = sandbox
            .population_timing
            .stock_cell_target(base.iter().sum(), age);
        let tiles = stock_allocations(&base, &spawnable, total, self.stock_cell_seed(cell));
        let initial = tiles.iter().map(|tiles| tiles.len() as u32).collect();
        Some(StockCellQuota {
            base,
            initial,
            tiles: Some(tiles),
        })
    }

    pub(super) fn initial_chunk_tiles<'a>(
        &'a self,
        chunk: Coord,
        new: Option<&'a StockCellQuota>,
    ) -> Option<&'a [u8]> {
        let quota = new.or_else(|| {
            self.population_history.cells.get(&cell_of(chunk))?.stock_quota.as_ref()
        })?;
        let tiles = quota.tiles.as_ref()?;
        Some(&tiles[usize::from(chunk_index(chunk))])
    }

    fn upgrade_next_stock_quota(&mut self) -> io::Result<()> {
        if self.map.is_none() {
            return Ok(());
        }
        while let Some(cell) = self.population_history.quota_upgrades.pop_front() {
            let row = &self.population_history.cells[&cell];
            if row.stock_quota.is_some() {
                continue;
            }
            let age = row.initialized_at.unwrap_or(self.world_age);
            let Some(quota) = self.build_stock_cell_quota(self.population_config(), cell, age) else {
                return Ok(());
            };
            let mut row = row.clone();
            row.stock_quota = Some(quota);
            row.reserved = None;
            let writes = [row.write(cell), self.world_age_write()];
            if let Err(error) = self.inventory.store_mut().commit(&writes) {
                self.population_history.quota_upgrades.push_back(cell);
                return Err(error);
            }
            self.population_history.cells.insert(cell, row);
            break;
        }
        Ok(())
    }

    pub(super) fn initial_chunk_population(
        &self,
        sandbox: &Sandbox,
        chunk: Coord,
        intensity: u8,
    ) -> (u32, Option<StockCellQuota>) {
        if self.population_history.cells.get(&cell_of(chunk)).is_some_and(|row| row.cleared_initial) {
            return (0, None);
        }
        let age = self.initial_population_age(chunk);
        if matches!(sandbox.zombies, ZombiePopulation::Stock { .. }) {
            let cell = cell_of(chunk);
            let index = usize::from(chunk_index(chunk));
            if let Some(quota) = self
                .population_history
                .cells
                .get(&cell)
                .and_then(|row| row.stock_quota.as_ref())
            {
                return (quota.initial[index], None);
            }
            if let Some(quota) = self.build_stock_cell_quota(sandbox, cell, age) {
                return (quota.initial[index], Some(quota));
            }
        }
        (
            Population::target_count_with_terrain(
                sandbox, self.zombie_seed, self.population_terrain_seed(), chunk, intensity, age,
            ),
            None,
        )
    }

    pub(super) fn commit_ordinary_spawn_batch(
        &mut self,
        packets: Vec<nec_proto::zombie::ZombiePacket>,
        chunk: Coord,
        stock_quota: Option<StockCellQuota>,
    ) -> Result<usize, &'static str> {
        let marker = Key::Meta(format!("zombie:spawned-chunk:{},{}", chunk.0, chunk.1));
        if self.inventory.store().get(&marker).is_some() {
            return Err("zombie chunk already populated");
        }
        let mut writes = vec![StoreWrite::put(marker, vec![1])];
        let cell = cell_of(chunk);
        let current = self.population_history.cells.get(&cell);
        let updated = if current.is_none() || stock_quota.is_some() {
            let mut row = current
                .cloned()
                .unwrap_or_else(|| CellHistory::new(self.world_age));
            row.stock_quota = stock_quota;
            row.reserved = None;
            Some(row)
        } else {
            None
        };
        if let Some(row) = &updated {
            writes.push(row.write(cell));
            writes.push(self.world_age_write());
        }
        let count = self.commit_population_batch(packets, writes)?;
        if let Some(row) = updated {
            self.population_history.cells.insert(cell, row);
        }
        Ok(count)
    }

    pub fn load_population_history(&mut self) -> io::Result<()> {
        let rows = self.inventory.store().meta_entries(PREFIX)?;
        let invalid = || io::Error::other("invalid population history");
        let mut cells = BTreeMap::new();
        for (key, value) in rows {
            let (x, y) = key
                .strip_prefix(PREFIX)
                .and_then(|coords| coords.split_once(','))
                .ok_or_else(invalid)?;
            let cell = (
                x.parse::<i32>().map_err(|_| invalid())?,
                y.parse::<i32>().map_err(|_| invalid())?,
            );
            if [cell.0, cell.1]
                .iter()
                .any(|&axis| !(i32::MIN / SIDE..=i32::MAX / SIDE).contains(&axis))
            {
                return Err(invalid());
            }
            let mut row: CellHistory = serde_json::from_slice(&value)?;
            if !valid_age(row.last_respawn)
                || row.reserved.as_ref().is_some_and(|s| !s.valid() || row.stock_quota.is_some())
                || row.initialized_at.is_some_and(|age| !valid_age(age))
                || row.last_redistribution.is_some_and(|age| !valid_age(age))
                || row.stock_quota.as_ref().is_some_and(|quota| {
                    quota.base.len() != CELL_CHUNKS * CELL_CHUNKS
                        || quota.initial.len() != CELL_CHUNKS * CELL_CHUNKS
                        || quota.base.iter().any(|&count| count > 4 * u32::from(u8::MAX))
                        || quota.tiles.as_ref().is_some_and(|tiles| {
                            tiles.len() != quota.initial.len()
                                || tiles.iter().zip(&quota.initial).any(|(chunk, &count)| {
                                    chunk.len() != count as usize || chunk.iter().any(|&tile| tile >= 64)
                                })
                        })
                })
            {
                return Err(invalid());
            }
            for (&index, last_seen) in &mut row.last_seen {
                if usize::from(index) >= CELL_CHUNKS * CELL_CHUNKS
                    || last_seen.is_some_and(|age| !valid_age(age))
                {
                    return Err(invalid());
                }
                if last_seen.is_none() {
                    *last_seen = Some(self.world_age);
                }
            }
            if row.chunk_respawn_at.iter().any(|(&index, &age)| {
                usize::from(index) >= CELL_CHUNKS * CELL_CHUNKS || !valid_age(age)
            }) {
                return Err(invalid());
            }
            if row.initialized_at.is_none() {
                row.initialized_at = Some(
                    row.last_seen
                        .values()
                        .flatten()
                        .copied()
                        .fold(row.last_respawn, f64::min),
                );
            }
            if row.last_redistribution.is_none() {
                row.last_redistribution = row.initialized_at;
            }
            if row.respawn_below_cutoff {
                row.last_respawn = self.world_age;
            }
            cells.insert(cell, row);
        }
        // Older saves only know which chunks were initially populated. Start
        // their unseen timer at the saved world age.
        for &chunk in &self.spawned_chunks {
            cells
                .entry(cell_of(chunk))
                .or_insert_with(|| CellHistory::new(self.world_age))
                .last_seen
                .entry(chunk_index(chunk))
                .or_insert(Some(self.world_age));
        }
        self.population_history.centers.clear();
        self.population_history.cells = cells;
        self.population_history.quota_upgrades = self.spawned_chunks
            .iter()
            .map(|&chunk| cell_of(chunk))
            .filter(|cell| self.population_history.cells[cell].stock_quota.is_none())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let door_type = nec_proto::inventory::java_string_hash(nec_game::object_state::DOOR);
        for chunk in self.inventory.store().ground_object_state_chunks(door_type)? {
            self.population_history.respawn_paths.invalidate_chunk(chunk);
        }
        self.load_redistribution_routes()?;
        Ok(())
    }

    pub fn note_population_chunk(&mut self, wx: i32, wy: i32) {
        if self.spawned_chunks.contains(&(wx, wy)) {
            self.population_history.served.insert((wx, wy));
        }
    }

    pub(crate) fn reserve_population_view(&mut self, player: i16, position: (f32, f32), width: u8) {
        self.population_history
            .connect_areas
            .insert(player, (position, width));
    }

    #[cfg(test)]
    fn observe_population_chunks(&mut self) -> io::Result<()> {
        self.observe_population_coverage(&BTreeSet::new())
    }

    fn population_view_rectangles(&self) -> impl Iterator<Item = (Coord, Coord)> + '_ {
        let history = &self.population_history;
        let player_areas = self
            .positions
            .iter()
            .map(|(id, &(x, y, _))| ((x, y), history.view_widths.get(id).copied().unwrap_or(21)));
        player_areas
            .chain(history.connect_areas.values().copied())
            .map(|((x, y), width)| {
                let width = i32::from(width);
                let wx = (x.floor() as i32).div_euclid(8) - width / 2;
                let wy = (y.floor() as i32).div_euclid(8) - width / 2;
                ((wx, wy), (wx + width, wy + width))
            })
    }

    // Stock LoadedAreas includes loaded 64-tile server cells. The 42.23
    // save footprints add one 256-tile cell on every side of their union.
    // Do not iterate over previous reservations, or the area grows forever.
    fn reserve_population_neighbors(&self, changed: &mut BTreeMap<Coord, CellHistory>) -> BTreeSet<Coord> {
        let config = self.population_config();
        if !matches!(config.zombies, ZombiePopulation::Stock { .. })
            || config.zombies.stock_options().0 == 6
        {
            return BTreeSet::new();
        }
        let Some(map) = self.map.as_ref() else { return BTreeSet::new() };
        let centers: BTreeSet<_> = self.loaded_server_cells.iter()
            .map(|&(cx, cy)| cell_of((cx * SERVER_CELL_SIDE, cy * SERVER_CELL_SIDE)))
            .collect();
        for &(cx, cy) in centers.difference(&self.population_history.centers) {
            for x in cx - 1..=cx + 1 {
                for y in cy - 1..=cy + 1 {
                    let cell = (x, y);
                    if self.population_history.cells.contains_key(&cell)
                        || changed.contains_key(&cell)
                        || map.population_cell(x, y).is_none()
                    {
                        continue;
                    }
                    let mut row = CellHistory::new(self.world_age);
                    row.reserved = Some(AllocationSettings::capture(config));
                    changed.insert(cell, row);
                }
            }
        }
        centers
    }

    fn observe_population_coverage(&mut self, loaded: &BTreeSet<Coord>) -> io::Result<()> {
        let history = &self.population_history;
        let mut visible = history.served.clone();
        for ((x0, y0), (x1, y1)) in self.population_view_rectangles() {
            for x in x0..x1 {
                for y in y0..y1 {
                    let chunk = (x, y);
                    if self.spawned_chunks.contains(&chunk)
                        || history.cells.get(&cell_of(chunk)).is_some_and(|row| row.stock_quota.is_some())
                    {
                        visible.insert(chunk);
                    }
                }
            }
        }
        let mut changed = BTreeMap::new();
        for &chunk in history.visible.symmetric_difference(&visible) {
            let cell = cell_of(chunk);
            changed
                .entry(cell)
                .or_insert_with(|| {
                    history
                        .cells
                        .get(&cell)
                        .cloned()
                        .unwrap_or_else(|| CellHistory::new(self.world_age))
                })
                .last_seen
                .insert(
                    chunk_index(chunk),
                    (!visible.contains(&chunk)).then_some(self.world_age),
                );
        }
        for &chunk in loaded.difference(&visible) {
            let cell = cell_of(chunk);
            let index = chunk_index(chunk);
            if self.spawned_chunks.contains(&chunk)
                && history
                    .cells
                    .get(&cell)
                    .is_some_and(|row| !row.last_seen.contains_key(&index))
            {
                changed
                    .entry(cell)
                    .or_insert_with(|| history.cells[&cell].clone())
                    .last_seen
                    .entry(index)
                    .or_insert(Some(self.world_age));
            }
        }
        let centers = self.reserve_population_neighbors(&mut changed);
        if !changed.is_empty() {
            let mut writes: Vec<_> = changed.iter().map(|(&cell, row)| row.write(cell)).collect();
            writes.push(self.world_age_write());
            self.inventory.store_mut().commit(&writes)?;
        }
        self.population_history.centers = centers;
        self.population_history.cells.extend(changed);
        self.population_history.visible = visible;
        self.population_history.served.clear();
        Ok(())
    }

    fn loaded_population_chunks(&self) -> BTreeSet<Coord> {
        let mut loaded = BTreeSet::new();
        for &(cx, cy) in &self.loaded_server_cells {
            let start_x = cx * SERVER_CELL_SIDE;
            let start_y = cy * SERVER_CELL_SIDE;
            for wx in start_x..start_x + SERVER_CELL_SIDE {
                for wy in start_y..start_y + SERVER_CELL_SIDE {
                    loaded.insert((wx, wy));
                }
            }
        }
        loaded
    }

    fn populate_loaded_chunks(&mut self, population: &Population, loaded: &BTreeSet<Coord>) {
        let Some(map) = self.map.clone() else { return };
        let mut initialized = 0;
        for &(wx, wy) in loaded {
            if initialized >= OFFSCREEN_CHUNKS_PER_TICK
                || self.zombies.len() >= nec_game::zombies::MAX_LIVE_ZOMBIES
            {
                break;
            }
            if self.chunk_needs_zombies(wx, wy) {
                if let Some(chunk) = map.chunk(wx, wy) {
                    initialized += 1;
                    if let Err(error) = self.prepare_trash_vermin(wx, wy, &chunk) {
                        eprintln!("trash vermin ({wx},{wy}) pending: {error}");
                        continue;
                    }
                    self.spawn_chunk_zombies(population, wx, wy, &chunk);
                }
            }
        }
    }

    pub fn advance_zombie_population(&mut self, population: &Population) {
        let now = self.now_ms();
        if now < self.population_history.next_check_ms {
            return;
        }
        self.population_history.next_check_ms = now.saturating_add(1_000);
        if matches!(self.population_config().zombies, ZombiePopulation::Stock { .. })
            && self.population_config().zombies.multiplier() != 0.0
        {
            if let Err(error) = self.upgrade_next_stock_quota() {
                eprintln!("zombie population quota upgrade pending: {error}");
            }
        }
        self.update_loaded_server_cells();
        let loaded = self.loaded_population_chunks();
        if self.population_config().zombies.multiplier() != 0.0 {
            self.populate_loaded_chunks(population, &loaded);
        }
        if let Err(error) = self.observe_population_coverage(&loaded) {
            eprintln!("zombie visits pending: {error}");
            return;
        }
        self.redistribute_zombie_population(population);
        let timing = &self.population_config().population_timing;
        if timing.respawn_hours == 0.0
            || respawn_quota(self.population_config(), 1) == 0
            || self.population_config().zombies.multiplier() == 0.0
            || self.zombies.len() >= nec_game::zombies::MAX_LIVE_ZOMBIES
        {
            return;
        }
        if matches!(self.population_config().zombies, ZombiePopulation::Stock { .. })
            && !self.refresh_respawn_collision()
        {
            return;
        }
        let timing = &self.population_config().population_timing;
        let unseen_hours = timing.respawn_unseen_hours;
        let stock = matches!(self.population_config().zombies, ZombiePopulation::Stock { .. });
        let due: Vec<_> = self
            .population_history
            .cells
            .iter()
            .filter_map(|(&cell, row)| {
                let planned_stock = stock && row.stock_quota.is_some();
                if planned_stock {
                    return Some((cell, Vec::new()));
                }
                if !row.debug_respawn && self.world_age - row.last_respawn < timing.respawn_hours {
                    return None;
                }
                let unseen: Vec<_> = row
                    .last_seen
                    .iter()
                    .filter_map(|(&index, seen)| {
                        seen.filter(|&age| {
                            self.world_age - age >= unseen_hours
                        })
                            .map(|_| index)
                    })
                    .collect();
                (row.debug_respawn || !unseen.is_empty()).then_some((cell, unseen))
            })
            .collect();
        if due.is_empty() {
            return;
        }
        let counts = self.zombies.population_by_chunk();
        for (cell, unseen) in due {
            if let Err(error) =
                self.respawn_population_cell(population, cell, &unseen, &counts, &loaded)
            {
                eprintln!("zombie respawn for {cell:?} pending: {error}");
            }
        }
    }

    fn stock_virtual_chunk_count(&self, chunk: Coord, initial: u32, living: u32) -> u32 {
        if self.spawned_chunks.contains(&chunk) {
            living
        } else {
            // Stock initializes the entire cell. Count the reserved initial
            // share until Necrod streams the chunk.
            living + initial
        }
    }

    fn stock_respawn_neighbor_surplus(
        &self,
        (cx, cy): Coord,
        counts: &HashMap<Coord, u32>,
        loaded: &BTreeSet<Coord>,
    ) -> u32 {
        let neighbors = (-1..=1).flat_map(|dx| {
            (-1..=1)
                .filter(move |&dy| dx != 0 || dy != 0)
                .map(move |dy| (cx + dx, cy + dy))
        });
        neighbors
            .filter_map(|cell| {
                let quota = self
                    .population_history
                    .cells
                    .get(&cell)?
                    .stock_quota
                    .as_ref()?;
                let target = self
                    .population_config()
                    .population_timing
                    .stock_cell_target(quota.base.iter().sum(), self.world_age);
                let virtual_count: u32 = quota
                    .initial
                    .iter()
                    .enumerate()
                    .map(|(index, &initial)| {
                        let chunk = chunk_at(cell, index as u16);
                        if loaded.contains(&chunk) {
                            return 0;
                        }
                        self.stock_virtual_chunk_count(
                            chunk,
                            initial,
                            counts.get(&chunk).copied().unwrap_or(0),
                        )
                    })
                    .sum();
                Some(virtual_count.saturating_sub(target))
            })
            .sum()
    }

    fn stock_respawn_ready(&mut self, cell: Coord, deficit: u32) -> Result<bool, &'static str> {
        let row = &self.population_history.cells[&cell];
        if row.debug_respawn {
            return Ok(true);
        }
        let below_cutoff = deficit < STOCK_RESPAWN_BATCH;
        if below_cutoff {
            self.population_history.respawn_paths.cancel(cell);
        }
        let stamp = if below_cutoff {
            self.world_age
        } else {
            self.world_age.min(row.last_respawn)
        };
        if row.respawn_below_cutoff != below_cutoff || stamp < row.last_respawn {
            let mut row = row.clone();
            row.respawn_below_cutoff = below_cutoff;
            row.last_respawn = stamp;
            row.respawn_cycle = None;
            let writes = [row.write(cell), self.world_age_write()];
            self.inventory
                .store_mut()
                .commit(&writes)
                .map_err(|_| "could not save the stock respawn clock")?;
            self.population_history.cells.insert(cell, row);
        } else if below_cutoff {
            // Record the latest reset in memory. The saved flag lets a reload
            // recover the reset from saved world age without a write per tick.
            self.population_history
                .cells
                .get_mut(&cell)
                .unwrap()
                .last_respawn = stamp;
        }
        Ok(!below_cutoff
            && stock_interval_elapsed(
                self.world_age,
                stamp,
                self.population_config().population_timing.respawn_hours,
            ))
    }

    fn respawn_population_cell(
        &mut self,
        population: &Population,
        cell: Coord,
        unseen: &[u16],
        counts: &std::collections::HashMap<Coord, u32>,
        loaded: &BTreeSet<Coord>,
    ) -> Result<usize, &'static str> {
        let Some(map) = self.map.clone() else {
            return Ok(0);
        };
        let Some(intensities) = map.population_cell(cell.0, cell.1) else {
            return Ok(0);
        };
        let stock_quota = self
            .population_history
            .cells
            .get(&cell)
            .and_then(|row| row.stock_quota.as_ref())
            .filter(|_| matches!(self.population_config().zombies, ZombiePopulation::Stock { .. }));
        let mut desired: u32 = 0;
        let mut current: u32 = 0;
        let mut deficits = [0; CELL_CHUNKS * CELL_CHUNKS];
        let timing = &self.population_config().population_timing;
        for (index, intensity) in intensities.into_iter().enumerate() {
            let chunk = chunk_at(cell, index as u16);
            let living = counts.get(&chunk).copied().unwrap_or(0);
            if let Some(quota) = stock_quota {
                let virtual_count = if loaded.contains(&chunk) {
                    0
                } else {
                    self.stock_virtual_chunk_count(chunk, quota.initial[index], living)
                };
                current += virtual_count;
                continue;
            }
            let target = Population::target_count_with_terrain(
                self.population_config(),
                self.zombie_seed,
                self.population_terrain_seed(),
                chunk,
                intensity,
                self.world_age,
            );
            desired += target;
            if self.spawned_chunks.contains(&chunk) {
                current += living;
                deficits[index] = if loaded.contains(&chunk) {
                    // Replacement is budgeted over the population cell. A loaded,
                    // unwatched chunk can receive it with its initial share intact.
                    target
                } else {
                    target.saturating_sub(living)
                };
            } else {
                // Reserve the unfilled share without counting zombies that
                // already moved into this chunk twice.
                if self.population_history.cells[&cell].cleared_initial {
                    current += living;
                    deficits[index] = target.saturating_sub(living);
                } else {
                    current += target.max(living);
                }
            }
        }
        let planned_stock = stock_quota.is_some();
        if let Some(quota) = stock_quota {
            desired = timing.stock_cell_target(quota.base.iter().sum(), self.world_age);
        }
        let mut deficit = desired.saturating_sub(current);
        if matches!(self.population_config().zombies, ZombiePopulation::Stock { .. }) {
            if deficit >= STOCK_RESPAWN_BATCH {
                deficit = deficit
                    .saturating_sub(self.stock_respawn_neighbor_surplus(cell, counts, loaded));
            }
            let ready = if planned_stock {
                self.stock_respawn_ready(cell, deficit)?
            } else {
                deficit >= STOCK_RESPAWN_BATCH
            };
            if !ready {
                return Ok(0);
            }
            if planned_stock {
                return self.respawn_stock_wave(population, cell, desired, deficit, counts, loaded);
            }
        }
        if self.population_history.cells[&cell].debug_respawn {
            let mut row = self.population_history.cells[&cell].clone();
            row.debug_respawn = false;
            self.inventory.store_mut().commit(&[row.write(cell)]).map_err(|_| "debug respawn save")?;
            self.population_history.cells.insert(cell, row);
        }
        if unseen.is_empty() {
            return Ok(0);
        }
        let mut budget = respawn_quota(self.population_config(), desired).min(deficit);
        let mut cursor = self.next_zombie_id;
        let mut reserved = HashSet::new();
        let mut next_id = || self.allocate_population_id(&mut cursor, &mut reserved);
        let mut packets = Vec::new();
        let seed = self.zombie_seed ^ self.world_age.to_bits();
        // Rotate the scan so the same corner does not always get the whole cell budget.
        let offset = nec_game::loot::Rng::new(seed).below(unseen.len() as u32) as usize;
        for &index in unseen.iter().cycle().skip(offset).take(unseen.len()) {
            if budget == 0 {
                break;
            }
            let coords = chunk_at(cell, index);
            let deficit = deficits[usize::from(index)];
            if deficit == 0 {
                continue;
            }
            let Some(chunk) = map.chunk(coords.0, coords.1) else {
                continue;
            };
            let batch = population.place_zombies(
                &self.sandbox,
                seed,
                coords,
                &chunk,
                budget.min(deficit),
                &mut next_id,
                &|square| self.zombie_spawn_square(coords, square),
            );
            budget -= batch.len() as u32;
            packets.extend(batch);
        }
        if packets.is_empty() {
            return Ok(0);
        }
        for zombie in &packets {
            self.ensure_zombie_appearance(zombie.id, zombie.outfit_id);
            self.assign_zombie_key(zombie);
        }
        let mut row = self.population_history.cells[&cell].clone();
        row.last_respawn = self.world_age;
        let count =
            self.commit_population_batch(packets, vec![row.write(cell), self.world_age_write()])?;
        self.population_history.cells.insert(cell, row);
        self.next_zombie_id = cursor;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_density_mask_uses_the_public_map_seed_only() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let cell = (32, 45);
        let intensities = data.world.population_cell(cell.0, cell.1).unwrap();
        let sample = |terrain: &str, private, noise| {
            let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), private));
            game.setup_m7_options(&format!("Seed={terrain}"), None, None).unwrap();
            game.set_zombie_seed(private);
            game.set_world(data.world.clone());
            let mut sandbox = data.population.sandbox.clone();
            sandbox.zombies = ZombiePopulation::Stock {
                selection: nec_game::population::ZombieCount::Normal,
                multiplier: 1.0,
            };
            sandbox.population_timing.uniform_distribution = false;
            sandbox.population_timing.voronoi_noise = noise;
            let quota = game.build_stock_cell_quota(&sandbox, cell, 1.0).unwrap();
            // Exclude fractional quota rolls. Compare only the mask on dense chunks.
            quota.base.into_iter().zip(&intensities)
                .filter_map(|(base, &density)| (density >= 2).then_some(base))
                .collect::<Vec<_>>()
        };
        let map = "CdWQCFayEdSBwSyJ";
        let original = sample(map, 4242, true);
        assert_ne!(original, sample("second-map", 4242, true));
        assert_eq!(original, sample(map, 9876, true));
        assert_eq!(sample(map, 4242, false), sample("second-map", 4242, false));
    }

    #[test]
    fn stock_respawn_clock_resets_below_cutoff_even_without_an_unseen_anchor() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let mut sandbox = data.population.sandbox.clone();
        sandbox.zombies = ZombiePopulation::Stock {
            selection: nec_game::population::ZombieCount::Normal,
            multiplier: 1.0,
        };
        sandbox.population_timing.start_multiplier = 1.0;
        sandbox.population_timing.peak_multiplier = 1.0;
        sandbox.population_timing.respawn_hours = 1.0;
        game.set_sandbox(sandbox.clone());

        let cell = (41, 40);
        let chunk = chunk_at(cell, 0);
        let mut base = vec![0; CELL_CHUNKS * CELL_CHUNKS];
        base[0] = 20;
        let mut row = CellHistory::new(1.0);
        row.stock_quota = Some(StockCellQuota {
            initial: base.clone(),
            base,
            tiles: None,
        });
        game.population_history.cells.insert(cell, row);
        game.spawned_chunks.insert(chunk);
        game.world_age = 2.0;
        game.respawn_population_cell(
            &data.population,
            cell,
            &[],
            &HashMap::from([(chunk, 11)]),
            &BTreeSet::new(),
        )
        .unwrap();
        assert!(game.population_history.cells[&cell].respawn_below_cutoff);
        game.world_age = 3.0;
        assert!(!game.stock_respawn_ready(cell, 9).unwrap());
        assert_eq!(game.population_history.cells[&cell].last_respawn, 3.0);

        let mut restarted = Game::new(game.inventory);
        restarted.set_world(data.world.clone());
        restarted.set_sandbox(sandbox);
        restarted.world_age = 3.0;
        restarted.load_population_history().unwrap();
        assert_eq!(restarted.population_history.cells[&cell].last_respawn, 3.0);
        restarted.world_age = 3.25;
        assert_eq!(
            restarted.respawn_population_cell(
                &data.population,
                cell,
                &[],
                &HashMap::from([(chunk, 11)]),
                &BTreeSet::from([chunk]),
            ),
            Ok(0)
        );
        assert!(!restarted.population_history.cells[&cell].respawn_below_cutoff);
        assert_eq!(restarted.population_history.cells[&cell].last_respawn, 3.0);
        restarted.world_age = 4.0;
        assert!(!restarted.stock_respawn_ready(cell, 10).unwrap());
        restarted.world_age = 4.001;
        assert!(restarted.stock_respawn_ready(cell, 10).unwrap());
    }

    #[test]
    fn stock_cell_allocation_keeps_the_whole_aged_budget() {
        let base = [5, 3, 2, 0];
        let sizes = |budget| stock_allocations(&base, &[u64::MAX; 4], budget, 42)
            .into_iter().map(|tiles| tiles.len() as u32).collect::<Vec<_>>();
        assert_eq!(sizes(20), [10, 6, 4, 0]);
        let reduced = sizes(5);
        assert_eq!(reduced.iter().sum::<u32>(), 5);
        assert!(
            reduced
                .iter()
                .zip([2, 1, 1, 0])
                .all(|(&actual, share)| actual >= share)
        );
        assert_eq!(reduced[3], 0);
    }

    #[test]
    fn stock_initial_placement_reassigns_failed_proportional_draws() {
        let placed = stock_allocations(&[3, 1], &[0, 1 << 21], 12, 42);
        assert!(placed[0].is_empty());
        assert_eq!(placed[1], vec![21; 12]);
        assert_eq!(stock_allocations(&[3, 1], &[0, 0], 12, 42), [Vec::<u8>::new(), Vec::new()]);
    }

    #[test]
    fn stock_neighbors_keep_the_first_budget_across_reload_failure_and_restart() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(
            Box::new(nec_persist::MemoryStore::new()),
        );
        let mut game = Game::new(data.inventory(store, 29));
        game.set_world(data.world.clone());
        game.world_age = 24.0;
        game.loaded_server_cells.insert((203, 23)); // 50,5
        game.loaded_server_cells.insert((204, 23)); // 51,5
        let disabled = Sandbox::parse("VERSION = 6, Zombies = 6, ZombieConfig = { PopulationMultiplier = 0.0 }");
        game.set_sandbox(disabled.clone());
        game.observe_population_chunks().unwrap();
        assert!(game.population_history.cells.is_empty());

        let mut active = disabled.clone();
        active.zombies = ZombiePopulation::Stock {
            selection: nec_game::population::ZombieCount::High,
            multiplier: 1.2,
        };
        active.population_timing.start_multiplier = 1.5;
        active.population_timing.peak_multiplier = 2.;
        game.set_sandbox(active.clone());
        fail();
        assert!(game.observe_population_chunks().is_err());
        assert!(game.population_history.cells.is_empty());
        assert!(game.population_history.centers.is_empty());
        game.observe_population_chunks().unwrap();
        game.observe_population_chunks().unwrap();
        let target = (51, 6);
        assert_eq!(game.population_history.cells.len(), 12);
        assert!(!game.population_history.cells.contains_key(&(51, 7)));
        let row = &game.population_history.cells[&target];
        assert!(row.last_seen.is_empty());
        assert_eq!(row.reserved.as_ref().unwrap().multiplier, 1.2);
        assert!(row.stock_quota.is_none());
        assert!(game.spawned_chunks.is_empty());
        assert_eq!(game.zombies.len(), 0);

        game.retain_population_config();
        game.set_sandbox(disabled.clone());
        game.reload_population_config();
        assert_eq!(game.population_config().zombies.multiplier(), 0.);
        game.world_age = 72.0;
        game.loaded_server_cells.insert((205, 25));
        game.observe_population_chunks().unwrap();
        assert_eq!(game.population_history.cells[&(51, 7)].reserved.as_ref().unwrap().multiplier, 0.);
        let first = chunk_at(target, 0);
        let (_, plan) = game.initial_chunk_population(game.population_config(), first, 0);
        let plan = plan.unwrap();
        let total = plan.initial.iter().sum::<u32>();
        assert!(total > 0);
        assert_eq!(total, active.population_timing.stock_cell_target(plan.base.iter().sum(), 24.0));
        let mut cold = Game::new(game.inventory);
        cold.set_world(data.world.clone());
        cold.set_sandbox(disabled);
        cold.load_population_history().unwrap();
        let (_, saved) = cold.initial_chunk_population(&cold.sandbox, first, 0);
        assert_eq!(saved.as_ref().unwrap().initial, plan.initial);
        cold.commit_ordinary_spawn_batch(vec![], first, saved).unwrap();
        let row = &cold.population_history.cells[&target];
        assert!(row.reserved.is_none());
        assert!(row.stock_quota.is_some());
        assert_eq!(row.initialized_at, Some(24.0));
        let (_, empty) = cold.initial_chunk_population(&active, chunk_at((51, 7), 0), 0);
        assert_eq!(empty.unwrap().initial.iter().sum::<u32>(), 0);
    }

    #[test]
    fn stock_initial_cell_allocation_survives_reload_and_population_changes() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let mut sandbox = data.population.sandbox.clone();
        sandbox.zombies = ZombiePopulation::Stock {
            selection: nec_game::population::ZombieCount::Normal,
            multiplier: 0.65,
        };
        sandbox.population_timing.uniform_distribution = true;
        sandbox.population_timing.start_multiplier = 0.5;
        sandbox.population_timing.peak_multiplier = 2.0;
        sandbox.population_timing.peak_day = 3;
        game.set_sandbox(sandbox.clone());
        let population = Population {
            sandbox: sandbox.clone(),
            ..data.population.clone()
        };
        game.world_age = 24.0;
        let first = (1329, 1283);
        let cell = cell_of(first);
        let first_chunk = data.world.chunk(first.0, first.1).unwrap();
        game.spawn_chunk_zombies(&population, first.0, first.1, &first_chunk);
        let row = &game.population_history.cells[&cell];
        assert_eq!(row.initialized_at, Some(24.0));
        let quota = row.stock_quota.as_ref().unwrap();
        let base_total = quota.base.iter().sum();
        assert!(base_total > 0);
        assert_eq!(
            quota.initial.iter().sum::<u32>(),
            sandbox.population_timing.stock_cell_target(base_total, 24.0)
        );
        let late_index = quota
            .initial
            .iter()
            .enumerate()
            .find(|&(index, count)| index != usize::from(chunk_index(first)) && *count > 0)
            .map(|(index, _)| index)
            .unwrap();
        let late = chunk_at(cell, late_index as u16);
        let expected = quota.initial[late_index];
        let saved_initial = quota.initial.clone();
        let saved_tiles = quota.tiles.clone().unwrap();
        let mut restarted = Game::new(game.inventory);
        restarted.set_world(data.world.clone());
        sandbox.zombies = ZombiePopulation::Stock {
            selection: nec_game::population::ZombieCount::Normal,
            multiplier: 4.0,
        };
        restarted.set_sandbox(sandbox.clone());
        restarted.load_ordinary_zombies().unwrap();
        restarted.load_population_history().unwrap();
        restarted.world_age = 72.0;
        let row = &restarted.population_history.cells[&cell];
        assert_eq!(row.initialized_at, Some(24.0));
        assert_eq!(row.stock_quota.as_ref().unwrap().initial, saved_initial);
        assert_eq!(row.stock_quota.as_ref().unwrap().tiles.as_ref(), Some(&saved_tiles));
        let late_chunk = data.world.chunk(late.0, late.1).unwrap();
        let (actual, new_quota) =
            restarted.initial_chunk_population(&sandbox, late, late_chunk.intensity);
        assert_eq!(actual, expected);
        assert!(new_quota.is_none());
        assert_eq!(restarted.spawn_chunk_zombies(&population, late.0, late.1, &late_chunk), expected as usize);
        let mut streamed: Vec<_> = restarted.zombies.ordinary_ids().into_iter().filter_map(|id| {
            let packet = restarted.zombies.packet(id)?;
            let (x, y) = (packet.x.floor() as i32, packet.y.floor() as i32);
            ((x.div_euclid(8), y.div_euclid(8)) == late).then(|| (x.rem_euclid(8) + y.rem_euclid(8) * 8) as u8)
        }).collect();
        let mut planned = saved_tiles[late_index].clone();
        streamed.sort_unstable();
        planned.sort_unstable();
        assert_eq!(streamed, planned);
    }

    #[test]
    fn a_fully_streamed_old_stock_cell_gets_a_quota_without_replacing_its_zombie() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        let cell = (41, 40);
        let mut old = CellHistory::new(1.0);
        old.last_respawn = 4.0;
        let mut writes = vec![old.write(cell)];
        for index in 0..(CELL_CHUNKS * CELL_CHUNKS) as u16 {
            let (x, y) = chunk_at(cell, index);
            writes.push(StoreWrite::put(Key::Meta(format!("zombie:spawned-chunk:{x},{y}")), vec![1]));
        }
        let mut zombie = nec_proto::zombie::ZombiePacket::new(4, 10637.5, 10267.5);
        zombie.health = 1000;
        game.commit_population_batch(vec![zombie], writes).unwrap();
        let before = game.inventory.store().meta_entries("zombie:ordinary:").unwrap();

        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        let mut sandbox = data.population.sandbox.clone();
        sandbox.zombies = ZombiePopulation::Stock {
            selection: nec_game::population::ZombieCount::Normal,
            multiplier: 0.65,
        };
        sandbox.population_timing.uniform_distribution = true;
        sandbox.population_timing.start_multiplier = 0.5;
        sandbox.population_timing.peak_multiplier = 2.0;
        sandbox.population_timing.peak_day = 3;
        sandbox.population_timing.respawn_hours = 0.0;
        game.set_sandbox(sandbox.clone());
        game.world_age = 80.0;
        assert_eq!(game.load_ordinary_zombies().unwrap(), 1);
        game.load_population_history().unwrap();
        assert!(game.population_history.cells[&cell].stock_quota.is_none());
        game.advance_zombie_population(&data.population);
        let row = &game.population_history.cells[&cell];
        let quota = row.stock_quota.as_ref().unwrap();
        assert_eq!(row.last_respawn, 4.0);
        assert_eq!(row.initialized_at, Some(1.0));
        assert_eq!(quota.initial.iter().sum::<u32>(), sandbox.population_timing.stock_cell_target(quota.base.iter().sum(), 1.0));
        assert_eq!(game.inventory.store().meta_entries("zombie:ordinary:").unwrap(), before);
        assert_eq!(game.zombies.len(), 1);
        let mut reopened = Game::new(game.inventory);
        reopened.load_ordinary_zombies().unwrap();
        reopened.load_population_history().unwrap();
        assert!(reopened.population_history.cells[&cell].stock_quota.is_some());
        assert!(reopened.population_history.quota_upgrades.is_empty());
    }

    #[test]
    fn stock_respawn_uses_ten_even_when_the_legacy_fraction_would_round_to_zero() {
        let mut sandbox = Sandbox::default();
        sandbox.zombies = ZombiePopulation::Stock {
            selection: nec_game::population::ZombieCount::Normal,
            multiplier: 0.65,
        };
        sandbox.population_timing.respawn_multiplier = 0.0;
        assert_eq!(respawn_quota(&sandbox, 184), 10);
        sandbox.zombies = ZombiePopulation::Legacy(1);
        assert_eq!(respawn_quota(&sandbox, 184), 0);
        sandbox.population_timing.respawn_multiplier = 0.025;
        assert_eq!(respawn_quota(&sandbox, 184), 5);
    }

    #[test]
    fn loaded_server_cell_initializes_chunks_outside_the_player_grid() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.set_sandbox(data.population.sandbox.clone());
        let player_chunk = (1329, 1283);
        game.positions.insert(7, (10638.5, 10267.5, 0.0));
        game.set_relevant_range(7, 1);
        game.world_age = 2.0;
        game.advance_zombie_population(&data.population);
        assert_eq!(game.spawned_chunks.len(), OFFSCREEN_CHUNKS_PER_TICK);
        let offscreen = game
            .spawned_chunks
            .iter()
            .copied()
            .find(|&chunk| chunk != player_chunk)
            .unwrap();
        let row = &game.population_history.cells[&cell_of(offscreen)];
        assert_eq!(row.last_seen[&chunk_index(offscreen)], Some(2.0));
        assert!(!game.population_history.visible.contains(&offscreen));

        game.world_age = 2.25;
        game.skew_ms += 1_000;
        game.advance_zombie_population(&data.population);
        assert_eq!(game.spawned_chunks.len(), OFFSCREEN_CHUNKS_PER_TICK * 2);
        let row = &game.population_history.cells[&cell_of(offscreen)];
        assert_eq!(row.last_seen[&chunk_index(offscreen)], Some(2.0));

        game.set_relevant_range(7, 13);
        game.update_loaded_server_cells();
        game.positions.insert(7, (10745.0, 10268.0, 0.0));
        game.update_loaded_server_cells();
        assert!(game.loaded_population_chunks().contains(&player_chunk));
        game.positions.insert(7, (10925.0, 10268.0, 0.0));
        game.update_loaded_server_cells();
        assert!(!game.loaded_population_chunks().contains(&player_chunk));

        game.positions.clear();
        game.loaded_server_cells.clear();
        game.reserve_population_view(7, (10638.5, 10267.5), 13);
        game.update_loaded_server_cells();
        assert!(game.loaded_population_chunks().contains(&player_chunk));
        game.reserve_population_view(7, (10745.0, 10268.0), 13);
        game.update_loaded_server_cells();
        assert!(game.loaded_population_chunks().contains(&player_chunk));
        game.finish_respawn(7);
        game.update_loaded_server_cells();
        assert!(game.loaded_population_chunks().is_empty());
        game.positions.insert(7, (10745.0, 10268.0, 0.0));
        game.update_loaded_server_cells();
        assert!(!game.loaded_population_chunks().contains(&player_chunk));
    }

    #[test]
    fn respawn_waits_for_unseen_chunks_and_commits_the_cell_budget_once() {
        let assets = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 29));
        game.set_world(data.world.clone());
        let mut sandbox = data.population.sandbox.clone();
        sandbox.zombies = ZombiePopulation::Stock {
            selection: nec_game::population::ZombieCount::Normal,
            multiplier: 4.0,
        };
        sandbox.population_timing.start_multiplier = 1.0;
        sandbox.population_timing.peak_multiplier = 1.0;
        sandbox.population_timing.voronoi_noise = false;
        game.set_sandbox(sandbox);
        let cell = (41, 40);
        let intensities = data.world.population_cell(cell.0, cell.1).unwrap();
        let target = |index| {
            Population::target_count(
                &game.sandbox,
                game.zombie_seed,
                chunk_at(cell, index),
                intensities[usize::from(index)],
                2.0,
            )
        };
        let known: Vec<_> = (0..intensities.len() as u16)
            .filter(|&index| target(index) > STOCK_RESPAWN_BATCH)
            .map(|index| chunk_at(cell, index))
            .filter(|&(wx, wy)| {
                data.world
                    .chunk(wx, wy)
                    .is_some_and(|chunk| chunk.squares.iter().any(|square| square.z == 0))
            })
            .take(2)
            .collect();
        let [unseen, watched] = known.as_slice() else {
            panic!("missing respawn fixture chunks")
        };
        let unserved = (0..intensities.len() as u16)
            .filter(|&index| target(index) >= 2)
            .map(|index| chunk_at(cell, index))
            .find(|chunk| !known.contains(chunk))
            .expect("an unserved chunk with a two-zombie reserve");
        let unseen_target = target(chunk_index(*unseen));
        let visited_target = unseen_target + target(chunk_index(*watched));
        let timing = &mut game.sandbox.population_timing;
        timing.respawn_hours = 1.0;
        timing.respawn_unseen_hours = 1.0;
        timing.respawn_multiplier = 0.0;
        game.world_age = 2.0;
        for &(wx, wy) in [unseen, watched] {
            game.commit_ordinary_spawn_batch(Vec::new(), (wx, wy), None)
                .unwrap();
            game.spawned_chunks.insert((wx, wy));
            game.note_population_chunk(wx, wy);
        }
        let watched_position = ((watched.0 * 8) as f32 + 0.5, (watched.1 * 8) as f32 + 0.5);
        game.reserve_population_view(7, watched_position, 1);
        game.observe_population_chunks().unwrap();
        assert!(game.population_history.visible.contains(unseen));
        game.skew_ms += 1_000;
        game.world_age = 3.0;
        game.observe_population_chunks().unwrap();
        let row = &game.population_history.cells[&cell];
        assert_eq!(row.last_seen[&chunk_index(*unseen)], Some(3.0));
        assert_eq!(row.last_seen[&chunk_index(*watched)], None);
        assert!(game.zombies.is_empty());
        // Keep the remaining scheduler assertions on the two seeded chunks.
        game.finish_respawn(7);

        game.world_age = 3.99;
        game.skew_ms += 1_000;
        game.advance_zombie_population(&data.population);
        assert!(game.zombies.is_empty());
        game.world_age = 4.0;
        game.skew_ms += 1_000;
        fail();
        game.advance_zombie_population(&data.population);
        assert!(game.zombies.is_empty());
        assert_eq!(game.population_history.cells[&cell].last_respawn, 2.0);
        // Two zombies moved into an unserved chunk and fit within its initial
        // reserve. Counting them twice would put the deficit below the stock cutoff.
        let unseen_index = chunk_index(*unseen);
        let below_cutoff = std::collections::HashMap::from([
            (*watched, visited_target - STOCK_RESPAWN_BATCH + 1),
            (unserved, 2),
        ]);
        assert_eq!(
            game.respawn_population_cell(
                &data.population,
                cell,
                &[unseen_index],
                &below_cutoff,
                &BTreeSet::new(),
            ),
            Ok(0)
        );
        assert!(game.zombies.is_empty());
        let neighbor = (cell.0 + 1, cell.1 + 1);
        let surplus_chunk = chunk_at(neighbor, 0);
        let mut base = vec![0; CELL_CHUNKS * CELL_CHUNKS];
        base[0] = 1;
        let quota = StockCellQuota {
            initial: base.clone(),
            base,
            tiles: None,
        };
        let mut neighbor_history = CellHistory::new(2.0);
        neighbor_history.stock_quota = Some(quota);
        game.population_history
            .cells
            .insert(neighbor, neighbor_history);
        game.spawned_chunks.insert(surplus_chunk);
        let counts = std::collections::HashMap::from([
            (*watched, visited_target - STOCK_RESPAWN_BATCH),
            (unserved, 2),
            (surplus_chunk, 2),
        ]);
        assert_eq!(
            game.respawn_population_cell(
                &data.population,
                cell,
                &[unseen_index],
                &counts,
                &BTreeSet::new(),
            ),
            Ok(0)
        );
        assert!(game.zombies.is_empty());
        // Loading the neighboring chunk moves its residents out of the
        // virtual count, so they stop consuming the source cell's budget.
        let spawned = game
            .respawn_population_cell(
                &data.population,
                cell,
                &[unseen_index],
                &counts,
                &BTreeSet::from([surplus_chunk]),
            )
            .unwrap();
        assert_eq!(spawned, STOCK_RESPAWN_BATCH as usize);
        assert_eq!(game.zombies.len(), STOCK_RESPAWN_BATCH as usize);
        let population_id = game.zombies.ordinary_ids()[0];
        let mut transient = game.zombies.packet(population_id).unwrap().clone();
        transient.id = i16::MAX;
        game.zombies.insert(transient);
        assert_eq!(game.zombies.len(), STOCK_RESPAWN_BATCH as usize + 1);
        assert_eq!(
            game.zombies.population_by_chunk().get(unseen),
            Some(&STOCK_RESPAWN_BATCH)
        );
        assert!(!game.zombies.population_by_chunk().contains_key(watched));

        game.finish_respawn(7);
        assert!(game.population_history.connect_areas.is_empty());
        game.set_relevant_range(7, 1);
        let (x, y) = watched_position;
        game.positions.insert(7, (x, y, 0.0));
        game.observe_population_chunks().unwrap();
        assert_eq!(
            game.population_history.cells[&cell].last_seen[&chunk_index(*watched)],
            None
        );

        let sandbox = game.sandbox.clone();
        let mut restarted = Game::new(game.inventory);
        restarted.set_world(data.world.clone());
        restarted.set_sandbox(sandbox);
        assert_eq!(
            restarted.load_ordinary_zombies().unwrap(),
            STOCK_RESPAWN_BATCH as usize
        );
        restarted.load_population_history().unwrap();
        // This fixture tests the compatibility path before the queued upgrade.
        restarted.population_history.quota_upgrades.clear();
        assert_eq!(restarted.population_history.cells[&cell].last_respawn, 4.0);
        assert_eq!(
            restarted.population_history.cells[&cell].last_seen[&chunk_index(*watched)],
            Some(4.0)
        );
        restarted.world_age = 4.99;
        restarted.advance_zombie_population(&data.population);
        assert_eq!(restarted.zombies.len(), STOCK_RESPAWN_BATCH as usize);

        // The watched chunk now supplies the cell deficit. The eligible destination
        // can accept replacements at its initial target while its server cell is loaded.
        restarted.world_age = 5.0;
        let counts = std::collections::HashMap::from([
            (*unseen, unseen_target),
            (*watched, visited_target - unseen_target - STOCK_RESPAWN_BATCH),
        ]);
        let eligible = [chunk_index(*unseen)];
        let population = &data.population;
        assert_eq!(
            restarted.respawn_population_cell(
                population,
                cell,
                &eligible,
                &counts,
                &BTreeSet::new()
            ),
            Ok(0)
        );
        assert_eq!(
            restarted.respawn_population_cell(
                population,
                cell,
                &eligible,
                &counts,
                &BTreeSet::from([*unseen])
            ),
            Ok(STOCK_RESPAWN_BATCH as usize)
        );
    }
}
