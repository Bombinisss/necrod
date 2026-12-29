//! A map cell: `<cx>_<cy>.lotheader` and `world_<cx>_<cy>.lotpack`.
//! A cell is 256 x 256 squares, 32 x 32 chunks of 8 x 8 (`docs/terrain-format.md`).

use crate::reader::{Error, Reader, Result};

/// Chunks along one side of a cell.
pub const CELL_CHUNKS: usize = 32;
/// The header ends with this many bytes of zombie intensity (32 x 32).
const INTENSITY_BYTES: usize = 1_024;
/// The loader clamps the level range of a cell to what a column flag word holds.
pub const LOWEST_LEVEL: i32 = -32;
const HIGHEST_LEVEL: i32 = 31;

/// What a chunk needs from `<cx>_<cy>.lotheader`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellHeader {
    pub version: i32,
    /// Tile names; a square in the pack stores indices into this list.
    pub tiles: Vec<String>,
    pub min_level: i32,
    pub max_level: i32,
    pub room_count: usize,
    pub building_count: usize,
    /// The rooms, in file order (building entries refer to them by index).
    pub rooms: Vec<Room>,
    /// The zombie intensity of every chunk of the cell: 32 x 32 bytes, indexed
    /// `chunk_x * 32 + chunk_y` (cell-local chunk coordinates). The per-chunk weight a
    /// spawner scales, not a zombie count (`M5-ZOMBIES.md` 6b).
    pub zombie_intensity: Vec<u8>,
    /// The buildings, each the indices of its rooms in [`rooms`](Self::rooms).
    pub buildings: Vec<Vec<usize>>,
}

/// One room: a name and the rectangles it covers on one level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    pub name: String,
    pub level: i32,
    /// `(x, y, width, height)` in cell-local squares.
    pub rectangles: Vec<(i32, i32, i32, i32)>,
}

impl CellHeader {
    /// Parse a header, requiring it to end with exactly 1,024 bytes: that is the
    /// check that every room, rectangle and building before it was read right.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        if reader.bytes(4).ok() != Some(b"LOTH") {
            // Very old maps have no magic and start at the version.
            reader.seek(0);
        }
        let version = reader.i32()?;
        if !(0..=1).contains(&version) {
            return Err(Error::UnsupportedVersion(version));
        }
        let tile_count = reader.count("tile count")?;
        let mut tiles = Vec::with_capacity(tile_count);
        for _ in 0..tile_count {
            tiles.push(reader.line()?);
        }
        if version == 0 {
            reader.skip(1)?;
        }
        let _width = reader.i32()?;
        let _height = reader.i32()?;
        let (min_level, max_level) = if version >= 1 {
            (reader.i32()?, reader.i32()?)
        } else {
            (0, reader.i32()?.saturating_sub(1))
        };
        let room_count = reader.count("room count")?;
        let mut rooms = Vec::with_capacity(room_count);
        for _ in 0..room_count {
            let name = reader.line()?;
            let level = reader.i32()?;
            let rectangle_count = reader.count("rectangle count")?;
            if rectangle_count
                .checked_mul(16)
                .is_none_or(|bytes| bytes > reader.remaining())
            {
                return Err(Error::Invalid("rectangles"));
            }
            let mut rectangles = Vec::with_capacity(rectangle_count);
            for _ in 0..rectangle_count {
                rectangles.push((reader.i32()?, reader.i32()?, reader.i32()?, reader.i32()?));
            }
            rooms.push(Room {
                name,
                level,
                rectangles,
            });
            let objects = reader.count("room object count")?;
            reader.skip(
                objects
                    .checked_mul(12)
                    .ok_or(Error::Invalid("room objects"))?,
            )?;
        }
        let building_count = reader.count("building count")?;
        let mut buildings = Vec::with_capacity(building_count);
        for _ in 0..building_count {
            let count = reader.count("building room count")?;
            let mut members = Vec::with_capacity(count);
            for _ in 0..count {
                let index = reader.i32()?;
                if index < 0 || index as usize >= room_count {
                    return Err(Error::Invalid("building room index"));
                }
                members.push(index as usize);
            }
            buildings.push(members);
        }
        if reader.remaining() != INTENSITY_BYTES {
            return Err(Error::BadTrailer(reader.remaining()));
        }
        let zombie_intensity = reader.bytes(INTENSITY_BYTES)?.to_vec();
        Ok(Self {
            version,
            tiles,
            min_level,
            max_level,
            room_count,
            building_count,
            rooms,
            zombie_intensity,
            buildings,
        })
    }

    /// The zombie intensity of the chunk at cell-local `(chunk_x, chunk_y)`, each 0..32.
    pub fn intensity(&self, chunk_x: usize, chunk_y: usize) -> u8 {
        self.zombie_intensity
            .get(chunk_x * CELL_CHUNKS + chunk_y)
            .copied()
            .unwrap_or(0)
    }

    /// The building that has a room covering the cell-local square `(x, y)` on level `z`.
    pub fn building_at(&self, x: i32, y: i32, z: i32) -> Option<usize> {
        let room = self
            .room_index_at(x, y, z, false)
            .or_else(|| self.room_index_at(x, y, z, true))?;
        self.buildings
            .iter()
            .position(|rooms| rooms.contains(&room))
    }

    /// The bounding box `(min_x, min_y, max_x, max_y)` (inclusive, cell-local squares)
    /// of every rectangle of every room of building `index`, on all levels.
    pub fn building_bounds(&self, index: usize) -> Option<(i32, i32, i32, i32)> {
        let mut bounds: Option<(i32, i32, i32, i32)> = None;
        for room in self.buildings.get(index)? {
            for &(x, y, width, height) in &self.rooms.get(*room)?.rectangles {
                let (x1, y1) = (x + width - 1, y + height - 1);
                bounds = Some(match bounds {
                    None => (x, y, x1, y1),
                    Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x1), d.max(y1)),
                });
            }
        }
        bounds
    }

    /// The name of the room covering the cell-local square `(x, y)` on level
    /// `z`. The pack's own per-square room id is `-1` throughout the installed
    /// map, so the header's rectangles are the only source.
    pub fn room_at(&self, x: i32, y: i32, z: i32) -> Option<&str> {
        self.room_index_at(x, y, z, false)
            .map(|index| self.rooms[index].name.as_str())
    }

    pub(crate) fn room_index_at(
        &self,
        x: i32,
        y: i32,
        z: i32,
        empty_outside: bool,
    ) -> Option<usize> {
        self.rooms.iter().position(|room| {
            room.level == z
                && room.name.eq_ignore_ascii_case("emptyoutside") == empty_outside
                && room.rectangles.iter().any(|&(rx, ry, width, height)| {
                    x >= rx && x < rx + width && y >= ry && y < ry + height
                })
        })
    }
}

