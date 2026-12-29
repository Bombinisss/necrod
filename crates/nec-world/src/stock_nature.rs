//! Observed native plants, bushes and small ground props on outdoor natural floors.

use std::collections::HashMap;
use std::io;

use crate::tiles::TileTable;

/// New decoration gets durable indices after ordinary map and player objects.
/// Only squares with room below this boundary ever use these reserved indices.
pub(crate) const GENERATED_INDEX: usize = 32_512;
const MAX_PROPS: usize = 32;
const MAX_ATTACHMENTS: usize = 32;

pub(crate) fn is_nature_sheet(sheet: &str) -> bool {
    matches!(
        sheet,
        "vegetation_groundcover_01" | "d_plants_1" | "f_bushes_1" | "d_generic_1"
    )
}

/// One native ErosionData.Square with a spawned NatureBush or NaturePlants.
/// The slot is the export ordinal until the map resolves the live object.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StockPlant {
    pub slot: usize,
    pub fields: [u8; 3],
    pub species: u8,
    pub season: u8,
    pub bloom: bool,
    pub stage: Option<u8>,
    pub maximum: Option<u8>,
    pub spawn: u16,
}

impl StockPlant {
    fn decode(slot: usize, hex: &str, object: &NatureObject, tiles: &TileTable) -> Option<Self> {
        if !matches!(hex.len(), 22 | 24) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        let bytes = (0..hex.len()).step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i+2], 16).ok())
            .collect::<Option<Vec<_>>>()?;
        let [5, noise, soil, magic, 0, category, season, flags, species, tail @ ..] =
            bytes.as_slice() else { return None };
        // Require hasSpawned. Only dispBloom and the stage-one flag may vary.
        if *soil >= 12 || !matches!(*season, 0 | 1 | 2 | 4)
            || flags & !(4 | 8) != 2 || (flags & 4 != 0 && *season != 2)
        {
            return None;
        }
        let (sheet, tile) = tiles.sheet_of(object.sprite)?;
        let bloom = flags & 4 != 0;
        let mut children = Vec::new();
        let (stage, maximum, spawn) = match (*category, sheet, tail) {
            (1, "f_bushes_1", [max, hi, lo]) if *species < 16 && *max <= 1 => {
                let current = flags >> 3;
                let trunk = species % 8 + 8 * current;
                if current > *max || tile != i32::from(trunk) { return None; }
                let leaf = match *season {
                    1 => Some(32 + trunk),
                    2 => Some(64 + species + 32 * current),
                    4 => Some(48 + trunk),
                    _ => None,
                };
                if let Some(id) = leaf {
                    children.push(tiles.sprite_id(&format!("f_bushes_1_{id}"))?);
                    if bloom { children.push(tiles.sprite_id(&format!("f_bushes_1_{}", id + 16))?); }
                }
                (Some(current), Some(*max), [*hi, *lo])
            }
            (2, "d_plants_1", [hi, lo]) if *species < 24 && flags & 8 == 0 => {
                // A dormant plant has no named sprite. Use its summer
                // base as a durable identity for the otherwise blank slot.
                let base = 16 + species + species / 8 * 8;
                let valid = match *season {
                    1 => (0..8).contains(&tile),
                    4 => (8..16).contains(&tile),
                    _ => tile == i32::from(base),
                };
                if !valid { return None; }
                if bloom { children.push(tiles.sprite_id(&format!("d_plants_1_{}", base + 8))?); }
                (None, None, [*hi, *lo])
            }
            _ => return None,
        };
        if children != object.attached { return None; }
        let spawn = i16::from_be_bytes(spawn).try_into().ok()?;
        Some(Self { slot, fields: [*noise, *soil, *magic], species: *species,
            season: *season, bloom, stage, maximum, spawn })
    }
}

pub(crate) struct NatureObject {
    pub(crate) plant: Option<Box<StockPlant>>,
    pub(crate) sprite: i32,
    pub(crate) attached: Vec<i32>,
}

pub(crate) struct NatureSquare {
    pub(crate) floor: i32,
    pub(crate) objects: Vec<NatureObject>,
}

#[derive(Default)]
pub(crate) struct StockNature {
    squares: HashMap<(i32, i32), NatureSquare>,
}

impl StockNature {
    pub(crate) fn parse(
        text: &str,
        worldgen: &[u8],
        map: &str,
        tiles: &TileTable,
    ) -> io::Result<Self> {
        let (version, seed) = worldgen_header(worldgen)
            .ok_or_else(|| invalid("invalid stock map_worldgen.bin"))?;
        let mut lines = text.lines();
        let expected_header = format!("NECROD_STOCK_NATURE_V1\t{version}\t{map}\t{seed}");
        if lines.next() != Some(expected_header.as_str()) {
            return Err(invalid(
                "stock nature header must match game version, map list and stock world seed",
            ));
        }
        let mut squares: HashMap<(i32, i32), NatureSquare> = HashMap::new();
        for (line, row) in lines.enumerate() {
            // Metadata can be appended after an existing fingerprinted V1
            // export. Never let a metadata row create or reorder objects.
            if let Some(record) = row.strip_prefix("@erosion\t") {
                let read = || -> Option<_> {
                    let mut fields = record.split('\t');
                    let x = fields.next()?.parse::<i32>().ok()?;
                    let y = fields.next()?.parse::<i32>().ok()?;
                    let slot = fields.next()?.parse::<usize>().ok()?;
                    let hex = fields.next()?;
                    let objects = &squares.get(&(x, y))?.objects;
                    if fields.next().is_some() || objects.iter().any(|o| o.plant.is_some()) {
                        return None;
                    }
                    Some(((x, y), slot, StockPlant::decode(slot, hex, objects.get(slot)?, tiles)?))
                };
                let (at, slot, plant) = read()
                    .ok_or_else(|| invalid(format!("invalid stock erosion row {}", line + 2)))?;
                squares.get_mut(&at).unwrap().objects[slot].plant = Some(Box::new(plant));
                continue;
            }
            let ((x, y), square) = parse_row(row, tiles)
                .ok_or_else(|| invalid(format!("invalid stock nature row {}", line + 2)))?;
            if squares.insert((x, y), square).is_some() {
                return Err(invalid(format!("duplicate stock nature square ({x}, {y})")));
            }
        }
        if squares.is_empty() {
            return Err(invalid("stock nature export contains no squares"));
        }
        Ok(Self { squares })
    }

