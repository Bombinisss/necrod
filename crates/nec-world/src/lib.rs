//! nec-world — the installed game's map files: cells, chunks and tile names
//! (`necrod/docs/terrain-format.md`).
//!
//! Map files are little-endian and their strings are newline-terminated, the
//! opposite of the wire. Nothing here knows about the network.

pub mod basements;
pub mod cell;
pub mod map;
mod population_collision;
mod reader;
mod stock_nature;
pub mod stashes;
pub use map::REMOVED_GROWTH;
pub use stock_nature::{StockPlant, worldgen_bounds};
pub mod tiles;

pub use cell::{CellHeader, LotPack, MapSquare, Room, CELL_CHUNKS};
pub use map::{BuildingId, Chunk, ChunkLookup, ChunkSquare, RemovedMapObject, WorldMap};
pub use population_collision::{PopulationCollision, PopulationCollisionChanges, PopulationRoute, population_spawn_masks};
pub use reader::{Error, Result};
pub use tiles::{
    read_sheets, ClassCounts, DoorKind, DoorTile, MoveableTile, ObjectClass, SheetDefinition,
    TileContainers, TileTable, TreeTile, WindowTile,
};
