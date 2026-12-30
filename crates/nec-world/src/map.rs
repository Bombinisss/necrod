//! The world as the installed map files describe it: chunk `(wx, wy)` in, the
//! squares and their sprite ids out.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use crate::cell::{CellHeader, LotPack, CELL_CHUNKS};
use crate::reader::{Error, Result};
use crate::stock_nature::{StockNature, GENERATED_INDEX};
use crate::tiles::{TileTable, WallOverlay};

/// Keep a bounded FIFO for adjacent and recently vacated terrain. Occupied
/// cells have a separate allowance so dispersed players do not evict each
/// other's lotpacks every simulation pass.
const CACHED_CELLS: usize = 16;
const MAX_OCCUPIED_CELLS: usize = 1_000;

/// Tombstone for a plant that grew on a bare square after map generation.
/// Outside both authored slots and the bounded imported nature range.
pub const REMOVED_GROWTH: usize = 0xffff;

fn growth_cleared(entries: &[RemovedMapObject], at: (i32, i32, i32)) -> bool {
    entries.iter().any(|e| e.square == at && e.authored_index == REMOVED_GROWTH)
}

/// One square ready for the wire: sprite ids, floor first.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChunkSquare {
    pub x: u8,
    pub y: u8,
    pub z: i32,
    pub sprites: Vec<i32>,
    /// The floor's object index and attached overlay sprites in authored order.
    pub floor_overlays: Option<(usize, Vec<i32>)>,
    /// Indices formerly occupied by overlays or replaceable nature in Necrod saves.
    pub removed_object_indices: Vec<usize>,
    /// Final nature appearance from an import or a post-erosion grass replacement.
    pub stock_nature: bool,
    /// Imported category bound to its live slot, including any panel shifts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stock_plant: Option<Box<crate::StockPlant>>,
    /// Wall details, countertop caps and authored attachments of nature objects.
    pub object_attachments: Vec<(usize, Vec<i32>)>,
    /// WorldGen has already selected the replacement on this square.
    pub forest_replacement: bool,
    /// Original tile slot and sprite for the first removable wall vine.
    pub wall_vine: Option<(usize, i32)>,
    /// Original compact index and final index of a plant reappended by erosion.
    pub moved_plant: Option<(usize, usize)>,
    /// Live positions of the leading topology rows inserted among map objects.
    /// Indexed by local topology slot. The chunk encoder fills these slots.
    pub panel_slots: Vec<usize>,
    pub generated_nature: usize,
    /// The name of the room the square is in (`kitchen`, `bedroom`, ...), or
    /// `None` outdoors. Loot tables are chosen by it.
    pub room: Option<String>,
}

impl ChunkSquare {
    pub fn authored_len(&self) -> usize {
        self.sprites.len() - self.panel_slots.len()
    }

    pub fn dynamic_index(&self, local: usize) -> usize {
        self.panel_slots.get(local).copied().unwrap_or_else(|| self.authored_len() + local)
    }

    pub fn dynamic_slot(&self, live: usize) -> Option<usize> {
        if live >= self.sprites.len() {
            Some(live - self.authored_len())
        } else {
            self.panel_slots.iter().position(|&i| i == live)
        }
    }

    fn with_panels(&self, mut index: usize) -> usize {
        // Slots are in topology order, which can differ from spatial order.
        if index >= self.authored_len() {
            return self.dynamic_index(index - self.authored_len());
        }
        let original = index;
        loop {
            let next = original + self.panel_slots.iter().filter(|&&i| i <= index).count();
            if next == index { return index; }
            index = next;
        }
    }

    fn insert_panels(&mut self, tiles: &TileTable, sides: &[u8]) {
        use crate::{DoorKind, ObjectClass};
        for &side in sides {
            let north = side == 0;
            let slot = if side == 8 {
                // A stair already occupies the square when addFloor appends its deck.
                self.sprites.iter().position(|&id| tiles.is_floor(id))
            } else if matches!(side, 0 | 6) {
                self.sprites.iter().rposition(|&id| match tiles.class_of(id) {
                    Some(ObjectClass::Window(w)) => w.north == north,
                    Some(ObjectClass::Door(d)) => d.kind == DoorKind::Plain && d.north == north,
                    Some(ObjectClass::WindowFrame { north: n }) => *n == north,
                    _ => false,
                }).map(|i| i + 1)
            } else {
                let edge = if side == 2 { 1 } else { 3 };
                self.sprites.iter().position(|&id| id.rem_euclid(4) == edge
                    && matches!(tiles.class_of(id), Some(ObjectClass::Curtain { .. })))
                    .or_else(|| self.sprites.iter().rposition(|&id| tiles.is_floor(id)).map(|i| i + 1))
            }.unwrap_or(self.sprites.len());
            if slot == self.sprites.len() && sides.len() == 1 { return; }
            let shift = |i: &mut usize| *i += usize::from(*i >= slot);
            for (i, _) in &mut self.object_attachments { shift(i); }
            if let Some(plant) = &mut self.stock_plant { shift(&mut plant.slot); }
            if let Some((i, _)) = &mut self.floor_overlays { shift(i); }
            for i in &mut self.panel_slots { shift(i); }
            self.panel_slots.push(slot);
            self.sprites.insert(slot, i32::MIN);
        }
    }

    /// The lone generated tree on bare ground belongs to erosion. Its
    /// identity survives sprite changes and is separate from import slots.
    pub fn has_grown_tree(&self) -> bool {
        self.generated_nature == 1 && !self.stock_nature && !self.forest_replacement
    }

    pub fn legacy_object_index(&self, mut index: usize) -> usize {
        if let Some(local) = self.dynamic_slot(index) {
            index = self.authored_len() + local;
        } else {
            index -= self.panel_slots.iter().filter(|&&i| i < index).count();
        }
        let first_generated = self.authored_len() - self.generated_nature;
        if self.generated_nature != 0 && index >= first_generated {
            if index < self.authored_len() {
                if self.has_grown_tree() { return REMOVED_GROWTH; }
                let mut slot = GENERATED_INDEX + index - first_generated;
                for &removed in self.removed_object_indices.iter().filter(|&&i| i >= GENERATED_INDEX)
                {
                    if removed > slot { break; }
                    slot += 1;
                }
                return slot;
            }
            index -= self.generated_nature;
        }
        if let Some((from, to)) = self.moved_plant {
            if index == to {
                index = from;
            } else if (from..to).contains(&index) {
                index += 1;
            }
        }
        for &removed in &self.removed_object_indices {
            if removed > index {
                break;
            }
            index += 1;
        }
        index
    }

    pub fn live_object_index(&self, legacy: usize) -> Option<usize> {
        let first_generated = self.authored_len() - self.generated_nature;
        if legacy >= GENERATED_INDEX {
            if self.has_grown_tree() {
                return (legacy == REMOVED_GROWTH).then(|| self.with_panels(first_generated));
            }
            let first = self.removed_object_indices.partition_point(|&i| i < GENERATED_INDEX);
            let skipped = self.removed_object_indices[first..].binary_search(&legacy).err()?;
            let offset = legacy - GENERATED_INDEX - skipped;
            return (offset < self.generated_nature).then_some(self.with_panels(first_generated + offset));
        }
        let removed_before = self.removed_object_indices.binary_search(&legacy).err()?;
        let mut index = legacy - removed_before;
        if let Some((from, to)) = self.moved_plant {
            if index == from {
                index = to;
            } else if (from + 1..=to).contains(&index) {
                index -= 1;
            }
        }
        Some(self.with_panels(index + usize::from(index >= first_generated) * self.generated_nature))
    }

    pub fn has_index_remapping(&self) -> bool {
        !self.panel_slots.is_empty() || self.moved_plant.is_some() || self.generated_nature != 0 || !self.removed_object_indices.is_empty()
    }
}

#[cfg(test)]
#[test]
fn nature_indices_do_not_reassign_preexisting_records() {
    let square = ChunkSquare {
        x: 0,
        y: 0,
        z: 0,
        sprites: vec![10, 11, 12, 13, 14],
        floor_overlays: None,
        removed_object_indices: vec![1, 3],
        stock_nature: true,
        object_attachments: Vec::new(), wall_vine: None, forest_replacement: false,
        moved_plant: None,
        panel_slots: Vec::new(),
        stock_plant: None, generated_nature: 2,
        room: None,
    };
    // Raw authored positions 0, 2, 4; two stock-generated props; then dynamic objects.
    for (live, saved) in [0, 2, 4, GENERATED_INDEX, GENERATED_INDEX + 1, 5, 6]
        .into_iter()
        .enumerate()
    {
        assert_eq!(square.legacy_object_index(live), saved);
        assert_eq!(square.live_object_index(saved), Some(live));
    }
    assert_eq!(square.live_object_index(1), None);
    assert_eq!(square.live_object_index(3), None);
    assert_eq!(square.live_object_index(GENERATED_INDEX + 2), None);

    let mut shifted = square;
    shifted.sprites.insert(1, i32::MIN);
    shifted.sprites.insert(4, i32::MIN);
    shifted.panel_slots = vec![4, 1];
    for (live, saved) in [0, 6, 2, 4, 5, GENERATED_INDEX, GENERATED_INDEX + 1, 7]
        .into_iter().enumerate()
    {
        assert_eq!(shifted.legacy_object_index(live), saved);
        assert_eq!(shifted.live_object_index(saved), Some(live));
    }
}

