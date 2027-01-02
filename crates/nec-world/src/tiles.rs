//! Tile names to sprite ids, from `media/tile_definitions/*.tiles`
//! (`docs/terrain-format.md`, "Tile names to sprite ids").
//!
//! A tile has no name of its own: it is `<sheet>_<index>`, so the table only
//! needs each sheet's tileset number and size.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use crate::reader::{Error, Reader, Result};

/// `(file name, fileNumber)` in load order. `fileNumber` is hardcoded per file,
/// not the load order. The `.patch.tiles` file only changes properties.
const FILES: [(&str, i32); 6] = [
    ("newtiledefinitions.tiles", 1),
    ("tiledefinitions_erosion.tiles", 2),
    ("tiledefinitions_overlays.tiles", 4),
    ("tiledefinitions_b42chunkcaching.tiles", 5),
    ("jumbo_trees_big.tiles", 6),
    ("jumbo_trees.tiles", 8),
];

/// `jumbo_tree_01_0` is in no definition file: the client registers it by hand
/// as its "fake jumbo tree", registered with fileNumber 7: `7 * 512 * 512 + 6144`.
const FAKE_JUMBO_TREE: (&str, i32) = ("jumbo_tree_01_0", 7 * 512 * 512 + 6_144);
const REGION_STAIRS_BIT: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sheet {
    file_number: i32,
    tileset: i32,
    tile_count: i32,
}

/// What a tile's `container`, `ContainerCapacity`, `Freezer` and `FreezerCapacity`
/// properties say about the containers an object made from it carries. The
/// client builds the same containers from the same properties
/// (`IsoObject.createContainersFromSpriteProperties`), which is why the server
/// does not have to send them: it has to *agree* with them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TileContainers {
    /// ItemContainer.isFridge also consults IsFridge on the parent sprite.
    pub is_fridge: bool,
    /// Stock emptyTrash checks this sprite property, not the loot category.
    pub is_trash_can: bool,
    /// The `container` property: `counter`, `shelves`, `crate`, ...
    pub primary: Option<String>,
    /// `ContainerCapacity`, when the tile sets one.
    pub primary_capacity: Option<i32>,
    /// Whether the tile has a `Freezer` property: a second container, type
    /// `freezer`, after the primary one.
    pub freezer: bool,
    pub freezer_capacity: Option<i32>,
}

impl TileContainers {
    fn is_empty(&self) -> bool {
        self.primary.is_none() && !self.freezer
    }
}

/// The properties of a tile that has `IsMoveAble`: a sprite an object can be picked
/// up as (`M4-PERSISTENCE.md` 6e, `Moveable.ReadFromWorldSprite`). Every property
/// is kept, as `(key, value)` in file order, so a reader asks for the ones it
/// understands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MoveableTile {
    /// One-based stock grid index and total slots, including upper levels.
    pub grid: Option<(i32, i32)>,
    pub grid_size: Option<(i32, i32)>,
    pub properties: Vec<(String, String)>,
}

impl MoveableTile {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// `PickUpWeight`, in **tenths** of a weight unit (the item's weight is this
    /// divided by 10); `None` when the property is absent.
    pub fn pick_up_weight(&self) -> Option<f32> {
        self.get("PickUpWeight")?.trim().parse().ok()
    }

    /// Whether the tile emits light: the property `lightR` exists (`lightG` and
    /// `lightB` are the colour of the same light and do not decide it).
    pub fn emits_light(&self) -> bool {
        self.get("lightR").is_some()
    }

    /// `CustomItem`: the sprite stands for another item script (`Base.X`).
    pub fn custom_item(&self) -> Option<&str> {
        self.get("CustomItem").filter(|value| !value.is_empty())
    }
}

/// What a tile's properties make an object drawn with it (`M4-PERSISTENCE.md` 6f):
/// the class decides behaviour, and for doors and windows it decides whether the
/// object blocks. A tile that is neither is a plain `IsoObject` and has no entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectClass {
    Curtain { north: bool, closed_sprite: i32, open_sprite: i32 },
    Door(DoorTile),
    Window(WindowTile),
    WindowFrame { north: bool },
    /// A tree: the tile has the `tree` property or is a `vegetation_trees*` sprite.
    Tree(TreeTile),
}

/// An `IsoTree` as the client builds one from its tile (`M5-ZOMBIES.md` 6c5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeTile {
    /// The `tree` property clamped to `1..=8`, with stock's fallback of 4.
    pub size: u8,
    /// `LOGS_PER_SIZE[size - 1]` over `{1, 1, 2, 3, 4, 5, 6, 8}`.
    pub log_yield: u8,
    /// `max((logYield - 1) * 80, 40)`.
    pub damage: u16,
}

impl TreeTile {
    fn new(size: u8) -> Self {
        const LOGS_PER_SIZE: [u8; 8] = [1, 1, 2, 3, 4, 5, 6, 8];
        let size = size.clamp(1, 8);
        let log_yield = LOGS_PER_SIZE[usize::from(size) - 1];
        Self {
            size,
            log_yield,
            damage: ((u16::from(log_yield) - 1) * 80).max(40),
        }
    }
}

/// A door tile: the property `doorN` or `doorW`. (`doorFrN` and `doorFrW` are
/// frames and `UnbreakableWindowN` is a wall: none of them is a door.)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoorTile {
    /// `doorN`: the door sits on the north edge of its square; `doorW`: the west one.
    pub north: bool,
    /// The tile is itself the *open* sprite (a `DoubleDoor` whose index is 5 or more,
    /// a `GarageDoor` whose index is 4 or more): the client's loader marks such a door
    /// open, and so must the server.
    pub open: bool,
    /// The tile, or for an open-sprite tile the tile that closes it.
    pub closed_sprite: i32,
    /// The tile whose name index is the closed one plus 2 (4 for a `DoubleDoor`, 8
    /// for a `GarageDoor`); for an open-sprite tile, the tile itself.
    pub open_sprite: i32,
    /// 500, 2000 with `forceLocked`, 100 for a sprite whose name contains `fences`.
    pub health: i32,
    /// The `forceLocked` property: the door is always locked.
    pub force_locked: bool,
    /// Which kind of door: a plain one, a `DoubleDoor` (part index 1..8) or a
    /// `GarageDoor` (1..6).
    pub kind: DoorKind,
}

/// The door kinds 6f tells apart by property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoorKind {
    Plain,
    /// `DoubleDoor`: the open sprite is 4 tile names on.
    Double,
    /// `GarageDoor`: the open sprite is 8 tile names on.
    Garage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoorEdge {
    North,
    West,
    South,
    East,
}

/// One of the four panels in a stock double door.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoubleDoorPart {
    index: u8,
    north: bool,
    pub closed_sprite: i32,
    pub open_sprite: i32,
}

impl DoubleDoorPart {
    /// Stock panel number, shared by the closed and open forms.
    pub fn number(self) -> u8 {
        self.index + 1
    }

    pub fn offset_for(self, number: u8, open: bool) -> (i32, i32) {
        Self { index: number - 1, ..self }.offset(open)
    }

    /// Square offset from the first panel in either phase.
    pub fn offset(self, open: bool) -> (i32, i32) {
        let offsets = match (self.north, open) {
            (true, false) => [(0, 0), (1, 0), (2, 0), (3, 0)],
            (true, true) => [(0, 0), (0, 1), (3, 1), (3, 0)],
            (false, false) => [(0, 0), (0, -1), (0, -2), (0, -3)],
            (false, true) => [(0, 0), (1, 0), (1, -3), (0, -3)],
        };
        offsets[usize::from(self.index)]
    }
}

impl WindowTile {
    /// CellLoader checks removed glass before the smashed variant. A
    /// missing or zero offset refers to the intact tile, never to damage.
    pub fn authored_damage(&self, sprite: i32) -> Option<bool> {
        if sprite == self.closed_sprite {
            None
        } else if self.glass_removed_sprite == Some(sprite) {
            Some(true)
        } else if self.smashed_sprite == Some(sprite) {
            Some(false)
        } else {
            None
        }
    }
}

/// A glass window tile, marked with the lowercase `windowN` or `windowW` property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowTile {
    pub north: bool,
    /// The `WindowLocked` property: the window can never be opened (`permaLocked`).
    pub perma_locked: bool,
    /// The tile itself.
    pub closed_sprite: i32,
    /// The tile whose name index is this one plus `OpenTileOffset` (no offset: the
    /// same tile), and likewise for the two below. `None` only when the index the
    /// offset names is past the end of the sheet, so no such sprite exists.
    pub open_sprite: Option<i32>,
    pub smashed_sprite: Option<i32>,
    pub glass_removed_sprite: Option<i32>,
}

/// How many tiles of each kind a table classified, for the status notes and the
/// tests that pin them to the numbers the spec states.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClassCounts {
    pub door_north: usize,
    pub door_west: usize,
    pub window_north: usize,
    pub window_west: usize,
    /// Tiles classified as trees.
    pub trees: usize,
    /// Doors whose tile is the open sprite.
    pub doors_open_sprite: usize,
    pub doors_force_locked: usize,
    /// Closed doors whose open sprite names a tile past the end of the sheet, so they
    /// were given their own sprite for the open state.
    pub doors_without_open_sprite: usize,
    /// Windows with a state whose sprite does not exist.
    pub windows_missing_a_sprite: usize,
}

/// One sheet of a `.tiles` file, every tile's properties as `(key, value)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetDefinition {
    pub name: String,
    pub tileset: i32,
    pub tiles: Vec<Vec<(String, String)>>,
}

/// Parse a `.tiles` file into its sheets (`docs/terrain-format.md`).
pub fn read_sheets(bytes: &[u8]) -> Result<Vec<SheetDefinition>> {
    let mut reader = Reader::new(bytes);
    if reader.bytes(4)? != b"tdef" {
        return Err(Error::BadMagic);
    }
    let version = reader.i32()?;
    if version != 1 {
        return Err(Error::UnsupportedVersion(version));
    }
    let count = reader.count("sheet count")?;
    let mut sheets = Vec::new();
    for _ in 0..count {
        let name = reader.line()?;
        let _image = reader.line()?;
        let _width = reader.i32()?;
        let _height = reader.i32()?;
        let tileset = reader.i32()?;
        let tile_count = reader.i32()?;
        if tile_count < 0 {
            return Err(Error::Invalid("tile count"));
        }
        let mut tiles = Vec::new();
        for _ in 0..tile_count {
            let properties = reader.count("property count")?;
            let mut all = Vec::with_capacity(properties);
            for _ in 0..properties {
                let key = reader.line()?;
                let value = reader.line()?;
                all.push((key, value));
            }
            tiles.push(all);
        }
        sheets.push(SheetDefinition {
            name,
            tileset,
            tiles,
        });
    }
    Ok(sheets)
}

fn property<'a>(properties: &'a [(String, String)], key: &str) -> Option<&'a str> {
    properties
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn number(properties: &[(String, String)], key: &str) -> Option<i32> {
    property(properties, key)?.trim().parse().ok()
}

