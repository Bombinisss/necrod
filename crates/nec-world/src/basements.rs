//! Stock PZBY basement and ground-level entrance templates.
use crate::{reader::Reader, CellHeader, Error, MapSquare, Result, Room, TileTable};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

type At = (i32, i32, i32);
type Rect = (i32, i32, i32, i32);
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Placement {
    pub at: At,
    pub size: (i32, i32),
    pub name: String,
}

struct Definition {
    name: String,
    size: (i32, i32),
    stair: (i32, i32),
    north: bool,
    levels: i32,
    rooms: Vec<Room>,
    squares: Vec<(At, Patch)>,
}

#[derive(Default, Clone)]
pub(crate) struct Patch {
    keep: i32,
    tiles: Vec<i32>,
    stair_opening: bool,
}

fn bounded(r: &mut Reader<'_>, max: i32) -> Result<i32> {
    let v = r.i32()?;
    if v < 0 || v > max {
        return Err(Error::Invalid("basement dimension"));
    }
    Ok(v)
}

fn plane(
    r: &mut Reader<'_>,
    size: usize,
    mut set: impl FnMut(usize, &mut Reader<'_>, usize) -> Result<()>,
) -> Result<()> {
    let mut i = 0;
    while i < size {
        let n = r.i32()?;
        match n {
            -1 => i += bounded(r, 1 << 20)?.max(1) as usize,
            0 | 1 => i += 1,
            2..=65536 => {
                set(i, r, (n - 1) as usize)?;
                i += 1;
            }
            _ => return Err(Error::Invalid("basement square")),
        }
    }
    Ok(())
}

impl Definition {
    fn parse(name: &str, line: &str, data: &[u8], tiles: &TileTable) -> Result<Self> {
        let mut r = Reader::new(data);
        if r.bytes(4)? != b"PZBY" {
            return Err(Error::BadMagic);
        }
        let _version = r.i32()?;
        let mut ids = Vec::new();
        for _ in 0..r.count("template sprites")? {
            ids.push(tiles.sprite_id(&r.line()?));
        }
        let width = bounded(&mut r, 64)?;
        let height = bounded(&mut r, 64)?;
        let levels = bounded(&mut r, 32)?;
        let mut rooms = Vec::new();
        for _ in 0..r.count("template rooms")? {
            let name = r.line()?;
            let level = bounded(&mut r, 31)?;
            let mut rectangles = Vec::new();
            for _ in 0..r.count("room rectangles")? {
                rectangles.push((
                    bounded(&mut r, 512)?,
                    bounded(&mut r, 512)?,
                    bounded(&mut r, 512)?,
                    bounded(&mut r, 512)?,
                ));
            }
            rooms.push(Room {
                name,
                level,
                rectangles,
            });
            let n = r.count("room objects")?;
            r.skip(n * 12)?;
        }
        let mut bounds = (i32::MAX, i32::MAX, 0, 0);
        let buildings = r.count("basement buildings")?;
        for _ in 0..buildings {
            for _ in 0..r.count("building rooms")? {
                let room = rooms
                    .get(r.i32()? as usize)
                    .ok_or(Error::Invalid("building room"))?;
                for &(x, y, w, h) in &room.rectangles {
                    bounds = (
                        bounds.0.min(x),
                        bounds.1.min(y),
                        bounds.2.max(x + w),
                        bounds.3.max(y + h),
                    );
                }
            }
        }
        let size = if name.starts_with("ba_") {
            (number(line, "width")?, number(line, "height")?)
        } else {
            if buildings != 1 || bounds.0 >= bounds.2 || bounds.1 >= bounds.3 {
                return Err(Error::Invalid("basement footprint"));
            }
            (bounds.2 - bounds.0, bounds.3 - bounds.1)
        };
        if buildings == 0 {
            rooms.clear();
        }
        let mut squares = Vec::new();
        for cy in 0..height {
            for cx in 0..width {
                let offset = r.i32()? as usize;
                r.skip(4)?;
                let mut stream = Reader::at(data, offset);
                let mut flags = vec![0; 64 * levels as usize];
                plane(&mut stream, flags.len(), |i, r, _| {
                    flags[i] = r.i32()?;
                    Ok(())
                })?;
                plane(&mut stream, flags.len(), |i, r, n| {
                    let mut sprites = Vec::new();
                    for _ in 0..n {
                        if let Some(id) = ids
                            .get(r.i32()? as usize)
                            .ok_or(Error::Invalid("basement tile index"))?
                        {
                            sprites.push(*id);
                        }
                    }
                    let (x, y, z) = (
                        cx * 8 + (i / 8 % 8) as i32,
                        cy * 8 + (i % 8) as i32,
                        (i / 64) as i32,
                    );
                    squares.push((
                        (x, y, z),
                        Patch {
                            keep: flags[i],
                            tiles: sprites,
                            stair_opening: false,
                        },
                    ));
                    Ok(())
                })?;
            }
        }
        Ok(Self {
            name: name.into(),
            size,
            stair: (number(line, "stairx")?, number(line, "stairy")?),
            north: field(line, "stairDir") == Some("N"),
            levels,
            rooms,
            squares,
        })
    }
}

// Read only literal keys in the installed map records, without executing Lua.
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split([',', '{', '}']).find_map(|s| {
        let (k, v) = s.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"'))
    })
}
fn number(line: &str, key: &str) -> Result<i32> {
    field(line, key)
        .and_then(|v| v.parse::<i32>().ok())
        .filter(|v| v.unsigned_abs() <= 100000)
        .ok_or(Error::Invalid("basement field"))
}