/// What looking a chunk up found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkLookup {
    /// No map covers it.
    NoMap,
    /// A map covers it and its files could not be read.
    Failed(String),
    Chunk(Chunk),
}

/// A chunk's content.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Chunk {
    /// Generated outside a lotpack, with floor transitions pending.
    pub wilderness: bool,
    pub squares: Vec<ChunkSquare>,
    /// Tiles whose name no loaded definition file knows; they are left out.
    pub unresolved: usize,
    /// The chunk's zombie intensity from the cell header (`M5-ZOMBIES.md` 6b).
    pub intensity: u8,
}

const CELL_SIDE: i32 = CELL_CHUNKS as i32 * 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BuildingId {
    pub cell: (i32, i32),
    pub index: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SurfaceMark {
    Grime,
    Graffiti,
}

impl SurfaceMark {
    pub fn matches(self, tiles: &crate::TileTable, sprite: i32) -> bool {
        match self {
            Self::Grime => tiles.is_grime(sprite),
            Self::Graffiti => tiles.is_graffiti(sprite),
        }
    }
}

#[derive(Default)]
struct PanelLayout {
    editor: Option<Arc<HashMap<(u8, u8, i32), EditorTiles>>>,
    cleaned: HashMap<(u8, u8, i32), [bool; 2]>,
    floors: HashMap<(u8, u8, i32), i32>,
    dirt_edges: HashMap<(u8, u8, i32), Vec<i32>>,
    revision: usize,
    squares: HashMap<(u8, u8, i32), Vec<u8>>,
}

#[derive(Clone, Default)]
struct EditorTiles {
    added: Vec<i32>,
    replacements: HashMap<usize, (i32, i32)>,
}

impl EditorTiles {
    fn resolve(&self, slot: usize, sprite: i32) -> i32 {
        self.replacements.get(&slot)
            .filter(|(original, _)| *original == sprite)
            .map_or(sprite, |&(_, current)| current)
    }
}

mod room_index;
use room_index::RoomIndex;

struct Cell {
    header: CellHeader,
    rooms: RoomIndex,
    pack: LotPack,
    bounds: Vec<Option<(i32, i32, i32, i32)>>,
    map_index: usize,
}

type CellAt = (i32, i32);
type RoomId = (CellAt, usize);

pub(crate) struct CrossingRoom {
    id: RoomId,
    map_index: usize,
    level: i32,
    name: Arc<str>,
    /// Half-open rectangle in world coordinates.
    bounds: (i64, i64, i64, i64),
}

impl CrossingRoom {
    fn contains(&self, x: i32, y: i32, z: i32) -> bool {
        let (x0, y0, x1, y1) = self.bounds;
        let (x, y) = (i64::from(x), i64::from(y));
        z == self.level && x0 <= x && x < x1 && y0 <= y && y < y1
    }
}

/// Changes to authored outdoor squares in a generation region.
#[derive(Default)]
pub struct ForestLayout {
    /// Grass added after erosion during stock tree thinning.
    pub blended_grass: std::collections::HashSet<(i32, i32)>,
    /// Ground seen by initial erosion before wilderness edge blending.
    pub pre_blend: HashMap<(i32, i32), i32>,
    /// None clears an authored plant. A new trunk may land on bare ground.
    pub vegetation: HashMap<(i32, i32), Option<i32>>,
    /// (authored floor, replacement) preserves the original save slot.
    pub floors: HashMap<(i32, i32), (i32, i32)>,
}
type ForestGenerator = dyn Fn(&WorldMap, i32, i32) -> Arc<ForestLayout> + Send + Sync;

type Growth = dyn Fn(i32, i32, i32, &mut Chunk) + Send + Sync;
type WildernessGenerator = dyn Fn(i32, i32) -> Chunk + Send + Sync;
pub struct WorldMap {
    stashes: crate::stashes::Catalog,
    basements: std::sync::OnceLock<crate::basements::Layout>,
    growth: std::sync::OnceLock<Box<Growth>>,
    growth_tick: std::sync::atomic::AtomicI32,
    wilderness: std::sync::OnceLock<Box<WildernessGenerator>>,
    forest: std::sync::OnceLock<Box<ForestGenerator>>,
    /// Directories under `media/maps`, in the order of the map list.
    maps: Vec<PathBuf>,
    tiles: TileTable,
    cells: Mutex<Cache>,
    large_buildings: Vec<BuildingId>,
    crossing_rooms: HashMap<CellAt, Vec<CrossingRoom>>,
    authored_bounds: [i32; 4],
    stock_nature: StockNature,
    potted_plants: Option<PottedPlants>,
    population_collision: std::sync::OnceLock<Option<crate::PopulationCollision>>,
    panels: RwLock<HashMap<(i32, i32), PanelLayout>>,
    removed_objects: RwLock<HashMap<(i32, i32), Vec<RemovedMapObject>>>,
}

// A synchronous storage batch repeatedly resolves the same authored indices.
// Keep its terrain snapshot local to that reader, including on early return.
struct SquareReads {
    map: *const WorldMap,
    chunks: HashMap<(i32, i32), Option<Chunk>>,
}

thread_local! {
    static READS: std::cell::RefCell<Option<SquareReads>> = const { std::cell::RefCell::new(None) };
}

struct RestoreReads(Option<SquareReads>);

impl Drop for RestoreReads {
    fn drop(&mut self) {
        READS.set(self.0.take());
    }
}

impl WorldMap {
    pub fn stashes(&self) -> &crate::stashes::Catalog {
        &self.stashes
    }

    /// Share chunk decoding across square lookups. End the batch before
    /// publishing changes to terrain, growth or authored object indices.
    pub fn with_square_reads<T>(&self, read: impl FnOnce() -> T) -> T {
        let _restore = RestoreReads(READS.replace(Some(SquareReads {
            map: self,
            chunks: HashMap::new(),
        })));
        read()
    }
}

// MapObjects.OnNewWithSprite applies only on first materialization. A
// replacement callback must not change an object already seen by a reader.
struct PottedPlants {
    seed: u64,
    placeholder: i32,
    state: Mutex<PlantState>,
}

struct PlantState {
    choices: Vec<i32>,
    assigned: HashMap<((i32, i32, i32), usize), i32>,
}

/// A destroyed or moved map-authored object. The index is in the original
/// terrain, before floor overlays, nature and other removals are applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemovedMapObject {
    pub square: (i32, i32, i32),
    pub authored_index: usize,
    pub sprite: i32,
}

#[derive(Default)]
struct Cache {
    cells: HashMap<(i32, i32), Option<Arc<Cell>>>,
    // Only resident cells outside occupied are in the FIFO.
    order: VecDeque<CellAt>,
    occupied: HashSet<CellAt>,
}

impl Cache {
    fn trim(&mut self) {
        while self.order.len() > CACHED_CELLS {
            let oldest = self.order.pop_front().unwrap();
            self.cells.remove(&oldest);
        }
    }

    fn insert(&mut self, key: CellAt, loaded: Option<Arc<Cell>>) {
        if !self.occupied.contains(&key) {
            self.order.push_back(key);
        }
        self.cells.insert(key, loaded);
        self.trim();
    }
}

impl WorldMap {
    /// Keep the current player cells hot without reading any files here.
    /// A departing player releases the reservation on the next refresh.
    /// Held Arc readers remain safe across eviction, including unload.
    pub fn set_occupied_squares(&self, squares: impl IntoIterator<Item = (i32, i32)>) {
        let mut occupied = HashSet::new();
        for (x, y) in squares {
            occupied.insert((x.div_euclid(CELL_SIDE), y.div_euclid(CELL_SIDE)));
            if occupied.len() == MAX_OCCUPIED_CELLS {
                break;
            }
        }
        let mut cache = self.cells.lock().unwrap_or_else(|e| e.into_inner());
        if cache.occupied == occupied {
            return;
        }
        let old = std::mem::replace(&mut cache.occupied, occupied);
        let Cache { cells, order, occupied } = &mut *cache;
        order.retain(|key| !occupied.contains(key));
        for key in old.difference(occupied) {
            if cells.contains_key(key) {
                order.push_back(*key);
            }
        }
        cache.trim();
    }

