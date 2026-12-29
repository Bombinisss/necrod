use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use crate::{reader::Reader, Error, Result, CELL_CHUNKS};

type Point = (i32, i32);
const SIDE: i32 = CELL_CHUNKS as i32 * 8;
const TILES: usize = SIDE as usize * SIDE as usize;
const IMPASSABLE: u8 = 0x19;
const NORTH: u8 = 2;
const WEST: u8 = 4;
const BLOCKED: u32 = u32::MAX;
const DIRECTIONS: [Point; 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];

/// Ground-level collision used by the stock zombie population worker.
pub struct PopulationCollision {
    providers: HashMap<Point, Vec<PathBuf>>,
    bounds: (Point, Point),
    cells: Mutex<CellCache>,
}

/// Ground-level collision for chunks changed since the authored map.
#[derive(Clone, Default)]
pub struct PopulationCollisionChanges {
    cells: HashMap<Point, Arc<HashMap<Point, [u8; 64]>>>,
}

impl PopulationCollisionChanges {
    pub fn replace_chunk(&mut self, (x, y): Point, flags: [u8; 64]) {
        let side = CELL_CHUNKS as i32;
        let cell = (x.div_euclid(side), y.div_euclid(side));
        let local = (x.rem_euclid(side), y.rem_euclid(side));
        let chunks = self.cells.entry(cell).or_default();
        if chunks.get(&local) != Some(&flags) {
            Arc::make_mut(chunks).insert(local, flags);
        }
    }

    pub fn agrees_in_cells(&self, other: &Self, cells: &HashSet<Point>) -> bool {
        cells
            .iter()
            .all(|cell| match (self.cells.get(cell), other.cells.get(cell)) {
                (None, None) => true,
                (Some(current), Some(snapshot)) => Arc::ptr_eq(current, snapshot),
                _ => false,
            })
    }
}

pub struct PopulationRoute<'a> {
    map: &'a PopulationCollision,
    changes: &'a PopulationCollisionChanges,
    updated: HashMap<Point, Arc<Region>>,
    visited: HashSet<Point>,
}

#[derive(Default)]
struct CellCache {
    entries: HashMap<Point, Arc<Region>>,
    order: VecDeque<Point>,
}

enum Region {
    Open,
    Blocked,
    Mixed {
        flags: Vec<u8>,
        components: Vec<u32>,
        exits: Vec<Vec<(Point, Point)>>,
    },
}

fn decode(bytes: &[u8], flags: &mut [u8]) -> Result<()> {
    let mut reader = Reader::new(bytes);
    let version = u16::from_be_bytes(reader.bytes(2)?.try_into().unwrap());
    if version != 1 {
        return Err(Error::UnsupportedVersion(i32::from(version)));
    }
    for cy in 0..CELL_CHUNKS {
        for cx in 0..CELL_CHUNKS {
            let tag = reader.bytes(1)?[0];
            let tiles = match tag {
                0 => [0; 64],
                1 => [1; 64],
                2 => reader.bytes(64)?.try_into().unwrap(),
                3 => [8; 64],
                4 => [16; 64],
                5 => continue,
                _ => return Err(Error::Invalid("population collision chunk tag")),
            };
            copy_chunk(flags, (cx, cy), &tiles);
        }
    }
    if reader.remaining() != 0 {
        return Err(Error::Invalid("population collision trailer"));
    }
    Ok(())
}

fn copy_chunk(flags: &mut [u8], (cx, cy): (usize, usize), tiles: &[u8; 64]) {
    for (dy, row) in tiles.chunks_exact(8).enumerate() {
        let offset = (cy * 8 + dy) * SIDE as usize + cx * 8;
        flags[offset..offset + 8].copy_from_slice(row);
    }
}

fn index((x, y): Point) -> usize {
    (x + y * SIDE) as usize
}

fn step_allowed(here: u8, there: u8, (dx, dy): Point) -> bool {
    (here | there) & IMPASSABLE == 0
        && (dx >= 0 || here & WEST == 0)
        && (dx <= 0 || there & WEST == 0)
        && (dy >= 0 || here & NORTH == 0)
        && (dy <= 0 || there & NORTH == 0)
}

fn open_edges((x, y): Point, flags: &mut impl FnMut(Point) -> u8) -> u8 {
    let here = flags((x, y));
    if here & IMPASSABLE != 0 {
        return 0;
    }
    DIRECTIONS
        .iter()
        .enumerate()
        .fold(0u8, |mask, (i, &dir @ (dx, dy))| {
            let there = flags((x + dx, y + dy));
            // Stock checks east and west from the neighbor toward the tested
            // tile, so it only tests the wall edge in those two directions.
            let open = match dx {
                -1 => here & WEST == 0,
                1 => there & WEST == 0,
                _ => step_allowed(here, there, dir),
            };
            mask | (u8::from(open) << i)
        })
}