/// One square of a chunk as the map stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapSquare {
    pub x: u8,
    pub y: u8,
    pub z: i32,
    /// Cell-local room id, `-1` outdoors. **Always `-1` in the installed map**:
    /// use [`CellHeader::room_at`] to find a square's room.
    pub room: i32,
    /// Indices into the header's tile table: the floor first, then the objects
    /// stacked on it.
    pub tiles: Vec<i32>,
}

/// `world_<cx>_<cy>.lotpack`.
#[derive(Debug, Clone)]
pub struct LotPack {
    data: Vec<u8>,
    version: i32,
}

impl LotPack {
    pub fn parse(data: Vec<u8>) -> Result<Self> {
        let version = if data.get(..4) == Some(b"LOTP") {
            let version = Reader::at(&data, 4).i32()?;
            if !(0..=1).contains(&version) {
                return Err(Error::UnsupportedVersion(version));
            }
            version
        } else {
            0
        };
        let pack = Self { data, version };
        // The index must be inside the file.
        pack.offset(CELL_CHUNKS * CELL_CHUNKS - 1)?;
        Ok(pack)
    }

    /// Where chunk `index` (`localX * 32 + localY`) starts. The index holds two
    /// words per chunk; the loader reads the first and never the second.
    pub fn offset(&self, index: usize) -> Result<usize> {
        let base = if self.version >= 1 { 8 } else { 0 } + 4;
        let mut reader = Reader::at(&self.data, base + index * 8);
        let offset = reader.i32()?;
        usize::try_from(offset)
            .ok()
            .filter(|offset| *offset <= self.data.len())
            .ok_or(Error::Invalid("chunk offset"))
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Decode chunk `(local_x, local_y)`, returning its squares and the byte
    /// position where its payload ended (the oracle: that is where the next
    /// chunk's payload starts).
    pub fn chunk(
        &self,
        header: &CellHeader,
        local_x: usize,
        local_y: usize,
    ) -> Result<(Vec<MapSquare>, usize)> {
        if local_x >= CELL_CHUNKS || local_y >= CELL_CHUNKS {
            return Err(Error::Invalid("chunk coordinate"));
        }
        let start = self.offset(local_x * CELL_CHUNKS + local_y)?;
        let mut reader = Reader::at(&self.data, start);
        let low = header.min_level.max(LOWEST_LEVEL);
        let high = header.max_level.min(HIGHEST_LEVEL);
        let mut squares = Vec::new();
        // `-1, n` leaves this square and the `n - 1` after it empty.
        let mut skip = 0u32;
        for z in low..=high {
            for x in 0..8u8 {
                for y in 0..8u8 {
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    let entries = reader.i32()?;
                    if entries == -1 {
                        let run = reader.i32()?;
                        if run > 0 {
                            skip = run as u32 - 1;
                        }
                        continue;
                    }
                    if entries > 1 {
                        let room = reader.i32()?;
                        let tile_count = (entries - 1) as usize;
                        if tile_count * 4 > reader.remaining() {
                            return Err(Error::UnexpectedEnd);
                        }
                        let mut tiles = Vec::with_capacity(tile_count);
                        for _ in 0..tile_count {
                            tiles.push(reader.i32()?);
                        }
                        squares.push(MapSquare {
                            x,
                            y,
                            z,
                            room,
                            tiles,
                        });
                    }
                }
            }
        }
        Ok((squares, reader.position()))
    }
}