    /// Open the maps named in `game_map` (`;`-separated, as in a server's `Map=`)
    /// under `<media>/maps`, with the tile definitions from
    /// `<media>/tile_definitions`.
    pub fn open(media: &Path, game_map: &str) -> Result<Self> {
        let maps: Vec<_> = game_map
            .split(';')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| media.join("maps").join(name))
            .filter(|path| path.is_dir())
            .collect();
        let tiles = TileTable::load_dir(&media.join("tile_definitions"))?;
        let mut large_buildings = Vec::new();
        let (crossing_rooms, authored_bounds) = index_crossing_rooms(&maps, &mut large_buildings);
        Ok(Self {
            basements: Default::default(),
            stashes: crate::stashes::load(media)?,
            maps,
            tiles,
            cells: Mutex::new(Cache::default()),
            large_buildings,
            crossing_rooms,
            authored_bounds,
            wilderness: std::sync::OnceLock::new(),
            growth: Default::default(),
            growth_tick: Default::default(),
            forest: Default::default(),
            stock_nature: StockNature::default(),
            potted_plants: None,
            population_collision: Default::default(),
            panels: RwLock::default(),
            removed_objects: RwLock::default(),
        })
    }

    /// A world with no maps: every chunk is `None`. For tests and for servers
    /// started without map data.
    pub fn empty() -> Self {
        Self {
            basements: Default::default(),
            wilderness: std::sync::OnceLock::new(),
            growth: Default::default(),
            growth_tick: Default::default(),
            stashes: Default::default(),
            maps: Vec::new(),
            tiles: TileTable::default(),
            cells: Mutex::new(Cache::default()),
            large_buildings: Vec::new(),
            crossing_rooms: HashMap::new(),
            authored_bounds: [0, 0, 1, 1],
            forest: Default::default(),
            stock_nature: StockNature::default(),
            potted_plants: None,
            population_collision: Default::default(),
            panels: RwLock::default(),
            removed_objects: RwLock::default(),
        }
    }

    pub fn set_potted_plants(&mut self, seed: u64, placeholder: i32, choices: Vec<i32>) {
        if !choices.is_empty() {
            self.potted_plants = Some(PottedPlants {
                seed,
                placeholder,
                state: Mutex::new(PlantState { choices, assigned: HashMap::new() }),
            });
        }
    }

    pub fn plant_placeholder(&self) -> Option<i32> {
        self.potted_plants.as_ref().map(|plants| plants.placeholder)
    }

    pub fn replace_plant_choices(&self, choices: Vec<i32>) {
        if let Some(plants) = &self.potted_plants {
            if !choices.is_empty() {
                plants.state.lock().unwrap_or_else(|e| e.into_inner()).choices = choices;
            }
        }
    }

    // Stock rolls once on creation. Use a stable world and original slot
    // so the same sprite is seen by every reader, including later pickups.
    fn plant_variant(&self, (x, y, z): (i32, i32, i32), index: usize, sprite: i32) -> i32 {
        let Some(plants) = &self.potted_plants else { return sprite };
        if sprite != plants.placeholder {
            return sprite;
        }
        let mut state = plants.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = ((x, y, z), index);
        if let Some(&assigned) = state.assigned.get(&key) {
            return assigned;
        }
        let mut h = plants.seed ^ ((x as u64) << 32) ^ ((y as u64) << 16)
            ^ ((z as u8 as u64) << 8) ^ index as u64;
        h = (h ^ (h >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        h = (h ^ (h >> 27)).wrapping_mul(0x94d049bb133111eb);
        let picked = state.choices[((h ^ (h >> 31)) % state.choices.len() as u64) as usize];
        state.assigned.insert(key, picked);
        picked
    }

    pub fn tiles(&self) -> &TileTable {
        &self.tiles
    }

    /// IsoMetaGrid expands the authored rectangle to include the generated map.
    pub fn meta_bounds(&self, generated: [i32; 4]) -> [i32; 4] {
        let [x0, y0, x1, y1] = self.authored_bounds;
        [x0.min(generated[0]), y0.min(generated[1]), x1.max(generated[2]), y1.max(generated[3])]
    }

    pub fn population_collision(&self) -> Option<&crate::PopulationCollision> {
        self.population_collision
            .get_or_init(|| crate::PopulationCollision::open(&self.maps))
            .as_ref()
    }

    pub fn record_removed_object(&self, object: RemovedMapObject) {
        let (x, y, _) = object.square;
        let mut entries = self
            .removed_objects
            .write()
            .unwrap_or_else(|err| err.into_inner());
        let chunk = entries
            .entry((x.div_euclid(8), y.div_euclid(8)))
            .or_default();
        if !chunk.contains(&object) {
            chunk.push(object);
        }
    }

    /// Brush-created doors and windows use normal map-object state and keys.
    /// Keep their original slots even after demolition, like the lotpack.
    pub fn set_editor_tiles(&self, (x, y, z): (i32, i32, i32), sprites: Vec<i32>) {
        let mut chunks = self.panels.write().unwrap_or_else(|e| e.into_inner());
        let layout = chunks.entry((x.div_euclid(8), y.div_euclid(8))).or_default();
        let editor = Arc::make_mut(layout.editor.get_or_insert_with(Default::default));
        let key = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z);
        let row = editor.entry(key).or_default();
        if row.added != sprites {
            row.added = sprites;
            layout.revision += 1;
        }
    }

    /// Stable import slots survive a neighboring object's removal. A changed
    /// map with a different source tile must never inherit the old edit.
    pub fn replace_editor_sprites(&self, edits: &[((i32, i32, i32), usize, i32, i32)]) {
        let mut chunks = self.panels.write().unwrap_or_else(|e| e.into_inner());
        for &((x, y, z), slot, original, current) in edits {
            let layout = chunks.entry((x.div_euclid(8), y.div_euclid(8))).or_default();
            let editor = Arc::make_mut(layout.editor.get_or_insert_with(Default::default));
            let row = editor.entry((x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z)).or_default();
            if original == current {
                row.replacements.remove(&slot);
            } else {
                row.replacements.insert(slot, (original, current));
            }
            layout.revision += 1;
        }
    }

    /// Remove a constructed landing and invalidate the streamed chunk layout.
    pub fn clear_built_floor(&self, (x, y, z): (i32, i32, i32)) {
        let mut chunks = self.panels.write().unwrap_or_else(|e| e.into_inner());
        if let Some(layout) = chunks.get_mut(&(x.div_euclid(8), y.div_euclid(8))) {
            if layout.floors.remove(&(x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z)).is_some() {
                layout.revision += 1;
            }
        }
    }

    /// Replace the terrain before computing growth or panel positions. Keep
    /// the original floor slot stable for the objects standing on the floor.
    pub fn set_built_floor(&self, (x, y, z): (i32, i32, i32), sprite: i32) {
        let mut chunks = self.panels.write().unwrap_or_else(|e| e.into_inner());
        let layout = chunks.entry((x.div_euclid(8), y.div_euclid(8))).or_default();
        let key = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z);
        let cleared = layout.dirt_edges.remove(&key).is_some();
        if layout.floors.insert(key, sprite) != Some(sprite) || cleared {
            layout.revision += 1;
        }
    }

    /// Attach the dirt transition sprites without allocating new object slots.
    pub fn set_dirt_edges(&self, (x, y, z): (i32, i32, i32), edges: Vec<i32>) {
        let mut chunks = self.panels.write().unwrap_or_else(|e| e.into_inner());
        let layout = chunks.entry((x.div_euclid(8), y.div_euclid(8))).or_default();
        let key = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z);
        if layout.dirt_edges.get(&key) != Some(&edges) {
            layout.dirt_edges.insert(key, edges);
            layout.revision += 1;
        }
    }

    pub fn clean_surface(&self, (x, y, z): (i32, i32, i32), mark: SurfaceMark) {
        let mut chunks = self.panels.write().unwrap_or_else(|e| e.into_inner());
        let layout = chunks.entry((x.div_euclid(8), y.div_euclid(8))).or_default();
        let flags = layout.cleaned.entry((x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z)).or_default();
        if !flags[mark as usize] {
            flags[mark as usize] = true;
            layout.revision += 1;
        }
    }

    pub fn set_panel_sides(&self, (x, y, z): (i32, i32, i32), sides: Vec<u8>) {
        let mut chunks = self.panels.write().unwrap_or_else(|e| e.into_inner());
        let layout = chunks.entry((x.div_euclid(8), y.div_euclid(8))).or_default();
        let key = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z);
        if layout.squares.get(&key).map(Vec::as_slice).unwrap_or_default() == sides { return; }
        if sides.is_empty() { layout.squares.remove(&key); } else { layout.squares.insert(key, sides); }
        layout.revision += 1;
    }

    pub fn chunk_layout_revision(&self, wx: i32, wy: i32) -> usize {
        self.removed_objects
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .get(&(wx, wy))
            .map_or(0, Vec::len)
            + self.panels.read().unwrap_or_else(|e| e.into_inner())
                .get(&(wx, wy)).map_or(0, |layout| layout.revision)
    }

    pub fn install_stock_nature(
        &mut self,
        data: &str,
        worldgen: &[u8],
        game_map: &str,
    ) -> std::io::Result<usize> {
        self.stock_nature = StockNature::parse(data, worldgen, game_map, &self.tiles)?;
        Ok(self.stock_nature.len())
    }

    /// Chunk `(wx, wy)`, or `None` when no map covers it (open water beyond the
    /// map, or a cell file that cannot be read).
    /// The chunk, or `None` when no map covers it or it could not be read; see
    /// [`lookup_chunk`](Self::lookup_chunk) for which.
    pub fn chunk(&self, wx: i32, wy: i32) -> Option<Chunk> {
        match self.lookup_chunk(wx, wy) {
            ChunkLookup::Chunk(chunk) => Some(chunk),
            _ => None,
        }
    }

    pub fn pre_blend_floor(&self, x: i32, y: i32) -> Option<i32> {
        let layout = self.forest.get()?(self, x.div_euclid(8), y.div_euclid(8));
        layout.pre_blend.get(&(x, y)).copied()
    }

    /// Zombie density weights for a 256-square population cell, in chunk order.
    pub fn population_cell(&self, cx: i32, cy: i32) -> Option<Vec<u8>> {
        self.cell(cx, cy).ok().flatten().map(|cell| cell.header.zombie_intensity.clone())
    }

    /// [`chunk`](Self::chunk) that says why there is none: **no map covers the chunk** (open
    /// water, outside every map: a placeholder is right), or **a map covers it and reading
    /// failed** (a bug to report and retry, never to substitute silently).
    pub fn lookup_chunk(&self, wx: i32, wy: i32) -> ChunkLookup {
        let layout = self.forest.get().map(|generate| generate(self, wx, wy));
        let mut result = self.read_chunk(wx, wy, true, true, layout.as_deref());
        if let ChunkLookup::Chunk(chunk) = &mut result {
            // Only project live terrain. Generation and imported baselines
            // must never see a previous erosion pass.
            let chunks = self.panels.read().unwrap_or_else(|e| e.into_inner());
            if let Some(layout) = chunks.get(&(wx, wy)).filter(|l| !l.floors.is_empty() || !l.dirt_edges.is_empty()) {
                for sq in &mut chunk.squares {
                    if let Some(&sprite) = layout.floors.get(&(sq.x, sq.y, sq.z)) {
                        if let Some(i) = sq.sprites.iter().position(|&id| self.tiles.is_floor(id)) {
                            sq.sprites[i] = sprite;
                            sq.floor_overlays = None;
                            sq.object_attachments.retain(|(slot, _)| *slot != i);
                            sq.stock_plant = None;
                            sq.stock_nature = true;
                        } else {
                            // A stair landing can add the first floor to an existing
                            // upper square. Preserve the slots of authored objects.
                            sq.sprites.push(sprite);
                        }
                    } else if let Some(edges) = layout.dirt_edges.get(&(sq.x, sq.y, sq.z)) {
                        if let Some(i) = sq.sprites.iter().position(|&id| self.tiles.is_floor(id)) {
                            let (_, layers) = sq.floor_overlays.get_or_insert_with(|| (i, Vec::new()));
                            layers.extend_from_slice(edges);
                        }
                    }
                }
                // A new landing over open air has no lotpack square at all.
                for (&(x, y, z), &sprite) in &layout.floors {
                    if !chunk.squares.iter().any(|sq| (sq.x, sq.y, sq.z) == (x, y, z)) {
                        chunk.squares.push(ChunkSquare { x, y, z, sprites: vec![sprite], ..Default::default() });
                    }
                }
            }
            if let Some(grow) = self.growth.get() {
                grow(wx, wy, self.growth_tick.load(std::sync::atomic::Ordering::Relaxed), chunk);
            }
            if let Some(layout) = chunks.get(&(wx, wy)) {
                for square in &mut chunk.squares {
                    if let Some(flags) = layout.cleaned.get(&(square.x, square.y, square.z)) {
                        for (_, layers) in square.floor_overlays.iter_mut().chain(&mut square.object_attachments) {
                            layers.retain(|&id| {
                                !(flags[SurfaceMark::Grime as usize] && self.tiles.is_grime(id)
                                    || flags[SurfaceMark::Graffiti as usize] && self.tiles.is_graffiti(id))
                            });
                        }
                        square.object_attachments.retain(|(_, layers)| !layers.is_empty());
                        square.floor_overlays.take_if(|(_, layers)| layers.is_empty());
                    }
                    if let Some(sides) = layout.squares.get(&(square.x, square.y, square.z)) {
                        square.insert_panels(self.tiles(), sides);
                    }
                }
            }
        }
        result
    }

    /// Called during world startup before chunk workers are started.
    pub fn install_basements(
        &self,
        library: &crate::basements::Library,
        placements: &[crate::basements::Placement],
    ) -> Result<()> {
        let mut layout = library.layout(placements, &self.tiles)?;
        // A room spanning a cell boundary still belongs to the source
        // header. A second room ID would split loot and discovery state.
        for (&key, groups) in &layout.buildings {
            let mut first = None;
            for (offset, room) in groups.iter().flatten().enumerate() {
                for &(x, y, w, h) in &room.rectangles {
                    if x + w <= CELL_SIDE && y + h <= CELL_SIDE { continue; }
                    if first.is_none() {
                        let cell = self.cell(key.0, key.1).map_err(|_| Error::Invalid("basement header"))?
                            .ok_or(Error::Invalid("missing basement header"))?;
                        first = Some((cell.map_index, cell.header.rooms.len()));
                    }
                    let (map_index, base) = first.unwrap();
                    let (a, b) = (key.0 * CELL_SIDE + x, key.1 * CELL_SIDE + y);
                    for cx in a.div_euclid(CELL_SIDE)..=(a+w-1).div_euclid(CELL_SIDE) {
                        for cy in b.div_euclid(CELL_SIDE)..=(b+h-1).div_euclid(CELL_SIDE) {
                            if (cx, cy) != key {
                                layout.crossing.entry((cx, cy)).or_default().push(CrossingRoom {
                                    id: (key, base + offset), map_index, level: room.level,
                                    name: Arc::from(room.name.as_str()),
                                    bounds: (a.into(), b.into(), (a+w).into(), (b+h).into()),
                                });
                            }
                        }
                    }
                }
            }
        }
        let mut cache = self.cells.lock().unwrap_or_else(|e| e.into_inner());
        self.basements.set(layout).map_err(|_| Error::Invalid("basements already initialized"))?;
        cache.cells.clear();
        cache.order.clear();
        Ok(())
    }

    pub fn install_growth(&self, grow: Box<Growth>) -> std::io::Result<()> {
        self.growth.set(grow).map_err(|_| std::io::Error::other("growth already initialized"))
    }

    pub fn set_growth_tick(&self, tick: i32) {
        self.growth_tick.store(tick, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn install_wilderness(&self, generate: Box<WildernessGenerator>) -> std::io::Result<()> {
        self.wilderness.set(generate)
            .map_err(|_| std::io::Error::other("wilderness already initialized"))
    }

    pub fn install_forest(&self, generate: Box<ForestGenerator>) -> std::io::Result<()> {
        self.forest.set(generate).map_err(|_| std::io::Error::other("forest already initialized"))
    }

    /// WorldGen inspects a pristine 2x2 group. Saved removals must never
    /// free up space for new trees when a region is generated again.
    pub fn generation_chunk(&self, wx: i32, wy: i32) -> ChunkLookup {
        self.read_chunk(wx, wy, false, false, None)
    }

    pub fn is_wilderness_cell(&self, x: i32, y: i32) -> bool {
        self.wilderness.get().is_some() && (-250..=250).contains(&x)
            && (-250..=250).contains(&y) && matches!(self.cell(x, y), Ok(None))
    }

    /// Evaluate an authored edge after vegetation placement, before saved removals.
    pub fn unmodified_edge(&self, wx: i32, wy: i32, layout: &ForestLayout) -> ChunkLookup {
        self.read_chunk(wx, wy, false, false, Some(layout))
    }

    /// Authored terrain with generated forest and plant variants, before
    /// any saved removals or player-built panels. Used by /worldgen.
    pub fn pregenerate_chunk(&self, wx: i32, wy: i32) -> ChunkLookup {
        let layout = self.forest.get().map(|generate| generate(self, wx, wy));
        self.read_chunk(wx, wy, false, true, layout.as_deref())
    }

    pub fn authored_maps(&self) -> &[PathBuf] {
        &self.maps
    }

    fn read_chunk(&self, wx: i32, wy: i32, live: bool, resolve_plants: bool, forest: Option<&ForestLayout>) -> ChunkLookup {
        let editor = if live {
            self.panels.read().unwrap_or_else(|e| e.into_inner()).get(&(wx, wy))
                .and_then(|layout| layout.editor.clone())
        } else {
            None
        };
        let cell_x = wx.div_euclid(CELL_CHUNKS as i32);
        let cell_y = wy.div_euclid(CELL_CHUNKS as i32);
        let cell = match self.cell(cell_x, cell_y) {
            Ok(Some(cell)) => cell,
            Ok(None) => {
                // WorldGenParams defaults. A covered but unreadable cell
                // still takes the error path below, never the generator.
                let Some(generate) = self.wilderness.get().filter(|_| {
                    live && (-250..=250).contains(&cell_x) && (-250..=250).contains(&cell_y)
                }) else {
                    return ChunkLookup::NoMap;
                };
                let mut chunk = generate(wx, wy);
                if let Some(editor) = editor {
                    for sq in &mut chunk.squares {
                        if let Some(extra) = editor.get(&(sq.x, sq.y, sq.z)) {
                            sq.sprites.extend_from_slice(&extra.added);
                            for (i, sprite) in sq.sprites.iter_mut().enumerate() {
                                *sprite = extra.resolve(i, *sprite);
                            }
                        }
                    }
                }
                let removed = self.removed_objects.read().unwrap_or_else(|e| e.into_inner());
                if let Some(entries) = removed.get(&(wx, wy)) {
                    for sq in &mut chunk.squares {
                        let at = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y), sq.z);
                        if growth_cleared(entries, at) && sq.sprites.len() == 1 {
                            sq.stock_nature = true;
                        }
                        for (slot, &id) in sq.sprites.iter().enumerate() {
                            if entries.iter().any(|e| {
                                e.square == at && e.authored_index == slot && e.sprite == id
                            }) {
                                sq.removed_object_indices.push(slot);
                            }
                        }
                        for &slot in sq.removed_object_indices.iter().rev() {
                            sq.sprites.remove(slot);
                        }
                    }
                }
                return ChunkLookup::Chunk(chunk);
            }
            Err(why) => return ChunkLookup::Failed(why),
        };
        let local_x = wx.rem_euclid(CELL_CHUNKS as i32) as usize;
        let local_y = wy.rem_euclid(CELL_CHUNKS as i32) as usize;
        let (mut squares, _end) = match cell.pack.chunk(&cell.header, local_x, local_y) {
            Ok(read) => read,
            Err(error) => {
                return ChunkLookup::Failed(format!(
                    "cell {cell_x}_{cell_y} chunk ({local_x},{local_y}): {error:?}"
                ));
            }
        };
        let patches = self.basements.get().and_then(|b| b.prepare((wx, wy), &mut squares));
        let world_x = wx * 8;
        let world_y = wy * 8;
        let incoming: Vec<_> = self.incoming_rooms((cell_x, cell_y))
            .filter(|room| {
                if room.name.eq_ignore_ascii_case("emptyoutside") {
                    return false;
                }
                let (x0, y0, x1, y1) = room.bounds;
                let (x, y) = (i64::from(world_x), i64::from(world_y));
                x0 < x + 8 && x1 > x && y0 < y + 8 && y1 > y && self.crossing_room_loaded(room)
            })
            .collect();
        let mut unresolved = 0;
        // Use a single revision for all squares in the snapshot. Chunk workers
        // never hold the mutable layout lock while reading assets.
        let removed = if live {
            self.removed_objects
                .read()
                .unwrap_or_else(|err| err.into_inner())
                .get(&(wx, wy))
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let squares = squares
            .into_iter()
            .map(|square| {
                let mut sprites = Vec::with_capacity(square.tiles.len());
                for index in square.tiles {
                    let sprite = usize::try_from(index)
                        .ok()
                        .and_then(|index| cell.header.tiles.get(index))
                        .and_then(|name| self.tiles.sprite_id(name));
                    match sprite {
                        Some(sprite) => sprites.push(sprite),
                        None => unresolved += 1,
                    }
                }
                if let Some(patch) = patches.and_then(|rows| rows.get(&(square.x, square.y, square.z))) {
                    patch.apply(&self.tiles, &mut sprites);
                }
                let room = cell
                    .rooms
                    .find(
                        &cell.header,
                        local_x as i32 * 8 + i32::from(square.x),
                        local_y as i32 * 8 + i32::from(square.y),
                        square.z,
                        false,
                    )
                    .map(|id| cell.header.rooms[id].name.as_str())
                    .or_else(|| {
                        incoming
                            .iter()
                            .find(|room| {
                                room.contains(
                                    world_x + i32::from(square.x),
                                    world_y + i32::from(square.y),
                                    square.z,
                                )
                            })
                            .map(|room| room.name.as_ref())
                    })
                    .map(str::to_owned);
                let mut floor = None;
                let mut diamond_floor = false;
                let mut replacement_floor = None;
                let mut overlays = Vec::new();
                let mut removed_object_indices = Vec::new();
                let stock_nature =
                    (square.z == 0 && room.is_none() && sprites.len() < GENERATED_INDEX)
                        .then(|| {
                            self.stock_nature
                                .square(wx * 8 + i32::from(square.x), wy * 8 + i32::from(square.y))
                        })
                        .flatten()
                        .filter(|stock| {
                            sprites.iter().find(|&&sprite| self.tiles.is_floor(sprite))
                                == Some(&stock.floor)
                        });
                let mut stock_objects = stock_nature
                    .into_iter()
                    .flat_map(|stock| stock.objects.iter());
                let mut object_attachments: Vec<(usize, Vec<i32>)> = Vec::new();
                let mut stock_plant = None;
                let mut wall_vine = None;
                let mut countertop_parent = None;
                let mut wall_parent = [None; 2];
                let mut first_cut = [None; 3];
                let mut last_cut = None;
                let mut garages = [None; 2];
                let at = (
                    wx * 8 + i32::from(square.x),
                    wy * 8 + i32::from(square.y),
                    square.z,
                );
                let generated = forest.filter(|_| at.2 == 0 && stock_nature.is_none());
                let change = generated.and_then(|layout| layout.vegetation.get(&(at.0, at.1)));
                let ground = generated.and_then(|layout| layout.floors.get(&(at.0, at.1)));
                let mut next = 0;
                let edits = editor.as_ref().and_then(|e| e.get(&(square.x, square.y, square.z)));
                sprites = sprites
                    .into_iter()
                    .enumerate()
                    .filter_map(|(legacy, sprite)| {
                        let authored = edits.map_or(sprite, |row| row.resolve(legacy, sprite));
                        let sprite = ground.filter(|(source, _)| *source == authored)
                            .map_or(authored, |(_, replacement)| *replacement);
                        // Reuse a replaceable object's slot. Protected foliage
                        // stays on the square when a trunk is added beside it.
                        let sprite = match change.filter(|_| next == 1 && !self.tiles.is_floor_overlay(sprite)
                            && !self.tiles.is_floor(sprite) && !self.tiles.is_authored_foliage(sprite)) {
                            Some(Some(id)) => *id,
                            Some(None) => {
                                removed_object_indices.push(legacy);
                                return None;
                            }
                            None if resolve_plants => self.plant_variant(at, legacy, sprite),
                            None => sprite,
                        };
                        // Consume a replacement row before testing its saved identity.
                        let imported = stock_nature.is_some() && self.tiles.is_stock_nature(sprite);
                        let was_removed = |id| removed.iter().any(|entry| entry.square == at
                            && entry.authored_index == legacy
                            && (entry.sprite == id || entry.sprite == authored));
                        if !imported && was_removed(sprite)
                        {
                            removed_object_indices.push(legacy);
                            return None;
                        }
                        // CellLoader replaces an opaque diamond floor in place,
                        // clearing only attachments belonging to the old floor.
                        if diamond_floor && self.tiles.is_floor(sprite)
                            && self.tiles.is_diamond_floor(sprite)
                            && !self.tiles.vision(sprite).transparent_floor
                        {
                            replacement_floor = Some(sprite);
                            overlays.clear();
                            object_attachments.retain(|(parent, _)| Some(*parent) != floor);
                            removed_object_indices.push(legacy);
                            return None;
                        }
                        if self.tiles.is_floor_overlay(sprite) {
                            removed_object_indices.push(legacy);
                            // CellLoader only attaches an overlay once its floor exists.
                            if floor.is_some() {
                                overlays.push(sprite);
                            }
                            return None;
                        }
                        // CellLoader attaches only to a preceding object. An orphan
                        // wall overlay stays a standalone object in the square.
                        let parent = if self.tiles.is_countertop(sprite) {
                            countertop_parent
                        } else if let Some(crate::ObjectClass::WindowFrame { north }) = self.tiles.class_of(sprite) {
                            wall_parent[usize::from(!north)]
                        } else {
                            match self.tiles.wall_overlay(sprite) {
                                Some(WallOverlay::North) => first_cut[0].or(garages[0]),
                                Some(WallOverlay::West) => first_cut[1].or(garages[1]),
                                Some(WallOverlay::SouthEast) => first_cut[2],
                                Some(WallOverlay::Any) => last_cut,
                                None => None,
                            }
                        };
                        if let Some(parent) = parent {
                            if self.tiles.wall_vine(sprite) {
                                wall_vine.get_or_insert((legacy, sprite));
                            }
                            removed_object_indices.push(legacy);
                            if let Some((_, attachments)) = object_attachments.iter_mut()
                                .find(|(index, _)| *index == parent)
                            {
                                attachments.push(sprite);
                            } else {
                                object_attachments.push((parent, vec![sprite]));
                            }
                            return None;
                        }
                        // WorldGenChunk replaces an existing IsoTree when placing a bush.
                        // A V1 row with no bush is not evidence that a tree disappeared.
                        let replaced_tree = matches!(self.tiles.class_of(sprite), Some(crate::ObjectClass::Tree(_)))
                            && stock_nature.is_some_and(|row| row.objects.iter()
                                .any(|object| self.tiles.can_cut(object.sprite)));
                        if stock_nature.is_some() && (self.tiles.is_authored_foliage(sprite) || replaced_tree) {
                            removed_object_indices.push(legacy);
                            return None;
                        }
                        let sprite = if imported {
                            let Some(object) = stock_objects.next() else {
                                removed_object_indices.push(legacy);
                                return None;
                            };
                            if was_removed(object.sprite) {
                                removed_object_indices.push(legacy);
                                return None;
                            }
                            if let Some(mut plant) = object.plant.clone() {
                                plant.slot = next;
                                stock_plant = Some(plant);
                            }
                            if !object.attached.is_empty() {
                                object_attachments.push((next, object.attached.clone()));
                            }
                            object.sprite
                        } else {
                            sprite
                        };
                        if floor.is_none() && self.tiles.is_floor(sprite) {
                            floor = Some(next);
                            diamond_floor = self.tiles.is_diamond_floor(sprite);
                        }
                        if self.tiles.accepts_countertop(sprite) {
                            countertop_parent = Some(next);
                        }
                        if let Some(edges) = self.tiles.overlay_edges(sprite) {
                            for (parent, edge) in first_cut.iter_mut().zip(edges) {
                                if edge {
                                    parent.get_or_insert(next);
                                }
                            }
                            last_cut = Some(next);
                        }
                        if let Some(crate::ObjectClass::Door(door)) = self.tiles.class_of(sprite) {
                            if door.kind == crate::DoorKind::Garage {
                                garages[usize::from(!door.north)].get_or_insert(next);
                            }
                        }
                        for (parent, wall) in wall_parent.iter_mut().zip(self.tiles.window_frame_wall_edges(sprite)) {
                            if wall {
                                *parent = Some(next);
                            }
                        }
                        next += 1;
                        Some(sprite)
                    })
                    .collect();
                if let (Some(index), Some(sprite)) = (floor, replacement_floor) {
                    sprites[index] = sprite;
                }
                // NaturePlants removes and reappends a single outdoor plant.
                // Match that ordering before resolving fixtures and save keys.
                let mut moved_plant = None;
                if stock_nature.is_none() && square.z == 0 && room.is_none()
                    && sprites.len() > 2 && floor == Some(0)
                    && self.tiles.soft_landing_floor(&sprites)
                {
                    let mut plants = sprites.iter().enumerate()
                        .filter(|&(_, &id)| self.tiles.is_authored_groundcover(id));
                    if let Some((from, _)) = plants.next() {
                        let to = sprites.len() - 1;
                        if from < to && plants.next().is_none()
                            && !object_attachments.iter().any(|(i, _)| *i == from)
                            && !sprites.iter().any(|&id| matches!(self.tiles.class_of(id), Some(crate::ObjectClass::Tree(_))))
                        {
                            sprites[from..].rotate_left(1);
                            for (i, _) in &mut object_attachments {
                                if *i > from {
                                    *i -= 1;
                                }
                            }
                            moved_plant = Some((from, to));
                        }
                    }
                }
                // Project after original tile/overlay resolution, before
                // generated objects (which have their own legacy namespace).
                if let Some(extra) = edits {
                    for &sprite in &extra.added {
                        let slot = sprites.len() + removed_object_indices.len();
                        let sprite = extra.resolve(slot, sprite);
                        if removed.iter().any(|e| e.square == at && e.authored_index == slot && e.sprite == sprite) {
                            removed_object_indices.push(slot);
                        } else {
                            sprites.push(sprite);
                        }
                    }
                }
                let first_generated = sprites.len();
                if let Some(&Some(id)) = change {
                    // A trunk centered on bare ground uses a generated slot.
                    if (sprites.len() == 1 || (sprites.len()==2 && self.tiles.is_authored_foliage(sprites[1]))) && !removed.iter().any(|e| {
                        e.square == at && (e.authored_index != GENERATED_INDEX || e.sprite == id)
                    }) {
                        sprites.push(id);
                    }
                }
                for (offset, object) in stock_objects.enumerate() {
                    let slot = GENERATED_INDEX + offset;
                    if removed.iter().any(|e| e.square == at && e.authored_index == slot
                        && e.sprite == object.sprite)
                    {
                        removed_object_indices.push(slot);
                        continue;
                    }
                    if let Some(mut plant) = object.plant.clone() {
                        plant.slot = sprites.len();
                        stock_plant = Some(plant);
                    }
                    if !object.attached.is_empty() {
                        object_attachments.push((sprites.len(), object.attached.clone()));
                    }
                    sprites.push(object.sprite);
                }
                ChunkSquare {
                    x: square.x,
                    y: square.y,
                    z: square.z,
                    floor_overlays: floor
                        .filter(|_| !overlays.is_empty())
                        .map(|index| (index, overlays)),
                    removed_object_indices,
                    stock_plant,
                    stock_nature: stock_nature.is_some()
                        || (sprites.len() == 1 && (growth_cleared(&removed, at)
                            || (change.is_some() && removed.iter().any(|e| e.square == at))))
                        || generated.is_some_and(|g| g.blended_grass.contains(&(at.0, at.1))),
                    object_attachments,
                    forest_replacement: change.is_some(),
                    wall_vine,
                    moved_plant,
                    panel_slots: Vec::new(),
                    generated_nature: sprites.len() - first_generated,
                    sprites,
                    room,
                }
            })
            .filter(|square| !square.sprites.is_empty() || square.has_index_remapping())
            .collect();
        ChunkLookup::Chunk(Chunk {
            wilderness: false,
            squares,
            unresolved,
            intensity: cell.header.intensity(local_x, local_y),
        })
    }

    pub fn square(&self, x: i32, y: i32, z: i32) -> Option<ChunkSquare> {
        let key = (x.div_euclid(8), y.div_euclid(8));
        let local = (x.rem_euclid(8), y.rem_euclid(8), z);
        let matches = |square: &ChunkSquare| {
            (i32::from(square.x), i32::from(square.y), square.z) == local
        };
        let cached = READS.with_borrow_mut(|slot| {
            let reads = slot.as_mut().filter(|r| std::ptr::eq(r.map, self))?;
            let chunk = reads.chunks.entry(key).or_insert_with(|| self.chunk(key.0, key.1));
            Some(chunk.as_ref().and_then(|c| c.squares.iter().find(|s| matches(s)).cloned()))
        });
        cached.unwrap_or_else(|| self.chunk(key.0, key.1)?.squares.into_iter().find(matches))
    }

    /// The building covering world square `(x, y, z)`, if any: its bounding box in world
    /// squares `(min_x, min_y, max_x, max_y)` (inclusive). The building is found from the
    /// header's room rectangles, like [`chunk`](Self::chunk)'s room names.
    pub fn building_bounds_at(&self, x: i32, y: i32, z: i32) -> Option<(i32, i32, i32, i32)> {
        self.building_bounds(self.building_id_at(x, y, z)?)
    }

    /// Find overlapping building definitions, including stacked buildings
    /// with no room at the point itself (a courtyard, for example).
    pub fn buildings_enclosing(&self, x: i32, y: i32) -> Vec<BuildingId> {
        let home = (x.div_euclid(CELL_SIDE), y.div_euclid(CELL_SIDE));
        let mut cells = vec![home];
        for room in self.incoming_rooms(home) {
            if !cells.contains(&room.id.0) && self.crossing_room_loaded(room) {
                cells.push(room.id.0);
            }
        }
        let mut found = Vec::new();
        for (cx, cy) in cells {
            let Ok(Some(cell)) = self.cell(cx, cy) else { continue };
            let (px, py) = (x - cx * CELL_SIDE, y - cy * CELL_SIDE);
            for (index, bounds) in cell.bounds.iter().enumerate() {
                if bounds.is_some_and(|(a, b, c, d)| a <= px && px <= c && b <= py && py <= d) {
                    found.push(BuildingId { cell: (cx, cy), index });
                }
            }
        }
        found
    }

    pub fn building_bounds(&self, id: BuildingId) -> Option<(i32, i32, i32, i32)> {
        let BuildingId { cell: (cell_x, cell_y), index } = id;
        let cell = self.cell(cell_x, cell_y).ok()??;
        let (x0, y0, x1, y1) = cell.bounds.get(index).copied().flatten()?;
        let (ox, oy) = (cell_x * CELL_SIDE, cell_y * CELL_SIDE);
        Some((x0 + ox, y0 + oy, x1 + ox, y1 + oy))
    }

    /// Authored room squares inside a half-open world rectangle. Visit the room
    /// definitions once per cell instead of looking up each outdoor tile.
    pub fn room_tiles_in(
        &self,
        [left, top, right, bottom]: [i32; 4],
        level: i32,
    ) -> Vec<(i32, i32)> {
        let mut tiles = Vec::new();
        if right <= left || bottom <= top {
            return tiles;
        }
        for cy in top.div_euclid(CELL_SIDE)..=(bottom - 1).div_euclid(CELL_SIDE) {
            for cx in left.div_euclid(CELL_SIDE)..=(right - 1).div_euclid(CELL_SIDE) {
                let Ok(Some(cell)) = self.cell(cx, cy) else {
                    continue;
                };
                let (ox, oy) = (i64::from(cx * CELL_SIDE), i64::from(cy * CELL_SIDE));
                let mut add = |(x, y, end_x, end_y): (i64, i64, i64, i64)| {
                    let xs = x.max(ox).max(left.into())
                        ..end_x.min(ox + i64::from(CELL_SIDE)).min(right.into());
                    let ys = y.max(oy).max(top.into())
                        ..end_y.min(oy + i64::from(CELL_SIDE)).min(bottom.into());
                    for y in ys {
                        tiles.extend(xs.clone().map(|x| (x as i32, y as i32)));
                    }
                };
                for room in &cell.header.rooms {
                    if room.level != level || room.name.eq_ignore_ascii_case("emptyoutside") {
                        continue;
                    }
                    for &(x, y, w, h) in &room.rectangles {
                        let (x, y) = (ox + i64::from(x), oy + i64::from(y));
                        add((x, y, x + i64::from(w), y + i64::from(h)));
                    }
                }
                for room in self.incoming_rooms((cx, cy)) {
                    if room.level == level
                        && !room.name.eq_ignore_ascii_case("emptyoutside")
                        && self.crossing_room_loaded(room)
                    {
                        add(room.bounds);
                    }
                }
            }
        }
        tiles
    }

    /// The stable room index and its originating cell, including rooms that cross cell borders.
    pub fn room_id_at(&self, x: i32, y: i32, z: i32) -> Option<RoomId> {
        self.authored_room_at(x, y, z, false)
    }

    fn authored_room_at(&self, x: i32, y: i32, z: i32, empty_outside: bool) -> Option<RoomId> {
        let cell = (x.div_euclid(CELL_SIDE), y.div_euclid(CELL_SIDE));
        let loaded = self.cell(cell.0, cell.1).ok()??;
        let local = loaded.rooms.find(
            &loaded.header,
            x.rem_euclid(CELL_SIDE),
            y.rem_euclid(CELL_SIDE),
            z,
            empty_outside,
        );
        local.map(|room| (cell, room)).or_else(|| {
            self.incoming_rooms(cell)
                .find(|room| {
                    room.name.eq_ignore_ascii_case("emptyoutside") == empty_outside
                        && room.contains(x, y, z)
                        && self.crossing_room_loaded(room)
                })
                .map(|room| room.id)
        })
    }

    fn incoming_rooms(&self, cell: CellAt) -> impl Iterator<Item = &CrossingRoom> {
        self.crossing_rooms.get(&cell).into_iter().flatten().chain(
            self.basements.get().and_then(|b| b.crossing.get(&cell)).into_iter().flatten()
        )
    }

    fn crossing_room_loaded(&self, room: &CrossingRoom) -> bool {
        let ((cx, cy), _) = room.id;
        self.cell(cx, cy)
            .ok()
            .flatten()
            .is_some_and(|cell| cell.map_index == room.map_index)
    }

    pub fn building_id_at(&self, x: i32, y: i32, z: i32) -> Option<BuildingId> {
        let (cell, room) = self
            .room_id_at(x, y, z)
            .or_else(|| self.authored_room_at(x, y, z, true))?;
        let index = self.cell(cell.0, cell.1).ok()??.rooms.building(room)?;
        Some(BuildingId { cell, index })
    }

    /// Stock compares distance to the closest bounds on each axis and keeps
    /// the first tie across the current cell and its eight neighbors.
    pub fn nearest_building(&self, x: f32, y: f32) -> Option<BuildingId> {
        let (cx, cy) = (
            (x / CELL_SIDE as f32).floor() as i32,
            (y / CELL_SIDE as f32).floor() as i32,
        );
        let mut closest = None;
        let mut best = f32::INFINITY;
        for cell_y in cy - 1..=cy + 1 {
            for cell_x in cx - 1..=cx + 1 {
                let Ok(Some(cell)) = self.cell(cell_x, cell_y) else {
                    continue;
                };
                for (index, bounds) in cell.bounds.iter().enumerate() {
                    let Some((x0, y0, x1, y1)) = bounds else {
                        continue;
                    };
                    let (ox, oy) = ((cell_x * CELL_SIDE) as f32, (cell_y * CELL_SIDE) as f32);
                    let dx = (x - (ox + *x0 as f32))
                        .abs()
                        .min((x - (ox + *x1 as f32 + 1.0)).abs());
                    let dy = (y - (oy + *y0 as f32))
                        .abs()
                        .min((y - (oy + *y1 as f32 + 1.0)).abs());
                    let distance = (dx * dx + dy * dy).sqrt();
                    if distance < best {
                        best = distance;
                        closest = Some(BuildingId {
                            cell: (cell_x, cell_y),
                            index,
                        });
                    }
                }
            }
        }
        closest
    }

    /// Building membership with room rectangles in world coordinates.
    pub fn building_rooms(&self, building: BuildingId) -> Vec<(usize, crate::Room)> {
        let Ok(Some(cell)) = self.cell(building.cell.0, building.cell.1) else {
            return Vec::new();
        };
        let Some(members) = cell.header.buildings.get(building.index) else {
            return Vec::new();
        };
        let (ox, oy) = (building.cell.0 * CELL_SIDE, building.cell.1 * CELL_SIDE);
        members
            .iter()
            .filter_map(|index| {
                let mut room = cell.header.rooms.get(*index)?.clone();
                for (x, y, _, _) in &mut room.rectangles {
                    *x += ox;
                    *y += oy;
                }
                Some((*index, room))
            })
            .collect()
    }

    /// Authored buildings with more than two interior rooms, indexed without loading lotpacks.
    pub fn large_buildings(&self) -> &[BuildingId] {
        &self.large_buildings
    }

    /// The cell, from the cache or the files. A cell no map has is remembered as absent; a
    /// cell whose files exist but failed to read is **not** remembered, so the next request
    /// reads it again (`M5-ZOMBIES.md` 6c5: retry rather than substitute).
    fn cell(&self, cell_x: i32, cell_y: i32) -> std::result::Result<Option<Arc<Cell>>, String> {
        let key = (cell_x, cell_y);
        let cache = self
            .cells
            .lock()
            .map_err(|_| "the cell cache is poisoned".to_owned())?;
        if let Some(found) = cache.cells.get(&key) {
            return Ok(found.clone());
        }
        drop(cache);

        // A disk read on one worker must not block cache hits on other threads.
        let mut failure = None;
        let mut loaded = None;
        for (map_index, map) in self.maps.iter().enumerate() {
            match load_cell(map, map_index, cell_x, cell_y) {
                CellLoad::Loaded(mut cell) => {
                    if let Some(layout) = self.basements.get() {
                        layout.extend_header(key, &mut cell.header);
                        cell.bounds.extend((cell.bounds.len()..cell.header.buildings.len())
                            .map(|index| cell.header.building_bounds(index)));
                    }
                    // Build after installing basement rooms. Cross-cell fallback
                    // remains separate and follows the original map order.
                    cell.rooms = RoomIndex::new(&cell.header);
                    loaded = Some(Arc::new(cell));
                    break;
                }
                CellLoad::Failed(why) => failure = failure.or(Some(why)),
                CellLoad::Missing => {}
            }
        }
        let mut cache = self
            .cells
            .lock()
            .map_err(|_| "the cell cache is poisoned".to_owned())?;
        if let Some(found) = cache.cells.get(&key) {
            return Ok(found.clone());
        }
        if loaded.is_none() {
            if let Some(why) = failure {
                return Err(why);
            }
        }
        cache.insert(key, loaded.clone());
        Ok(loaded)
    }
}