fn spawnable_square((x, y): Point, flags: &mut impl FnMut(Point) -> u8) -> bool {
    let edges = open_edges((x, y), flags);
    match edges.count_ones() {
        0 => false,
        1 => {
            let i = edges.trailing_zeros() as usize;
            let (dx, dy) = DIRECTIONS[i];
            // Stock rejects a sealed two-square pocket as well as an isolated square.
            open_edges((x + dx, y + dy), flags) != 1 << (i ^ 1)
        }
        _ => true,
    }
}

/// Row-major open and spawnable tile masks for an eight-square chunk.
pub fn population_spawn_masks((wx, wy): Point, mut flags: impl FnMut(Point) -> u8) -> (u64, u64) {
    let (mut open, mut spawnable) = (0, 0);
    for i in 0..64 {
        let at = (wx * 8 + i % 8, wy * 8 + i / 8);
        if flags(at) & IMPASSABLE == 0 {
            open |= 1 << i;
            if spawnable_square(at, &mut flags) {
                spawnable |= 1 << i;
            }
        }
    }
    (open, spawnable)
}

fn edge_tiles() -> &'static [(Point, Point)] {
    static EXITS: OnceLock<Vec<(Point, Point)>> = OnceLock::new();
    EXITS.get_or_init(|| {
        (0..SIDE)
            .flat_map(|i| {
                [
                    ((0, i), (-1, 0)),
                    ((SIDE - 1, i), (1, 0)),
                    ((i, 0), (0, -1)),
                    ((i, SIDE - 1), (0, 1)),
                ]
            })
            .collect()
    })
}

impl Region {
    fn new(flags: Vec<u8>) -> Self {
        if flags.iter().all(|&flag| flag == 0) {
            return Self::Open;
        }
        if flags.iter().all(|&flag| flag & IMPASSABLE != 0) {
            return Self::Blocked;
        }
        let mut components = vec![BLOCKED; TILES];
        let mut exits = Vec::new();
        let mut queue = Vec::new();
        for (i, &flag) in flags.iter().enumerate() {
            if flag & IMPASSABLE != 0 || components[i] != BLOCKED {
                continue;
            }
            let component = exits.len() as u32;
            let mut ports = Vec::new();
            queue.clear();
            queue.push((i as i32 % SIDE, i as i32 / SIDE));
            components[i] = component;
            let mut read = 0;
            while let Some(&(x, y)) = queue.get(read) {
                read += 1;
                let here = flags[index((x, y))];
                for dir @ (dx, dy) in DIRECTIONS {
                    let to @ (tx, ty) = (x + dx, y + dy);
                    if !(0..SIDE).contains(&tx) || !(0..SIDE).contains(&ty) {
                        ports.push(((x, y), dir));
                        continue;
                    }
                    let i = index(to);
                    if components[i] == BLOCKED && step_allowed(here, flags[i], dir) {
                        components[i] = component;
                        queue.push(to);
                    }
                }
            }
            exits.push(ports);
        }
        Self::Mixed {
            flags,
            components,
            exits,
        }
    }

    fn component(&self, at: Point) -> u32 {
        match self {
            Self::Open => 0,
            Self::Blocked => BLOCKED,
            Self::Mixed { components, .. } => components[index(at)],
        }
    }

    fn flags(&self, at: Point) -> u8 {
        match self {
            Self::Open => 0,
            Self::Blocked => 1,
            Self::Mixed { flags, .. } => flags[index(at)],
        }
    }

    fn exits(&self, component: u32) -> &[(Point, Point)] {
        match self {
            Self::Open => edge_tiles(),
            Self::Blocked => &[],
            Self::Mixed { exits, .. } => &exits[component as usize],
        }
    }
}

fn position((x, y): Point) -> (Point, Point) {
    (
        (x.div_euclid(SIDE), y.div_euclid(SIDE)),
        (x.rem_euclid(SIDE), y.rem_euclid(SIDE)),
    )
}