struct Random(u64);
impl Random {
    fn new(seed: &str) -> Self {
        let hash = seed
            .encode_utf16()
            .fold(0_i32, |h, c| h.wrapping_mul(31).wrapping_add(c as i32));
        Self((hash as u64) ^ 0x5deece66d)
    }
    fn pick(&mut self, n: usize) -> usize {
        loop {
            self.0 = self.0.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1 << 48) - 1);
            let bits = self.0 >> 17;
            if n.is_power_of_two() {
                return ((bits * n as u64) >> 31) as usize;
            }
            let v = bits % n as u64;
            if bits - v + n as u64 <= 1 << 31 {
                return v as usize;
            }
        }
    }
}

pub struct Library(Vec<Definition>);
impl Library {
    pub fn load(media: &Path, map: &Path, tiles: &TileTable) -> Result<Self> {
        let mut defs = Vec::new();
        for line in fs::read_to_string(map.join("basements.lua"))?.lines() {
            let line = line.split("--").next().unwrap().trim();
            if !line.contains("stairDir") {
                continue;
            }
            let name = line.split('=').next().unwrap().trim();
            if !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                return Err(Error::Invalid("basement name"));
            }
            let dir = if name.starts_with("ba_") {
                "basement_access"
            } else {
                "binmap"
            };
            let path = media.join(dir).join(format!("{name}.pzby"));
            if path.is_file() {
                defs.push(Definition::parse(name, line, &fs::read(path)?, tiles)?);
            }
        }
        Ok(Self(defs))
    }

    pub fn select(&self, map: &Path, seed: &str) -> Result<Vec<Placement>> {
        let mut rng = Random::new(seed);
        let mut result = Vec::new();
        let mut occupied: Vec<Rect> = Vec::new();
        let objects = fs::read_to_string(map.join("objects.lua"))?;
        for block in objects.split("type = \"Basement\",").skip(1) {
            let s = block.split('}').next().unwrap();
            let (x, y, z) = (number(s, "x")?, number(s, "y")?, number(s, "z")?);
            if !map
                .join(format!("{}_{}.lotheader", x / 256, y / 256))
                .exists()
            {
                continue;
            }
            let (w, h) = (number(s, "width")?, number(s, "height")?);
            let north = field(s, "StairDirection").is_none_or(|d| d == "N");
            let (tx, ty) = (
                x + number(s, "StairX").unwrap_or(0),
                y + number(s, "StairY").unwrap_or(0),
            );
            let mut choices = Vec::new();
            for d in &self.0 {
                if d.north != north || d.name.starts_with("ba_") {
                    continue;
                }
                let (u, v) = (tx - d.stair.0, ty - d.stair.1);
                let (right, bottom) = (u + d.size.0, v + d.size.1);
                if w > 1 && h > 1 && (u < x || v < y || right > x + w || bottom > y + h) {
                    continue;
                }
                if occupied
                    .iter()
                    .any(|&(a, b, c, e)| u < c && v < e && right > a && bottom > b)
                {
                    continue;
                }
                choices.push((d, (u, v, right, bottom)));
            }
            if choices.is_empty() {
                continue;
            }
            let (d, rect) = choices[rng.pick(choices.len())];
            occupied.push(rect);
            result.push(Placement {
                at: (rect.0, rect.1, z - d.levels),
                size: d.size,
                name: d.name.clone(),
            });
            if let Some(access) =
                field(s, "Access").and_then(|a| self.0.iter().find(|d| d.name == a))
            {
                result.push(Placement {
                    at: (tx - access.stair.0, ty - access.stair.1, z),
                    size: access.size,
                    name: access.name.clone(),
                });
            }
        }
        Ok(result)
    }
}

