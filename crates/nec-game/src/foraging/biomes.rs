//! Search Mode regions generated from the map's authored biome rasters.

use crate::loot::Rng;
use crate::lua_table::{table_after, Value};
use clipper2_rust::{area, point_in_polygon, Point64, PointInPolygonResult, Rect64, RectClip64};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) mod streets;
use streets::SCALE;

const CELL: i32 = 256;
const CHUNK: i32 = 8;
const SIDE: usize = (CELL / CHUNK) as usize;
const CHUNKS: usize = SIDE * SIDE;

#[derive(Clone, Debug)]
pub struct BiomeZone {
    pub name: Arc<str>,
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
    outline: Option<Arc<Vec<Point64>>>,
}

impl BiomeZone {
    pub(crate) fn is_polyline(&self) -> bool {
        self.outline.is_some()
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        let dx = i64::from(x) - i64::from(self.x);
        let dy = i64::from(y) - i64::from(self.y);
        (0..i64::from(self.width)).contains(&dx)
            && (0..i64::from(self.height)).contains(&dy)
            && self.outline.as_ref().is_none_or(|outline| {
                Self::inside(
                    (
                        i64::from(x) * SCALE + SCALE / 2,
                        i64::from(y) * SCALE + SCALE / 2,
                    ),
                    outline,
                )
            })
    }

    fn inside(point: (i64, i64), outline: &Vec<Point64>) -> bool {
        point_in_polygon(Point64::new(point.0, point.1), outline) == PointInPolygonResult::IsInside
    }

    pub fn area(&self) -> f64 {
        self.outline.as_ref().map_or_else(
            || f64::from(self.width) * f64::from(self.height),
            |outline| area(outline).abs() / (SCALE * SCALE) as f64,
        )
    }

    pub fn near(&self, x: f32, y: f32, margin: i32) -> bool {
        let left = i64::from((x - margin as f32) as i32);
        let top = i64::from((y - margin as f32) as i32);
        let right = left + i64::from(margin) * 2;
        let bottom = top + i64::from(margin) * 2;
        if right <= i64::from(self.x)
            || left >= i64::from(self.x) + i64::from(self.width)
            || bottom <= i64::from(self.y)
            || top >= i64::from(self.y) + i64::from(self.height)
        {
            return false;
        }
        self.outline.as_ref().is_none_or(|outline| {
            let rect = Rect64::new(left * SCALE, top * SCALE, right * SCALE, bottom * SCALE);
            !RectClip64::new(rect)
                .execute(&vec![outline.as_ref().clone()])
                .is_empty()
        })
    }

    pub fn random_tile(&self, rng: &mut Rng) -> Option<(i32, i32)> {
        if let Some(outline) = &self.outline {
            let width = u32::from(self.width) * SCALE as u32;
            let height = u32::from(self.height) * SCALE as u32;
            for _ in 0..512 {
                let x = i64::from(self.x) * SCALE + i64::from(rng.below(width));
                let y = i64::from(self.y) * SCALE + i64::from(rng.below(height));
                let tile = (x.div_euclid(SCALE) as i32, y.div_euclid(SCALE) as i32);
                if Self::inside((x, y), outline) && self.contains(tile.0, tile.1) {
                    return Some(tile);
                }
            }
            None
        } else {
            Some((
                self.x + rng.below(u32::from(self.width)) as i32,
                self.y + rng.below(u32::from(self.height)) as i32,
            ))
        }
    }
}

#[derive(Default)]
pub struct BiomeZones {
    directories: Vec<PathBuf>,
    names: HashMap<u8, Arc<str>>,
    cells: HashMap<(i32, i32), Vec<BiomeZone>>,
    streets: HashMap<(i32, i32), Vec<BiomeZone>>,
}