#[cfg(test)]
#[test]
fn dispersed_players_keep_their_cells_without_pin_leaks_after_departure() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let world = WorldMap::open(&media, "Muldraugh, KY").unwrap();
    let route = [
        (31, 41), (39, 38), (40, 43), (47, 43), (41, 46), (49, 20), (26, 27),
        (34, 31), (39, 31), (46, 32), (33, 33), (28, 34), (32, 38), (34, 38),
        (30, 39), (38, 40), (45, 40), (26, 43), (28, 43), (33, 43), (35, 43),
    ];
    let squares = route.map(|(x, y)| (x * CELL_SIDE + 1, y * CELL_SIDE + 1));
    let first = world.cell(31, 41).unwrap().unwrap();
    world.set_occupied_squares(squares.into_iter().chain(squares));
    let refs: Vec<_> = route.iter().map(|&(x,y)| {
        Arc::downgrade(&world.cell(x, y).unwrap().unwrap())
    }).collect();
    drop(first);
    for _ in 0..3 {
        for (i, &(x, y)) in route.iter().enumerate() {
            let again = world.cell(x, y).unwrap().unwrap();
            assert!(Arc::ptr_eq(&again, &refs[i].upgrade().unwrap()));
        }
    }
    world.set_occupied_squares([squares[0]]);
    assert!(refs[0].upgrade().is_some());
    assert_eq!(refs.iter().filter(|r| r.upgrade().is_some()).count(), CACHED_CELLS + 1);
    world.set_occupied_squares([]);
    assert_eq!(refs.iter().filter(|r| r.upgrade().is_some()).count(), CACHED_CELLS);
    world.set_occupied_squares((0..1_100).map(|i| (-1 - i * CELL_SIDE, 0)));
    let cache = world.cells.lock().unwrap();
    assert_eq!(cache.occupied.len(), MAX_OCCUPIED_CELLS);
    assert!(cache.occupied.contains(&(-1, 0)));
    assert_eq!(cache.cells.len(), CACHED_CELLS);
}