type Local = (u8, u8, i32);
type ChunkPatches = BTreeMap<Local, Patch>;
#[derive(Default)]
pub(crate) struct Layout {
    chunks: HashMap<(i32, i32), ChunkPatches>,
    pub(crate) crossing: HashMap<(i32, i32), Vec<crate::map::CrossingRoom>>,
    pub(crate) buildings: HashMap<(i32, i32), Vec<Vec<Room>>>,
}

impl Library {
    pub(crate) fn layout(&self, placements: &[Placement], tiles: &TileTable) -> Result<Layout> {
        let mut out = Layout::default();
        for p in placements {
            let d = self
                .0
                .iter()
                .find(|d| d.name == p.name && d.size == p.size)
                .ok_or(Error::Invalid("saved basement template"))?;
            let (x, y, z) = p.at;
            if x.unsigned_abs() > 100000 || y.unsigned_abs() > 100000 || !(-32..32).contains(&z) {
                return Err(Error::Invalid("saved basement position"));
            }
            for &((dx, dy, dz), ref patch) in &d.squares {
                let (a, b, l) = (x + dx, y + dy, z + dz);
                let dest = out
                    .chunks
                    .entry((a.div_euclid(8), b.div_euclid(8)))
                    .or_default();
                let key = (a.rem_euclid(8) as u8, b.rem_euclid(8) as u8, l);
                let old = dest.entry(key).or_default();
                let opening = old.stair_opening;
                *old = patch.clone();
                old.stair_opening = opening;
                if dz + 1 == d.levels && patch.tiles.iter().any(|&id| tiles.is_stair(id)) {
                    let above = dest.entry((key.0, key.1, l + 1)).or_default();
                    if above.tiles.is_empty() {
                        above.keep = 7;
                    }
                    above.stair_opening = true;
                }
            }
            if d.rooms.is_empty() {
                continue;
            }
            let key = (x.div_euclid(256), y.div_euclid(256));
            let rooms = d
                .rooms
                .iter()
                .map(|r| Room {
                    level: z + r.level,
                    name: r.name.clone(),
                    rectangles: r
                        .rectangles
                        .iter()
                        .map(|&(dx, dy, w, h)| {
                            (x.rem_euclid(256) + dx, y.rem_euclid(256) + dy, w, h)
                        })
                        .collect(),
                })
                .collect();
            out.buildings.entry(key).or_default().push(rooms);
        }
        Ok(out)
    }
}