/// Classify one tile from its properties (`M4-PERSISTENCE.md` 6f), once, when the
/// table loads. `sprite_of(index)` is the id of the tile at `index` of the same
/// sheet, `None` past its end: the open and closed sprites are found by **name
/// index**, never by adding to the numeric id.
fn classify(
    sheet: &str,
    index: i32,
    properties: &[(String, String)],
    sprite_of: &dyn Fn(i32) -> Option<i32>,
) -> Option<ObjectClass> {
    let own = sprite_of(index)?;
    // CellLoader pairs the two halves of each eight-sprite curtain set.
    let curtain = |side| property(properties, side).is_some();
    let north = curtain("curtainN") || curtain("curtainS");
    if north || curtain("curtainW") || curtain("curtainE") {
        let closed = index & !4;
        return Some(ObjectClass::Curtain {
            north, closed_sprite: sprite_of(closed)?, open_sprite: sprite_of(closed + 4)?,
        });
    }
    let door_north = property(properties, "doorN").is_some();
    if door_north || property(properties, "doorW").is_some() {
        // The step from the closed tile to the open one, and where the open ones start.
        let double = number(properties, "DoubleDoor");
        let garage = number(properties, "GarageDoor");
        let (step, is_open) = match (double, garage) {
            (Some(at), _) => (4, at >= 5),
            (None, Some(at)) => (8, at >= 4),
            (None, None) => (2, false),
        };
        let force_locked = property(properties, "forceLocked").is_some();
        let health = if force_locked {
            2000
        } else if sheet.contains("fences") {
            100
        } else {
            500
        };
        let (closed_sprite, open_sprite) = if is_open {
            (sprite_of(index - step).unwrap_or(own), own)
        } else {
            (own, sprite_of(index + step).unwrap_or(own))
        };
        return Some(ObjectClass::Door(DoorTile {
            north: door_north,
            kind: match (double, garage) {
                (Some(_), _) => DoorKind::Double,
                (None, Some(_)) => DoorKind::Garage,
                (None, None) => DoorKind::Plain,
            },
            open: is_open,
            closed_sprite,
            open_sprite,
            health,
            force_locked,
        }));
    }
    let north = property(properties, "windowN").is_some();
    if north || property(properties, "windowW").is_some() {
        let shifted = |key: &str| sprite_of(index + number(properties, key).unwrap_or(0));
        return Some(ObjectClass::Window(WindowTile {
            north,
            perma_locked: property(properties, "WindowLocked").is_some(),
            closed_sprite: own,
            open_sprite: shifted("OpenTileOffset"),
            smashed_sprite: shifted("SmashedTileOffset"),
            glass_removed_sprite: shifted("GlassRemovedOffset"),
        }));
    }
    let north = property(properties, "WindowN").is_some();
    if north || property(properties, "WindowW").is_some() {
        return Some(ObjectClass::WindowFrame { north });
    }
    // A tree: the blocking comes from the tile type the client derives from the tile, so every
    // tile with the `tree` property and every `vegetation_trees*` sprite must be sent as an
    // `IsoTree`, or it blocks and does not draw (6c5).
    let vegetation = sheet.starts_with("vegetation_trees");
    if vegetation || property(properties, "tree").is_some() {
        let size = if sheet == "e_riverbirch_1" && index == 1 {
            1
        } else {
            number(properties, "tree").unwrap_or(4).clamp(1, 8) as u8
        };
        return Some(ObjectClass::Tree(TreeTile::new(size)));
    }
    None
}

#[derive(Debug, Clone, Copy)]
pub struct WaterSource {
    pub infinite: bool,
    pub piped: bool,
    pub amount: f32,
    pub footprint: Option<FixtureFootprint>,
}

#[derive(Debug, Clone, Copy)]
pub struct FixtureFootprint {
    grid: (i32, i32),
    pub offset: (i32, i32),
    pub size: (i32, i32),
}

/// Stock builds grids per sheet, movable group and facing. Keep the bounds
/// of each valid grid for piped fixtures and inventory flatpacks.
fn moveable_footprints(sheet: &SheetDefinition) -> HashMap<i32, FixtureFootprint> {
    let mut groups = HashMap::<_, Vec<_>>::new();
    for (index, props) in sheet.tiles.iter().enumerate() {
        if property(props, "IsMoveAble").is_none() && property(props, "SpriteGridPos").is_none() {
            continue;
        }
        if let (Some(group), Some(name)) =
            (property(props, "GroupName"), property(props, "CustomName"))
        {
            if !name.is_empty() {
                groups
                    .entry((group, name))
                    .or_default()
                    .push((index as i32, props.as_slice()));
            }
        }
    }
    let mut footprints = HashMap::new();
    for members in groups.into_values() {
        let mut facings = HashMap::<_, Vec<_>>::new();
        for (index, props) in &members {
            if let Some((facing, pos)) = fixture_grid_position(props) {
                facings.entry(facing).or_default().push((*index, pos));
            }
        }
        let count = facings.values().next().map_or(0, Vec::len);
        if count == 0
            || facings.len() * count != members.len()
            || facings.values().any(|tiles| tiles.len() != count)
        {
            continue;
        }
        let mut grids = Vec::new();
        for tiles in facings.into_values() {
            let positions: HashSet<_> = tiles.iter().map(|&(_, pos)| pos).collect();
            let levels: HashSet<_> = positions.iter().map(|&(_, _, z)| z).collect();
            if positions.len() != count
                || levels.iter().copied().max().unwrap_or(0) as usize + 1 != levels.len()
            {
                break;
            }
            let width = positions.iter().map(|&(x, _, _)| x).max().unwrap_or(0) + 1;
            let height = positions.iter().map(|&(_, y, _)| y).max().unwrap_or(0) + 1;
            grids.push((tiles, (width, height), levels.len() as i32));
        }
        if grids.len() * count == members.len() {
            for (tiles, size, depth) in grids {
                let Some(area) = size.0.checked_mul(size.1) else { continue };
                let Some(total) = area.checked_mul(depth) else { continue };
                for (index, (x, y, z)) in tiles {
                    footprints.insert(
                        index,
                        FixtureFootprint {
                            grid: (1 + x + y * size.0 + z * area, total),
                            offset: (x, y),
                            size,
                        },
                    );
                }
            }
        }
    }
    footprints
}