#[cfg(test)]
#[test]
fn streamed_cells_release_after_eviction_and_last_reader() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let world = WorldMap::open(&media, "Muldraugh, KY").unwrap();
    let route = [
        (31, 41), (39, 38), (40, 43), (47, 43), (41, 46), (49, 20), (26, 27),
        (34, 31), (39, 31), (46, 32), (33, 33), (28, 34), (32, 38), (34, 38),
        (30, 39), (38, 40), (45, 40), (26, 43), (28, 43), (33, 43), (35, 43),
        (42, 43), (28, 48), (41, 48), (28, 29),
    ];
    let reader = world.cell(31, 41).unwrap().unwrap();
    let mut references = Vec::new();
    for (x, y) in route {
        let cell = world.cell(x, y).unwrap().unwrap();
        references.push(Arc::downgrade(&cell));
    }
    let evicted = route.len() - CACHED_CELLS;
    assert!(references[0].upgrade().is_some());
    drop(reader);
    assert!(references[..evicted].iter().all(|cell| cell.upgrade().is_none()));
    assert!(references[evicted..].iter().all(|cell| cell.upgrade().is_some()));
    assert!(world.cell(31, 41).unwrap().is_some());
    assert!(references[evicted].upgrade().is_none());
    drop(world);
    assert!(references.iter().all(|cell| cell.upgrade().is_none()));
}