fn parse_cell_name(name: &str) -> Option<Point> {
    let (x, y) = name.split_once('_')?;
    let valid = |axis: i32| i16::try_from(axis).is_ok();
    let cell = (x.parse().ok()?, y.parse().ok()?);
    (valid(cell.0) && valid(cell.1)).then_some(cell)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_spawn_mask_rejects_isolated_squares_and_two_square_pockets() {
        let open = |(x, y)| {
            if y == 0 && (0..=1).contains(&x) {
                u8::from(x == 0) * WEST
            } else {
                7
            }
        };
        assert_eq!(population_spawn_masks((0, 0), open), (3, 0));
        let open = |(x, y)| {
            if y == 0 && (0..=2).contains(&x) {
                u8::from(x == 0) * WEST
            } else {
                7
            }
        };
        assert_eq!(population_spawn_masks((0, 0), open), (7, 7));
    }

    #[test]
    fn live_collision_changes_a_route_in_an_intermediate_cell() {
        let map = PopulationCollision {
            providers: HashMap::new(),
            bounds: ((0, 0), (3 * SIDE, SIDE)),
            cells: Default::default(),
        };
        let original = PopulationCollisionChanges::default();
        let mut original_route = map.route(&original);
        let origin = (0, 4);
        let anchor = (3 * SIDE - 1, 4);
        assert!(original_route.connects(origin, anchor));
        let visited = original_route.visited_cells();

        let mut changed = original.clone();
        changed.replace_chunk((0, 32), [1; 64]);
        assert!(changed.agrees_in_cells(&original, &visited));
        for y in 0..32 {
            changed.replace_chunk((40, y), [1; 64]);
        }
        assert!(!changed.agrees_in_cells(&original, &visited));
        assert!(!map.route(&changed).connects(origin, anchor));
        let mut gap = [1; 64];
        gap[32..40].fill(0);
        changed.replace_chunk((40, 0), gap);
        assert!(map.route(&changed).connects(origin, anchor));
    }

    #[test]
    fn stock_collision_connects_muldraugh_to_the_same_side_of_the_river() {
        let media =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/maps/Muldraugh, KY");
        let collision = PopulationCollision::open(&[media]).expect("stock collision assets");
        let ((x0, _), (_, y1)) = collision.bounds();
        let anchor = (10499, 10242);
        let changes = PopulationCollisionChanges::default();
        let mut route = collision.route(&changes);
        assert!(route.is_walkable(anchor));
        assert!(!route.connects((x0, 953), anchor));
        let origin = (10499, y1 - 1);
        assert!(route.is_walkable(origin));
        assert!(route.connects(origin, anchor));
    }
}

impl PopulationCollision {
    pub(crate) fn open(maps: &[PathBuf]) -> Option<Self> {
        let mut providers: HashMap<Point, Vec<PathBuf>> = HashMap::new();
        let mut headers = Vec::new();
        for map in maps.iter().rev() {
            let mut has_headers = false;
            let mut has_collision = false;
            for file in fs::read_dir(map).ok()?.flatten() {
                let name = file.file_name();
                let Some(name) = name.to_str() else { continue };
                if let Some(cell) = name.strip_suffix(".lotheader").and_then(parse_cell_name) {
                    headers.push(cell);
                    has_headers = true;
                }
                if let Some(cell) = name
                    .strip_prefix("chunkdata_")
                    .and_then(|name| name.strip_suffix(".bin"))
                    .and_then(parse_cell_name)
                {
                    providers.entry(cell).or_default().push(file.path());
                    has_collision = true;
                }
            }
            if has_headers && !has_collision {
                return None;
            }
        }
        if providers.is_empty() {
            return None;
        }
        let lower = (
            headers.iter().map(|p| p.0).min()? * SIDE,
            headers.iter().map(|p| p.1).min()? * SIDE,
        );
        let upper = (
            (headers.iter().map(|p| p.0).max()? + 1) * SIDE,
            (headers.iter().map(|p| p.1).max()? + 1) * SIDE,
        );
        Some(Self {
            providers,
            bounds: (lower, upper),
            cells: Default::default(),
        })
    }

    /// Inclusive lower and exclusive upper world tile bounds.
    pub fn bounds(&self) -> (Point, Point) {
        self.bounds
    }

    fn contains(&self, (x, y): Point) -> bool {
        let ((x0, y0), (x1, y1)) = self.bounds;
        (x0..x1).contains(&x) && (y0..y1).contains(&y)
    }

    fn load(&self, cell: Point) -> Arc<Region> {
        let mut cache = self.cells.lock().unwrap();
        if let Some(region) = cache.entries.get(&cell) {
            return region.clone();
        }
        let region = Arc::new(
            self.load_flags(cell)
                .map(Region::new)
                .unwrap_or(Region::Open),
        );
        if cache.order.len() == 128 {
            if let Some(old) = cache.order.pop_front() {
                cache.entries.remove(&old);
            }
        }
        cache.order.push_back(cell);
        cache.entries.insert(cell, region.clone());
        region
    }

