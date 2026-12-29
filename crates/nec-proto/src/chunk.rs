//! Chunk delivery: `RequestZipList` (41), `NotRequiredInZip` (42), `ChunkNotReady`
//! (44) and `SentChunk` (40), plus the chunk blob they carry.
//!
//! Wire shapes are from `packet-spec.csv` and `chunk-format.md`, checked against
//! the reference capture (1,217 answered chunk requests). Where the capture and
//! the written documents differ the capture was followed; the differences are
//! listed in `M3-STATUS.md`.

use crate::map_object::ObjectBody;
use crate::writer::{put_i16, put_i32, put_i64};
use crate::{DecodeError, Reader};

/// Bytes of the compressed stream carried by one `SentChunk` (`chunk-format.md`;
/// every captured slice but the last is exactly this long).
pub const SLICE_SIZE: usize = 1_000;

/// `worldVersion` in the blob header (`chunk-format.md` row 2).
pub use crate::WORLD_VERSION;

/// One entry of a `RequestZipList`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkRequest {
    /// Echoed in every `SentChunk` that answers the request.
    pub request_number: i32,
    /// Chunk coordinates (8x8 squares per chunk: `wx * 8` is the world x).
    pub wx: i32,
    pub wy: i32,
    /// CRC32 of the copy the client already holds; `0` when it has none.
    pub crc: i64,
}

/// `RequestZipList` (client to server): `i32 count`, then per request
/// `i32 requestNumber, i32 wx, i32 wy, i64 crc`.
pub fn decode_request_zip_list(payload: &[u8]) -> Result<Vec<ChunkRequest>, DecodeError> {
    let mut reader = Reader::new(payload);
    let count = reader.i32()?;
    let count = usize::try_from(count).map_err(|_| DecodeError::UnexpectedEnd)?;
    // Each entry is 20 bytes; refuse a count the payload cannot hold.
    if count > payload.len() / 20 {
        return Err(DecodeError::UnexpectedEnd);
    }
    let mut requests = Vec::with_capacity(count);
    for _ in 0..count {
        requests.push(ChunkRequest {
            request_number: reader.i32()?,
            wx: reader.i32()?,
            wy: reader.i32()?,
            crc: reader.i64()?,
        });
    }
    reader.finish()?;
    Ok(requests)
}

/// `NotRequiredInZip` (client to server): `i32 count`, then `i32 requestNumber`
/// each. The client withdrawing requests it no longer wants (it moved on).
pub fn decode_not_required_in_zip(payload: &[u8]) -> Result<Vec<i32>, DecodeError> {
    let mut reader = Reader::new(payload);
    let count = reader.i32()?;
    let count = usize::try_from(count).map_err(|_| DecodeError::UnexpectedEnd)?;
    if count > payload.len() / 4 {
        return Err(DecodeError::UnexpectedEnd);
    }
    let numbers = (0..count)
        .map(|_| reader.i32())
        .collect::<Result<Vec<_>, _>>()?;
    reader.finish()?;
    Ok(numbers)
}

/// `ChunkNotReady` (server to client): `i32 count`, then `i32 requestNumber` each.
pub fn encode_chunk_not_ready(request_numbers: &[i32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + request_numbers.len() * 4);
    put_i32(&mut out, request_numbers.len() as i32);
    for number in request_numbers {
        put_i32(&mut out, *number);
    }
    out
}

/// The `SentChunk` payloads that deliver `compressed` for one request.
///
/// `compressed` must be the **whole** zlib stream: it is sliced here, after
/// compression, because the deflate window spans slice boundaries. Every slice
/// carries the same `requestNumber`, `numChunks` (the number of slices, not the
/// number of chunks: the capture's one-chunk requests have `numChunks` 1, 2, 5
/// for 754, 1,461 and 4,297 byte streams) and `fileSize`; `chunkIndex` counts
/// the slices from 0 and `bytesSent` is the offset of the slice.
pub fn sent_chunk_slices(request_number: i32, compressed: &[u8]) -> Vec<Vec<u8>> {
    let count = compressed.len().div_ceil(SLICE_SIZE).max(1);
    (0..count)
        .map(|index| {
            let start = index * SLICE_SIZE;
            let end = (start + SLICE_SIZE).min(compressed.len());
            let slice = &compressed[start..end];
            let mut out = Vec::with_capacity(24 + slice.len());
            put_i32(&mut out, request_number);
            put_i32(&mut out, count as i32);
            put_i32(&mut out, index as i32);
            put_i32(&mut out, compressed.len() as i32);
            put_i32(&mut out, start as i32);
            put_i32(&mut out, slice.len() as i32);
            out.extend_from_slice(slice);
            out
        })
        .collect()
}

/// Floor sprite for [`flat_chunk`]: the ground tile id most often found in the
/// reference capture's chunks (2,377 of 23,433 single-object squares; its
/// neighbours `0x1f010`, `0x1f015`, `0x1f017` follow at about 2,200 each). Its
/// tile name was not resolved, so it is a ground tile and not claimed to be
/// grass.
pub const GROUND_SPRITE: i32 = 0x1_f016;

/// A chunk that parses but has no squares: every column's flag word is zero.
///
/// The client reads it and then rejects it: `IsoChunk.LoadFromDiskOrBuffer`
/// throws `black chunk` when the squares at `(0,0,0)` and `(7,7,0)` are both
/// missing. It is kept as the evidence for that, and for tests.
pub fn empty_chunk() -> Vec<u8> {
    chunk_blob(None)
}

/// A chunk whose 64 columns each hold one square at level 0 with a single
/// floor object using `floor_sprite`. This is placeholder terrain: it is
/// structurally the same as captured squares but is not Knox County.
pub fn flat_chunk(floor_sprite: i32) -> Vec<u8> {
    chunk_blob(Some(floor_sprite))
}

/// One column entry while a blob is built: the level, the map sprites and the
/// world items.
type Column<'a> = (
    i32,
    &'a [i32],
    &'a [crate::world_item::WorldItemObject],
    &'a [Vec<u8>],
);

/// One square of terrain: its place in the chunk and the sprite ids of its
/// objects, the floor first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerrainSquare<'a> {
    pub x: u8,
    pub y: u8,
    pub z: i32,
    pub sprites: &'a [i32],
}

/// A chunk made of `squares`, every object a plain `IsoObject` with the given
/// sprite. `None` when the chunk has neither of the squares `(0,0,0)` and
/// `(7,7,0)`: the client rejects such a chunk as a "black chunk" (see
/// [`empty_chunk`]), so there is nothing useful to send.
///
/// The squares must be inside the chunk (`x`, `y` below 8, `z` in -32..=31).
/// `minLevel` and `maxLevel` of the blob are the lowest and highest level
/// written; `maxLevel` is inclusive (a chunk with squares at levels 0 and 1
/// carries 1, as in the capture).
pub fn terrain_chunk(squares: &[TerrainSquare<'_>]) -> Option<Vec<u8>> {
    terrain_chunk_with_items(squares, &[])
}

/// World items on a square, in object-list order after the square's map objects:
/// `(x, y, z)` of the square within the chunk and the items there.
pub type SquareItems<'a> = (u8, u8, i32, &'a [crate::world_item::WorldItemObject]);

/// A local square and its `IsoDeadBody.save` payloads in body index order.
pub type SquareCorpses = ((u8, u8, i32), Vec<Vec<u8>>);