/// What looking for one cell of one map found.
enum CellLoad {
    /// This map has no such cell (no `.lotheader` file): not an error.
    Missing,
    /// The cell's files exist and could not be read or parsed.
    Failed(String),
    Loaded(Cell),
}

/// Index the parts of authored rooms outside their originating cells. Headers
/// are small and the index keeps only crossing rectangles, so chunk workers
/// can resolve these rooms without scanning files or opening unrelated packs.
fn index_crossing_rooms(maps: &[PathBuf], large_buildings: &mut Vec<BuildingId>) -> (HashMap<CellAt, Vec<CrossingRoom>>, [i32; 4]) {
    let header_files: Vec<_> = maps
        .iter()
        .enumerate()
        .flat_map(|(map_index, map)| {
            fs::read_dir(map)
                .into_iter()
                .flatten()
                .filter_map(move |entry| {
                    let path = entry.ok()?.path();
                    let (x, y) = path
                        .file_name()?
                        .to_str()?
                        .strip_suffix(".lotheader")?
                        .split_once('_')?;
                    let cell: CellAt = (x.parse().ok()?, y.parse().ok()?);
                    map.join(format!("world_{}_{}.lotpack", cell.0, cell.1))
                        .is_file()
                        .then_some((map_index, cell, path))
                })
        })
        .collect();
    let cells: HashSet<_> = header_files.iter().map(|(_, cell, _)| *cell).collect();
    let bounds = cells.iter().map(|&(x, y)| [x, y, x, y]).reduce(|a, b| {
        [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
    }).unwrap_or([0, 0, 1, 1]);
    let mut index: HashMap<_, Vec<_>> = HashMap::new();
    let side = i64::from(CELL_SIDE);
    let mut indexed = HashSet::new();
    for (map_index, cell, path) in header_files {
        let Ok(bytes) = fs::read(path) else { continue };
        let Ok(header) = CellHeader::parse(&bytes) else {
            continue;
        };
        if indexed.insert(cell) {
            for (index, members) in header.buildings.iter().enumerate() {
                if members.iter().filter_map(|&id| header.rooms.get(id))
                    .filter(|room| !room.name.eq_ignore_ascii_case("emptyoutside")).nth(2).is_some()
                {
                    large_buildings.push(BuildingId { cell, index });
                }
            }
        }
        let (ox, oy) = (i64::from(cell.0) * side, i64::from(cell.1) * side);
        for (room_index, room) in header.rooms.into_iter().enumerate() {
            let name: Arc<str> = Arc::from(room.name);
            for (x, y, width, height) in room.rectangles {
                if width <= 0 || height <= 0 {
                    continue;
                }
                let (x0, y0) = (ox + i64::from(x), oy + i64::from(y));
                let (x1, y1) = (x0 + i64::from(width), y0 + i64::from(height));
                let (cx0, cy0) = (x0.div_euclid(side), y0.div_euclid(side));
                let (cx1, cy1) = ((x1 - 1).div_euclid(side), (y1 - 1).div_euclid(side));
                if (cx0, cy0, cx1, cy1)
                    == (
                        i64::from(cell.0),
                        i64::from(cell.1),
                        i64::from(cell.0),
                        i64::from(cell.1),
                    )
                {
                    continue;
                }
                let mut insert = |destination| {
                    if destination != cell {
                        index.entry(destination).or_default().push(CrossingRoom {
                            id: (cell, room_index),
                            map_index,
                            level: room.level,
                            name: Arc::clone(&name),
                            bounds: (x0, y0, x1, y1),
                        });
                    }
                };
                if (cx1 - cx0 + 1) * (cy1 - cy0 + 1) <= cells.len() as i64 {
                    for cy in cy0..=cy1 {
                        for cx in cx0..=cx1 {
                            let (Ok(cx), Ok(cy)) = (i32::try_from(cx), i32::try_from(cy)) else {
                                continue;
                            };
                            if cells.contains(&(cx, cy)) {
                                insert((cx, cy));
                            }
                        }
                    }
                } else {
                    for &(cx, cy) in &cells {
                        if (cx0..=cx1).contains(&i64::from(cx))
                            && (cy0..=cy1).contains(&i64::from(cy))
                        {
                            insert((cx, cy));
                        }
                    }
                }
            }
        }
    }
    for rooms in index.values_mut() {
        rooms.sort_by_key(|room| (room.map_index, room.id));
    }
    (index, bounds)
}

#[test]
fn meta_bounds_include_authored_and_generated_extents_on_each_axis() {
    let mut map = WorldMap::empty();
    map.authored_bounds = [-10, -45, 80, 90];
    assert_eq!(map.meta_bounds([-70, -40, 100, 25]), [-70, -45, 100, 90]);
    assert_eq!(map.meta_bounds([-250, -250, 250, 250]), [-250, -250, 250, 250]);
}

fn load_cell(map: &Path, map_index: usize, cell_x: i32, cell_y: i32) -> CellLoad {
    let header_path = map.join(format!("{cell_x}_{cell_y}.lotheader"));
    let header = match fs::read(&header_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return CellLoad::Missing,
        Err(error) => return CellLoad::Failed(format!("{}: {error}", header_path.display())),
    };
    let pack_path = map.join(format!("world_{cell_x}_{cell_y}.lotpack"));
    let pack = match fs::read(&pack_path) {
        Ok(bytes) => bytes,
        Err(error) => return CellLoad::Failed(format!("{}: {error}", pack_path.display())),
    };
    match (CellHeader::parse(&header), LotPack::parse(pack)) {
        (Ok(header), Ok(pack)) => {
            let bounds = (0..header.buildings.len())
                .map(|index| header.building_bounds(index))
                .collect();
            CellLoad::Loaded(Cell {
                rooms: RoomIndex::default(),
                header,
                pack,
                bounds,
                map_index,
            })
        }
        (Err(error), _) => CellLoad::Failed(format!("{}: {error:?}", header_path.display())),
        (_, Err(error)) => CellLoad::Failed(format!("{}: {error:?}", pack_path.display())),
    }
}