impl Layout {
    pub(crate) fn extend_header(&self, key: (i32, i32), header: &mut CellHeader) {
        let Some(groups) = self.buildings.get(&key) else {
            return;
        };
        for group in groups {
            let start = header.rooms.len();
            header.rooms.extend(group.iter().cloned());
            header.buildings.push((start..header.rooms.len()).collect());
        }
        header.room_count = header.rooms.len();
        header.building_count = header.buildings.len();
    }
    pub(crate) fn prepare(
        &self,
        key: (i32, i32),
        squares: &mut Vec<MapSquare>,
    ) -> Option<&ChunkPatches> {
        let changes = self.chunks.get(&key)?;
        for &(x, y, z) in changes.keys() {
            if !squares.iter().any(|s| (s.x, s.y, s.z) == (x, y, z)) {
                squares.push(MapSquare {
                    x,
                    y,
                    z,
                    room: -1,
                    tiles: Vec::new(),
                });
            }
        }
        Some(changes)
    }
}
impl Patch {
    pub(crate) fn apply(&self, tiles: &TileTable, ids: &mut Vec<i32>) {
        ids.retain(|&id| {
            let flag = if tiles.is_floor(id) {
                1
            } else if tiles.basement_wall(id) {
                2
            } else {
                4
            };
            self.keep & flag != 0
        });
        ids.extend_from_slice(&self.tiles);
        if self.stair_opening {
            if let Some(i) = ids.iter().position(|&id| tiles.is_floor(id)) {
                ids.remove(i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_placements_match_dedicated_save() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = media.join("maps/Muldraugh, KY");
        let tiles = TileTable::load_dir(&media.join("tile_definitions")).unwrap();
        let library = Library::load(&media, &map, &tiles).unwrap();
        let selected = library.select(&map, "evhTnMzYvFoUKCDl").unwrap();
        assert_eq!(selected.len(), 785);
        let mut hash = 0_u64;
        for p in &selected {
            let (x, y, z) = p.at;
            let (w, h) = p.size;
            for v in [x, y, z, w, h]
                .into_iter()
                .flat_map(i32::to_be_bytes)
                .chain(p.name.bytes())
            {
                hash = hash.wrapping_mul(31).wrapping_add(v as u64);
            }
        }
        assert_eq!(hash, 14679535729608388925);
        // Hash the ordered names, levels and world-space rectangles from
        // map_basements.bin independently of the placement table.
        let mut room_hash = 0_u64;
        let mut count = 0;
        for p in &selected {
            let d = library.0.iter().find(|d| d.name == p.name).unwrap();
            for r in &d.rooms {
                count += 1;
                let fields = [p.at.2 + r.level, r.rectangles.len() as i32]
                    .into_iter()
                    .chain(
                        r.rectangles
                            .iter()
                            .flat_map(|&(x, y, w, h)| [x + p.at.0, y + p.at.1, w, h]),
                    );
                for v in r.name.bytes().chain(fields.flat_map(i32::to_be_bytes)) {
                    room_hash = room_hash.wrapping_mul(31).wrapping_add(v as u64);
                }
            }
        }
        assert_eq!((count, room_hash), (856, 11855234769465090739));

        assert_ne!(selected, library.select(&map, "another seed").unwrap());
    }

    #[test]
    fn generated_stairs_connect_rooms_across_chunks_without_losing_authored_flight() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = media.join("maps/Muldraugh, KY");
        let world = crate::WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let library = Library::load(&media, &map, world.tiles()).unwrap();
        let selected = library.select(&map, "evhTnMzYvFoUKCDl").unwrap();
        let at = |x, y, z| world.square(x, y, z);
        let authored = at(7255, 8171, -1).unwrap();
        assert!(at(10751, 10214, -1).is_none());
        world.install_basements(&library, &selected).unwrap();
        assert_eq!(at(7255, 8171, -1).unwrap(), authored);
        let store = at(10751, 10214, -1).unwrap();
        assert_eq!(store.room.as_deref(), Some("storage"));
        assert_eq!(at(10748, 10210, 0).unwrap().room.as_deref(), Some("hall"));
        let room = world.room_id_at(10748, 10211, -1).unwrap();
        assert_eq!(world.room_id_at(10753, 10215, -1), Some(room));
        assert!(world.building_id_at(10751, 10214, -1).is_some());
        for y in 10211..=10213 {
            let low = at(10748, y, -1).unwrap();
            assert!(low.sprites.iter().any(|&id| world.tiles().is_stair(id)));
            assert!(!world.tiles().has_floor(&at(10748, y, 0).unwrap().sprites));
        }
        assert!(world
            .tiles()
            .has_floor(&at(10748, 10210, 0).unwrap().sprites));
        assert!(world
            .tiles()
            .has_floor(&at(10748, 10214, -1).unwrap().sprites));
    }
}