/// [`terrain_chunk`] with items lying on the ground. Each item is a world object
/// (object entry flag `4`) whose payload is `IsoWorldInventoryObject.save`, listed
/// after the square's map objects, so its object index is the number of map
/// objects plus its position in `items`. An item on a square the map does not
/// have is left out.
pub fn terrain_chunk_with_items(
    squares: &[TerrainSquare<'_>],
    items: &[SquareItems<'_>],
) -> Option<Vec<u8>> {
    terrain_chunk_classified(squares, items, &|_, _| ObjectBody::Plain)
}

/// Where a map object is: the square within the chunk and its index in the square's
/// object list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectPos {
    pub x: u8,
    pub y: u8,
    pub z: i32,
    pub index: usize,
}

/// What a map object is, by where it is and the sprite it is drawn with (the sprite
/// decides the class; the position lets a saved state, such as an open window,
/// override the body).
pub type Classify<'a> = &'a dyn Fn(ObjectPos, i32) -> ObjectBody;

/// [`terrain_chunk_with_items`] where each map object is written with the class and
/// body `classify` gives for its sprite (`M4-PERSISTENCE.md` 6f): a door sprite as an
/// `IsoDoor`, a window sprite as an `IsoWindow`, anything else `Plain`. The class is
/// what makes a door or window block the player.
pub fn terrain_chunk_classified(
    squares: &[TerrainSquare<'_>],
    items: &[SquareItems<'_>],
    classify: Classify<'_>,
) -> Option<Vec<u8>> {
    terrain_chunk_with_state(squares, items, &[], classify)
}

pub fn terrain_chunk_with_state(
    squares: &[TerrainSquare<'_>],
    items: &[SquareItems<'_>],
    corpses: &[SquareCorpses],
    classify: Classify<'_>,
) -> Option<Vec<u8>> {
    terrain_chunk_with_square_data(squares, items, corpses, &[], &[], classify)
}

pub type SquareModData = ((u8, u8, i32), Vec<u8>);
/// Saved marks keyed by local square, original object slot and base sprite.
pub type WallMarks = std::collections::BTreeMap<(u8, u8, i32, usize, i32), Vec<(f32, i32)>>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Paint {
    Sprite(i32),
    Tint(i32, [f32; 3]),
    Sign(i32, u8, [f32; 3]),
}

pub type Paints = std::collections::BTreeMap<(u8, u8, i32, usize, i32), Paint>;

/// Extra visual state for a static square.
pub struct TerrainDecoration<'a> {
    pub position: (u8, u8, i32),
    pub attachments: Vec<(usize, &'a [i32])>,
    pub overlays: Vec<(usize, i32)>,
    pub paint: Vec<(usize, Paint)>,
    pub wall_marks: Vec<(usize, &'a [(f32, i32)])>,
    pub preserve_erosion: bool,
    /// IsoDoor.toggleDoubleDoorObject appends a moved panel after loose items.
    pub items_before: Vec<(usize, usize)>,
}

pub fn terrain_chunk_with_square_data(
    squares: &[TerrainSquare<'_>],
    items: &[SquareItems<'_>],
    corpses: &[SquareCorpses],
    mod_data: &[SquareModData],
    burnt_squares: &[(u8, u8, i32)],
    classify: Classify<'_>,
) -> Option<Vec<u8>> {
    terrain_chunk_with_decorations(
        squares,
        items,
        corpses,
        mod_data,
        burnt_squares,
        &[],
        classify,
    )
}

pub fn terrain_chunk_with_decorations(
    squares: &[TerrainSquare<'_>],
    items: &[SquareItems<'_>],
    corpses: &[SquareCorpses],
    mod_data: &[SquareModData],
    burnt_squares: &[(u8, u8, i32)],
    decorations: &[TerrainDecoration<'_>],
    classify: Classify<'_>,
) -> Option<Vec<u8>> {
    terrain_chunk_with_transitions(squares, items, corpses, mod_data, burnt_squares, decorations, false, classify)
}

/// WorldGen leaves floor attachments pending until all eight neighboring chunks are loaded.
pub fn terrain_chunk_with_transitions(
    squares: &[TerrainSquare<'_>],
    items: &[SquareItems<'_>],
    corpses: &[SquareCorpses],
    mod_data: &[SquareModData],
    burnt_squares: &[(u8, u8, i32)],
    decorations: &[TerrainDecoration<'_>],
    wilderness: bool,
    classify: Classify<'_>,
) -> Option<Vec<u8>> {
    let mut columns: Vec<Vec<Column<'_>>> = vec![Vec::new(); 64];
    for square in squares {
        assert!(
            square.x < 8 && square.y < 8 && (-32..=31).contains(&square.z),
            "square outside the chunk"
        );
        let on_square: &[crate::world_item::WorldItemObject] = items
            .iter()
            .find(|(x, y, z, _)| *x == square.x && *y == square.y && *z == square.z)
            .map_or(&[], |(_, _, _, found)| *found);
        let bodies = corpses
            .iter()
            .find(|(pos, _)| *pos == (square.x, square.y, square.z))
            .map_or(&[][..], |(_, bodies)| bodies.as_slice());
        if square.sprites.is_empty() && on_square.is_empty() && bodies.is_empty() {
            continue;
        }
        columns[usize::from(square.x) * 8 + usize::from(square.y)].push((
            square.z,
            square.sprites,
            on_square,
            bodies,
        ));
    }
    let has = |x: usize, y: usize| columns[x * 8 + y].iter().any(|(z, _, _, _)| *z == 0);
    if !has(0, 0) && !has(7, 7) {
        return None;
    }
    for column in &mut columns {
        column.sort_by_key(|(z, _, _, _)| *z);
    }
    Some(blob_from_columns(
        &columns,
        mod_data,
        burnt_squares,
        decorations,
        wilderness,
        classify,
    ))
}

pub fn flat_chunk_with_corpses(sprite: i32, corpses: &[SquareCorpses]) -> Vec<u8> {
    if corpses.is_empty() {
        return flat_chunk(sprite);
    }
    let sprites = [sprite];
    let mut squares: Vec<_> = (0..8)
        .flat_map(|x| (0..8).map(move |y| (x, y)))
        .map(|(x, y)| TerrainSquare {
            x,
            y,
            z: 0,
            sprites: &sprites,
        })
        .collect();
    for &((x, y, z), _) in corpses {
        if z != 0 {
            squares.push(TerrainSquare {
                x,
                y,
                z,
                sprites: &[],
            });
        }
    }
    terrain_chunk_with_state(&squares, &[], corpses, &|_, _| ObjectBody::Plain)
        .expect("flat chunk has both corners")
}

/// The objects of one square as [`map_object_classes`] reads them back:
/// `(x, y, z, [(classId, spriteId, north)])` in object-list order; `north` is the
/// body's `north` byte for a door or window and `false` for a plain object.
pub type SquareClasses = (u8, u8, i32, Vec<(u8, i32, bool)>);

/// Read back the class id and sprite id of every object of a chunk this module wrote
/// (map objects only; a world item, an unsupported erosion block or a class whose
/// body is not known gives `None`). It walks the blob with the same rules the
/// writer uses, and `None` is also the answer for a blob that does not end exactly
/// where the walk does, so a test that uses it cannot pass on a misaligned body.
pub fn map_object_classes(blob: &[u8]) -> Option<Vec<SquareClasses>> {
    let int = |at: usize| -> Option<i32> {
        Some(i32::from_be_bytes(blob.get(at..at + 4)?.try_into().ok()?))
    };
    let (max, min) = (int(24)?, int(28)?);
    let blood = usize::try_from(int(32)?).ok()?;
    let mut at = 36usize.checked_add(blood.checked_mul(FloorBloodSplat::LEN)?)?;
    let mut squares = Vec::new();
    for column in 0..64u8 {
        let flags = i64::from_be_bytes(blob.get(at..at + 8)?.try_into().ok()?);
        at += 8;
        for z in min..=max {
            if flags & (1 << (z + 32)) == 0 {
                continue;
            }
            at += match *blob.get(at)? {
                0 => 1,
                STATIC_SQUARE_EROSION_FLAGS => STATIC_SQUARE_EROSION.len(),
                5 if blob.get(at + 4..at + 6) == Some(&[2, 0]) => match *blob.get(at + 16)? {
                    0 => 17,
                    1 => 24,
                    _ => return None,
                },
                5 if blob.get(at + 4..at + 6) == Some(&[2, 1]) && *blob.get(at + 19)? == 0 => 20,
                count @ (5 | 9) => {
                    let len = match blob.get(at + 4..at + 6)? {
                        [1, 0] => 17,
                        [0, 0] => 12 + usize::from(*blob.get(at + 7)? & 128 != 0),
                        [0, 1] => 12,
                        [0, 2] => 11,
                        [0, 3] => 13,
                        _ => return None,
                    };
                    if count == 5 {
                        len
                    } else {
                        let offset = at + len;
                        let extra = match blob.get(offset..offset + 2)? {
                            [2, 0] => 13,
                            [2, 1] => 16,
                            _ => return None,
                        };
                        match *blob.get(offset + extra - 1)? {
                            0 => len + extra,
                            1 if extra == 13 => len + extra + 7,
                            _ => return None,
                        }
                    }
                }
                _ => return None,
            };
            let header = *blob.get(at)?;
            at += 1;
            let mut count = 0;
            if header & 1 != 0 {
                count = if header & 2 != 0 {
                    2
                } else if header & 4 != 0 {
                    3
                } else if header & 8 != 0 {
                    at += 2;
                    usize::from(u16::from_be_bytes(blob.get(at - 2..at)?.try_into().ok()?))
                } else {
                    1
                };
            }
            let mut objects = Vec::new();
            for _ in 0..count {
                let flags = *blob.get(at)?;
                if *blob.get(at + 1)? != 1 {
                    return None; // not an `IsoObject`
                }
                let class = *blob.get(at + 2)?;
                let laundry = crate::map_object::LaundryKind::from_class(class);
                // Doors, windows and moveable laundry placement use the special list.
                let special = matches!(
                    class,
                    crate::map_object::CLASS_DOOR | crate::map_object::CLASS_WINDOW
                        | crate::map_object::CLASS_CURTAIN
                        | crate::map_object::CLASS_BROKEN_GLASS
                );
                if flags != if special { 2 } else { 0 } && !(laundry.is_some() && flags == 2) {
                    return None;
                }
                let sprite = int(at + 3)?;
                let mut header = *blob.get(at + 7)?;
                at += 8;
                if header & 1 != 0 {
                    let attached = if header & 2 != 0 {
                        1
                    } else {
                        let count = usize::from(*blob.get(at)?);
                        at += 1;
                        count
                    };
                    for _ in 0..attached {
                        // Attached tile id followed by flags. The following optional
                        // values are three offsets, three color channels and alpha.
                        let flags = *blob.get(at + 4)?;
                        let size =
                            5 + usize::from(flags & 2 != 0) * 15 + usize::from(flags & 16 != 0) * 4;
                        blob.get(at..at + size)?;
                        at += size;
                    }
                    header &= !3;
                }
                if header == 64 && blob.get(at..at + 2)? == [0, 1] {
                    let count = usize::from(*blob.get(at + 2)?);
                    if count > 32 { return None; }
                    at += 3 + count * 8;
                    header = 0;
                }
                match (class, header) {
                    (_, 0) => {}
                    (crate::map_object::CLASS_OBJECT | crate::map_object::CLASS_TREE, 0x14) if *blob.get(at)? == 8 => {
                        let len = u16::from_be_bytes(blob.get(at + 1..at + 3)?.try_into().ok()?);
                        at += 3 + usize::from(len);
                    }
                    (crate::map_object::CLASS_OBJECT, 4) if *blob.get(at)? == 2 => at += 1,
                    (crate::map_object::CLASS_TREE, 0x14) if *blob.get(at)? == 4 => at += 2,
                    (crate::map_object::CLASS_STOVE, _) => {}
                    (crate::map_object::CLASS_FIREPLACE, 0x40) => {
                        let mut record = Reader::new(blob.get(at..)?);
                        if record.i16().ok()? != 2 || record.u8().ok()? != 1 {
                            return None;
                        }
                        crate::item::ItemContainerData::read(&mut record).ok()?;
                        at += record.consumed();
                    }
                    (_, 0x40) if laundry.is_some() => {
                        let mut record = Reader::new(blob.get(at..)?);
                        let object_bits = record.i16().ok()?;
                        if !matches!(object_bits, 2 | 38 | 2050 | 2054 | 2086)
                            || (flags == 2) != (object_bits & 2048 != 0)
                        {
                            return None;
                        }
                        for _ in 0..record.u8().ok()? {
                            crate::item::ItemContainerData::read(&mut record).ok()?;
                        }
                        if object_bits & 4 != 0 {
                            crate::classes::LuaTable::read(&mut record, 0).ok()?;
                        }
                        at += record.consumed();
                    }
                    (crate::map_object::CLASS_OBJECT, 0x44) => {
                        let mut record = Reader::new(blob.get(at..)?);
                        if record.u8().ok()? != 8
                            || !matches!(record.utf().ok()?.as_str(), "SheetRope" | "Rope")
                            || record.i16().ok()? != 64
                        {
                            return None;
                        }
                        record.f32().ok()?;
                        at += record.consumed();
                    }
                    (crate::map_object::CLASS_OBJECT, 0x40) => {
                        let mut record = Reader::new(blob.get(at..)?);
                        match record.i16().ok()? {
                            4 => {
                                if record.i32().ok()? != 1
                                    || record.u8().ok()? != 0
                                    || record.utf().ok()? != "waterAmount"
                                    || record.u8().ok()? != 1
                                {
                                    return None;
                                }
                                record.f64().ok()?;
                            }
                            4096 => {
                                // Single FluidContainer on an authored dispenser.
                                if record.u8().ok()? != 1 { return None; }
                                let len = usize::try_from(record.i32().ok()?).ok()?;
                                if record.i16().ok()? != 2 { return None; }
                                crate::fluid::FluidContainer::from_encoded(
                                    record.take(len.checked_sub(2)?).ok()?,
                                )?;
                            }
                            _ => return None,
                        }
                        at += record.consumed();
                    }
                    _ => return None,
                }
                let north_at = match class {
                    crate::map_object::CLASS_DOOR => Some(at + 2),
                    crate::map_object::CLASS_WINDOW | crate::map_object::CLASS_CURTAIN => Some(at + 1),
                    crate::map_object::CLASS_WINDOW_FRAME => Some(at),
                    _ => None,
                };
                let north = match north_at {
                    Some(index) => *blob.get(index)? == 1,
                    None => false,
                };
                at += match class {
                    crate::map_object::CLASS_OBJECT | crate::map_object::CLASS_BROKEN_GLASS => 0,
                    crate::map_object::CLASS_STOVE => crate::map_object::STOVE_BODY_LEN,
                    crate::map_object::CLASS_FIREPLACE => crate::map_object::FIREPLACE_BODY_LEN,
                    crate::map_object::CLASS_BARBECUE => {
                        let mut len = crate::map_object::BARBECUE_FIXED_BODY_LEN;
                        for _ in 0..2 {
                            len += match *blob.get(at + len)? {
                                0 => 1,
                                1 => 5,
                                _ => return None,
                            };
                        }
                        len
                    }
                    crate::map_object::CLASS_CURTAIN => 14,
                    crate::map_object::CLASS_TREE => 2,
                    crate::map_object::CLASS_WINDOW_FRAME => 1,
                    crate::map_object::CLASS_DOOR => crate::map_object::DoorBody::LEN,
                    crate::map_object::CLASS_WINDOW => {
                        // open, north, health, four flags, then four sprites that
                        // are present or not, then maxHealth.
                        let mut len = 1 + 1 + 4 + 4;
                        for _ in 0..4 {
                            len += 1 + 4 * usize::from(*blob.get(at + len)? == 1);
                        }
                        len + 4
                    }
                    _ => laundry?.saved_len(),
                };
                objects.push((class, sprite, north));
            }
            if header & 64 != 0 {
                // The burntOut flag has no payload. Other square data is outside this reader.
                if *blob.get(at)? != 4 {
                    return None;
                }
                at += 1;
            }
            at += 1; // vis
            squares.push((column / 8, column % 8, z, objects));
        }
    }
    let erosion = match blob.get(at)? {
        0 => 1,
        1 => 18,
        _ => return None,
    };
    (at + erosion + 10 == blob.len()).then_some(squares)
}

/// Chunk blob layout (`chunk-format.md`, corrected against the capture;
/// offsets from the start of the blob):
///
/// | offset | field |
/// |---:|---|
/// | 0 | `isDebugSave` u8 = 0 |
/// | 1 | `worldVersion` i32 = 253 |
/// | 5 | `length` i32 (patched) |
/// | 9 | `crc` i64 (patched; CRC32 of bytes 17..length) |
/// | 17 | `blendingDoneFull` u8, `blendingModified` u8, `blendingDonePartial` u8 |
/// | 20 | `attachmentsDoneFull` u8, `attachmentsState` u8, `attachmentsPartial.count` i16 |
/// | 24 | `maxLevel` i32, `minLevel` i32, `bloodSplatCount` i32 |
/// | 36 | `bloodSplatCount` x 9-byte floor blood marks |
/// | after | 64 x (`i64` column flags, then that column's squares) |
/// | after | erosion (1 byte uninitialized, 18 initialized) |
/// | after | `generatorsTouching.count` i16, reserved i16, `lootRespawnHour` i32, `spawnedRooms.count` i16 |
///
/// There is no `timestamp` field after `crc`, although `chunk-format.md` lists
/// one: in all 1,217 captured chunks the level fields start at offset 24.
///
/// `columns` is indexed `x * 8 + y`; each holds that column's `(z, sprites)` in
/// ascending `z`.
fn blob_from_columns(
    columns: &[Vec<Column<'_>>],
    mod_data: &[SquareModData],
    burnt_squares: &[(u8, u8, i32)],
    decorations: &[TerrainDecoration<'_>],
    wilderness: bool,
    classify: Classify<'_>,
) -> Vec<u8> {
    let mut blob = Vec::with_capacity(1_200);
    blob.push(0); // isDebugSave
    put_i32(&mut blob, WORLD_VERSION);
    put_i32(&mut blob, 0); // length, patched below
    put_i64(&mut blob, 0); // crc, patched below
    debug_assert_eq!(blob.len(), 17);

    blob.push(0); // blendingDoneFull
    blob.push(0x0f); // blendingModified: the value 1,042 of 1,217 captured chunks carry
    blob.push(0); // blendingDonePartial (so no blendingDepth[4])
    blob.push(u8::from(!wilderness)); // attachmentsDoneFull
    blob.push(if wilderness { 0 } else { 0x1f }); // attachmentsState
    put_i16(&mut blob, 0); // attachmentsPartial.count
    let levels = columns.iter().flatten().map(|(z, _, _, _)| *z);
    let max_level = levels.clone().max().unwrap_or(0);
    let min_level = levels.min().unwrap_or(0);
    put_i32(&mut blob, max_level);
    put_i32(&mut blob, min_level);
    put_i32(&mut blob, 0); // bloodSplatCount
    for (column_index, column) in columns.iter().enumerate() {
        // Bit `z + 32` of the flag word marks level z present.
        let flags = column
            .iter()
            .fold(0i64, |flags, (z, _, _, _)| flags | 1 << (z + 32));
        put_i64(&mut blob, flags);
        for (z, sprites, items, bodies) in column {
            let at = (column_index as u8 / 8, column_index as u8 % 8, *z);
            let square_data = mod_data
                .iter()
                .find_map(|(pos, body)| (*pos == at).then_some(body.as_slice()));
            let decoration = decorations.iter().find(|entry| entry.position == at);
            put_square(
                &mut blob,
                at,
                sprites,
                items,
                bodies,
                square_data,
                burnt_squares.contains(&at),
                decoration,
                classify,
            );
        }
    }
    // ErosionData.Chunk.save(init=false). The client derives soil from the
    // chunk coordinates and runs its initial seasonal update before stamping.
    blob.push(0);
    put_i16(&mut blob, 0); // generatorsTouching.count
    put_i16(&mut blob, 0); // reserved
    put_i32(&mut blob, -1); // lootRespawnHour until first scheduled check
    put_i16(&mut blob, 0); // spawnedRooms.count
    seal(&mut blob);
    blob
}

fn chunk_blob(floor_sprite: Option<i32>) -> Vec<u8> {
    let floor = floor_sprite.map(|sprite| [sprite]);
    let columns: Vec<Vec<Column<'_>>> = (0..64)
        .map(|_| {
            floor
                .iter()
                .map(|sprite| (0, sprite.as_slice(), &[][..], &[][..]))
                .collect()
        })
        .collect();
    blob_from_columns(&columns, &[], &[], &[], false, &|_, _| ObjectBody::Plain)
}

/// One `IsoGridSquare`: erosion, header, objects, `vis` (`chunk-format.md`,
/// "Square payload"). Predecorated trees, nonterminal plants and imported snapshots
/// use initialized `doNothing` erosion state. Resolved growing grass carries
/// a NatureGeneric record and optionally a WallVines record. Remaining
/// squares use one zero byte. The header holds bit 1 (has
/// objects), bit 16 (overlay done) and the object count: none for one object,
/// bit 2 for two, bit 4 for three, bit 8 and an `i16` count for four or more.
/// Each object is `flagsObj`, then `IsoObject.save`: `serialise`, `classId`,
/// `spriteId` and a `bitHeader` followed by any extra fields and class body.
fn put_square(
    blob: &mut Vec<u8>,
    at: (u8, u8, i32),
    sprites: &[i32],
    items: &[crate::world_item::WorldItemObject],
    bodies: &[Vec<u8>],
    mod_data: Option<&[u8]>,
    burnt: bool,
    decoration: Option<&TerrainDecoration<'_>>,
    classify: Classify<'_>,
) {
    let erosion_at = blob.len();
    blob.push(0); // uninitialized erosion unless the square has authored vegetation
    let objects = sprites.len() + items.len();
    let count_bits = match objects {
        0 | 1 => 0,
        2 => 2,
        3 => 4,
        _ => 8,
    };
    let secondary =
        u8::from(!bodies.is_empty()) | (u8::from(mod_data.is_some()) << 1) | (u8::from(burnt) << 2);
    blob.push(16 | count_bits | u8::from(objects > 0) | if secondary != 0 { 64 } else { 0 });
    if objects >= 4 {
        put_i16(blob, objects.min(i16::MAX as usize) as i16);
    }
    let mut has_authored_vegetation = false;
    let mut plant_state = None;
    let mut seasonal_plant = false;
    let mut grass_state = None;
    let mut written = 0;
    let mut write_items = |blob: &mut Vec<u8>, count: usize| {
        let end = count.min(items.len()).max(written);
        for item in &items[written..end] {
            blob.push(4); // flagsObj: a world object
            item.write_payload(blob);
        }
        written = end;
    };
    for (index, &sprite) in sprites.iter().enumerate() {
        let pos = ObjectPos {
            x: at.0,
            y: at.1,
            z: at.2,
            index,
        };
        if let Some((_, count)) = decoration.and_then(|d| d.items_before.iter().find(|(slot, _)| *slot == index)) {
            write_items(blob, *count);
        }
        let object = classify(pos, sprite);
        if let ObjectBody::GrowingGrass { noise, soil, magic, tile, vine } = &object {
            let display = tile / 24 + 1;
            let stage = 2 - (tile % 24) / 8;
            let flags = 2 | [0, 8, 16][stage as usize]; // hasSpawned and optional stage
            // Placed grass starts at tick zero. Moving spawnTime to one
            // also moves the native stage changes from 20/40 to 21/41.
            let count = if vine.is_some() { 9 } else { 5 };
            let state = [count, *noise, *soil, *magic, 0, 3, display, flags,
                         tile % 8, 2, 0, 0, 0];
            if let Some(vine) = vine {
                plant_state = Some((state.to_vec(), Some(crate::map_object::PlantWall::Vine(*vine))));
            } else {
                grass_state = Some(state);
            }
        } else if let ObjectBody::ErosionWall { fields, overlay, street } = &object {
            let count = u8::from(overlay.is_some()) + u8::from(street.is_some());
            let mut state = vec![if count == 0 { 3 } else { 1 + 4 * count }];
            state.extend(fields);
            if let Some(crack) = street {
                state.extend([1, 0, 0, 0, crack.variant, crack.max_stage, 0, crack.start]);
                state.extend((-999999_i32).to_be_bytes());
                state.push(u8::from(crack.grass));
            }
            plant_state = Some((state, *overlay));
        } else if let ObjectBody::SeasonalTree(tree) = &object {
            let mut state = vec![5];
            state.extend(tree.fields);
            let stage = match tree.stage {
                0 => 0,
                1..=4 => 4 << tree.stage,
                _ => 128,
            };
            state.extend([0, 0, tree.season, 2 | stage]);
            if stage == 128 {
                state.push(tree.stage);
            }
            state.extend([tree.species, tree.max_stage]);
            state.extend(tree.spawn_time.to_be_bytes());
            plant_state = Some((state, None));
        } else if let ObjectBody::Seasonal(plant) = &object {
            seasonal_plant = true;
            let category = if plant.bush_stage.is_some() { 1 } else { 2 };
            let flags = 2 | u8::from(plant.bloom) * 4 | plant.bush_stage.unwrap_or(0) * 8;
            let mut state = vec![if plant.wall.is_some() { 9 } else { 5 }];
            state.extend(plant.fields);
            state.extend([0, category, plant.season, flags, plant.species]);
            state.extend(plant.bush_stage.map(|stage| plant.bush_maximum.unwrap_or(stage)));
            state.extend(plant.spawn_time.to_be_bytes());
            plant_state = Some((state, plant.wall));
        }
        // Preserve prepared canopies and indices after a plant. NatureTrees
        // selects the species for bare vegetation_trees using the chunk soil.
        has_authored_vegetation |= match &object {
            ObjectBody::Tree { erosion: Some(_), .. } => true,
            ObjectBody::Tree { .. } | ObjectBody::Groundcover => index + 1 < objects,
            _ => false,
        };
        // flagsObj: bit 2 for a door or window (a special object), else 0.
        blob.push(object.flags_obj());
        let attached = decoration
            .and_then(|entry| {
                entry
                    .attachments
                    .iter()
                    .find(|(parent, _)| *parent == index)
            })
            .map_or(&[][..], |(_, sprites)| *sprites);
        let overlay = decoration.and_then(|entry| entry.overlays.iter()
            .find(|(parent, _)| *parent == index).map(|&(_, id)| id));
        let marks = decoration.and_then(|entry| entry.wall_marks.iter()
            .find(|(slot, _)| *slot == index).map(|(_, marks)| *marks)).unwrap_or_default();
        let paint = decoration.and_then(|d| d.paint.iter().find(|(slot, _)| *slot == index));
        let (sprite, tint, sign) = match paint {
            Some((_, Paint::Sprite(id))) => (*id, None, None),
            Some((_, Paint::Tint(id, rgb))) => (*id, Some(*rgb), None),
            Some((_, Paint::Sign(id, sign, rgb))) => (*id, None, Some((*sign, *rgb))),
            None => (sprite, None, None),
        };
        object.write_save_with_attachments(sprite, attached, overlay, marks, tint, sign, blob);
    }
    write_items(blob, items.len());
    if secondary != 0 {
        blob.push(secondary);
    }
    if !bodies.is_empty() {
        put_i16(
            blob,
            i16::try_from(bodies.len()).expect("body count fits a short"),
        );
        for body in bodies {
            blob.extend_from_slice(body);
        }
    }
    if let Some(fields) = mod_data {
        blob.extend_from_slice(fields);
    }
    blob.push(0); // vis

    if at.2 == 0
        && !seasonal_plant
        && (has_authored_vegetation || decoration.is_some_and(|entry| entry.preserve_erosion))
    {
        // The stock client otherwise validates this square before checking the
        // chunk's erosion stamp. Removing an authored plant shifts every live object after it.
        blob.splice(erosion_at..erosion_at + 1, STATIC_SQUARE_EROSION);
    } else if let Some(state) = grass_state {
        blob.splice(erosion_at..erosion_at + 1, state);
    } else if let Some((mut state, wall)) = plant_state {
        use crate::map_object::PlantWall;
        let unset = (-999999_i32).to_be_bytes();
        let mut vine = |id: u8, stage: u8, start: u8, upper_id: [u8; 4]| {
            state.extend([2, 0, 0, 0, id, stage, 0, start]);
            state.extend(unset);
            // WallVines saves the upper variant, spawn tick and id,
            // but no upper maxStage. On load it defaults to zero.
            state.push(u8::from(stage == 3));
            if stage == 3 {
                state.push(id);
                state.extend((u16::from(start) + 60).to_be_bytes());
                state.extend(upper_id);
            }
        };
        match wall {
            Some(PlantWall::AttachedVine { variant, start, sprite, .. }) =>
                vine(variant, 3, start, sprite.to_be_bytes()),
            Some(PlantWall::Vine([id, stage, start])) => vine(id, stage, start, unset),
            Some(PlantWall::Crack { variant, start }) => {
                state.extend([2, 1, 0, 0, variant, 0, start]);
                state.extend(unset);
                state.extend([0; 5]); // alpha and upper-wall flag
            }
            None => {}
        }
        blob.splice(erosion_at..erosion_at + 1, state);
    }
}

const STATIC_SQUARE_EROSION_FLAGS: u8 = 0x03; // initialized | doNothing
const STATIC_SQUARE_EROSION: [u8; 4] = [STATIC_SQUARE_EROSION_FLAGS, 0, 0, 0];

#[cfg(test)]
#[test]
fn generated_overlay_precedes_authored_trim_and_carries_its_alpha() {
    let mut bytes = Vec::new();
    ObjectBody::Plain.write_save_with_attachments(123, &[456], Some(789), &[], None, None, &mut bytes);
    let mut r = Reader::new(&bytes);
    assert_eq!(r.take(2).unwrap(), [1, 0]);
    assert_eq!(r.i32().unwrap(), 123);
    assert_eq!(r.take(2).unwrap(), [1, 2]);
    assert_eq!(r.i32().unwrap(), 789);
    assert_eq!(r.u8().unwrap(), 0x10);
    assert_eq!(r.f32().unwrap(), 1.0);
    assert_eq!(r.i32().unwrap(), 456);
    assert_eq!(r.u8().unwrap(), 0x08);
    r.finish().unwrap();
}

#[cfg(test)]
#[test]
fn painted_object_keeps_attachment_before_packed_tint() {
    let mut bytes = Vec::new();
    ObjectBody::Plain.write_save_with_attachments(
        123, &[456], None, &[], Some([0.35, 0.35, 0.8]), None, &mut bytes,
    );
    let mut r = Reader::new(&bytes);
    assert_eq!(r.take(2).unwrap(), [1, 0]);
    assert_eq!(r.i32().unwrap(), 123);
    assert_eq!(r.u8().unwrap(), 0x0b);
    assert_eq!(r.i32().unwrap(), 456);
    assert_eq!(r.u8().unwrap(), 0x08);
    // Bits.packFloatUnitToByte truncates *after* subtracting 128.
    assert_eq!(r.take(3).unwrap(), [218, 218, 76]);
    r.finish().unwrap();
}

#[cfg(test)]
#[test]
fn painted_sign_follows_wall_marks_and_keeps_packed_overlay_color() {
    let mut bytes = Vec::new();
    ObjectBody::Plain.write_save_with_attachments(
        123, &[], None, &[(2.0, 77)], None, Some((44, [0.35, 0.35, 0.8])), &mut bytes,
    );
    let mut r = Reader::new(&bytes);
    assert_eq!(r.take(2).unwrap(), [1, 0]);
    assert_eq!(r.i32().unwrap(), 123);
    assert_eq!(r.take(4).unwrap(), [64, 7, 1, 1]);
    assert_eq!(r.f32().unwrap(), 2.);
    assert_eq!(r.i32().unwrap(), 77);
    assert_eq!(r.take(2).unwrap(), [0, 30]);
    assert_eq!(r.take(30).unwrap(), b"constructedobjects_signs_01_44");
    assert_eq!(r.take(4).unwrap(), [218, 218, 76, 127]);
    r.finish().unwrap();
}

#[cfg(test)]
#[test]
fn decorated_wall_keeps_latest_marks_without_shifting_next_object() {
    // IsoObject.save writes attachments first, then the last 32 wall marks.
    let marks: Vec<_> = (0..34).map(|i| (i as f32, 500 + i)).collect();
    let blob = terrain_chunk_with_decorations(
        &[TerrainSquare {
            x: 0,
            y: 0,
            z: 0,
            sprites: &[123, 999],
        }],
        &[],
        &[],
        &[],
        &[],
        &[TerrainDecoration {
            position: (0, 0, 0),
            attachments: vec![(0, &[456])],
            overlays: vec![(0, 789)],
            paint: vec![], wall_marks: vec![(0, &marks)],
            preserve_erosion: false,
            items_before: vec![],
        }],
        &|_, _| ObjectBody::Plain,
    )
    .unwrap();
    let mut r = Reader::new(&blob[44..]);
    assert_eq!(r.take(5).unwrap(), [0, 0x13, 0, 1, 0]);
    assert_eq!(r.i32().unwrap(), 123);
    assert_eq!(r.take(2).unwrap(), [0x41, 2]);
    assert_eq!(r.i32().unwrap(), 789);
    assert_eq!(r.u8().unwrap(), 0x10);
    assert_eq!(r.f32().unwrap(), 1.0);
    assert_eq!(r.i32().unwrap(), 456);
    assert_eq!(r.take(4).unwrap(), [0x08, 0, 1, 32]);
    for &(age, sprite) in &marks[2..] {
        assert_eq!(r.f32().unwrap(), age);
        assert_eq!(r.i32().unwrap(), sprite);
    }
    assert_eq!(r.take(3).unwrap(), [0, 1, 0]);
    assert_eq!(r.i32().unwrap(), 999);
    assert_eq!(r.u8().unwrap(), 0);
    assert_eq!(
        map_object_classes(&blob).unwrap()[0].3,
        [(0, 123, false), (0, 999, false)]
    );
}

#[cfg(test)]
#[test]
fn floor_overlays_are_attached_before_the_next_object_body() {
    let squares = [TerrainSquare {
        x: 0,
        y: 0,
        z: 0,
        sprites: &[128_096, 999],
    }];
    for sprites in [&[64_516][..], &[64_516, 59_421][..]] {
        let blob = terrain_chunk_with_decorations(
            &squares,
            &[],
            &[],
            &[],
            &[],
            &[TerrainDecoration {
                position: (0, 0, 0),
                attachments: vec![(0, sprites)],
                overlays: Vec::new(),
                paint: vec![], wall_marks: vec![], preserve_erosion: false,
                items_before: vec![],
            }],
            &|_, _| ObjectBody::Plain,
        )
        .unwrap();
        let mut r = Reader::new(&blob[44..]);
        assert_eq!(r.take(5).unwrap(), [0, 0x13, 0, 1, 0]);
        assert_eq!(r.i32().unwrap(), 128_096);
        if sprites.len() == 1 {
            assert_eq!(r.u8().unwrap(), 0x03);
        } else {
            assert_eq!(r.take(2).unwrap(), [0x01, 2]);
        }
        for sprite in sprites {
            assert_eq!(r.i32().unwrap(), *sprite);
            assert_eq!(r.u8().unwrap(), 0x08);
        }
        assert_eq!(r.take(3).unwrap(), [0, 1, 0]);
        assert_eq!(r.i32().unwrap(), 999);
        assert_eq!(r.u8().unwrap(), 0);
        assert_eq!(
            map_object_classes(&blob).unwrap()[0].3,
            [(0, 128_096, false), (0, 999, false)]
        );
    }
}

#[cfg(test)]
#[test]
fn bare_tree_uses_local_soil_without_shifting_later_objects() {
    for sprites in [&[127_008, 1][..], &[127_008, 1, 2][..]] {
        let squares = [TerrainSquare { x: 0, y: 0, z: 0, sprites }];
        let blob = terrain_chunk_with_decorations(
            &squares, &[], &[], &[], &[], &[],
            &|_, id| match id {
                1 => ObjectBody::Tree { log_yield: 2, damage: 100, erosion: None },
                _ => ObjectBody::Plain,
            },
        ).unwrap();
        assert_eq!(blob[44], if sprites.len() == 2 { 0 } else { STATIC_SQUARE_EROSION_FLAGS });
        assert_eq!(map_object_classes(&blob).unwrap()[0].3.len(), sprites.len());
    }
}

#[cfg(test)]
#[test]
fn resolved_grass_keeps_its_name_and_pre_blend_stage() {
    let squares = [TerrainSquare { x: 0, y: 0, z: 0, sprites: &[127_008, 68_629] }];
    let blob = terrain_chunk_with_decorations(
        &squares, &[], &[], &[], &[], &[],
        &|_, id| if id == 68_629 { ObjectBody::ResolvedGrass } else { ObjectBody::Plain },
    ).unwrap();
    assert_eq!(blob[44], 0); // Client initializes the native seasonal category.
    let blob = with_chunk_erosion(blob, 3, 7, (0.25, 0.5, 6));
    assert_eq!(&blob[blob.len()-28..blob.len()-19], &[1,0,0,0,3,0,0,0,7]);
    assert_eq!(map_object_classes(&blob).unwrap()[0].3.len(), 2);
}

#[cfg(test)]
#[test]
fn native_grass_category_records_season_stage_and_variant_without_freezing_neighbors() {
    for (tile, flags) in [(24, 18), (34, 10), (45, 2)] {
        let squares = [
            TerrainSquare { x: 0, y: 0, z: 0, sprites: &[127_008, 68_629] },
            TerrainSquare { x: 1, y: 0, z: 0, sprites: &[127_008] },
        ];
        let blob = terrain_chunk_with_decorations(
            &squares, &[], &[], &[], &[], &[],
            &|_, id| if id == 68_629 {
                ObjectBody::GrowingGrass { noise: 9, soil: 2, magic: 7, tile, vine: (tile == 34).then_some([2, 1, 42]) }
            } else {
                ObjectBody::Plain
            },
        ).unwrap();
        assert_eq!(&blob[44..57], &[if tile == 34 { 9 } else { 5 }, 9, 2, 7, 0, 3, 2, flags, tile % 8, 2, 0, 0, 0]);
        if tile == 34 {
            assert_eq!(&blob[57..65], &[2, 0, 0, 0, 2, 1, 0, 42]);
            assert_eq!(&blob[65..69], &(-999999_i32).to_be_bytes());
            assert_eq!(blob[69], 0);
        }
        assert_eq!(map_object_classes(&blob).unwrap().len(), 2);
    }
}

#[cfg(test)]
#[test]
fn pavement_cracks_survive_removing_the_second_category() {
    use crate::map_object::{PlantWall, StreetCracks};
    let squares = [
        TerrainSquare { x: 0, y: 0, z: 0, sprites: &[123, 222] },
        TerrainSquare { x: 1, y: 0, z: 0, sprites: &[444] },
    ];
    for overlay in [Some(PlantWall::Vine([2, 3, 29])), None] {
        let blob = terrain_chunk_with_decorations(
            &squares, &[], &[], &[], &[], &[],
            &|_, id| if id == 123 {
                ObjectBody::ErosionWall {
                    fields: [6, 11, 218],
                    overlay,
                    street: Some(StreetCracks { variant: 1, max_stage: 2, start: 79, grass: false }),
                }
            } else { ObjectBody::Plain },
        ).unwrap();
        assert_eq!(blob[44], if overlay.is_some() { 9 } else { 5 });
        assert_eq!(&blob[48..61], &[1,0,0,0,1,2,0,79,255,240,189,193,0]);
        assert_eq!(map_object_classes(&blob).unwrap().len(), 2);
    }
}

#[cfg(test)]
#[test]
fn wall_only_categories_match_saved_dedicated_chunk_records() {
    use crate::map_object::PlantWall;
    for (fields, overlay, expected) in [
        ([6, 11, 218], Some(PlantWall::Vine([2, 0, 48])), vec![5,6,11,218,2,0,0,0,2,0,0,48]),
        ([6, 11, 218], Some(PlantWall::Vine([2, 3, 29])),
            vec![5,6,11,218,2,0,0,0,2,3,0,29,255,240,189,193,1,2,0,89,255,240,189,193]),
        ([6, 11, 218], Some(PlantWall::AttachedVine { variant: 5, start: 24, host: 1, sprite: 1060393 }),
            vec![5,6,11,218,2,0,0,0,5,3,0,24,255,240,189,193,1,5,0,84,0,16,46,41]),
        ([181, 11, 187], None, vec![3,181,11,187]),
        ([181, 11, 187], Some(PlantWall::Crack { variant: 5, start: 20 }), vec![5,181,11,187,2,1,0,0,5,0,20]),
    ] {
        let squares = [
            TerrainSquare { x: 0, y: 0, z: 0, sprites: &[123, 222, 333] },
            TerrainSquare { x: 1, y: 0, z: 0, sprites: &[123] },
        ];
        let blob = terrain_chunk_with_decorations(
            &squares, &[], &[], &[], &[], &[],
            &|_, id| if id == 222 {
                ObjectBody::ErosionWall {fields, overlay, street: None}
            } else { ObjectBody::Plain },
        ).unwrap();
        assert_eq!(&blob[44..44+expected.len()], expected);
        let decoded = map_object_classes(&blob).unwrap();
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].3.len(), 3);
    }
}

#[cfg(test)]
#[test]
fn tree_stages_and_explicit_names_preserve_the_next_square() {
    for (stage, flags, canopy, max_stage, spawn_time) in [
        (0, 2, None, 2, 58),
        (1, 10, Some(234), 3, 42),
        (4, 66, Some(234), 5, 0),
        (5, 130, Some(235), 5, 0),
        (7, 130, None, 7, 0),
    ] {
        let squares = [
            TerrainSquare { x: 0, y: 0, z: 0, sprites: &[123, 222] },
            TerrainSquare { x: 1, y: 0, z: 0, sprites: &[123] },
        ];
        let blob = terrain_chunk_with_decorations(
            &squares, &[], &[], &[], &[], &[],
            &|_, id| if id == 222 {
                ObjectBody::SeasonalTree(crate::map_object::SeasonalTree {
                    name: "Redmaple", canopy, fields: [11, 6, 23], species: 9, stage,
                    max_stage, spawn_time, season: 2, log_yield: 4, damage: 240,
                })
            } else { ObjectBody::Plain },
        ).unwrap();
        assert_eq!(&blob[44..52], &[5, 11, 6, 23, 0, 0, 2, flags]);
        if stage > 4 { assert_eq!(blob[52], stage); }
        let offset = 52 + usize::from(stage > 4);
        assert_eq!(&blob[offset..offset + 4], &[9, max_stage, 0, spawn_time as u8]);
        let decoded = map_object_classes(&blob).unwrap();
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].3[1], (crate::map_object::CLASS_TREE, 222, false));
    }
}

#[cfg(test)]
#[test]
fn seasonal_plant_name_bloom_and_wall_records_end_before_the_next_square() {
    use crate::map_object::{PlantWall, SeasonalPlant};
    for (stage, wall, length) in [
        (None, None, 11),
        (Some(1), Some(PlantWall::Vine([3, 2, 33])), 25),
        (None, Some(PlantWall::Crack { variant: 22, start: 39 }), 27),
    ] {
        let squares = [
            TerrainSquare { x: 0, y: 0, z: 0, sprites: &[127_008, 68_629] },
            TerrainSquare { x: 1, y: 0, z: 0, sprites: &[127_008] },
        ];
        let blob = terrain_chunk_with_decorations(
            &squares, &[], &[], &[], &[],
            &[TerrainDecoration {
                position: (0, 0, 0), attachments: vec![], overlays: vec![],
                paint: vec![], wall_marks: vec![], items_before: vec![], preserve_erosion: wall.is_none(),
            }],
            &|_, id| if id == 68_629 {
                ObjectBody::Seasonal(SeasonalPlant {
                    name: "Wild Ginger", children: vec![111, 222], fields: [1, 2, 3],
                    species: 7, bush_stage: stage, bloom: true, season: 2, spawn_time: 42, bush_maximum: stage, wall,
                })
            } else { ObjectBody::Plain },
        ).unwrap();
        assert_eq!(blob[44], if wall.is_some() {9} else {5});
        assert_eq!(&blob[45..49], &[1, 2, 3, 0]);
        assert_eq!(blob[49], if stage.is_some() {1} else {2});
        let end = if stage.is_some() { 56 } else { 55 };
        assert_eq!(&blob[end-2..end], &[0, 42]);
        assert_eq!(blob[51], if stage.is_some() {14} else {6});
        assert_eq!(blob[44 + length] & 3, 3);
        assert!(blob.windows(14).any(|w| w == b"\x08\x00\x0bWild Ginger"));
        assert_eq!(map_object_classes(&blob).unwrap().len(), 2);
    }
}

#[cfg(test)]
#[test]
fn terminal_plants_use_native_erosion_unless_imported() {
    let squares = [TerrainSquare { x: 0, y: 0, z: 0, sprites: &[127_008, 68_629] }];
    for imported in [false, true] {
        let blob = terrain_chunk_with_decorations(
            &squares, &[], &[], &[], &[],
            &[TerrainDecoration {
                position: (0, 0, 0),
                attachments: Vec::new(),
                overlays: Vec::new(),
                paint: vec![], wall_marks: vec![],
                preserve_erosion: imported,
                items_before: vec![],
            }],
            &|_, id| if id == 68_629 { ObjectBody::Groundcover } else { ObjectBody::Plain },
        ).unwrap();
        assert_eq!(blob[44], if imported { STATIC_SQUARE_EROSION_FLAGS } else { 0 });
        let tail = blob.len() - 11;
        assert_eq!(blob[tail], 0);
        let objects = map_object_classes(&blob).unwrap();
        assert_eq!(objects[0].3.len(), 2);
        // Keep accepting previously saved initialized chunk tails.
        let mut old = blob;
        old.splice(tail..=tail, [1].into_iter().chain([0; 17]));
        seal(&mut old);
        assert_eq!(map_object_classes(&old).unwrap(), objects);
    }
}

#[cfg(test)]
#[test]
fn authored_groundcover_preserves_later_object_indexes_on_stock_load() {
    let squares = [TerrainSquare {
        x: 0,
        y: 0,
        z: 0,
        sprites: &[127_008, 126_993, 68_629, 296_056],
    }];
    let blob = terrain_chunk_classified(&squares, &[], &|_, sprite| match sprite {
        68_629 => ObjectBody::Groundcover,
        296_056 => ObjectBody::Custom {
            class: 40,
            special: false,
            header: 0,
            body: Vec::new(),
        },
        _ => ObjectBody::Plain,
    })
    .unwrap();
    let mut r = Reader::new(&blob[44..]);
    assert_eq!(r.take(4).unwrap(), STATIC_SQUARE_EROSION);
    assert_eq!(r.u8().unwrap(), 0x19);
    assert_eq!(r.i16().unwrap(), 4);
    for (index, sprite) in squares[0].sprites.iter().enumerate() {
        assert_eq!(r.take(2).unwrap(), [0, 1]);
        assert_eq!(r.u8().unwrap(), if index == 3 { 40 } else { 0 });
        assert_eq!(r.i32().unwrap(), *sprite);
        assert_eq!(r.u8().unwrap(), 0);
    }
}

/// Patch `length` and `crc` into a finished blob (`chunk-format.md` rows 3-4).
fn seal(blob: &mut [u8]) {
    let length = blob.len() as i32;
    blob[5..9].copy_from_slice(&length.to_be_bytes());
    let crc = i64::from(crc32(&blob[17..]));
    blob[9..17].copy_from_slice(&crc.to_be_bytes());
}

/// Before adding generators and room IDs, replace the one-byte chunk marker.
/// Matching stamps let the client register the authored grass without
/// recomputing its pre-blend sprite against the final floor on first load.
pub fn with_chunk_erosion(mut blob: Vec<u8>, growth: i32, epoch: i32, soil: (f32, f32, u8)) -> Vec<u8> {
    let at = blob.len() - 11;
    debug_assert_eq!(blob[at], 0);
    let mut state = vec![1];
    put_i32(&mut state, growth);
    put_i32(&mut state, epoch);
    state.extend(soil.0.to_be_bytes());
    state.extend(soil.1.to_be_bytes());
    state.push(soil.2);
    blob.splice(at..=at, state);
    seal(&mut blob);
    blob
}

/// Install the variable-length room tail last, after generators and loot.
pub fn with_spawned_rooms(mut blob: Vec<u8>, ids: &[i64]) -> Vec<u8> {
    if ids.is_empty() {
        return blob;
    }
    let count = ids.len().min(i16::MAX as usize);
    let at = blob.len() - 2;
    debug_assert_eq!(&blob[at..], &[0, 0]);
    blob.truncate(at);
    put_i16(&mut blob, count as i16);
    for id in &ids[..count] {
        put_i64(&mut blob, *id);
    }
    seal(&mut blob);
    blob
}

#[test]
fn room_tail_preserves_generators_loot_hour_and_file_checksum() {
    let blob = with_loot_respawn_hour(flat_chunk(17), 96);
    let blob = with_touching_generators(blob, &[(5, 6, 1)]);
    let at = blob.len() - 2;
    let ids = [0x0028002900000003, 0x0028002900000004];
    let out = with_spawned_rooms(blob.clone(), &ids);
    assert_eq!(&out[17..at], &blob[17..at]);
    assert_eq!(&out[at..at + 2], &[0, 2]);
    assert_eq!(&out[at + 2..], &ids.map(i64::to_be_bytes).concat());
    assert_eq!(&out[9..17], &i64::from(crc32(&out[17..])).to_be_bytes());
}

/// Write the hour before installing the variable-length room tail.
pub fn with_loot_respawn_hour(mut blob: Vec<u8>, hour: i32) -> Vec<u8> {
    let at = blob.len() - 6;
    blob[at..at + 4].copy_from_slice(&hour.to_be_bytes());
    seal(&mut blob);
    blob
}

/// Insert the native `generatorsTouchingThisChunk` records into a newly encoded
/// chunk. Its fixed trailer starts with the empty list written by the encoder.
pub fn with_touching_generators(mut blob: Vec<u8>, generators: &[(i32, i32, i8)]) -> Vec<u8> {
    if generators.is_empty() {
        return blob;
    }
    let count_at = blob.len() - 10;
    let trailer = blob.split_off(count_at + 2);
    blob.truncate(count_at);
    let count = generators.len().min(i16::MAX as usize);
    put_i16(&mut blob, count as i16);
    for &(x, y, z) in &generators[..count] {
        put_i32(&mut blob, x);
        put_i32(&mut blob, y);
        blob.push(z as u8);
    }
    blob.extend(trailer);
    seal(&mut blob);
    blob
}

/// A saved stock floor blood mark, encoded before the chunk's tile columns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FloorBloodSplat([u8; 9]);

impl FloorBloodSplat {
    pub const LEN: usize = 9;
    pub const CHUNK_LIMIT: usize = 1_000;

    pub fn new(relative: [f32; 3], type_id: u8, world_age: f32, index: u8) -> Self {
        let mut bytes = [0; Self::LEN];
        for (byte, value) in bytes.iter_mut().zip(relative) {
            *byte = (value / 8.0 * 255.0).floor() as u8;
        }
        bytes[3] = type_id;
        bytes[4..8].copy_from_slice(&world_age.to_be_bytes());
        bytes[8] = index;
        Self(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let splat = Self(bytes.try_into().ok()?);
        (splat.kind() < 20 && splat.index() <= 10 && splat.world_age().is_finite()).then_some(splat)
    }

    pub fn kind(self) -> u8 {
        self.0[3]
    }

    pub fn world_age(self) -> f32 {
        f32::from_be_bytes(self.0[4..8].try_into().unwrap())
    }

    pub fn index(self) -> u8 {
        self.0[8]
    }

    pub fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }
}

/// Add saved stock marks to a freshly encoded chunk and update its length and CRC.
pub fn with_floor_blood(mut blob: Vec<u8>, splats: &[FloorBloodSplat]) -> Vec<u8> {
    if splats.is_empty() {
        return blob;
    }
    let count = splats.len().min(FloorBloodSplat::CHUNK_LIMIT);
    blob[32..36].copy_from_slice(&(count as i32).to_be_bytes());
    blob.splice(
        36..36,
        splats[splats.len() - count..].iter().flat_map(|splat| splat.0),
    );
    seal(&mut blob);
    blob
}

#[cfg(test)]
mod generator_tests {
    use super::*;

    #[test]
    fn chunk_floor_blood_precedes_the_columns_with_stock_quantization() {
        let original = flat_chunk(101);
        let mark = FloorBloodSplat::new([1.25, 1.5, 0.0], 7, 42.0, 3);
        let blob = with_floor_blood(original.clone(), &[mark]);
        assert_eq!(&blob[32..36], &1i32.to_be_bytes());
        assert_eq!(&blob[36..45], &[39, 47, 0, 7, 0x42, 0x28, 0, 0, 3]);
        assert_eq!(&blob[45..], &original[36..]);
        assert_eq!(map_object_classes(&blob), map_object_classes(&original));
        assert_eq!(i32::from_be_bytes(blob[5..9].try_into().unwrap()) as usize, blob.len());
        assert_eq!(i64::from_be_bytes(blob[9..17].try_into().unwrap()), i64::from(crc32(&blob[17..])));
    }

    #[test]
    fn chunk_generator_list_keeps_signed_positions_and_updates_the_seal() {
        let original = flat_chunk(101);
        let count_at = original.len() - 10;
        let blob = with_touching_generators(original.clone(), &[(1064, 2056, -3), (1072, 2056, 4)]);
        assert_eq!(blob.len(), original.len() + 18);
        assert_eq!(
            i32::from_be_bytes(blob[5..9].try_into().unwrap()) as usize,
            blob.len()
        );
        assert_eq!(
            i64::from_be_bytes(blob[9..17].try_into().unwrap()),
            i64::from(crc32(&blob[17..]))
        );
        let mut tail = crate::Reader::new(&blob[count_at..]);
        assert_eq!(tail.i16().unwrap(), 2);
        assert_eq!(
            (
                tail.i32().unwrap(),
                tail.i32().unwrap(),
                tail.u8().unwrap() as i8
            ),
            (1064, 2056, -3)
        );
        assert_eq!(
            (
                tail.i32().unwrap(),
                tail.i32().unwrap(),
                tail.u8().unwrap() as i8
            ),
            (1072, 2056, 4)
        );
        assert_eq!(tail.rest(), &original[count_at + 2..]);
    }
}

/// CRC32 (IEEE, as `java.util.zip.CRC32`).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (!(crc & 1)).wrapping_add(1));
        }
    }
    !crc
}

/// Adler-32, the zlib trailer.
pub fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut a, mut b) = (1u32, 0u32);
    for block in data.chunks(5_552) {
        for &byte in block {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

/// `data` as a zlib stream made of stored (uncompressed) deflate blocks.
///
/// Any valid zlib stream inflates correctly (`chunk-format.md`), and a stored
/// block is the simplest one to emit without a compression library. It does not
/// shrink the data; the reference server deflates at level 3.
pub fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 65_535 * 5 + 11);
    out.extend_from_slice(&[0x78, 0x01]); // 32 KiB window, fastest/no compression
    if data.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    }
    let mut blocks = data.chunks(65_535).peekable();
    while let Some(block) = blocks.next() {
        out.push(u8::from(blocks.peek().is_none())); // BFINAL, BTYPE 00
        out.extend_from_slice(&(block.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        out.extend_from_slice(block);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// First captured `RequestZipList` (frame 318): 40 requests, wx 1343-1345.
    #[test]
    fn decodes_a_request_zip_list() {
        let mut payload = Vec::new();
        put_i32(&mut payload, 2);
        for (number, wx, wy) in [(0, 1343, 1170), (1, 1343, 1171)] {
            put_i32(&mut payload, number);
            put_i32(&mut payload, wx);
            put_i32(&mut payload, wy);
            put_i64(&mut payload, 0);
        }
        let requests = decode_request_zip_list(&payload).unwrap();
        assert_eq!(
            requests,
            vec![
                ChunkRequest {
                    request_number: 0,
                    wx: 1343,
                    wy: 1170,
                    crc: 0
                },
                ChunkRequest {
                    request_number: 1,
                    wx: 1343,
                    wy: 1171,
                    crc: 0
                },
            ]
        );
    }

    #[test]
    fn request_zip_list_rejects_a_count_the_payload_cannot_hold() {
        let mut payload = Vec::new();
        put_i32(&mut payload, 1_000_000);
        assert!(decode_request_zip_list(&payload).is_err());
        let mut payload = Vec::new();
        put_i32(&mut payload, -1);
        assert!(decode_request_zip_list(&payload).is_err());
        // One entry short.
        let mut payload = Vec::new();
        put_i32(&mut payload, 1);
        payload.extend_from_slice(&[0; 19]);
        assert!(decode_request_zip_list(&payload).is_err());
    }

    /// Captured frame 4439: one withdrawn request, number 1198.
    #[test]
    fn decodes_not_required_in_zip() {
        assert_eq!(
            decode_not_required_in_zip(&[0, 0, 0, 1, 0, 0, 0x04, 0xae]).unwrap(),
            vec![1198]
        );
    }

    /// Captured request 5: a 1,461 byte stream is two slices (1000 + 461), with
    /// `numChunks` 2 in both, `chunkIndex` 0 and 1, `bytesSent` 0 and 1000.
    #[test]
    fn slices_match_the_captured_headers() {
        let stream = vec![7u8; 1_461];
        let slices = sent_chunk_slices(5, &stream);
        assert_eq!(slices.len(), 2);
        assert_eq!(
            slices[0][..24],
            hex("000000050000000200000000000005b500000000000003e8")
        );
        assert_eq!(
            slices[1][..24],
            hex("000000050000000200000001000005b5000003e8000001cd")
        );
        assert_eq!(slices[0].len(), 24 + 1_000);
        assert_eq!(slices[1].len(), 24 + 461);
        // Reassembled in order the slices are exactly the stream.
        let joined: Vec<u8> = slices.iter().flat_map(|s| s[24..].to_vec()).collect();
        assert_eq!(joined, stream);
    }

    #[test]
    fn a_stream_that_fits_one_slice_is_one_slice() {
        // Captured request 0: 754 bytes, numChunks 1, index 0, bytesToSend 754.
        let slices = sent_chunk_slices(0, &vec![1u8; 754]);
        assert_eq!(slices.len(), 1);
        assert_eq!(
            slices[0][..24],
            hex("000000000000000100000000000002f200000000000002f2")
        );
    }

    #[test]
    fn an_exact_multiple_of_the_slice_size_has_no_empty_tail_slice() {
        let slices = sent_chunk_slices(9, &vec![1u8; 2_000]);
        assert_eq!(slices.len(), 2);
        assert_eq!(slices[1].len(), 24 + 1_000);
    }

    #[test]
    fn chunk_not_ready_lists_request_numbers() {
        assert_eq!(
            encode_chunk_not_ready(&[3, 9]),
            hex("000000020000000300000009")
        );
    }

    #[test]
    fn crc32_and_adler32_match_the_standard_check_values() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        assert_eq!(crc32(b""), 0);
        assert_eq!(adler32(b""), 1);
    }

    #[test]
    fn zlib_stored_has_the_zlib_framing() {
        let stream = zlib_stored(b"hello");
        assert_eq!(stream[..2], [0x78, 0x01]);
        // One final stored block: BFINAL=1, LEN=5, NLEN=!5.
        assert_eq!(stream[2..8], [0x01, 0x05, 0x00, 0xfa, 0xff, b'h']);
        assert_eq!(stream[stream.len() - 4..], adler32(b"hello").to_be_bytes());
        // Larger than one stored block: two blocks, only the last final.
        let big = zlib_stored(&vec![0u8; 70_000]);
        assert_eq!(big[2], 0x00);
        assert_eq!(big[2 + 5 + 65_535], 0x01);
    }

    fn check_header(blob: &[u8]) {
        assert_eq!(blob[0], 0);
        assert_eq!(i32::from_be_bytes(blob[1..5].try_into().unwrap()), 253);
        let length = i32::from_be_bytes(blob[5..9].try_into().unwrap());
        assert_eq!(length as usize, blob.len());
        let crc = i64::from_be_bytes(blob[9..17].try_into().unwrap());
        assert_eq!(crc, i64::from(crc32(&blob[17..])));
        // The fixed tail every captured chunk ends with.
        assert_eq!(blob[blob.len() - 10..], hex("00000000ffffffff0000"));
    }

    #[test]
    fn loot_hour_preserves_generator_records_and_chunk_checksum() {
        let before = with_touching_generators(chunk_blob(Some(GROUND_SPRITE)), &[(11, 12, 1)]);
        let after = with_loot_respawn_hour(before.clone(), 55);
        let at = after.len() - 6;
        assert_eq!(&after[17..at], &before[17..at]);
        assert_eq!(&after[at..], &[0, 0, 0, 55, 0, 0]);
        assert_eq!(&after[9..17], &i64::from(crc32(&after[17..])).to_be_bytes());
        assert_eq!(with_loot_respawn_hour(after, -1), before);
    }

    #[test]
    fn only_wilderness_chunks_request_native_floor_transitions() {
        let squares = [TerrainSquare { x: 0, y: 0, z: 0, sprites: &[GROUND_SPRITE] }];
        let generated = terrain_chunk_with_transitions(
            &squares, &[], &[], &[], &[], &[], true, &|_, _| ObjectBody::Plain,
        ).unwrap();
        let authored = terrain_chunk(&squares).unwrap();
        check_header(&generated);
        check_header(&authored);
        assert_eq!(&generated[20..24], &[0, 0, 0, 0]);
        assert_eq!(&authored[20..24], &[1, 31, 0, 0]);
        assert_eq!(&authored[24..], &generated[24..]);
    }

    #[test]
    fn empty_chunk_header_is_patched_and_consistent() {
        let blob = empty_chunk();
        check_header(&blob);
        // 17 header + 19 flags/levels + 512 column flags + 1 erosion + 10 tail.
        assert_eq!(blob.len(), 17 + 19 + 64 * 8 + 1 + 10);
    }

    /// Walk a blob with the documented read path and return how many columns
    /// hold a level-0 square. Panics if the structure does not consume the
    /// blob exactly.
    fn walk(blob: &[u8]) -> usize {
        let mut at = 36;
        let max = i32::from_be_bytes(blob[24..28].try_into().unwrap());
        let min = i32::from_be_bytes(blob[28..32].try_into().unwrap());
        assert_eq!((max, min), (0, 0));
        let mut squares = 0;
        for _column in 0..64 {
            let flags = i64::from_be_bytes(blob[at..at + 8].try_into().unwrap());
            at += 8;
            for z in min..=max {
                if flags & (1 << (z + 32)) == 0 {
                    continue;
                }
                squares += 1;
                let erosion = blob[at];
                at += 1;
                assert_eq!(erosion & 1, 0, "walker only handles uninitialised erosion");
                let header = blob[at];
                at += 1;
                if header & 1 != 0 {
                    // Bits 2, 4 and 8 give 2, 3 or "an i16 count" of objects.
                    assert_eq!(header & (2 | 4 | 8), 0, "walker reads one object");
                    at += 1; // flagsObj
                    assert_eq!(blob[at], 1, "serialise");
                    assert_eq!(blob[at + 1], 0, "classId IsoObject");
                    at += 2 + 4; // serialise, classId, spriteId
                    assert_eq!(blob[at], 0, "bitHeader gates nothing");
                    at += 1;
                }
                assert_eq!(header & 64, 0, "no secondary bits block");
                at += 1; // vis
            }
        }
        // erosion (1), generators (2), reserved (2), loot (4), rooms (2).
        assert_eq!(blob[at], 0, "client initializes this chunk from its coordinates");
        assert_eq!(at + 1 + 10, blob.len());
        squares
    }

    #[test]
    fn flat_chunk_has_a_level_zero_square_in_every_column() {
        let blob = flat_chunk(GROUND_SPRITE);
        check_header(&blob);
        assert_eq!(walk(&blob), 64);
        assert_eq!(blob.len(), 17 + 19 + 64 * (8 + 11) + 1 + 10);
        // The client's `black chunk` check looks at (0,0,0) and (7,7,0): both exist.
        assert_eq!(blob[36..44], hex("0000000100000000"));
        assert_eq!(walk(&empty_chunk()), 0);
    }

    /// A captured square (chunk 1327,1175, first column) is the same bytes after
    /// its erosion block: header 0x11, flagsObj, serialise, classId, sprite
    /// 0x1f465, bitHeader, vis. The capture's erosion is initialised
    /// (`03 f5 0b e9`); ours is the single byte `00`.
    #[test]
    fn floor_square_matches_a_captured_square() {
        let captured = hex("03f50be9110001000001f4650000");
        let mut ours = Vec::new();
        put_square(
            &mut ours,
            (0, 0, 0),
            &[0x1_f465],
            &[],
            &[],
            None,
            false,
            None,
            &|_, _| ObjectBody::Plain,
        );
        assert_eq!(ours.len(), 11);
        assert_eq!(ours[1..], captured[4..]);
    }

    #[test]
    fn burnt_ground_uses_the_native_secondary_bit_without_a_payload() {
        let mut saved = Vec::new();
        put_square(
            &mut saved,
            (0, 0, 0),
            &[0x1_f465],
            &[],
            &[],
            None,
            true,
            None,
            &|_, _| ObjectBody::Plain,
        );
        assert_eq!(saved, hex("00510001000001f465000400"));
    }

    #[test]
    fn bare_ground_tree_keeps_its_class_and_sprite_before_native_initialization() {
        let floor = 123;
        let tree = 456;
        let objects = [floor, tree];
        let squares = [TerrainSquare {
            x: 0,
            y: 0,
            z: 0,
            sprites: &objects,
        }];
        let blob = terrain_chunk_classified(&squares, &[], &|_, sprite| {
            if sprite == tree {
                ObjectBody::Tree {
                    log_yield: 1,
                    damage: 100,
                    erosion: None,
                }
            } else {
                ObjectBody::Plain
            }
        })
        .unwrap();
        check_header(&blob);
        assert_eq!(&blob[44..46], &[0, 0x13]);
        assert_eq!(
            map_object_classes(&blob).unwrap(),
            [(0, 0, 0, vec![(0, floor, false), (28, tree, false)])]
        );
    }

    /// One object of a square as read back: its class id, its sprite and the body
    /// bytes that class appended after the bit header.
    type ReadObject = (u8, i32, Vec<u8>);

    /// How many bytes the class's body takes starting at `at`: none for a plain
    /// object, the ten fixed fields for a door, and for a window the fixed fields plus
    /// each of the four sprites that says it is present. Panics on a class the
    /// walker does not know, so a new class cannot slip through unchecked.
    fn body_len(blob: &[u8], class: u8, at: usize) -> usize {
        match class {
            0 => 0,
            17 => crate::map_object::DoorBody::LEN,
            26 => {
                // open, north, health, locked, permaLocked, destroyed, glassRemoved.
                let mut len = 1 + 1 + 4 + 4;
                for _ in 0..4 {
                    let present = blob[at + len];
                    assert!(present <= 1, "a presence flag");
                    len += 1 + 4 * usize::from(present);
                }
                len + 4 // maxHealth
            }
            other => panic!("class {other} has no body the walker knows"),
        }
    }

    /// Read a blob back with the documented read path, handling every object
    /// count and every class. Returns `(maxLevel, minLevel, squares)` with each
    /// square as `(x, y, z, objects)`, and panics unless the structure consumes the
    /// blob exactly.
    #[allow(clippy::type_complexity)]
    fn read_classed(blob: &[u8]) -> (i32, i32, Vec<(u8, u8, i32, Vec<ReadObject>)>) {
        let int = |at: usize| i32::from_be_bytes(blob[at..at + 4].try_into().unwrap());
        let (max, min) = (int(24), int(28));
        let mut at = 36;
        let mut squares = Vec::new();
        for column in 0..64u8 {
            let flags = i64::from_be_bytes(blob[at..at + 8].try_into().unwrap());
            at += 8;
            for z in min..=max {
                if flags & (1 << (z + 32)) == 0 {
                    continue;
                }
                assert_eq!(blob[at], 0, "erosion byte");
                let header = blob[at + 1];
                at += 2;
                let mut count = 0;
                if header & 1 != 0 {
                    count = if header & 2 != 0 {
                        2
                    } else if header & 4 != 0 {
                        3
                    } else if header & 8 != 0 {
                        at += 2;
                        i16::from_be_bytes(blob[at - 2..at].try_into().unwrap()) as usize
                    } else {
                        1
                    };
                }
                let mut objects = Vec::new();
                for _ in 0..count {
                    let class = blob[at + 2];
                    let special = u8::from(class != 0) * 2;
                    assert_eq!(blob[at..at + 2], [special, 1], "flagsObj, serialise");
                    let sprite = int(at + 3);
                    assert_eq!(blob[at + 7], 0, "bitHeader");
                    at += 8;
                    let len = body_len(blob, class, at);
                    objects.push((class, sprite, blob[at..at + len].to_vec()));
                    at += len;
                }
                assert_eq!(header & 64, 0);
                at += 1; // vis
                squares.push((column / 8, column % 8, z, objects));
            }
        }
        assert_eq!(at + 1 + 10, blob.len(), "the walk consumes the blob");
        (max, min, squares)
    }

    /// The plain-object view the older tests use: every object must be class 0.
    #[allow(clippy::type_complexity)]
    fn read_squares(blob: &[u8]) -> (i32, i32, Vec<(u8, u8, i32, Vec<i32>)>) {
        let (max, min, squares) = read_classed(blob);
        let squares = squares
            .into_iter()
            .map(|(x, y, z, objects)| {
                let sprites = objects
                    .into_iter()
                    .map(|(class, sprite, body)| {
                        assert_eq!((class, body.len()), (0, 0), "classId IsoObject");
                        sprite
                    })
                    .collect();
                (x, y, z, sprites)
            })
            .collect();
        (max, min, squares)
    }

    #[test]
    fn fireplace_container_and_state_preserve_the_next_object_in_the_chunk() {
        use crate::item::ItemContainerData;
        use crate::map_object::{FireplaceSave, CLASS_FIREPLACE};

        let sprites = [166_912, 17, 200];
        let squares = [TerrainSquare { x: 0, y: 0, z: 0, sprites: &sprites }];
        let save = FireplaceSave {
            fuel_minutes: 361,
            lit: true,
            last_update: 70.0,
            minutes_since_extinguished: -1,
        };
        let first = save.body(&ItemContainerData::new("fireplace", 20));
        let second = save.body(&ItemContainerData::new("woodstove", 15));
        let blob = terrain_chunk_classified(&squares, &[], &|pos, _| match pos.index {
            0 => first.clone(),
            1 => second.clone(),
            _ => ObjectBody::Plain,
        })
        .unwrap();
        assert_eq!(
            map_object_classes(&blob).unwrap(),
            vec![(0, 0, 0, vec![(CLASS_FIREPLACE, 166_912, false), (CLASS_FIREPLACE, 17, false), (0, 200, false)])],
        );
        let mut bytes = Vec::new();
        first.write_body(&mut bytes);
        let mut reader = Reader::new(&bytes);
        assert_eq!((reader.i16().unwrap(), reader.u8().unwrap()), (2, 1));
        let container = ItemContainerData::read(&mut reader).unwrap();
        assert_eq!(container.kind, "fireplace");
        assert_eq!(reader.i32().unwrap(), 361);
        assert!(reader.bool().unwrap());
        assert_eq!(reader.f32().unwrap(), 70.0);
        assert_eq!(reader.i32().unwrap(), -1);
        assert!(reader.rest().is_empty());
        assert_eq!(&save.encode_state_change(10779, 9411, 0, 2)[13..], &[0, 0, 0, 2, 10, 0, 0, 1, 105, 1]);
    }

    #[test]
    fn barbecue_optional_sprites_preserve_the_next_object_in_the_chunk() {
        use crate::map_object::{BarbecueSave, FireplaceSave, CLASS_BARBECUE};

        let sprites = [35, 46, 200];
        let squares = [TerrainSquare { x: 0, y: 0, z: 0, sprites: &sprites }];
        let charcoal = BarbecueSave {
            fire: FireplaceSave {
                fuel_minutes: 27,
                lit: false,
                last_update: 70.0,
                minutes_since_extinguished: 2,
            },
            has_tank: false,
            propane_sprites: None,
        };
        let propane = BarbecueSave {
            fire: FireplaceSave { fuel_minutes: 0, minutes_since_extinguished: -1, ..charcoal.fire },
            propane_sprites: Some((38, 46)),
            ..charcoal
        };
        let blob = terrain_chunk_classified(&squares, &[], &|pos, _| match pos.index {
            0 => charcoal.body(),
            1 => propane.body(),
            _ => ObjectBody::Plain,
        })
        .unwrap();
        assert_eq!(
            map_object_classes(&blob).unwrap(),
            vec![(0, 0, 0, vec![(CLASS_BARBECUE, 35, false), (CLASS_BARBECUE, 46, false), (0, 200, false)])],
        );
        let mut bytes = Vec::new();
        propane.body().write_body(&mut bytes);
        let mut reader = Reader::new(&bytes);
        assert!(!reader.bool().unwrap());
        assert_eq!(reader.i32().unwrap(), 0);
        assert!(!reader.bool().unwrap());
        assert_eq!(reader.f32().unwrap(), 70.0);
        assert_eq!(reader.i32().unwrap(), -1);
        assert!(reader.bool().unwrap());
        assert_eq!(reader.i32().unwrap(), 38);
        assert!(reader.bool().unwrap());
        assert_eq!(reader.i32().unwrap(), 46);
        assert!(reader.rest().is_empty());
        assert_eq!(&charcoal.encode_state_change(10710, 9379, 0, 1)[13..], &[0, 0, 0, 1, 10, 0, 0, 0, 27, 0, 0, 1]);
    }

    #[test]
    fn laundry_objects_preserve_the_next_object_in_the_chunk() {
        use crate::item::ItemContainerData;
        use crate::map_object::{LaundryKind, LaundrySave};

        let sprites = [1, 2, 3, 4, 5, 6, 7, 8];
        let squares = [TerrainSquare {
            x: 0,
            y: 0,
            z: 0,
            sprites: &sprites,
        }];
        let containers = [
            ItemContainerData::new("clothingwasher", 20),
            ItemContainerData::new("clothingdryer", 20),
        ];
        let blob = terrain_chunk_classified(&squares, &[], &|_, sprite| {
            let state = LaundrySave::default();
            let (kind, containers, plumbed) = match sprite {
                1 => (LaundryKind::Dryer, &containers[1..], false),
                2 => (LaundryKind::Washer, &containers[..1], true),
                3 => (LaundryKind::Combination, &containers[..1], false),
                4 => (LaundryKind::Stacked, &containers[..], false),
                5 => return state.moved_body(LaundryKind::Dryer, containers[1].clone(), None),
                6 => {
                    return state.moved_body(
                        LaundryKind::Washer,
                        containers[0].clone(),
                        Some(false),
                    )
                }
                7 => {
                    return state.moved_body(
                        LaundryKind::Combination,
                        containers[0].clone(),
                        Some(true),
                    )
                }
                _ => return ObjectBody::Plain,
            };
            state.body(kind, containers, plumbed)
        })
        .unwrap();
        assert_eq!(
            map_object_classes(&blob).unwrap(),
            vec![(
                0,
                0,
                0,
                vec![
                    (13, 1, false),
                    (14, 2, false),
                    (34, 3, false),
                    (35, 4, false),
                    (13, 5, false),
                    (14, 6, false),
                    (34, 7, false),
                    (0, 8, false),
                ],
            )]
        );
    }

    #[test]
    fn terrain_chunk_round_trips_squares_of_every_object_count_and_level() {
        let one = [0x1_f016];
        let two = [0x1_f010, 0x2_2405];
        let three = [1, 2, 3];
        let five = [10, 11, 12, 13, 14];
        let squares = [
            // Written out of order: columns and levels are sorted by the builder.
            TerrainSquare {
                x: 7,
                y: 7,
                z: 0,
                sprites: &three,
            },
            TerrainSquare {
                x: 0,
                y: 0,
                z: 1,
                sprites: &one,
            },
            TerrainSquare {
                x: 0,
                y: 0,
                z: 0,
                sprites: &five,
            },
            TerrainSquare {
                x: 3,
                y: 4,
                z: -1,
                sprites: &two,
            },
            TerrainSquare {
                x: 3,
                y: 4,
                z: 0,
                sprites: &two,
            },
            TerrainSquare {
                x: 5,
                y: 5,
                z: 2,
                sprites: &[],
            },
        ];
        let blob = terrain_chunk(&squares).expect("both corners exist");
        check_header(&blob);
        let (max, min, read) = read_squares(&blob);
        // The empty square at level 2 is not written, so it does not raise the range.
        assert_eq!((max, min), (1, -1));
        assert_eq!(
            read,
            [
                (0, 0, 0, five.to_vec()),
                (0, 0, 1, one.to_vec()),
                (3, 4, -1, two.to_vec()),
                (3, 4, 0, two.to_vec()),
                (7, 7, 0, three.to_vec()),
            ]
        );
        // Column (0,0) comes first and holds levels 0 and 1: bits 32 and 33. The
        // basement level -1 of column (3,4) was read back above, which needs bit 31.
        assert_eq!(blob[36..44], 0x3_0000_0000_i64.to_be_bytes());
    }

    #[test]
    fn terrain_chunk_needs_one_of_the_two_corner_squares_the_client_checks() {
        let floor = [1];
        let at = |x, y, z| TerrainSquare {
            x,
            y,
            z,
            sprites: &floor,
        };
        assert!(terrain_chunk(&[]).is_none());
        assert!(
            terrain_chunk(&[at(3, 3, 0), at(0, 0, 1)]).is_none(),
            "a corner above ground is not enough"
        );
        assert!(terrain_chunk(&[at(7, 7, 0)]).is_some());
        assert!(terrain_chunk(&[at(0, 0, 0)]).is_some());
    }

    #[test]
    fn a_world_item_is_an_object_after_the_map_objects_with_flag_4() {
        use crate::world_item::WorldItemObject;
        let item = WorldItemObject::dropped(
            crate::item::ItemRecord::fresh(7, 0x0a0b_0c0d),
            (0.5, 0.25, 0.0),
        );
        let sprites = [0x1_f465, 0x1_f466];
        let squares = [TerrainSquare {
            x: 0,
            y: 0,
            z: 0,
            sprites: &sprites,
        }];
        let items = [(0u8, 0u8, 0i32, &[item.clone()][..])];
        let blob = terrain_chunk_with_items(&squares, &items).unwrap();
        check_header(&blob);
        let payload = item.payload();
        let at = blob
            .windows(payload.len())
            .position(|window| window == payload)
            .expect("the item payload is in the blob");
        // Two sprites then the item: three objects (header bit 4), and the item
        // entry is `flagsObj = 4` then the payload, after both sprite entries.
        assert_eq!(blob[at - 1], 4);
        let sprite_entry = 1 + 1 + 1 + 4 + 1; // flags, serialise, class, sprite, bits
        assert_eq!(
            blob[at - 1 - 2 * sprite_entry - 1],
            0x11 | 4,
            "header: 3 objects"
        );
        let decoration = TerrainDecoration {
            position: (0, 0, 0), attachments: vec![], overlays: vec![],
            items_before: vec![(1, 1)], paint: vec![], wall_marks: vec![], preserve_erosion: false,
        };
        let moved = terrain_chunk_with_decorations(
            &squares, &items, &[], &[], &[], &[decoration], &|_, _| ObjectBody::Plain,
        ).unwrap();
        assert_eq!(moved.len(), blob.len());
        let start = at - sprite_entry;
        assert_eq!(moved[start - 1], 4);
        assert_eq!(&moved[start..start + payload.len()], payload.as_slice());
        assert_eq!(&moved[start + payload.len()..at + payload.len()], &blob[start - 1..at - 1]);
        // Without the item the same square has two objects.
        let plain = terrain_chunk(&squares).unwrap();
        assert_eq!(plain.len() + 1 + payload.len(), blob.len());
    }

    #[test]
    fn terrain_chunk_with_one_floor_per_column_equals_the_flat_chunk() {
        let floor = [GROUND_SPRITE];
        let squares: Vec<TerrainSquare> = (0..8)
            .flat_map(|x| (0..8).map(move |y| (x, y)))
            .map(|(x, y)| TerrainSquare {
                x,
                y,
                z: 0,
                sprites: &floor,
            })
            .collect();
        assert_eq!(terrain_chunk(&squares).unwrap(), flat_chunk(GROUND_SPRITE));
    }

    fn classify_test(_pos: ObjectPos, sprite: i32) -> ObjectBody {
        use crate::map_object::{DoorBody, WindowBody};
        match sprite {
            // A north door whose open form is the tile two on.
            100 => ObjectBody::Door(DoorBody::new(true, 500, 100, 102)),
            // A west door.
            200 => ObjectBody::Door(DoorBody::new(false, 500, 200, 202)),
            300 => ObjectBody::Window(WindowBody {
                open: false,
                north: true,
                health: 75,
                locked: false,
                perma_locked: false,
                destroyed: false,
                glass_removed: false,
                open_sprite: Some(300),
                closed_sprite: Some(300),
                smashed_sprite: None,
                glass_removed_sprite: Some(301),
                max_health: 75,
            }),
            _ => ObjectBody::Plain,
        }
    }

    #[test]
    fn a_door_and_a_window_are_written_with_their_class_and_body_among_plain_objects() {
        // A floor, a door, a window and a wall on one square; a lone door on another.
        let mixed = [1, 100, 300, 2];
        let lone = [200];
        let squares = [
            TerrainSquare {
                x: 0,
                y: 0,
                z: 0,
                sprites: &mixed,
            },
            TerrainSquare {
                x: 7,
                y: 7,
                z: 0,
                sprites: &lone,
            },
        ];
        let blob = terrain_chunk_classified(&squares, &[], &classify_test).unwrap();
        check_header(&blob);
        let (_, _, read) = read_classed(&blob);
        let first = &read.iter().find(|s| (s.0, s.1) == (0, 0)).unwrap().3;
        let classes: Vec<(u8, i32)> = first.iter().map(|(c, s, _)| (*c, *s)).collect();
        // Sprite order is kept; only the class byte changed.
        assert_eq!(classes, [(0, 1), (17, 100), (26, 300), (0, 2)]);
        assert_eq!(first[1].2.len(), crate::map_object::DoorBody::LEN);
        assert_eq!(first[1].2[2], 1, "doorN is north");
        assert_eq!(first[0].2.len() + first[3].2.len(), 0);
        let last = &read.iter().find(|s| (s.0, s.1) == (7, 7)).unwrap().3;
        assert_eq!(last[0].0, 17);
        assert_eq!(last[0].2[2], 0, "doorW is not north");
        // The same chunk with no classifier is every object class 0, and is the same
        // length less the bodies.
        let plain = terrain_chunk_with_items(&squares, &[]).unwrap();
        let bodies: usize = read
            .iter()
            .flat_map(|s| s.3.iter())
            .map(|(_, _, body)| body.len())
            .sum();
        assert_eq!(blob.len(), plain.len() + bodies);
        assert!(read_squares(&plain).2.iter().all(|s| !s.3.is_empty()));
    }

    #[test]
    fn a_door_sprite_does_not_change_the_object_count_or_the_square_header() {
        let doors = [100, 200];
        let squares = [TerrainSquare {
            x: 0,
            y: 0,
            z: 0,
            sprites: &doors,
        }];
        let with = terrain_chunk_classified(&squares, &[], &classify_test).unwrap();
        let without = terrain_chunk_with_items(&squares, &[]).unwrap();
        // The square header (two objects: bit 2) is the same; the objects differ only
        // in class byte and body.
        let at = 36 + 8 + 1;
        assert_eq!(with[at], without[at]);
        assert_eq!(with[at], 0x11 | 2);
    }

    fn hex(value: &str) -> Vec<u8> {
        (0..value.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
            .collect()
    }
}