fn fixture_grid_position(properties: &[(String, String)]) -> Option<(&str, (i32, i32, i32))> {
    let facing = property(properties, "Facing")?;
    if !matches!(facing, "N" | "W" | "S" | "E") {
        return None;
    }
    let mut parts = property(properties, "SpriteGridPos")?.split(',');
    let x = parts.next()?.parse::<i16>().ok()?;
    let y = parts.next()?.parse::<i16>().ok()?;
    let mut z = parts.next().map_or(Some(0), |z| z.parse::<i16>().ok())?;
    if let Some(level) = property(properties, "SpriteGridLevel") {
        z = level.parse().ok()?;
    }
    (x >= 0 && y >= 0 && z >= 0 && parts.next().is_none())
        .then_some((facing, (x.into(), y.into(), z.into())))
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum WallOverlay {
    North,
    West,
    SouthEast,
    Any,
}

#[derive(Debug, Clone, Default)]
pub struct TileTable {
    sheets: HashMap<String, Sheet>,
    containers: HashMap<i32, TileContainers>,
    classes: HashMap<i32, ObjectClass>,
    damaged_windows: HashMap<i32, i32>,
    moveables: HashMap<i32, MoveableTile>,
    floors: HashSet<i32>,
    natural_floors: HashMap<i32, bool>,
    soft_landing_floors: HashSet<i32>,
    movement_hedges: HashSet<i32>,
    stairs: HashMap<i32, usize>,
    sloped_surfaces: HashMap<i32, (u8, f32, f32)>,
    sink_sprites: HashSet<i32>,
    table_surfaces: HashSet<i32>,
    story_tables: HashMap<i32, (u16, bool)>,
    table_items: HashSet<i32>,
    diamond_floors: HashSet<i32>,
    floor_overlays: HashSet<i32>,
    grime: HashSet<i32>,
    graffiti: HashSet<i32>,
    painting: HashMap<i32, (String, &'static str)>,
    wall_overlays: HashMap<i32, WallOverlay>,
    overlay_parents: HashMap<i32, [bool; 3]>,
    countertops: HashSet<i32>,
    craft_surfaces: HashSet<i32>,
    blocks_placement: HashSet<i32>,
    blocks_construction_passage: HashSet<i32>,
    countertop_parents: HashSet<i32>,
    authored_foliage: HashSet<i32>,
    stock_nature: HashSet<i32>,
    rain_blockers: HashSet<i32>,
    invincible_windows: HashSet<i32>,
    window_frame_wall_edges: HashMap<i32, [bool; 2]>,
    groundcover: HashSet<i32>,
    loose_ground_items: HashMap<i32, String>,
    farm_weeds: HashSet<i32>,
    story_roads: HashSet<i32>,
    basement_walls: HashSet<i32>,
    floor_clears: HashSet<i32>,
    removable_grass: HashSet<i32>,
    stumps: HashSet<i32>,
    grass_floors: HashSet<i32>,
    cuttable: HashSet<i32>,
    wall_vines: HashSet<i32>,
    attached_wall_props: HashSet<i32>,
    region_properties: HashMap<i32, u16>,
    solid: HashSet<i32>,
    tie_sheet_rope: HashSet<i32>,
    solid_trans: HashSet<i32>,
    corpse_exclusions: HashSet<i32>,
    corpse_edges: HashMap<i32, [bool; 2]>,
    hoppable: HashMap<i32, [bool; 2]>,
    water: HashMap<i32, WaterSource>,
    water_tiles: HashSet<i32>,
    tainted_water_tiles: HashSet<i32>,
    water_floors: HashSet<i32>,
    fuel_sources: HashMap<i32, (i32, char)>,
    fire_properties: HashMap<i32, TileFire>,
    non_ignition_appliances: HashSet<i32>,
    generator_registration_tiles: HashSet<i32>,
    generator_sounds: HashMap<i32, String>,
    room_light_switches: HashSet<i32>,
    fixture_lights: HashMap<i32, FixtureLight>,
    vision: HashMap<i32, TileVision>,
    population_edges: HashMap<i32, PopulationEdges>,
    story_edges: HashMap<i32, [bool; 5]>,
    door_sounds: HashMap<i32, String>,
    door_leaf_attachments: HashMap<i32, DoorEdge>,
    door_materials: HashMap<i32, Vec<String>>,
    scrap_materials: HashMap<i32, Vec<String>>,
    garage_parts: HashMap<i32, u8>,
    double_door_parts: HashMap<i32, DoubleDoorPart>,
    open_gate_parts: HashMap<i32, DoubleDoorPart>,
    garage_interior_sides: HashSet<i32>,
}

#[derive(Clone, Copy, Debug)]
pub struct FixtureLight {
    pub street: bool,
    pub bulb_color: Option<[f32; 3]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PopulationEdges {
    /// North and west `collide` after the sprite loader applies its rules.
    pub collide: [bool; 2],
    /// North and west frames and aperture flags checked by MapCollisionData.
    pub aperture: [bool; 2],
    pub hoppable: [bool; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TileVision {
    /// North and west, respectively.
    pub collide: [bool; 2],
    pub transparent: [bool; 2],
    pub cuts: [bool; 2],
    pub door: [bool; 2],
    pub door_transparent: bool,
    pub blocks_sight: bool,
    pub trans: bool,
    pub floor: bool,
    pub transparent_floor: bool,
    pub no_start: bool,
    pub elevated_floor: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TileFire {
    pub unflammable: bool,
    pub vegetation: bool,
    pub requirement: i32,
    pub burnt_sprite: Option<String>,
    pub interior_floor: bool,
    pub burnt: bool,
    pub wall_burnt: Option<u8>,
    pub rubble: bool,
    pub attached: bool,
    pub signal: bool,
    pub fence_burnt: Option<u8>,
}

impl TileTable {
    /// Load every definition file found in `dir`. A missing file is skipped: the
    /// main one covers almost all terrain and the rest are fallback sprites.
    pub fn load_dir(dir: &Path) -> Result<Self> {
        let mut table = Self::default();
        // IsoSpriteManager.AddSprite keeps the original ID but replaces the
        // sprite's properties. Merge before deriving flags so old ones cannot leak.
        let mut sheets = std::collections::BTreeMap::<String, (i32, SheetDefinition)>::new();
        for (name, file_number) in FILES {
            let path = dir.join(name);
            if !path.is_file() {
                continue;
            }
            for sheet in read_sheets(&fs::read(path)?)? {
                if let Some((_, original)) = sheets.get_mut(&sheet.name) {
                    for (dst, src) in original.tiles.iter_mut().zip(sheet.tiles) {
                        *dst = src;
                    }
                } else {
                    sheets.insert(sheet.name.clone(), (file_number, sheet));
                }
            }
        }
        for (_, (number, sheet)) in sheets {
            table.add_sheets(std::iter::once(sheet), number);
        }
        // IsoWorld.registerFakeJumboTree registers the map placeholder as
        // a real size-4 tree before WorldGenChunk asks the square for its tree.
        table.classes.insert(FAKE_JUMBO_TREE.1, ObjectClass::Tree(TreeTile::new(4)));
        table.vision.entry(FAKE_JUMBO_TREE.1).or_default().blocks_sight = true;
        let sound_patch = dir.join("tiledefinitions_noiseworks.patch.tiles");
        if sound_patch.is_file() {
            for sheet in read_sheets(&fs::read(sound_patch)?)? {
                for (index, properties) in sheet.tiles.iter().enumerate() {
                    if let Some(sound) = property(properties, "DoorSound") {
                        if let Some(id) = table.sprite_id(&format!("{}_{index}", sheet.name)) {
                            if matches!(table.class_of(id), Some(ObjectClass::Door(_))) {
                                table.door_sounds.insert(id, sound.to_owned());
                            }
                        }
                    }
                }
            }
        }
        Ok(table)
    }

    /// Parse one `.tiles` file. A sheet seen again keeps its first definition.
    pub fn add_file(&mut self, bytes: &[u8], file_number: i32) -> Result<()> {
        self.add_sheets(read_sheets(bytes)?, file_number);
        Ok(())
    }

    fn add_sheets(&mut self, sheets: impl IntoIterator<Item = SheetDefinition>, file_number: i32) {
        for sheet in sheets {
            // A sheet seen again keeps its first definition, properties included.
            if self.sheets.contains_key(&sheet.name) {
                continue;
            }
            let tile_count = sheet.tiles.len() as i32;
            let tileset = sheet.tileset;
            let footprints = moveable_footprints(&sheet);
            let sprite_of = |index: i32| {
                (0..tile_count)
                    .contains(&index)
                    .then(|| sprite_id_of(file_number, tileset, index))
            };
            for (index, properties) in sheet.tiles.iter().enumerate() {
                let index = index as i32;
                let id = sprite_id_of(file_number, tileset, index);
                if property(properties, "CanScrap").is_some() {
                    let materials: Vec<_> = ["Material", "Material2", "Material3"]
                        .into_iter()
                        .filter_map(|key| property(properties, key))
                        .filter(|value| !value.is_empty() && *value != "Undefined")
                        .map(str::to_owned)
                        .collect();
                    if !materials.is_empty() {
                        self.scrap_materials.insert(id, materials);
                    }
                }
                if property(properties, "lightswitch").is_some()
                    && property(properties, "lightR").is_none()
                    && property(properties, "streetlight").is_none()
                {
                    self.room_light_switches.insert(id);
                }
                if property(properties, "lightswitch").is_some()
                    && property(properties, "lightR").is_some()
                {
                    let bulb_color = property(properties, "IsMoveAble").map(|_| {
                        ["lightR", "lightG", "lightB"].map(|channel| {
                            property(properties, channel)
                                .and_then(|value| value.parse::<u8>().ok())
                                .map_or(1.0, |value| f32::from(value) / 255.0)
                        })
                    });
                    self.fixture_lights.insert(id, FixtureLight {
                        street: property(properties, "streetlight").is_some(),
                        bulb_color,
                    });
                }
                if (property(properties, "lightswitch").is_some()
                    && property(properties, "streetlight").is_none())
                    || matches!(property(properties, "signal"), Some("tv" | "radio"))
                    || property(properties, "radio").is_some()
                {
                    self.generator_registration_tiles.insert(id);
                }
                if sheet.name == "blends_grassoverlays_01"
                    || (sheet.name == "vegetation_groundcover_01" && (16..=23).contains(&index))
                    || matches!(sheet.name.as_str(), "vegetation_foliage_01" | "d_plants_1" | "f_bushes_1")
                {
                    self.groundcover.insert(id);
                }
                if sheet.name == "vegetation_foliage_01" {
                    self.authored_foliage.insert(id);
                }
                if property(properties, "solidfloor").is_some() {
                    self.floors.insert(id);
                    if sheet.name.starts_with("blends_natural") {
                        self.soft_landing_floors.insert(id);
                    }
                    if sheet.name.starts_with("blends_natural_01")
                        || sheet.name.starts_with("floors_exterior_natural")
                    {
                        // These are the sand variants recognized by stock hasSand.
                        let sand = sheet.name == "blends_natural_01" && matches!(index, 0 | 5 | 6 | 7);
                        self.natural_floors.insert(id, sand);
                    }
                }
                if property(properties, "Movement").is_some_and(|movement| {
                    movement.eq_ignore_ascii_case("HedgeLow") || movement.eq_ignore_ascii_case("HedgeHigh")
                }) {
                    self.movement_hedges.insert(id);
                }
                if sheet.name.contains("sink") {
                    self.sink_sprites.insert(id);
                }
                if property(properties, "IsTable").is_some() {
                    self.table_surfaces.insert(id);
                    let height = |name| property(properties, name).and_then(|v| v.parse::<u8>().ok()).unwrap_or_default();
                    self.story_tables.insert(id, (
                        u16::from(height("Surface")) + u16::from(height("ItemHeight")),
                        property(properties, "BedType").is_none(),
                    ));
                }
                if property(properties, "IsTableTop").is_some() {
                    self.table_items.insert(id);
                }
                if property(properties, "diamondFloor").is_some() {
                    self.diamond_floors.insert(id);
                }
                if let Some(kind) = property(properties, "PaintingType") {
                    let suffix = if property(properties, "WallNW").is_some() {
                        "Corner"
                    } else if ["WallN", "WindowN", "DoorWallN"].iter()
                        .any(|key| property(properties, key).is_some()) {
                        "North"
                    } else {
                        ""
                    };
                    self.painting.insert(id, (kind.to_owned(), suffix));
                }
                if sheet.name.contains("overlay_grime") {
                    self.grime.insert(id);
                }
                // IsoGridSquare.haveGraffiti checks substrings of the full sprite name.
                if sheet.name.contains("overlay_graffiti")
                    || sheet.name.contains("overlay_messages")
                    || (sheet.name == "constructedobjects_signs_01" && index.to_string().starts_with('4'))
                {
                    self.graffiti.insert(id);
                }
                if property(properties, "FloorOverlay").is_some() {
                    self.floor_overlays.insert(id);
                }
                if property(properties, "Countertop").is_some() {
                    self.countertops.insert(id);
                }
                if matches!(property(properties, "GroupName"), Some("Coffee" | "Espresso" | "Fryers Club")) {
                    self.non_ignition_appliances.insert(id);
                }
                let surface = property(properties, "Surface").and_then(|value| value.parse::<u8>().ok());
                match property(properties, "GenericCraftingSurface") {
                    Some("true") => {
                        self.craft_surfaces.insert(id);
                    }
                    Some("false") => (),
                    _ if surface.is_some_and(|height| (24..=47).contains(&height))
                        && property(properties, "IsSurfaceOffset").is_none() =>
                    {
                        self.craft_surfaces.insert(id);
                    }
                    _ => (),
                }
                if property(properties, "CountertopAttach").is_some() {
                    self.countertop_parents.insert(id);
                }
                if crate::stock_nature::is_nature_sheet(&sheet.name) {
                    self.stock_nature.insert(id);
                }
                if property(properties, "BlockRain").is_some() {
                    self.rain_blockers.insert(id);
                }
                if property(properties, "solid").is_some()
                    || property(properties, "solidtrans").is_some()
                {
                    self.solid.insert(id);
                }
                let has = |key| property(properties, key).is_some();
                // ISWorldObjectContextMenuLogic excludes moveables. The pickup
                // recipe uses CustomName, not the sprite's internal name.
                if let Some(name) = property(properties, "CustomName").filter(|name| {
                    !has("IsMoveAble") && matches!(*name, "4Stones" | "LargeStoneTwigs" | "LargeStone"
                        | "FlatStone" | "StoneTwigs" | "Stone" | "Stone2" | "Log" | "Twigs"
                        | "TreeBranch2" | "Limestone")
                }) {
                    self.loose_ground_items.insert(id, name.to_owned());
                }
                // CellLoader creates interactive objects before considering
                // WallOverlay. Some fireplaces, lights and windows have both.
                if has("WallOverlay") && !has("lightswitch") && !has("windowN") && !has("windowW")
                    && property(properties, "container") != Some("fireplace")
                {
                    let edge = if has("attachedSE") {
                        WallOverlay::SouthEast
                    } else if has("attachedW") {
                        WallOverlay::West
                    } else if has("attachedN") {
                        WallOverlay::North
                    } else {
                        WallOverlay::Any
                    };
                    self.wall_overlays.insert(id, edge);
                }
                if has("attachedN") || has("attachedW") || has("attachedNW") {
                    self.attached_wall_props.insert(id);
                }
                if has("TieSheetRope") {
                    self.tie_sheet_rope.insert(id);
                }
                if let Some(sound) = property(properties, "DoorSound") {
                    self.door_sounds.insert(id, sound.to_owned());
                }
                if has("attachedE") {
                    self.door_leaf_attachments.insert(id, DoorEdge::East);
                } else if has("attachedS") {
                    self.door_leaf_attachments.insert(id, DoorEdge::South);
                }
                let wall_corner = ["WallNW", "WallNWTrans", "UnbreakableWindowNW"]
                    .into_iter()
                    .any(has);
                let story_edges = [
                    has("WallN"), has("WallW"), has("WallNW"),
                    has("DoorWallN") || has("doorN"), has("DoorWallW") || has("doorW"),
                ];
                if story_edges.iter().any(|&v| v) {
                    self.story_edges.insert(id, story_edges);
                }
                let mut population_edges = PopulationEdges::default();
                for (axis, (collision, wall, window, aperture, hoppable)) in [
                    (
                        "collideN",
                        ["WallN", "WallNTrans", "UnbreakableWindowN"],
                        "WindowN",
                        ["doorFrN", "DoorWallN", "windowFN", "windowN"],
                        "HoppableN",
                    ),
                    (
                        "collideW",
                        ["WallW", "WallWTrans", "UnbreakableWindowW"],
                        "WindowW",
                        ["doorFrW", "DoorWallW", "windowFW", "windowW"],
                        "HoppableW",
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    population_edges.collide[axis] = has(collision)
                        || has(window)
                        || has(hoppable)
                        || wall_corner
                        || wall.into_iter().any(has);
                    population_edges.aperture[axis] = has(window) || aperture.into_iter().any(has);
                    // The stock sprite loader clears a preceding hoppable
                    // flag when it reads the uppercase window property.
                    population_edges.hoppable[axis] = properties
                        .iter()
                        .rev()
                        .find(|(key, _)| key == hoppable || key == window)
                        .is_some_and(|(key, _)| key == hoppable);
                }
                if population_edges != PopulationEdges::default() {
                    self.population_edges.insert(id, population_edges);
                }
                // RandomizedWorldBase.isSquareClear and IsoGridSquare.isSomethingTo.
                // Door frames alone aren't doors, unlike population apertures.
                if has("waterPiped") || has("bed") {
                    self.corpse_exclusions.insert(id);
                }
                let edges = [
                    population_edges.collide[0] || has("windowN") || has("doorN"),
                    population_edges.collide[1] || has("windowW") || has("doorW"),
                ];
                if edges != [false; 2] {
                    self.corpse_edges.insert(id, edges);
                }
                if has("solidtrans") && !has("solid") {
                    self.solid_trans.insert(id);
                }
                if has("makeWindowInvincible") {
                    self.invincible_windows.insert(id);
                }
                let hoppable = [has("HoppableN"), has("HoppableW")];
                if hoppable.iter().any(|&value| value) {
                    self.hoppable.insert(id, hoppable);
                }
                if has("BlocksPlacement") {
                    self.blocks_placement.insert(id);
                }
                if [
                    "solid", "solidtrans", "doorN", "doorW", "WallN", "WallNTrans",
                    "WallW", "WallWTrans", "WallNW",
                ].into_iter().any(has) {
                    self.blocks_construction_passage.insert(id);
                }
                // Stock expands authored wall aliases into edge flags as it loads sprites.
                let wall_n = ["WallN", "WallNTrans", "WallNW", "WallNWTrans"].into_iter().any(has);
                let wall_w = ["WallW", "WallWTrans", "WallNW", "WallNWTrans"].into_iter().any(has);
                let vision = TileVision {
                    collide: [
                        has("collideN") || wall_n,
                        has("collideW") || wall_w,
                    ],
                    transparent: [
                        ["transparentN", "WallNTrans", "WallNWTrans"].into_iter().any(has),
                        ["transparentW", "WallWTrans", "WallNWTrans"].into_iter().any(has),
                    ],
                    cuts: [
                        !has("WallSE") && (has("cutN") || wall_n),
                        !has("WallSE") && (has("cutW") || wall_w),
                    ],
                    door: [has("doorN"), has("doorW")],
                    door_transparent: has("doorTrans"),
                    blocks_sight: has("solid") || has("blocksight"),
                    trans: has("trans"),
                    floor: has("solidfloor"),
                    transparent_floor: has("transparentFloor"),
                    no_start: has("noStart"),
                    elevated_floor: ["stairsTN", "stairsTW", "stairsMN", "stairsMW"]
                        .into_iter()
                        .any(has),
                };
                if vision != TileVision::default() {
                    self.vision.insert(id, vision);
                }
                // IsoWorld expands these aliases into cut edges while loading sprites.
                let edges = [
                    vision.cuts[0] || ["DoorWallN", "DoorWallNTrans", "WindowN", "UnbreakableWindowN",
                        "UnbreakableWindowNW"].into_iter().any(has),
                    vision.cuts[1] || ["DoorWallW", "DoorWallWTrans", "WindowW", "UnbreakableWindowW",
                        "UnbreakableWindowNW"].into_iter().any(has),
                    has("WallSE"),
                ];
                if edges.iter().any(|&v| v) {
                    self.overlay_parents.insert(id, edges);
                }
                // NatureBush replaces seasonal authored sprites with mature
                // trunks (8..15) before ISRemoveBush checks canBeCut.
                if has("canBeCut") || sheet.name == "f_bushes_1" {
                    self.cuttable.insert(id);
                }
                if sheet.name.starts_with("f_wallvines_") {
                    self.wall_vines.insert(id);
                }
                if has("grassFloor") {
                    self.grass_floors.insert(id);
                }
                if has("solidfloor") && (sheet.name.contains("street")
                    || matches!(property(properties, "FootstepMaterial"), Some("Sand" | "Gravel")))
                {
                    self.story_roads.insert(id);
                }
                if ["WallW", "WallN", "WallNW", "WallSE"].into_iter().any(has) {
                    self.basement_walls.insert(id);
                }
                // BuildRecipeCode.floor.OnCreate spares rugs and excludes trees
                // from the vegetation branch.
                if !sheet.name.contains("floors_rugs")
                    && (["canBeRemoved", "solidfloor", "noStart", "taintedWater"].into_iter().any(has)
                        || sheet.name.contains("blends_grassoverlays")
                        || has("vegitation") && !has("tree") && !sheet.name.starts_with("vegetation_trees"))
                {
                    self.floor_clears.insert(id);
                }
                if matches!(property(properties, "CustomName"), Some("Small Stump" | "Tree Stump" | "Stump")) {
                    self.stumps.insert(id);
                }
                if has("canBeRemoved") {
                    self.removable_grass.insert(id);
                }
                if ["canBeRemoved", "vegitation", "canBeCut"]
                    .into_iter()
                    .any(has)
                    || sheet.name.starts_with("blends_grassoverlays")
                {
                    self.farm_weeds.insert(id);
                }
                if let Some(prefix) = property(properties, "GeneratorSound") {
                    self.generator_sounds.insert(id, prefix.to_owned());
                }
                let fire = TileFire {
                    unflammable: has("unflamable"),
                    vegetation: has("vegitation"),
                    requirement: property(properties, "firerequirement")
                        .or_else(|| property(properties, "fireRequirement"))
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(0),
                    burnt_sprite: property(properties, "BurntTile").map(str::to_owned),
                    rubble: has("solidtrans") || has("bed") || has("waterPiped"),
                    attached: ["attachedN", "attachedS", "attachedE", "attachedW"].into_iter().any(has),
                    signal: matches!(property(properties, "signal"), Some("tv" | "radio")) || has("radio"),
                    fence_burnt: if (sheet.name.starts_with("fencing_") || sheet.name.starts_with("fixtures_railings_"))
                        && (has("HoppableN") || has("HoppableW"))
                    {
                        Some(match (has("transparentW"), has("transparentN")) {
                            (true, false) => 0,
                            (false, true) => 1,
                            _ => 2,
                        })
                    } else { None },
                    interior_floor: has("solidfloor") && !has("exterior"),
                    burnt: sheet.name.contains("_burnt"),
                    wall_burnt: if sheet.name.starts_with("fencing_")
                        || sheet.name.starts_with("fixtures_railings_")
                    {
                        None
                    } else if has("WindowW") || has("windowW") {
                        Some(8)
                    } else if has("WindowN") || has("windowN") {
                        Some(9)
                    } else if has("DoorWallW") {
                        Some(10)
                    } else if has("DoorWallN") {
                        Some(11)
                    } else if has("WallSE") {
                        Some(3)
                    } else if wall_n || wall_w {
                        // IsoWorld expands wall aliases to collision edges before
                        // BurnWalls chooses the facing of the damaged wall.
                        match (vision.collide[1], vision.collide[0]) {
                            (true, false) => Some(0),
                            (false, true) => Some(1),
                            (true, true) => Some(2),
                            (false, false) => None,
                        }
                    } else {
                        None
                    },
                };
                if fire.unflammable
                    || fire.vegetation
                    || fire.requirement != 0
                    || fire.burnt_sprite.is_some()
                    || fire.interior_floor
                    || fire.burnt
                    || fire.wall_burnt.is_some()
                    || fire.rubble || fire.attached || fire.signal || fire.fence_burnt.is_some()
                {
                    self.fire_properties.insert(id, fire);
                }
                let north_cut = wall_corner
                    || [
                        "cutN",
                        "doorFrN",
                        "WallN",
                        "WallNTrans",
                        "WindowN",
                        "windowN",
                        "DoorWallN",
                        "DoorWallNTrans",
                        "UnbreakableWindowN",
                    ]
                    .into_iter()
                    .any(has);
                let west_cut = wall_corner
                    || [
                        "cutW",
                        "doorFrW",
                        "WallW",
                        "WallWTrans",
                        "WindowW",
                        "windowW",
                        "DoorWallW",
                        "DoorWallWTrans",
                        "UnbreakableWindowW",
                    ]
                    .into_iter()
                    .any(has);
                let stair = ["stairsTN", "stairsTW", "stairsMN", "stairsMW", "stairsBN", "stairsBW"]
                    .into_iter().position(has);
                let region = u16::from(north_cut)
                    | u16::from(west_cut) << 1
                    | u16::from(has("WindowN") || has("windowN") || has("DoorWallN")) << 2
                    | u16::from(has("WindowW") || has("windowW") || has("DoorWallW")) << 3
                    | u16::from(has("solidfloor")) << 4
                    | u16::from(stair.is_some()) << REGION_STAIRS_BIT
                    | u16::from(has("WallSE")) << 6;
                if region != 0 {
                    self.region_properties.insert(id, region);
                }
                if let Some(stair) = stair {
                    self.stairs.insert(id, stair);
                }
                if let Some(direction) = property(properties, "SlopedSurfaceDirection")
                    .and_then(|value| value.as_bytes().first().copied())
                {
                    let height = |name| property(properties, name)
                        .and_then(|value| value.parse::<i32>().ok()).unwrap_or_default() as f32;
                    self.sloped_surfaces.insert(id, (
                        direction, height("SlopedSurfaceHeightMin"), height("SlopedSurfaceHeightMax"),
                    ));
                }
                let mut containers = TileContainers::default();
                for (key, value) in properties {
                    match key.as_str() {
                        "container" if !value.is_empty() => {
                            containers.primary = Some(value.clone());
                        }
                        "ContainerCapacity" => containers.primary_capacity = value.parse().ok(),
                        "IsTrashCan" => containers.is_trash_can = true,
                        "IsFridge" => containers.is_fridge = true,
                        "Freezer" => containers.freezer = true,
                        "FreezerCapacity" => containers.freezer_capacity = value.parse().ok(),
                        _ => {}
                    }
                }
                // Stock shared/Util/CustomTileProps.lua overrides this sprite
                // after the binary tile definitions load.
                if sheet.name == "camping_01" && index == 6 {
                    containers.primary_capacity = Some(15);
                }
                if let Some(amount) = number(properties, "fuelAmount") {
                    // IsoSprite.getFacing falls back to east in getPipedFuelAmount.
                    let facing = match property(properties, "Facing") {
                        Some("N") => 'N',
                        Some("W") => 'W',
                        Some("S") => 'S',
                        _ => 'E',
                    };
                    self.fuel_sources.insert(id, (amount, facing));
                }
                let amount = number(properties, "waterAmount")
                    .or_else(|| number(properties, "WaterAmount"))
                    .unwrap_or(0) as f32;
                if property(properties, "FloorMaterial") == Some("Water") {
                    self.water_floors.insert(id);
                }
                if has("taintedWater") {
                    self.tainted_water_tiles.insert(id);
                }
                let water_tile = property(properties, "water").is_some();
                if water_tile {
                    self.water_tiles.insert(id);
                }
                let infinite = water_tile || amount >= 9999.0;
                let piped = property(properties, "waterPiped").is_some();
                if infinite || piped || amount > 0.0 {
                    self.water.insert(
                        id,
                        WaterSource {
                            infinite,
                            piped,
                            amount,
                            footprint: footprints.get(&index).copied(),
                        },
                    );
                }
                if !containers.is_empty() {
                    self.containers.insert(id, containers);
                }
                if let Some(class) = classify(&sheet.name, index, properties, &sprite_of) {
                    if let ObjectClass::Door(door) = &class {
                        if let Some(part @ 1..=4) = number(properties, "DoubleDoor") {
                            let panel = (part - 1) as u8;
                            let offsets = if door.north { [5, 3, 4, 4] } else { [4, 4, 5, 3] };
                            let step = offsets[usize::from(panel)];
                            if let Some(open_sprite) = sprite_of(index + step) {
                                self.double_door_parts.insert(
                                    id,
                                    DoubleDoorPart {
                                        index: panel,
                                        north: door.north,
                                        closed_sprite: id,
                                        open_sprite,
                                    },
                                );
                            }
                        }
                        // CellLoader takes north from the authored sprite, even
                        // when the map starts with the gate already swung open.
                        if let Some(part @ 5..=8) = number(properties, "DoubleDoor") {
                            let panel = (part - 5) as u8;
                            let offsets = if door.north { [5, 3, 4, 4] } else { [4, 4, 5, 3] };
                            if let Some(closed_sprite) = sprite_of(index - offsets[usize::from(panel)]) {
                                self.open_gate_parts.insert(id, DoubleDoorPart {
                                    index: panel, north: door.north, closed_sprite, open_sprite: id,
                                });
                            }
                        }
                        if door.kind == DoorKind::Garage {
                            if has("InteriorSide") {
                                self.garage_interior_sides.insert(id);
                            }
                            if let Some(part @ 1..=6) = number(properties, "GarageDoor") {
                                self.garage_parts.insert(id, ((part - 1) % 3 + 1) as u8);
                            }
                        }
                    }
                    if matches!(class, ObjectClass::Door(_)) {
                        let materials: Vec<_> = ["Material", "Material2", "Material3"]
                            .into_iter()
                            .filter_map(|key| property(properties, key))
                            .filter(|value| !value.is_empty())
                            .map(str::to_owned)
                            .collect();
                        if !materials.is_empty() {
                            self.door_materials.insert(id, materials);
                        }
                    }
                    // IsoWorld.loadedTileDefinitions builds reverse lookups for
                    // already smashed panes and panes with their glass removed.
                    if let ObjectClass::Window(window) = &class {
                        for sprite in [window.smashed_sprite, window.glass_removed_sprite]
                            .into_iter().flatten().filter(|&sprite| sprite != id)
                        {
                            self.damaged_windows.insert(sprite, id);
                        }
                    }
                    self.classes.insert(id, class);
                } else {
                    let corner = ["WallNW", "WallNWTrans", "UnbreakableWindowNW"].into_iter().any(has);
                    let north = corner || ["WallN", "WallNTrans", "UnbreakableWindowN"].into_iter().any(has);
                    let west = corner || ["WallW", "WallWTrans", "UnbreakableWindowW"].into_iter().any(has);
                    if north || west {
                        self.window_frame_wall_edges.insert(id, [north, west]);
                    }
                }
                if property(properties, "IsMoveAble").is_some() {
                    self.moveables.insert(
                        id,
                        MoveableTile {
                            grid: footprints.get(&index).map(|g| g.grid),
                            grid_size: footprints.get(&index).map(|g| g.size),
                            properties: properties.clone(),
                        },
                    );
                }
            }
            self.sheets.insert(
                sheet.name,
                Sheet {
                    file_number,
                    tileset,
                    tile_count,
                },
            );
        }
    }

    /// Aggregate the sprite inputs to IsoRegions.calculateSquareFlags.
    pub fn region_properties(&self, sprite: i32) -> u16 {
        self.region_properties.get(&sprite).copied().unwrap_or(0)
    }

    pub fn generator_sound(&self, sprite: i32) -> &str {
        self.generator_sounds.get(&sprite).map_or("Generator", String::as_str)
    }

    pub fn fire_properties(&self, sprite: i32) -> Option<&TileFire> {
        self.fire_properties.get(&sprite)
    }

    pub fn appliance_can_light_tobacco(&self, sprite: i32) -> bool {
        !self.non_ignition_appliances.contains(&sprite)
    }

    pub fn makes_window_invincible(&self, sprite: i32) -> bool {
        self.invincible_windows.contains(&sprite)
    }

    pub(crate) fn window_frame_wall_edges(&self, sprite: i32) -> [bool; 2] {
        self.window_frame_wall_edges.get(&sprite).copied().unwrap_or_default()
    }

    pub fn vision(&self, sprite: i32) -> TileVision {
        self.vision.get(&sprite).copied().unwrap_or_default()
    }

    /// Raw WallN, WallW, WallNW, north door and west door for room stories.
    pub fn story_edges(&self, sprite: i32) -> [bool; 5] {
        self.story_edges.get(&sprite).copied().unwrap_or_default()
    }

    pub fn population_edges(&self, sprite: i32) -> PopulationEdges {
        self.population_edges
            .get(&sprite)
            .copied()
            .unwrap_or_default()
    }

    pub fn door_sound(&self, sprite: i32) -> &str {
        self.door_sounds.get(&sprite).map_or("WoodDoor", String::as_str)
    }

    /// Stock getSpriteEdge uses the open sprite attachment before the rotated edge.
    pub fn door_leaf_edge(&self, sprite: i32, north: bool, swinging_open: bool) -> DoorEdge {
        if swinging_open {
            if let Some(&edge) = self.door_leaf_attachments.get(&sprite) {
                return edge;
            }
        }
        if north != swinging_open {
            DoorEdge::North
        } else {
            DoorEdge::West
        }
    }

    pub fn uses_wood_scrap(&self, sprite: i32) -> bool {
        self.scrap_materials(sprite).first().is_some_and(|name| name == "Wood")
    }

    /// Furniture and player-built structures can share material definitions
    /// even when the sprite cannot be picked up.
    pub fn scrap_materials(&self, sprite: i32) -> &[String] {
        self.scrap_materials.get(&sprite).map_or(&[], Vec::as_slice)
    }

    pub fn door_materials(&self, sprite: i32) -> &[String] {
        self.door_materials.get(&sprite).map_or(&[], Vec::as_slice)
    }

    pub fn garage_part(&self, sprite: i32) -> Option<u8> {
        self.garage_parts.get(&sprite).copied()
    }

    /// Resolve from the original map tile, including gates authored open.
    pub fn authored_gate_part(&self, sprite: i32) -> Option<DoubleDoorPart> {
        self.double_door_part(sprite).or_else(|| self.open_gate_parts.get(&sprite).copied())
    }

    pub fn double_door_part(&self, closed_sprite: i32) -> Option<DoubleDoorPart> {
        self.double_door_parts.get(&closed_sprite).copied()
    }

    pub fn garage_interior_side(&self, sprite: i32) -> bool {
        self.garage_interior_sides.contains(&sprite)
    }

    pub fn is_floor(&self, sprite: i32) -> bool {
        self.floors.contains(&sprite)
    }

    /// Returns whether the first solid floor is sand, or `None` for a non-natural floor.
    pub fn natural_floor_sand(&self, sprites: &[i32]) -> Option<bool> {
        self.first_solid_floor(sprites)
            .and_then(|floor| self.natural_floors.get(&floor).copied())
    }

    pub fn soft_landing_floor(&self, sprites: &[i32]) -> bool {
        self.first_solid_floor(sprites)
            .is_some_and(|floor| self.soft_landing_floors.contains(&floor))
    }

    fn first_solid_floor(&self, sprites: &[i32]) -> Option<i32> {
        sprites.iter().copied().find(|&sprite| self.is_floor(sprite))
    }

    /// Tree whose slow factor is used by stock's walking and running code.
    pub fn movement_tree(&self, sprites: &[i32]) -> Option<TreeTile> {
        let tree = sprites.iter().find_map(|&sprite| match self.class_of(sprite) {
            Some(ObjectClass::Tree(tree)) => Some(*tree),
            _ => None,
        })?;
        (tree.size > 2 || sprites.iter().any(|sprite| self.movement_hedges.contains(sprite)))
            .then_some(tree)
    }

    pub fn is_stair(&self, sprite: i32) -> bool {
        self.region_properties(sprite) & (1 << REGION_STAIRS_BIT) != 0
    }

    /// Axis (north or west) and distance from the top section.
    pub fn stair_section(&self, sprite: i32) -> Option<(bool, i32)> {
        self.stairs.get(&sprite).map(|&i| (i % 2 == 0, (i / 2) as i32))
    }

    pub fn is_top_stair(&self, sprite: i32, north: bool) -> bool {
        self.stairs.get(&sprite) == Some(&usize::from(!north))
    }

    /// Terrain on which the stock population manager can materialize a zombie.
    pub fn supports_standing(&self, sprites: &[i32]) -> bool {
        sprites.iter().any(|&sprite| {
            self.is_floor(sprite)
                || self.is_stair(sprite)
                || self.sloped_surfaces.contains_key(&sprite)
        })
    }

    /// Dedicated stock getApparentZ relative to the owning tile's level.
    pub fn apparent_floor_height(&self, sprites: &[i32], x: f32, y: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        let y = y.clamp(0.0, 1.0);
        if let Some(&stair) = sprites.iter().filter_map(|sprite| self.stairs.get(sprite)).min() {
            let alpha = if stair % 2 == 0 { 1.0 - y } else { 1.0 - x };
            let (low, high) = [(0.6666 + 0.1, 1.0), (0.3333 + 0.1, 0.6666 + 0.1), (0.01, 0.3333 + 0.1)][stair / 2];
            return low + (high - low) * alpha;
        }
        let Some(&(direction, low, high)) = sprites.iter().rev()
            .find_map(|sprite| self.sloped_surfaces.get(sprite))
        else {
            return 0.0;
        };
        let alpha = match direction {
            b'N' => 1.0 - y,
            b'S' => y,
            b'W' => 1.0 - x,
            b'E' => x,
            _ => return 0.0,
        };
        ((low + (high - low) * alpha) / 100.0).max(0.0)
    }

    pub fn covered_table(&self, sprites: &[i32], index: usize) -> bool {
        sprites.get(index).is_some_and(|id| self.table_surfaces.contains(id))
            && sprites[index + 1..].iter().any(|id| {
                self.table_surfaces.contains(id) || self.table_items.contains(id)
            })
    }

    pub(crate) fn is_diamond_floor(&self, sprite: i32) -> bool {
        self.diamond_floors.contains(&sprite)
    }

    pub fn is_floor_overlay(&self, sprite: i32) -> bool {
        self.floor_overlays.contains(&sprite)
    }

    pub(crate) fn wall_vine(&self, sprite: i32) -> bool {
        self.wall_vines.contains(&sprite)
    }

    pub(crate) fn wall_overlay(&self, sprite: i32) -> Option<WallOverlay> {
        self.wall_overlays.get(&sprite).copied()
    }

    pub(crate) fn overlay_edges(&self, sprite: i32) -> Option<[bool; 3]> {
        self.overlay_parents.get(&sprite).copied()
    }

    pub(crate) fn is_countertop(&self, sprite: i32) -> bool {
        self.countertops.contains(&sprite)
    }

    pub fn is_crafting_surface(&self, sprite: i32) -> bool {
        self.craft_surfaces.contains(&sprite)
    }

    pub fn construction_collision(&self, sprite: i32) -> (bool, bool) {
        (
            self.blocks_placement.contains(&sprite),
            !self.blocks_construction_passage.contains(&sprite),
        )
    }

    pub(crate) fn accepts_countertop(&self, sprite: i32) -> bool {
        self.countertop_parents.contains(&sprite)
    }

    pub(crate) fn is_stock_nature(&self, sprite: i32) -> bool {
        self.stock_nature.contains(&sprite)
            && self.class_of(sprite).is_none()
            && !self.is_floor(sprite)
            && !self.is_floor_overlay(sprite)
            && self.containers_of(sprite).is_none()
    }

    /// NatureBush removes these authored markers, including sprites Necrod
    /// used to serialize as trees. Native bush objects get fresh identities.
    pub fn is_authored_foliage(&self, sprite: i32) -> bool {
        self.authored_foliage.contains(&sprite)
    }

    pub fn blocks_rain(&self, sprite: i32) -> bool {
        self.is_floor(sprite) || self.rain_blockers.contains(&sprite)
    }

    pub fn sheet_count(&self) -> usize {
        self.sheets.len()
    }

    /// The sheet name and tile index a sprite id of a later file (`2` and up) names, found by
    /// inverting the id formula; `None` for a main-file id or an id no sheet holds.
    pub fn fuel_source(&self, sprite: i32) -> Option<i32> {
        self.fuel_sources.get(&sprite).map(|p| p.0)
    }

    pub fn pump_facing(&self, sprite: i32) -> Option<char> {
        self.fuel_sources.get(&sprite).map(|p| p.1)
    }

    pub fn water_source(&self, sprite: i32) -> Option<WaterSource> {
        self.water.get(&sprite).copied()
    }

    pub fn is_story_road(&self, sprite: i32) -> bool {
        self.story_roads.contains(&sprite)
    }

    pub fn is_water_floor(&self, sprites: &[i32]) -> bool {
        self.first_solid_floor(sprites).is_some_and(|id| self.water_floors.contains(&id))
    }

    pub fn is_stair_water(&self, sprite: i32) -> bool {
        self.is_water_tile(sprite) || self.tainted_water_tiles.contains(&sprite)
    }

    pub fn is_water_tile(&self, sprite: i32) -> bool {
        self.water_tiles.contains(&sprite)
    }

    pub fn sheet_of(&self, sprite: i32) -> Option<(&str, i32)> {
        if sprite == FAKE_JUMBO_TREE.1 {
            return Some(("jumbo_tree_01", 0));
        }
        let (file, tileset, index) = match sprite {
            ..0 => return None,
            0..1_048_576 => (1, sprite / 1024 + 1, sprite % 1024),
            _ => {
                let past = sprite - 1_048_576;
                (past / 262_144 + 2, (past % 262_144) / 512 + 1, past % 512)
            }
        };
        self.sheets
            .iter()
            .find(|(_, sheet)| {
                sheet.file_number == file && sheet.tileset == tileset && index < sheet.tile_count
            })
            .map(|(name, _)| (name.as_str(), index))
    }

    /// Native painting category and orientation suffix for a map tile.
    pub fn painting(&self, sprite: i32) -> Option<(&str, &str)> {
        self.painting.get(&sprite).map(|(kind, suffix)| (kind.as_str(), *suffix))
    }

    pub fn is_grime(&self, sprite: i32) -> bool {
        self.grime.contains(&sprite)
    }

    pub fn is_graffiti(&self, sprite: i32) -> bool {
        self.graffiti.contains(&sprite)
    }

    /// Resolve a tile name to its installed sprite ID.
    pub fn sprite_id(&self, name: &str) -> Option<i32> {
        if name == FAKE_JUMBO_TREE.0 {
            return Some(FAKE_JUMBO_TREE.1);
        }
        let (sheet_name, index) = name.rsplit_once('_')?;
        let index: i32 = index.parse().ok()?;
        let sheet = self.sheets.get(sheet_name)?;
        if index < 0 || index >= sheet.tile_count {
            return None;
        }
        Some(sprite_id_of(sheet.file_number, sheet.tileset, index))
    }

    /// The tile name (`<sheet>_<index>`) and the definition file number of a sprite id.
    pub fn name_of(&self, sprite: i32) -> Option<(String, i32)> {
        self.sheets.iter().find_map(|(name, sheet)| {
            (0..sheet.tile_count)
                .find(|index| sprite_id_of(sheet.file_number, sheet.tileset, *index) == sprite)
                .map(|index| (format!("{name}_{index}"), sheet.file_number))
        })
    }

    /// The class an object drawn with `sprite` must be sent as, if it is not a plain
    /// `IsoObject` (`M4-PERSISTENCE.md` 6f).
    pub fn class_of(&self, sprite: i32) -> Option<&ObjectClass> {
        self.classes.get(&sprite).or_else(|| {
            self.classes.get(self.damaged_windows.get(&sprite)?)
        })
    }

    /// Plants and foliage that stock erosion may replace during initial validation.
    pub fn is_authored_groundcover(&self, sprite: i32) -> bool {
        self.groundcover.contains(&sprite)
    }

    pub fn loose_ground_item(&self, sprite: i32) -> Option<&str> {
        self.loose_ground_items.get(&sprite).map(String::as_str)
    }

    pub fn can_cut(&self, sprite: i32) -> bool {
        self.cuttable.contains(&sprite)
    }

    pub fn is_wall_attachment(&self, sprite: i32) -> bool {
        self.attached_wall_props.contains(&sprite)
    }

    pub fn is_grass_floor(&self, sprite: i32) -> bool {
        self.grass_floors.contains(&sprite)
    }

    pub(crate) fn basement_wall(&self, sprite: i32) -> bool {
        self.basement_walls.contains(&sprite)
    }

    pub fn cleared_by_floor(&self, sprite: i32) -> bool {
        self.floor_clears.contains(&sprite)
    }

    /// IsoObject.isStump uses the tile's CustomName, including jumbo variants.
    pub fn is_stump(&self, sprite: i32) -> bool {
        self.stumps.contains(&sprite)
    }

    pub fn can_remove_grass(&self, sprite: i32) -> bool {
        self.removable_grass.contains(&sprite)
    }

    pub fn is_farm_weed(&self, sprite: i32) -> bool {
        self.farm_weeds.contains(&sprite)
            || matches!(self.class_of(sprite), Some(ObjectClass::Tree(_)))
    }

    /// Whether an object drawn with `sprite` is a door (an `IsoDoor`, not a frame).
    pub fn is_walkable_floor(&self, sprites: &[i32]) -> bool {
        self.has_floor(sprites)
            && sprites.iter().all(|&id| !self.blocks_foot_traffic(id))
    }

    pub fn has_floor(&self, sprites: &[i32]) -> bool {
        sprites.iter().any(|id| self.floors.contains(id))
    }

    pub fn can_tie_sheet_rope(&self, sprites: &[i32]) -> bool {
        sprites.iter().any(|id| self.tie_sheet_rope.contains(id))
    }

    pub fn blocks_sheet_rope(&self, sprites: &[i32]) -> bool {
        sprites.iter().any(|id| {
            (self.solid.contains(id) && !self.solid_trans.contains(id)) || self.is_stair(*id)
        })
    }

    /// Furniture collision that a window traversal can cross, without solid
    /// wall collision on the same sprite.
    pub fn is_solid_trans(&self, sprite: i32) -> bool {
        self.solid_trans.contains(&sprite)
    }

    /// North and west hoppable edges are stored on the square that owns the sprite.
    pub fn is_hoppable(&self, sprite: i32, north: bool) -> bool {
        self.hoppable
            .get(&sprite)
            .is_some_and(|edges| edges[usize::from(!north)])
    }

    pub fn blocks_foot_traffic(&self, sprite: i32) -> bool {
        self.solid.contains(&sprite) || matches!(self.class_of(sprite), Some(ObjectClass::Tree(_)))
    }

    /// Return the north and west barriers of a free corpse placement square.
    pub fn corpse_square_edges(&self, sprites: impl Iterator<Item = i32>) -> Option<[bool; 2]> {
        let mut floor = false;
        let mut edges = [false; 2];
        for id in sprites {
            if self.blocks_foot_traffic(id) || self.is_stair(id) || self.corpse_exclusions.contains(&id) {
                return None;
            }
            floor |= self.is_floor(id);
            if let Some([north, west]) = self.corpse_edges.get(&id) {
                edges[0] |= *north;
                edges[1] |= *west;
            }
        }
        floor.then_some(edges)
    }

    pub fn is_door(&self, sprite: i32) -> bool {
        matches!(self.classes.get(&sprite), Some(ObjectClass::Door(_)))
    }

    /// How many tiles of each class were found.
    pub fn class_counts(&self) -> ClassCounts {
        let mut counts = ClassCounts::default();
        for class in self.classes.values() {
            match class {
                ObjectClass::Door(door) => {
                    counts.door_north += usize::from(door.north);
                    counts.door_west += usize::from(!door.north);
                    counts.doors_open_sprite += usize::from(door.open);
                    counts.doors_force_locked += usize::from(door.force_locked);
                    counts.doors_without_open_sprite +=
                        usize::from(!door.open && door.open_sprite == door.closed_sprite);
                }
                ObjectClass::Tree(_) => counts.trees += 1,
                ObjectClass::WindowFrame { .. } | ObjectClass::Curtain { .. } => {},
                ObjectClass::Window(window) => {
                    counts.window_north += usize::from(window.north);
                    counts.window_west += usize::from(!window.north);
                    counts.windows_missing_a_sprite += usize::from(
                        window.open_sprite.is_none()
                            || window.smashed_sprite.is_none()
                            || window.glass_removed_sprite.is_none(),
                    );
                }
            }
        }
        counts
    }

    /// The moveable tile named `name` (`<sheet>_<index>`), if the sprite exists and
    /// has the `IsMoveAble` property.
    pub fn moveable_by_name(&self, name: &str) -> Option<&MoveableTile> {
        self.moveable_by_id(self.sprite_id(name)?)
    }

    pub fn moveable_by_id(&self, id: i32) -> Option<&MoveableTile> {
        self.moveables.get(&id)
    }

    pub fn moveable_facing(&self, name: &str, facing: &str) -> Option<i32> {
        let (sheet, _) = name.rsplit_once('_')?;
        let original = self.moveable_by_name(name)?;
        let sheet = self.sheets.get(sheet)?;
        let group = original.get("GroupName")?;
        let name = original.get("CustomName")?;
        (0..sheet.tile_count).find_map(|index| {
            let id = sprite_id_of(sheet.file_number, sheet.tileset, index);
            let tile = self.moveable_by_id(id)?;
            (tile.get("GroupName") == Some(group)
                && tile.get("CustomName") == Some(name)
                && tile.get("Facing") == Some(facing))
            .then_some(id)
        })
    }

    /// How many tiles have `IsMoveAble`.
    pub fn moveable_count(&self) -> usize {
        self.moveables.len()
    }

    /// Every moveable tile, in no particular order.
    pub fn moveables(&self) -> impl Iterator<Item = &MoveableTile> {
        self.moveables.values()
    }

    /// RBBasic tests the sprite name independently of its localized label.
    pub fn is_sink_sprite(&self, sprite: i32) -> bool {
        self.sink_sprites.contains(&sprite)
    }

    /// Table height in square units and eligibility for desk clutter.
    pub fn story_table(&self, sprite: i32) -> Option<(f32, bool)> {
        self.story_surface(sprite, "desk")
    }

    pub fn story_surface(&self, sprite: i32, allowed: &str) -> Option<(f32, bool)> {
        let &(height, non_bed) = self.story_tables.get(&sprite)?;
        let container = self.containers_of(sprite).and_then(|c| c.primary.as_deref());
        Some((f32::from(height) / 96.0, non_bed && container.is_none_or(|kind| kind == allowed)))
    }

    /// The containers an object drawn with `sprite` carries, in the order the
    /// client creates them (primary first, then the freezer).
    pub fn containers_of(&self, sprite: i32) -> Option<&TileContainers> {
        self.containers.get(&sprite)
    }

    /// Switches and signals that register their authored square for stock generator scanning.
    pub fn registers_generator_square(&self, sprite: i32) -> bool {
        self.generator_registration_tiles.contains(&sprite)
    }

    /// An authored wall switch that controls its room's shared light state.
    pub fn is_room_light_switch(&self, sprite: i32) -> bool {
        self.room_light_switches.contains(&sprite)
    }

    pub fn fixture_light(&self, sprite: i32) -> Option<FixtureLight> {
        self.fixture_lights.get(&sprite).copied()
    }
}

fn sprite_id_of(file_number: i32, tileset: i32, index: i32) -> i32 {
    match file_number {
        1 => (tileset - 1) * 1024 + index,
        file => 1_048_576 + (file - 2) * 262_144 + (tileset - 1) * 512 + index,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_line(out: &mut Vec<u8>, text: &str) {
        out.extend_from_slice(text.as_bytes());
        out.push(b'\n');
    }

    fn put_i32(out: &mut Vec<u8>, value: i32) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    /// One sheet with `tiles` tiles, the first carrying one property.
    fn file(sheet: &str, tileset: i32, tiles: i32) -> Vec<u8> {
        let mut out = b"tdef".to_vec();
        put_i32(&mut out, 1);
        put_i32(&mut out, 1);
        put_line(&mut out, sheet);
        put_line(&mut out, "image.png");
        put_i32(&mut out, 8);
        put_i32(&mut out, 16);
        put_i32(&mut out, tileset);
        put_i32(&mut out, tiles);
        for tile in 0..tiles {
            put_i32(&mut out, i32::from(tile == 0));
            if tile == 0 {
                put_line(&mut out, "key");
                put_line(&mut out, "value");
            }
        }
        out
    }

    #[test]
    fn main_file_ids_follow_the_tileset_number() {
        let mut table = TileTable::default();
        table.add_file(&file("advertising_01", 88, 128), 1).unwrap();
        assert_eq!(table.sprite_id("advertising_01_0"), Some(89_088));
        assert_eq!(table.sprite_id("advertising_01_127"), Some(89_088 + 127));
        // Past the end of the sheet, and an unknown sheet.
        assert_eq!(table.sprite_id("advertising_01_128"), None);
        assert_eq!(table.sprite_id("nothing_here_0"), None);
        assert_eq!(table.sprite_id("advertising_01"), None);
    }

    #[test]
    fn later_files_use_their_own_base() {
        let mut table = TileTable::default();
        table.add_file(&file("d_floorleaves_1", 3, 16), 2).unwrap();
        table.add_file(&file("jumbo_tree_01", 12, 4), 8).unwrap();
        table.add_file(&file("jumbo_a", 1, 4), 8).unwrap();
        table.add_file(&file("jumbo_b", 1, 4), 6).unwrap();
        assert_eq!(
            table.sprite_id("d_floorleaves_1_5"),
            Some(1_048_576 + 2 * 512 + 5)
        );
        // Every file above 1 uses the generic formula; file 8 tileset 12 index 1.
        assert_eq!(
            table.sprite_id("jumbo_tree_01_1"),
            Some(1_048_576 + 6 * 262_144 + 11 * 512 + 1)
        );
        assert_eq!(table.sprite_id("jumbo_a_0"), Some(2_621_440));
        assert_eq!(table.sprite_id("jumbo_b_0"), Some(2_097_152));
        // The hand-registered fake tree is file 7.
        assert_eq!(table.sprite_id("jumbo_tree_01_0"), Some(1_841_152));
    }

    #[test]
    fn dropped_item_height_follows_stair_direction_and_ramp_grade() {
        let mut table = TileTable::default();
        table.add_file(&sheet_file("test_floor", 1, &[
            &[("stairsTN", "")],
            &[("stairsBW", "")],
            &[
                ("SlopedSurfaceDirection", "E"),
                ("SlopedSurfaceHeightMin", "20"),
                ("SlopedSurfaceHeightMax", "60"),
            ],
        ]), 1).unwrap();
        let north = table.sprite_id("test_floor_0").unwrap();
        let west = table.sprite_id("test_floor_1").unwrap();
        let ramp = table.sprite_id("test_floor_2").unwrap();
        for (sprites, x, y, expected) in [
            (&[north][..], 0.25, 0.0, 1.0),
            (&[north][..], 0.25, 1.0, 0.7666),
            (&[west][..], 0.0, 0.25, 0.4333),
            (&[west][..], 1.0, 0.25, 0.01),
            (&[west, north][..], 1.0, 0.0, 1.0),
            (&[ramp][..], 0.25, 0.9, 0.3),
            (&[ramp][..], 1.5, 0.1, 0.6),
            (&[][..], 0.5, 0.5, 0.0),
        ] {
            let actual = table.apparent_floor_height(sprites, x, y);
            assert!((actual - expected).abs() < 0.00001, "{actual} != {expected}");
        }
    }

    /// One sheet of `tiles.len()` tiles, each with the given properties.
    fn sheet_file(sheet: &str, tileset: i32, tiles: &[&[(&str, &str)]]) -> Vec<u8> {
        let mut out = b"tdef".to_vec();
        put_i32(&mut out, 1);
        put_i32(&mut out, 1);
        put_line(&mut out, sheet);
        put_line(&mut out, "image.png");
        put_i32(&mut out, 8);
        put_i32(&mut out, 16);
        put_i32(&mut out, tileset);
        put_i32(&mut out, tiles.len() as i32);
        for tile in tiles {
            put_i32(&mut out, tile.len() as i32);
            for (key, value) in *tile {
                put_line(&mut out, key);
                put_line(&mut out, value);
            }
        }
        out
    }

    fn table_of(sheet: &str, tiles: &[&[(&str, &str)]]) -> TileTable {
        let mut table = TileTable::default();
        table.add_file(&sheet_file(sheet, 5, tiles), 1).unwrap();
        table
    }

    #[test]
    fn interactive_wall_overlays_remain_objects() {
        let table = table_of("wall_test", &[
            &[("WallOverlay", ""), ("lightswitch", "")],
            &[("WallOverlay", ""), ("windowN", "")],
            &[("WallOverlay", ""), ("windowW", "")],
            &[("WallOverlay", ""), ("container", "fireplace")],
            &[("WallOverlay", ""), ("attachedN", "")],
        ]);
        let overlay = |i| table.wall_overlay(table.sprite_id(&format!("wall_test_{i}")).unwrap());
        for i in 0..4 {
            assert!(overlay(i).is_none());
        }
        assert!(matches!(overlay(4), Some(WallOverlay::North)));
    }

    #[test]
    fn curtain_pairs_use_all_four_directions_and_their_own_sprite_group() {
        let sides = ["curtainN", "curtainS", "curtainW", "curtainE"];
        for i in 8..16 {
            let props = vec![(sides[i % 4].to_owned(), String::new())];
            assert_eq!(classify("example", i as i32, &props, &|n| Some(n * 7)),
                Some(ObjectClass::Curtain {
                    north: i % 4 < 2,
                    closed_sprite: (8 + i as i32 % 4) * 7,
                    open_sprite: (12 + i as i32 % 4) * 7,
                }));
        }
    }

    #[test]
    fn sheet_rope_allows_solidtrans_but_not_solid_and_reads_tie_points() {
        let tiles = table_of("rope_test", &[
            &[("solidtrans", "")], &[("solid", "")], &[("TieSheetRope", "")],
        ]);
        let id = |n| tiles.sprite_id(&format!("rope_test_{n}")).unwrap();
        assert!(!tiles.blocks_sheet_rope(&[id(0)]));
        assert!(tiles.blocks_sheet_rope(&[id(1)]));
        assert!(tiles.can_tie_sheet_rope(&[id(0), id(2)]));
        assert!(!tiles.can_tie_sheet_rope(&[id(0)]));
    }

    #[test]
    fn fridge_property_preserves_the_original_loot_type() {
        let table = table_of("shop", &[
            &[("container", "displaycasebutcher"), ("IsFridge", "")],
            &[("container", "displaycasebakery")],
        ]);
        let lookup = |name| table.containers_of(table.sprite_id(name).unwrap()).unwrap();
        assert_eq!(lookup("shop_0").primary.as_deref(), Some("displaycasebutcher"));
        assert!(lookup("shop_0").is_fridge);
        assert!(!lookup("shop_1").is_fridge);
    }

    #[test]
    fn movement_tree_skips_a_small_tree_without_a_hedge_and_uses_stock_object_order() {
        let table = table_of("test_woodland", &[
            &[("tree", "2")],
            &[("tree", "4")],
            &[("Movement", "HedgeLow")],
            &[("tree", "6")],
        ]);
        let tile = |index| table.sprite_id(&format!("test_woodland_{index}")).unwrap();
        assert_eq!(table.movement_tree(&[tile(0), tile(1)]), None);
        assert_eq!(table.movement_tree(&[tile(2)]), None);
        assert_eq!(table.movement_tree(&[tile(0), tile(2)]).unwrap().size, 2);
        assert_eq!(table.movement_tree(&[tile(1), tile(3)]).unwrap().size, 4);
        assert_eq!(table.movement_tree(&[tile(3), tile(1)]).unwrap().size, 6);
    }

    #[test]
    fn vegetation_trees_use_the_sprite_size_for_movement_and_yield() {
        let table = table_of("vegetation_trees_01", &[&[("tree", "2")], &[]]);
        let small = table.sprite_id("vegetation_trees_01_0").unwrap();
        let default_size = table.sprite_id("vegetation_trees_01_1").unwrap();
        assert_eq!(table.class_of(small), Some(&ObjectClass::Tree(TreeTile::new(2))));
        assert_eq!(table.movement_tree(&[small]), None);
        assert_eq!(table.movement_tree(&[default_size]).unwrap().size, 4);
        let birch = table_of("e_riverbirch_1", &[&[], &[("tree", "4")]]);
        assert_eq!(birch.class_of(birch.sprite_id("e_riverbirch_1_1").unwrap()), Some(&ObjectClass::Tree(TreeTile::new(1))));
    }

    #[test]
    fn movement_uses_the_first_solid_floor_and_the_stock_sand_blends() {
        let mut table = TileTable::default();
        let floor = &[("solidfloor", "")][..];
        table.add_file(&sheet_file("blends_natural_01", 5, &[floor; 9]), 2).unwrap();
        table.add_file(&sheet_file("floors_exterior_natural_01", 6, &[floor; 25]), 2).unwrap();
        table.add_file(&sheet_file("blends_street_01", 7, &[floor, &[]]), 2).unwrap();
        let sprite = |name: &str| table.sprite_id(name).unwrap();
        let road = sprite("blends_street_01_0");
        let overlay = sprite("blends_street_01_1");
        for index in 0..9 {
            let blend = sprite(&format!("blends_natural_01_{index}"));
            assert_eq!(table.natural_floor_sand(&[overlay, blend]), Some(matches!(index, 0 | 5 | 6 | 7)));
            assert_eq!(table.natural_floor_sand(&[road, blend]), None);
            assert!(table.soft_landing_floor(&[overlay, blend]));
            assert!(!table.soft_landing_floor(&[road, blend]));
        }
        assert_eq!(table.natural_floor_sand(&[sprite("floors_exterior_natural_01_24")]), Some(false));
        assert!(!table.soft_landing_floor(&[sprite("floors_exterior_natural_01_24")]));
    }

    fn door(table: &TileTable, name: &str) -> DoorTile {
        match table.class_of(table.sprite_id(name).unwrap()) {
            Some(ObjectClass::Door(door)) => door.clone(),
            other => panic!("{name} is not a door: {other:?}"),
        }
    }

    fn window(table: &TileTable, name: &str) -> WindowTile {
        match table.class_of(table.sprite_id(name).unwrap()) {
            Some(ObjectClass::Window(window)) => window.clone(),
            other => panic!("{name} is not a window: {other:?}"),
        }
    }

    #[test]
    fn population_edges_use_stock_collision_and_aperture_flags() {
        let table = table_of(
            "population_edges",
            &[
                &[("cutN", ""), ("WallSE", ""), ("DoorWallNTrans", "")],
                &[("WallNWTrans", "")],
                &[("windowFN", ""), ("DoorWallW", "")],
                &[("HoppableN", ""), ("WindowN", "")],
                &[("WindowW", ""), ("HoppableW", "")],
                &[("doorN", "")],
                &[("UnbreakableWindowW", ""), ("doorFrN", "")],
            ],
        );
        let edges = |index| {
            table.population_edges(table.sprite_id(&format!("population_edges_{index}")).unwrap())
        };
        assert_eq!(edges(0), PopulationEdges::default());
        assert_eq!(edges(1).collide, [true; 2]);
        assert_eq!(edges(2).collide, [false; 2]);
        assert_eq!(edges(2).aperture, [true; 2]);
        assert_eq!(edges(3).collide, [true, false]);
        assert_eq!(edges(3).aperture, [true, false]);
        assert_eq!(edges(3).hoppable, [false; 2]);
        assert_eq!(edges(4).hoppable, [false, true]);
        assert_eq!(edges(5), PopulationEdges::default());
        assert_eq!(edges(6).collide, [false, true]);
        assert_eq!(edges(6).aperture, [true, false]);
    }

    #[test]
    fn only_the_exact_door_and_window_properties_select_a_class() {
        let tiles: [&[(&str, &str)]; 12] = [
            &[("doorN", "")],
            &[("doorW", "")],
            &[("doorFrN", "")],
            &[("doorFrW", "")],
            // The old rule ("a key containing door") took this for a door.
            &[("DoorWallN", "")],
            &[("doorTrans", "")],
            &[("WindowN", "")],
            &[("WindowW", "")],
            &[("windowN", "")],
            &[("windowW", "")],
            // A wall, not a window: it blocks by `collideN`, with no class.
            &[("UnbreakableWindowN", "")],
            &[("container", "fridge")],
        ];
        let table = table_of("misc_01", &tiles);
        let class =
            |index: usize| table.class_of(table.sprite_id(&format!("misc_01_{index}")).unwrap());
        assert!(matches!(class(0), Some(ObjectClass::Door(d)) if d.north));
        assert!(matches!(class(1), Some(ObjectClass::Door(d)) if !d.north));
        for plain in [2, 3, 4, 5, 10, 11] {
            assert_eq!(class(plain), None, "tile {plain} is a plain object");
        }
        assert!(matches!(class(6), Some(ObjectClass::WindowFrame { north: true })));
        assert!(matches!(class(7), Some(ObjectClass::WindowFrame { north: false })));
        assert!(matches!(class(8), Some(ObjectClass::Window(w)) if w.north));
        assert!(matches!(class(9), Some(ObjectClass::Window(w)) if !w.north));
        assert!(table.is_door(table.sprite_id("misc_01_0").unwrap()));
        assert!(
            !table.is_door(table.sprite_id("misc_01_2").unwrap()),
            "a frame"
        );
        assert!(
            !table.is_door(table.sprite_id("misc_01_6").unwrap()),
            "a window"
        );
        assert_eq!(
            table.class_counts(),
            ClassCounts {
                door_north: 1,
                door_west: 1,
                window_north: 1,
                window_west: 1,
                ..ClassCounts::default()
            }
        );
    }

    #[test]
    fn a_doors_open_sprite_is_the_tile_two_names_on_four_for_a_double_door_eight_for_a_garage() {
        // A 20-tile sheet. Tile 1: a plain door. Tile 3: the same door's open form
        // (it has no door property here, as in the files, where open tiles carry them
        // too, but the closed one is what the map places).
        let mut tiles: Vec<Vec<(&str, &str)>> = vec![Vec::new(); 20];
        tiles[1] = vec![("doorN", "")];
        tiles[2] = vec![("doorW", ""), ("DoubleDoor", "1")];
        tiles[6] = vec![("doorW", ""), ("DoubleDoor", "5")];
        tiles[8] = vec![("doorN", ""), ("GarageDoor", "1")];
        tiles[16] = vec![("doorN", ""), ("GarageDoor", "4")];
        tiles[19] = vec![("doorN", "")];
        let refs: Vec<&[(&str, &str)]> = tiles.iter().map(Vec::as_slice).collect();
        let table = table_of("doors_01", &refs);
        let id = |n: i32| table.sprite_id(&format!("doors_01_{n}")).unwrap();
        let plain = door(&table, "doors_01_1");
        assert_eq!((plain.closed_sprite, plain.open_sprite), (id(1), id(3)));
        assert!(!plain.open && plain.north);
        // Name arithmetic, not `+ 2` on the id: they agree inside a sheet, and the
        // last tile of a sheet has no tile two on, so it keeps its own sprite.
        let last = door(&table, "doors_01_19");
        assert_eq!(last.open_sprite, id(19), "no tile 21 exists");
        // A double door: +4; its open half (value 5 or more) is marked open and its
        // closed sprite is four tiles back.
        let double = door(&table, "doors_01_2");
        assert_eq!((double.closed_sprite, double.open_sprite), (id(2), id(6)));
        assert!(!double.open);
        let double_open = door(&table, "doors_01_6");
        assert!(double_open.open, "DoubleDoor 5 is an open tile");
        assert_eq!(
            (double_open.closed_sprite, double_open.open_sprite),
            (id(2), id(6))
        );
        // A garage door: +8; open from value 4.
        let garage = door(&table, "doors_01_8");
        assert_eq!((garage.closed_sprite, garage.open_sprite), (id(8), id(16)));
        assert!(!garage.open);
        let garage_open = door(&table, "doors_01_16");
        assert!(garage_open.open, "GarageDoor 4 is an open tile");
        assert_eq!(garage_open.closed_sprite, id(8));
        assert_eq!(table.class_counts().doors_open_sprite, 2);
    }

    #[test]
    fn swinging_door_edges_use_stock_attachment_precedence() {
        let table = table_of("doors", &[
            &[("attachedE", ""), ("attachedS", "")],
            &[("attachedS", "")],
            &[],
        ]);
        let id = |n| table.sprite_id(&format!("doors_{n}")).unwrap();
        assert_eq!(table.door_leaf_edge(id(0), true, true), DoorEdge::East);
        assert_eq!(table.door_leaf_edge(id(1), false, true), DoorEdge::South);
        assert_eq!(table.door_leaf_edge(id(2), true, true), DoorEdge::West);
        assert_eq!(table.door_leaf_edge(id(0), true, false), DoorEdge::North);
    }

    #[test]
    fn stock_fence_gate_panels_use_exact_toggle_sprites_and_offsets() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/tile_definitions");
        let table = TileTable::load_dir(&assets).unwrap();
        let id = |index| {
            table
                .sprite_id(&format!("fixtures_doors_fences_01_{index}"))
                .unwrap()
        };
        for (index, (closed, open, open_offset)) in [
            (114, 119, (0, 0)),
            (115, 118, (0, 1)),
            (122, 126, (3, 1)),
            (123, 127, (3, 0)),
        ]
        .into_iter()
        .enumerate()
        {
            let part = table.double_door_part(id(closed)).unwrap();
            assert_eq!(part.number(), index as u8 + 1);
            assert_eq!(part.offset(false), (index as i32, 0));
            assert_eq!(part.offset(true), open_offset);
            assert_eq!((part.closed_sprite, part.open_sprite), (id(closed), id(open)));
        }
        let colliding: Vec<_> = table.double_door_parts.values()
            .filter(|part| {
                table.vision(part.open_sprite).collide.iter().any(|&edge| edge)
                    || table.blocks_foot_traffic(part.open_sprite)
                    || table.is_solid_trans(part.open_sprite)
            })
            .map(|part| table.sheet_of(part.open_sprite)).collect();
        assert!(colliding.is_empty(), "open double-door sprite collision: {colliding:?}");
    }

    #[test]
    fn a_doors_health_is_500_2000_when_force_locked_and_100_for_a_fence_sheet() {
        let tiles: [&[(&str, &str)]; 3] = [
            &[("doorN", "")],
            &[("doorN", ""), ("forceLocked", "")],
            &[("doorW", "")],
        ];
        let normal = table_of("carpentry_01", &tiles);
        assert_eq!(door(&normal, "carpentry_01_0").health, 500);
        let forced = door(&normal, "carpentry_01_1");
        assert_eq!((forced.health, forced.force_locked), (2000, true));
        assert!(!door(&normal, "carpentry_01_0").force_locked);
        let fence = table_of("fixtures_doors_fences_01", &tiles);
        assert_eq!(door(&fence, "fixtures_doors_fences_01_2").health, 100);
        assert_eq!(
            door(&fence, "fixtures_doors_fences_01_1").health,
            2000,
            "forceLocked wins over the fence"
        );
        assert_eq!(normal.class_counts().doors_force_locked, 1);
    }

    #[test]
    fn authored_windows_resolve_damage_without_overwriting_intact_tiles() {
        let table = table_of("pane", &[
            &[("windowN", ""), ("SmashedTileOffset", "1"), ("GlassRemovedOffset", "2")],
            &[],
            &[],
            &[("windowW", ""), ("SmashedTileOffset", "1"), ("GlassRemovedOffset", "1")],
            &[],
            &[("windowW", ""), ("SmashedTileOffset", "0")],
        ]);
        for (n, base, damage) in [
            (0, 0, None), (1, 0, Some(false)), (2, 0, Some(true)),
            (3, 3, None), (4, 3, Some(true)), (5, 5, None),
        ] {
            let name = format!("pane_{n}");
            let pane = window(&table, &name);
            assert_eq!(pane.closed_sprite, table.sprite_id(&format!("pane_{base}")).unwrap());
            assert_eq!(pane.authored_damage(table.sprite_id(&name).unwrap()), damage);
        }
    }

    #[test]
    fn a_windows_sprites_come_from_its_offsets_by_name_and_a_missing_offset_keeps_the_tile() {
        let mut tiles: Vec<Vec<(&str, &str)>> = vec![Vec::new(); 12];
        // No offsets: every state is this tile.
        tiles[0] = vec![("windowN", "")];
        // The three offsets, one negative.
        tiles[4] = vec![
            ("windowW", ""),
            ("OpenTileOffset", "2"),
            ("SmashedTileOffset", "-4"),
            ("GlassRemovedOffset", "7"),
        ];
        // An offset past the end of the sheet names no sprite.
        tiles[9] = vec![("windowN", ""), ("SmashedTileOffset", "5")];
        let refs: Vec<&[(&str, &str)]> = tiles.iter().map(Vec::as_slice).collect();
        let table = table_of("fixtures_windows_01", &refs);
        let id = |n: i32| {
            table
                .sprite_id(&format!("fixtures_windows_01_{n}"))
                .unwrap()
        };
        let bare = window(&table, "fixtures_windows_01_0");
        assert!(bare.north);
        assert_eq!(bare.closed_sprite, id(0));
        for state in [
            bare.open_sprite,
            bare.smashed_sprite,
            bare.glass_removed_sprite,
        ] {
            assert_eq!(state, Some(id(0)), "no offset keeps the same sprite");
        }
        let full = window(&table, "fixtures_windows_01_4");
        assert!(!full.north);
        assert_eq!(full.open_sprite, Some(id(6)));
        assert_eq!(full.smashed_sprite, Some(id(0)));
        assert_eq!(full.glass_removed_sprite, Some(id(11)));
        let edge = window(&table, "fixtures_windows_01_9");
        assert_eq!(edge.smashed_sprite, None, "tile 14 does not exist");
        assert_eq!(edge.open_sprite, Some(id(9)));
    }

    #[test]
    fn door_kinds_and_window_locked_come_from_their_properties() {
        let tiles: [&[(&str, &str)]; 4] = [
            &[("doorN", "")],
            &[("doorW", ""), ("DoubleDoor", "3")],
            &[("doorN", ""), ("GarageDoor", "2")],
            &[("windowN", ""), ("WindowLocked", "")],
        ];
        let table = table_of("kinds_01", &tiles);
        assert_eq!(door(&table, "kinds_01_0").kind, DoorKind::Plain);
        assert_eq!(door(&table, "kinds_01_1").kind, DoorKind::Double);
        assert_eq!(door(&table, "kinds_01_2").kind, DoorKind::Garage);
        assert!(window(&table, "kinds_01_3").perma_locked);
        let plain = table_of("kinds_02", &[&[("windowN", "")]]);
        assert!(!window(&plain, "kinds_02_0").perma_locked);
    }

    #[test]
    fn a_sheet_seen_again_keeps_its_first_classes() {
        let mut table = TileTable::default();
        table
            .add_file(&sheet_file("dup_01", 5, &[&[("doorN", "")]]), 1)
            .unwrap();
        table
            .add_file(&sheet_file("dup_01", 9, &[&[("WindowN", "")]]), 1)
            .unwrap();
        assert!(table.is_door(table.sprite_id("dup_01_0").unwrap()));
        assert_eq!(table.class_counts().window_north, 0);
    }

    #[test]
    fn a_moveable_tile_needs_is_moveable_and_reads_its_weight_light_and_custom_item() {
        // Tile 0: moveable, 25 tenths, a light. Tile 1: moveable, stands for another
        // item. Tile 2: has a weight but is not moveable. Tile 3: moveable, no weight.
        let tiles: [&[(&str, &str)]; 4] = [
            &[
                ("IsMoveAble", ""),
                ("PickUpWeight", "25"),
                ("lightR", "255"),
            ],
            &[("IsMoveAble", ""), ("CustomItem", "Base.Sofa")],
            &[("PickUpWeight", "90")],
            &[("IsMoveAble", "")],
        ];
        let mut out = b"tdef".to_vec();
        put_i32(&mut out, 1);
        put_i32(&mut out, 1);
        put_line(&mut out, "furn");
        put_line(&mut out, "image.png");
        put_i32(&mut out, 8);
        put_i32(&mut out, 16);
        put_i32(&mut out, 9);
        put_i32(&mut out, tiles.len() as i32);
        for tile in tiles {
            put_i32(&mut out, tile.len() as i32);
            for (key, value) in tile {
                put_line(&mut out, key);
                put_line(&mut out, value);
            }
        }
        let mut table = TileTable::default();
        table.add_file(&out, 1).unwrap();
        assert_eq!(table.moveable_count(), 3);
        let lamp = table.moveable_by_name("furn_0").unwrap();
        assert_eq!(lamp.pick_up_weight(), Some(25.0));
        assert!(lamp.emits_light());
        assert_eq!(lamp.custom_item(), None);
        let sofa = table.moveable_by_name("furn_1").unwrap();
        assert_eq!(sofa.custom_item(), Some("Base.Sofa"));
        assert!(!sofa.emits_light(), "no lightR: not a light");
        assert!(table.moveable_by_name("furn_2").is_none(), "no IsMoveAble");
        assert_eq!(
            table.moveable_by_name("furn_3").unwrap().pick_up_weight(),
            None
        );
        assert!(table.moveable_by_name("furn_9").is_none(), "past the sheet");
        assert!(table.moveable_by_name("nothing_0").is_none());
    }

    #[test]
    fn burn_walls_uses_expanded_edges_and_preserves_frame_direction() {
        let table = table_of("burn", &[
            &[("WallW", "")],
            &[("WallNTrans", "")],
            &[("WallNWTrans", "")],
            &[("WallSE", "")],
            &[("WallN", ""), ("DoorWallN", "")],
            &[("WindowW", "")],
        ]);
        for (index, expected) in [0, 1, 2, 3, 11, 8].into_iter().enumerate() {
            let tile = table.sprite_id(&format!("burn_{index}")).unwrap();
            assert_eq!(table.fire_properties(tile).unwrap().wall_burnt, Some(expected));
        }
    }

    #[test]
    fn authored_wall_aliases_supply_stock_vision_edges() {
        let table = table_of("vision", &[&[("WallW", "")], &[("WallNWTrans", "")]]);
        let opaque = table.vision(table.sprite_id("vision_0").unwrap());
        assert_eq!(opaque.collide, [false, true]);
        assert_eq!(opaque.cuts, [false, true]);
        assert_eq!(opaque.transparent, [false, false]);
        let transparent = table.vision(table.sprite_id("vision_1").unwrap());
        assert_eq!(transparent.collide, [true, true]);
        assert_eq!(transparent.cuts, [true, true]);
        assert_eq!(transparent.transparent, [true, true]);
    }

    #[test]
    fn construction_collision_reads_placement_and_passage_independently() {
        let table = table_of("construction", &[
            &[("BlocksPlacement", "")],
            &[("WallNTrans", "")],
            &[("BlocksPlacement", ""), ("solidtrans", "")],
            &[],
        ]);
        for (index, expected) in [(true, true), (false, false), (true, false), (false, true)]
            .into_iter().enumerate()
        {
            let sprite = table.sprite_id(&format!("construction_{index}")).unwrap();
            assert_eq!(table.construction_collision(sprite), expected);
        }
    }

    #[test]
    fn a_truncated_file_is_an_error() {
        let mut table = TileTable::default();
        let mut bytes = file("sheet", 1, 4);
        bytes.truncate(bytes.len() - 3);
        assert!(table.add_file(&bytes, 1).is_err());
        assert!(table.add_file(b"nope", 1).is_err());
    }
}