    pub(crate) fn len(&self) -> usize {
        self.squares.len()
    }

    pub(crate) fn square(&self, x: i32, y: i32) -> Option<&NatureSquare> {
        self.squares.get(&(x, y))
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn worldgen_header(bytes: &[u8]) -> Option<(&'static str, &str)> {
    let [b'W', b'G', b'E', b'N', 0, 0, 0, version, a, b, ..] = bytes else {
        return None;
    };
    let build = match version {
        251 => "42.22.2",
        253 => "42.23.0",
        _ => return None,
    };
    let len = usize::from(u16::from_be_bytes([*a, *b]));
    if bytes.len() != 10 + len + 16 {
        return None;
    }
    let seed = std::str::from_utf8(&bytes[10..10 + len]).ok()?;
    (!seed.is_empty() && !seed.chars().any(char::is_control)).then_some((build, seed))
}

/// WorldGenParams.save writes min X/Y, then max X/Y after the seed string.
pub fn worldgen_bounds(bytes: &[u8]) -> Option<[i32; 4]> {
    let (_, seed) = worldgen_header(bytes)?;
    let mut bounds = [0; 4];
    for (value, word) in bounds.iter_mut().zip(bytes[10 + seed.len()..].chunks_exact(4)) {
        *value = i32::from_be_bytes(word.try_into().ok()?);
    }
    (bounds[0] <= bounds[2] && bounds[1] <= bounds[3]).then_some(bounds)
}

#[test]
fn worldgen_253_matches_the_dedicated_server_header() {
    // 20261217-215150-stock-4223-inv, map_worldgen.bin
    let mut bytes = b"WGEN\0\0\0\xfd\0\x10bUVTbdHArdvcilcP".to_vec();
    bytes.extend([0xff, 0xff, 0xff, 6, 0xff, 0xff, 0xff, 6, 0, 0, 0, 250, 0, 0, 0, 250]);
    assert_eq!(worldgen_header(&bytes), Some(("42.23.0", "bUVTbdHArdvcilcP")));
    assert_eq!(worldgen_bounds(&bytes), Some([-250, -250, 250, 250]));
    bytes[7] = 254;
    assert_eq!(worldgen_bounds(&bytes), None);
}

#[test]
fn worldgen_bounds_follow_the_utf8_seed() {
    let mut bytes = b"WGEN\0\0\0\xfb\0\x03abc".to_vec();
    for value in [-70_i32, -40, 100, 25] {
        bytes.extend(value.to_be_bytes());
    }
    assert_eq!(worldgen_bounds(&bytes), Some([-70, -40, 100, 25]));
    assert_eq!(worldgen_bounds(&bytes[..bytes.len() - 1]), None);
    bytes[13..17].copy_from_slice(&101_i32.to_be_bytes());
    assert_eq!(worldgen_bounds(&bytes), None);
}

fn parse_row(row: &str, tiles: &TileTable) -> Option<((i32, i32), NatureSquare)> {
    let mut fields = row.split('\t');
    let x = fields.next()?.parse().ok()?;
    let y = fields.next()?.parse().ok()?;
    if fields.next()? != "0" {
        return None;
    }
    let floor = fields.next()?;
    if !floor.starts_with("blends_natural_01_") {
        return None;
    }
    let floor = tiles.sprite_id(floor)?;
    if !tiles.is_floor(floor) {
        return None;
    }
    let sprite_id = |name| {
        let id = tiles.sprite_id(name)?;
        tiles.is_stock_nature(id).then_some(id)
    };
    let objects: Vec<_> = fields
        .take(MAX_PROPS + 1)
        .map(|object| {
            let (base, children) = object
                .split_once(':')
                .map_or((object, None), |(base, children)| (base, Some(children)));
            let sprite = sprite_id(base)?;
            let attached = match children {
                Some(children) => children
                    .split(',')
                    .take(MAX_ATTACHMENTS + 1)
                    .map(sprite_id)
                    .collect::<Option<Vec<_>>>()?,
                None => Vec::new(),
            };
            (attached.len() <= MAX_ATTACHMENTS).then_some(NatureObject { sprite, attached, plant: None })
        })
        .collect::<Option<_>>()?;
    (objects.len() <= MAX_PROPS).then_some(((x, y), NatureSquare { floor, objects }))
}