impl BiomeZones {
    pub fn load(media: &Path, map_list: &str) -> io::Result<Self> {
        let map_directories: Vec<_> = map_list
            .split(';')
            .map(str::trim)
            .filter(|map| !map.is_empty())
            .map(|map| media.join("maps").join(map))
            .collect();
        let streets = streets::load(&map_directories)?;
        let config = match fs::read_to_string(media.join("lua/server/metazones/BiomeMapConfig.lua"))
        {
            Ok(config) => config,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    streets,
                    ..Self::default()
                })
            }
            Err(error) => return Err(error),
        };
        let table = table_after(&config, "biome_map_config =")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing biome map table"))?;
        let names = table
            .array
            .into_iter()
            .filter_map(|row| {
                let Value::Table(row) = row else { return None };
                let pixel = row.number("pixel")?;
                let index = pixel as u8;
                (pixel == f64::from(index)).then_some((index, Arc::from(row.string("zone")?)))
            })
            .collect();
        let directories = map_directories
            .into_iter()
            .map(|map| map.join("maps"))
            .collect();
        Ok(Self {
            directories,
            names,
            cells: HashMap::new(),
            streets,
        })
    }

    /// IsoMetaChunk tests the union of registered biome types. Raster
    /// rectangles cover whole chunks, so a single lookup returns all bands.
    pub fn animal_path_allowed(&mut self, x: i32, y: i32) -> io::Result<bool> {
        let mut forage = false;
        let cell = self.ensure_cell(x, y)?;
        for zone in self.cells[&cell].iter().filter(|z| z.contains(x, y)) {
            match zone.name.as_ref() {
                "TrailerPark" | "TownZone" | "Vegitation" | "Water" => return Ok(false),
                name => forage |= self.names.values().any(|entry| entry.as_ref() == name),
            }
        }
        Ok(forage)
    }

    fn ensure_cell(&mut self, x: i32, y: i32) -> io::Result<(i32, i32)> {
        let cell = (x.div_euclid(CELL), y.div_euclid(CELL));
        if let std::collections::hash_map::Entry::Vacant(entry) = self.cells.entry(cell) {
            let pixels = read_cell(&self.directories, cell)?;
            entry.insert(build_cell(cell, pixels.as_deref(), &self.names));
        }
        Ok(cell)
    }

    /// Registration order is significant. Stock Search Mode uses the last matching
    /// region with a forage definition. Traps can use the full set of overlaps.
    pub fn at(&mut self, x: i32, y: i32) -> io::Result<impl Iterator<Item = &BiomeZone>> {
        let cell = self.ensure_cell(x, y)?;
        let zones = &self.cells[&cell];
        Ok(self
            .streets
            .get(&cell)
            .into_iter()
            .flatten()
            .chain(zones.iter())
            .filter(move |zone| zone.contains(x, y)))
    }
}

fn read_cell(directories: &[PathBuf], cell: (i32, i32)) -> io::Result<Option<Vec<u8>>> {
    read_band(directories, cell, 1)
}

pub(crate) fn read_band(directories: &[PathBuf], cell: (i32, i32), band: usize) -> io::Result<Option<Vec<u8>>> {
    let filename = format!("biomemap_{}_{}.png", cell.0, cell.1);
    for directory in directories {
        let path = directory.join(&filename);
        match File::open(&path) {
            Ok(file) => {
                return read_zone_band(file, band).map(Some).map_err(|error| {
                    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

fn read_zone_band(file: File, band: usize) -> io::Result<Vec<u8>> {
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(io::Error::other)?;
    let edge = CELL as u32;
    if reader.info().size() != (edge, edge) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid biome raster dimensions",
        ));
    }
    let mut pixels = vec![
        0;
        reader.output_buffer_size().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid biome raster buffer size",
            )
        })?
    ];
    let info = reader.next_frame(&mut pixels).map_err(io::Error::other)?;
    let channels = info.color_type.samples();
    // Stock reads red for biomes, green for foraging zones. Indexed PNG values
    // are palette entries, so the palette must be expanded before sampling.
    let zone_channel = if channels >= 3 { band } else { 0 };
    Ok(pixels[..info.buffer_size()]
        .chunks_exact(channels)
        .map(|pixel| pixel[zone_channel])
        .collect())
}