    fn load_flags(&self, cell: Point) -> Option<Vec<u8>> {
        let paths = self.providers.get(&cell)?;
        let mut flags = vec![0; TILES];
        for path in paths {
            if let Err(error) = fs::read(path)
                .map_err(Error::from)
                .and_then(|bytes| decode(&bytes, &mut flags))
            {
                eprintln!("population collision {}: {error}", path.display());
                flags.fill(1);
                break;
            }
        }
        Some(flags)
    }

    /// Read authored flags without building the world route graph on the game thread.
    pub fn initial_spawn_masks(&self, chunks: &[Point]) -> Vec<(u64, u64)> {
        let mut cells = HashMap::new();
        chunks
            .iter()
            .map(|&chunk| {
                population_spawn_masks(chunk, |at| {
                    if !self.contains(at) {
                        return 1;
                    }
                    let (cell, local) = position(at);
                    cells
                        .entry(cell)
                        .or_insert_with(|| self.load_flags(cell))
                        .as_ref()
                        .map_or(0, |flags| flags[index(local)])
                })
            })
            .collect()
    }

    pub fn route<'a>(&'a self, changes: &'a PopulationCollisionChanges) -> PopulationRoute<'a> {
        PopulationRoute {
            map: self,
            changes,
            updated: HashMap::new(),
            visited: HashSet::new(),
        }
    }
}

impl PopulationRoute<'_> {
    fn load(&mut self, cell: Point) -> Arc<Region> {
        self.visited.insert(cell);
        let Some(chunks) = self.changes.cells.get(&cell) else {
            return self.map.load(cell);
        };
        self.updated
            .entry(cell)
            .or_insert_with(|| {
                let base = self.map.load(cell);
                let mut flags = match base.as_ref() {
                    Region::Open => vec![0; TILES],
                    Region::Blocked => vec![1; TILES],
                    Region::Mixed { flags, .. } => flags.clone(),
                };
                for (&(cx, cy), tiles) in chunks.iter() {
                    copy_chunk(&mut flags, (cx as usize, cy as usize), tiles);
                }
                Arc::new(Region::new(flags))
            })
            .clone()
    }

    pub fn visited_cells(self) -> HashSet<Point> {
        self.visited
    }

    pub fn is_walkable(&mut self, at: Point) -> bool {
        if !self.map.contains(at) {
            return false;
        }
        let (cell, local) = position(at);
        self.load(cell).component(local) != BLOCKED
    }

    /// Search connected regions across map cells. Cardinal connections also
    /// cover stock's diagonals since each diagonal requires all four cardinal edges.
    pub fn connects(&mut self, from: Point, to: Point) -> bool {
        if !self.map.contains(from) || !self.map.contains(to) {
            return false;
        }
        let (source, entrance) = position(from);
        let (target, exit) = position(to);
        let begin = self.load(source).component(entrance);
        let end = self.load(target).component(exit);
        if begin == BLOCKED || end == BLOCKED {
            return false;
        }
        let distance = |(x, y): Point| x.abs_diff(target.0) + y.abs_diff(target.1);
        let mut queue = BinaryHeap::from([(Reverse(distance(source)), source, begin)]);
        let mut seen = HashSet::from([(source, begin)]);
        while let Some((_, cell @ (cx, cy), component)) = queue.pop() {
            if cell == target && component == end {
                return true;
            }
            let region = self.load(cell);
            let adjacent = DIRECTIONS.map(|(dx, dy)| {
                let p = (cx + dx, cy + dy);
                self.map
                    .contains((p.0 * SIDE, p.1 * SIDE))
                    .then(|| self.load(p))
            });
            for &(at @ (x, y), dir @ (dx, dy)) in region.exits(component) {
                let i = match dir {
                    (-1, 0) => 0,
                    (1, 0) => 1,
                    (0, -1) => 2,
                    _ => 3,
                };
                let Some(next) = &adjacent[i] else { continue };
                let there = ((x + dx).rem_euclid(SIDE), (y + dy).rem_euclid(SIDE));
                let neighbor = (cx + dx, cy + dy);
                let next_component = next.component(there);
                if next_component != BLOCKED
                    && step_allowed(region.flags(at), next.flags(there), dir)
                    && seen.insert((neighbor, next_component))
                {
                    queue.push((Reverse(distance(neighbor)), neighbor, next_component));
                }
            }
        }
        false
    }
}