fn build_cell(
    cell: (i32, i32),
    band: Option<&[u8]>,
    names: &HashMap<u8, Arc<str>>,
) -> Vec<BiomeZone> {
    let mut zones = Vec::new();
    if names.is_empty() {
        return zones;
    }
    let mut by_sample = HashMap::<u8, [bool; CHUNKS]>::new();
    let mut samples = Vec::new();
    let edge = CELL as usize;
    let chunk = CHUNK as usize;
    for x in 0..SIDE {
        for y in 0..SIDE {
            let mut chunk_values = [false; 256];
            if let Some(band) = band {
                for row in y * chunk..(y + 1) * chunk {
                    let start = row * edge + x * chunk;
                    for &value in &band[start..start + chunk] {
                        chunk_values[value as usize] = true;
                    }
                }
            } else {
                chunk_values[255] = true;
            }
            for (value, present) in chunk_values.into_iter().enumerate() {
                if present {
                    let value = value as u8;
                    by_sample.entry(value).or_insert_with(|| {
                        samples.push(value);
                        [false; CHUNKS]
                    })[y * SIDE + x] = true;
                }
            }
        }
    }
    // The stock Integer-keyed HashMap iterates by bucket, with a 0.75 load factor.
    // This order matters when two biome types occur in the same eight-square chunk.
    let mut buckets = 16;
    while samples.len() > buckets * 3 / 4 {
        buckets *= 2;
    }
    samples.sort_by_key(|value| usize::from(*value) % buckets);
    let mut covered = HashMap::<&str, [bool; CHUNKS]>::new();
    for sample in samples {
        let Some(name) = names.get(&sample) else {
            continue;
        };
        let Some(mask) = by_sample.get_mut(&sample) else {
            continue;
        };
        let filled = covered.entry(name).or_insert([false; CHUNKS]);
        while let Some(first) = mask.iter().position(|&present| present) {
            let x = first % SIDE;
            let y = first / SIDE;
            let end_x = (x..SIDE).find(|&col| !mask[y * SIDE + col]).unwrap_or(SIDE);
            let end_y = (y + 1..SIDE)
                .find(|&row| mask[row * SIDE + x..row * SIDE + end_x].contains(&false))
                .unwrap_or(SIDE);
            zones.push(BiomeZone {
                name: name.clone(),
                x: cell.0 * CELL + x as i32 * CHUNK,
                y: cell.1 * CELL + y as i32 * CHUNK,
                width: ((end_x - x) as i32 * CHUNK) as u16,
                height: ((end_y - y) as i32 * CHUNK) as u16,
                outline: None,
            });
            for row in y..end_y {
                filled[row * SIDE + x..row * SIDE + end_x].fill(true);
            }
            for (available, &used) in mask.iter_mut().zip(filled.iter()) {
                *available &= !used;
            }
        }
    }
    zones
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_town_zone_matches_live_search_mode_bounds() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut biomes = BiomeZones::load(&assets, "Rosewood, KY;Muldraugh, KY").unwrap();
        let zones = biomes.at(10655, 10266).unwrap().collect::<Vec<_>>();
        let town = zones.iter().find(|zone| &*zone.name == "TownZone").unwrap();
        assert_eq!(
            (town.x, town.y, town.width, town.height),
            (10600, 10240, 152, 248)
        );
        assert_eq!(town.area(), 37696.0);
        assert!(!town.contains(10752, 10240));
    }

    #[test]
    fn foraging_streets_match_the_installed_stock_runtime() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut biomes = BiomeZones::load(&assets, "Muldraugh, KY").unwrap();
        let cases = [
            ((10624, 10320), (10621, 10193, 6, 254), 1524.0),
            ((10632, 10176), (10621, 10157, 24, 39), 228.04),
            ((10737, 10352), (10733, 10094, 8, 512), 4096.0),
        ];
        let mut rng = Rng::new(29);
        for ((x, y), bounds, area) in cases {
            let nav = biomes.at(x, y).unwrap().next().unwrap();
            assert_eq!(nav.name.as_ref(), "Nav");
            assert_eq!((nav.x, nav.y, nav.width, nav.height), bounds);
            assert!((nav.area() - area).abs() < 0.1, "{} vs {area}", nav.area());
            assert!(nav.near(x as f32, y as f32, 25));
            for _ in 0..64 {
                let (x, y) = nav.random_tile(&mut rng).unwrap();
                assert!(nav.contains(x, y));
            }
        }
    }
}
