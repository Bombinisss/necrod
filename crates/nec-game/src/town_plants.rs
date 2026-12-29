//! WorldGenChunk replaces authored grass and bushes on town and farm biome floors.
mod forest;
mod trees;
mod flowers;
mod permutation;
use crate::lua_table::{table_after, Value};
use nec_world::{ChunkSquare, TileTable};
pub use permutation::PERMUTATION;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
};

type Features = Vec<(f32, Vec<[i32; 5]>)>;

#[derive(Clone)]
struct Biome {
    forest: Option<String>,
    features: Features,
    bushes: Features,
    excluded: HashSet<i32>,
}

#[derive(Default, Clone)]
pub struct TownPlants {
    directories: Vec<PathBuf>,
    pixels: HashMap<u8, usize>,
    // Farm, FarmLand and FarmMixForest share vegetation, but only the last rolls ore.
    deep_ore: HashMap<u8, bool>,
    clay: HashMap<u8, forest::Clay>,
    cells: VecDeque<((i32, i32), Option<Vec<u8>>)>,
    grass: HashSet<i32>,
    overlays: HashMap<i32, u8>,
    fences: HashMap<i32, [bool; 2]>,
    house_walls: HashMap<i32, [bool; 2]>,
    flowers: HashMap<i32, flowers::Source>,
    bushes: HashSet<i32>,
    floors: HashMap<i32, u8>,
    biomes: Vec<Biome>,
    seed: i64,
    factors: (i64, i64),
}

fn feature_path(reference: &str) -> Option<PathBuf> {
    let (kind, key) = reference
        .strip_prefix("worldgen.features.")?
        .split_once('.')?;
    if !matches!(kind, "TREE" | "BUSH" | "PLANT" | "ORE" | "GROUND")
        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    Some(PathBuf::from(format!(
        "features/{}/{key}.lua",
        kind.to_ascii_lowercase()
    )))
}

impl TownPlants {
    pub fn load(media: &Path, maps: &str, tiles: &TileTable, seed: &str) -> io::Result<Self> {
        let mut out = Self::default();
        let root = media.join("lua/server/WorldGen");
        let mut loaded = HashMap::new();
        for biome in [
            "townhouse",
            "farm_forest",
            "farmmix_forest",
            "pr_forest",
            "organic_forest",
            "primary_forest",
            "birch_forest",
            "birchmix_forest",
            "ph_forest",
        ] {
            let path = root.join(format!("biomes/map/{biome}.lua"));
            if !path.try_exists()? {
                continue;
            }
            let invalid = || {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid {biome} plant definition"),
                )
            };
            let script = fs::read_to_string(path)?;
            let table = table_after(&script, &format!("local {biome} =")).ok_or_else(invalid)?;
            let load_features = |kind: &str| -> io::Result<Features> {
                let mut features = Vec::new();
                let plants = table
                    .table("features")
                    .and_then(|f| f.table(kind))
                    .ok_or_else(invalid)?;
                let mut threshold = 0.0;
                for item in &plants.array {
                    let Value::Table(row) = item else {
                        return Err(invalid());
                    };
                    let Some(Value::Reference(name)) = row.get("f") else {
                        return Err(invalid());
                    };
                    let file = feature_path(name).ok_or_else(invalid)?;
                    let file = root.join(file);
                    let choices =
                        table_after(&fs::read_to_string(file)?, "main =").ok_or_else(invalid)?;
                    let mut ids = Vec::new();
                    for value in choices.array {
                        let Value::Str(name) = value else {
                            return Err(invalid());
                        };
                        let mut seasons = [tiles.sprite_id(&name).ok_or_else(invalid)?; 5];
                        if let Some(suffix) = name.strip_prefix("e_newgrass_1_") {
                            // NatureGeneric: three rows per season. Initially stage zero
                            // unless the placed grass has already reached its final stage.
                            let id = suffix.parse::<usize>().map_err(|_| invalid())?;
                            let offset = if id < 8 { id } else { 16 + id % 8 };
                            for (n, sprite) in seasons.iter_mut().enumerate() {
                                *sprite = tiles
                                    .sprite_id(&format!("e_newgrass_1_{}", n * 24 + offset))
                                    .ok_or_else(invalid)?;
                            }
                        }
                        ids.push(seasons);
                    }
                    if ids.is_empty() {
                        return Err(invalid());
                    }
                    threshold += row.number("p").ok_or_else(invalid)? as f32;
                    features.push((threshold, ids));
                }
                Ok(features)
            };
            let features = load_features("PLANT")?;
            let bushes = load_features("BUSH")?;
            let placements = table
                .table("params")
                .and_then(|r| r.table("placements"))
                .and_then(|r| r.table("GENERIC"))
                .ok_or_else(invalid)?;
            let excluded = placements
                .array
                .iter()
                .filter_map(|v| match v {
                    Value::Str(name) => tiles.sprite_id(name.strip_prefix('!')?),
                    _ => None,
                })
                .collect();
            loaded.insert(biome, out.biomes.len());
            out.biomes.push(Biome {
                forest: (biome != "townhouse").then(|| biome.to_owned()),
                features,
                bushes,
                excluded,
            });
        }
        if loaded.is_empty() {
            return Ok(out);
        }
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid biome map");
        let config = fs::read_to_string(media.join("lua/server/metazones/BiomeMapConfig.lua"))?;
        for v in table_after(&config, "biome_map_config =")
            .ok_or_else(invalid)?
            .array
        {
            if let Value::Table(row) = v {
                if let Some(name @ ("clay_shore" | "clay_lake")) = row.string("biome") {
                    let pixel = row.number("pixel").ok_or_else(invalid)? as u8;
                    out.clay
                        .insert(pixel, forest::Clay::load(&root, tiles, name)?);
                }
                if let Some(&index) = row.string("biome").and_then(|s| loaded.get(s)) {
                    let pixel = row.number("pixel").ok_or_else(invalid)? as u8;
                    out.pixels.insert(pixel, index);
                    match row.string("ore") {
                        Some("map_forest") => {
                            out.deep_ore.insert(pixel, false);
                        }
                        Some("map_deep_forest") => {
                            out.deep_ore.insert(pixel, true);
                        }
                        _ => {}
                    }
                }
            }
        }
        out.directories = maps
            .split(';')
            .map(|s| media.join("maps").join(s.trim()).join("maps"))
            .collect();
        for i in 0..256 {
            if let Some(id) = tiles.sprite_id(&format!("walls_exterior_house_01_{i}")) {
                let edge = tiles.population_edges(id);
                if !edge.aperture.contains(&true) && edge.collide.contains(&true) {
                    out.house_walls.insert(id, edge.collide);
                }
            }
            if (16..=23).contains(&i) {
                if let Some(id) = tiles.sprite_id(&format!("vegetation_groundcover_01_{i}")) {
                    out.flowers.insert(id, flowers::Source::Groundcover(i as u8));
                }
            }
            if let Some(id) = tiles.sprite_id(&format!("vegetation_foliage_01_{i}")) {
                out.flowers.insert(id, flowers::Source::Foliage);
            }
            if let Some(id) = tiles.sprite_id(&format!("d_plants_1_{i}")) {
                out.flowers.insert(id, flowers::Source::Plant(i as u8));
            }
            if let Some(id) = tiles.sprite_id(&format!("f_bushes_1_{i}")) {
                out.flowers.insert(id, flowers::Source::Bush(i as u8));
                out.bushes.insert(id);
            }
            if let Some(id) = tiles.sprite_id(&format!("blends_grassoverlays_01_{i}")) {
                out.grass.insert(id);
                let tile = match i {
                    0..=21 => Some(24 + i),
                    22..=45 => Some(48 + i - 22),
                    48..=69 => Some(72 + i - 48),
                    _ => None,
                };
                if let Some(tile) = tile {
                    out.overlays.insert(id, tile as u8);
                }
            }
            if let Some(id) = tiles.sprite_id(&format!("fencing_01_{i}")) {
                // WallCracks excludes fencing. WallVines requires a wall
                // without canPath on that edge. Low fences set canPath.
                let edges = tiles.population_edges(id);
                if !edges.aperture.contains(&true) {
                    let walls = [0, 1].map(|a| edges.collide[a] && !edges.hoppable[a]);
                    out.fences.insert(id, walls);
                }
            }

            if let Some(id) = tiles.sprite_id(&format!("blends_natural_01_{i}")) {
                let min = match i {
                    32 | 37..=39 => 3,
                    48 | 53..=55 => 4,
                    _ => 1,
                };
                out.floors.insert(id, min);
            }
        }
        out.seed = i64::from(nec_proto::inventory::java_string_hash(seed));
        let mut rng = Random::new(out.seed);
        out.factors = (rng.long(), rng.long());
        Ok(out)
    }

    fn biome(&mut self, x: i32, y: i32) -> Option<usize> {
        let pixel = self.pixel(x, y)?;
        self.pixels.get(&pixel).copied()
    }

    fn pixel(&mut self, x: i32, y: i32) -> Option<u8> {
        let cell = (x.div_euclid(256), y.div_euclid(256));
        let idx = self
            .cells
            .iter()
            .position(|(key, _)| *key == cell)
            .unwrap_or_else(|| {
                let pixels = crate::foraging::biomes::read_band(&self.directories, cell, 0)
                    .unwrap_or_else(|e| {
                        eprintln!("town plants {cell:?}: {e}");
                        None
                    });
                self.cells.push_front((cell, pixels));
                self.cells.truncate(16);
                0
            });
        let i = (y.rem_euclid(256) * 256 + x.rem_euclid(256)) as usize;
        self.cells[idx].1.as_ref().map(|p| p[i])
    }

    fn random(&self, x: i32, y: i32) -> Random {
        // WorldGenChunk passes the origin of the chunk PLUS the absolute square.
        let coord = |n: i32| i64::from(n.div_euclid(8) * 8 + n);
        Random::new(
            coord(x).wrapping_mul(self.factors.0)
                ^ coord(y).wrapping_mul(self.factors.1)
                ^ self.seed,
        )
    }

    /// Stock runs NatureGeneric before edge blending. An uninitialized
    /// client square would clamp grass to the new floor's later season.
    pub fn pre_blend_grass(
        &mut self,
        map: &nec_world::WorldMap,
        square: &ChunkSquare,
        at: (i32, i32, i32),
        sprite: i32,
        season: u8,
    ) -> Option<i32> {
        if at.2 != 0 || !self.grass.contains(&sprite) || square.sprites.len() != 2 {
            return None;
        }
        let min = *self.floors.get(square.sprites.first()?)?;
        if min <= season {
            return None;
        }
        let original = map.pre_blend_floor(at.0, at.1)?;
        let before = season.max(*self.floors.get(&original)?);
        if before >= min {
            return None;
        }
        let mut source = square.clone();
        source.sprites[0] = original;
        let id = self.replacement(&source, at, sprite, before)?;
        map.tiles().name_of(id)?.0.starts_with("e_newgrass_1_").then_some(id)
    }

    /// Resolve grass alone or beside an unadorned fence. Leave more complex
    /// squares to the native category scan so wall overlays remain eligible.
    pub fn grass_record(
        &self,
        sq: &ChunkSquare,
        sprite: i32,
        base: i32,
        season: u8,
        tick: i32,
    ) -> Option<(u8, Option<u8>)> {
        if sq.stock_nature || sq.room.is_some() || sq.wall_vine.is_some() {
            return None;
        }
        let [_, fences @ .., _] = sq.sprites.as_slice() else { return None };
        if !fences.is_empty() && !sq.object_attachments.is_empty() {
            return None;
        }
        let mut walls = [false; 2];
        for id in fences {
            let edges = self.fences.get(id)?;
            for axis in 0..2 {
                walls[axis] |= edges[axis];
            }
        }
        let vine = match walls {
            [false, false] => None,
            [false, true] => Some(0),
            [true, false] => Some(2),
            [true, true] => Some(4),
        };
        let tile = match self.overlays.get(&sprite) {
            Some(&tile) => i32::from(tile),
            None => sprite.checked_sub(base)?,
        };
        Some((self.grass_tile(sq.sprites[0], tile, season, tick)?, vine))
    }

    /// Native NatureGeneric recognizes six variants per row. Fully grown
    /// placements keep their stage. Other placements follow the world clock.
    pub fn grass_tile(&self, floor: i32, tile: i32, season: u8, tick: i32) -> Option<u8> {
        let minimum = *self.floors.get(&floor)?;
        if !(0..120).contains(&tile) || tile % 8 >= 6 || !(1..=5).contains(&season) {
            return None;
        }
        let row = if tile % 24 < 8 { 0 } else { 2 - (tick / 20).clamp(0, 2) };
        Some((season.max(minimum) - 1) * 24 + (row * 8 + tile % 8) as u8)
    }

    pub fn replacement(
        &mut self,
        square: &ChunkSquare,
        (x, y, z): (i32, i32, i32),
        sprite: i32,
        season: u8,
    ) -> Option<i32> {
        let bush = self.bushes.contains(&sprite);
        if z != 0
            || square.stock_nature
            || square.forest_replacement
            || (!bush && !self.grass.contains(&sprite))
        {
            return None;
        }
        let min = *self.floors.get(square.sprites.first()?)?;
        let index = self.biome(x, y)?;
        let biome = &self.biomes[index];
        if biome.excluded.contains(&square.sprites[0]) {
            return None;
        }
        let mut rng = self.random(x, y);
        let roll = rng.bits(24) as f32 / 16777216.0;
        let features = if bush { &biome.bushes } else { &biome.features };
        let (_, choices) = features.iter().find(|(limit, _)| roll < *limit)?;
        Some(choices[rng.index(choices.len())][usize::from(season.clamp(min, 5) - 1)])
    }
}

// java.util.Random as used by WorldGenParams and WorldGenTile.
struct Random(u64);
impl Random {
    fn new(seed: i64) -> Self {
        Self((seed as u64) ^ 0x5deece66d)
    }
    fn bits(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1 << 48) - 1);
        (self.0 >> (48 - n)) as u32
    }
    fn long(&mut self) -> i64 {
        (i64::from(self.bits(32)) << 32).wrapping_add(i64::from(self.bits(32) as i32))
    }
    fn index(&mut self, n: usize) -> usize {
        if n.is_power_of_two() {
            return ((u64::from(self.bits(31)) * n as u64) >> 31) as usize;
        }
        loop {
            let bits = self.bits(31) as usize;
            if bits < (1usize << 31) / n * n {
                return bits % n;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grass_stage_uses_twenty_tick_intervals_and_ground_season() {
        let mut plants = TownPlants::default();
        plants.floors.extend([(1, 1), (2, 4)]);
        for (tick, expected) in [(0, 41), (19, 41), (20, 33), (39, 33), (40, 25)] {
            assert_eq!(plants.grass_tile(1, 17, 2, tick), Some(expected));
            assert_eq!(plants.grass_tile(1, 1, 2, tick), Some(25));
        }
        assert_eq!(plants.grass_tile(2, 49, 2, 0), Some(73));
        assert_eq!(plants.grass_tile(1, 22, 2, 0), None);
        assert_eq!(plants.grass_tile(3, 1, 2, 0), None);
    }

    #[test]
    fn bush_selection_uses_the_biome_and_respects_protected_foliage() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = nec_world::WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let tiles = map.tiles();
        let mut gen = TownPlants::load(&media, "Muldraugh, KY", tiles, "ghLfItufDggBOdBY").unwrap();
        for (x, y, id) in [
            (10620, 10267, 104),
            (10620, 10268, 70),
            (10620, 10269, 102),
            (10775, 9426, 107),
            (8060, 11606, 76),
        ] {
            let mut sq = map.square(x, y, 0).unwrap();
            let sprite = *sq.sprites.last().unwrap();
            let expected = tiles.sprite_id(&format!("f_bushes_1_{id}")).unwrap();
            assert_eq!(gen.replacement(&sq, (x, y, 0), sprite, 2), Some(expected));
            sq.stock_nature = true;
            assert_eq!(gen.replacement(&sq, (x, y, 0), sprite, 2), None);
        }
        let sq = map.square(10744, 9395, 0).unwrap();
        let foliage = tiles.sprite_id("vegetation_foliage_01_12").unwrap();
        assert_eq!(gen.replacement(&sq, (10744, 9395, 0), foliage, 2), None);
    }

    #[test]
    fn rosewood_seed_matches_stock_and_preserves_imported_squares() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = nec_world::WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let tiles = map.tiles();
        let mut gen = TownPlants::load(&media, "Muldraugh, KY", tiles, "ghLfItufDggBOdBY").unwrap();
        assert_eq!(gen.seed, 1325029761);
        let base = tiles.sprite_id("e_newgrass_1_0").unwrap();
        for (x, y, tile, vine) in [
            (10739, 9390, 25, None),
            (10736, 9391, 42, None),
            (10739, 9392, 45, None),
            (10736, 9393, 40, None),
            (10724, 9378, 44, None),
            (10715, 9390, 41, Some(2)),
        ] {
            let sq = map.square(x, y, 0).unwrap();
            let id = *sq.sprites.last().unwrap();
            assert_eq!(gen.grass_record(&sq, id, base, 2, 0), Some((tile, vine)));
        }
        for (x, y, tile, name, bloom) in [
            (10723, 9378, 22, "Joe-Pye Weed", false),
            (10748, 9380, 55, "Foamflower", false),
            (10724, 9382, 22, "Joe-Pye Weed", false),
            (10732, 9382, 34, "White Beard-tongue", true),
        ] {
            let square = map.square(x, y, 0).unwrap();
            let id = *square.sprites.last().unwrap();
            let (sprite, body) = gen.placed_flower(
                tiles, &square, id, (x, y), crate::erosion::soil(x / 8, y / 8).2,
                (2, 86.0 / 142.0), 0, false,
            ).unwrap_or_else(|| panic!("{x},{y} {:?}", tiles.name_of(id)));
            assert_eq!(Some(sprite), tiles.sprite_id(&format!("d_plants_1_{tile}")));
            let nec_proto::map_object::ObjectBody::Seasonal(plant) = body else { panic!() };
            assert_eq!((plant.name, plant.bloom), (name, bloom));
        }
        use nec_proto::map_object::{ObjectBody, PlantWall};
        for (y, west, expected) in [
            (9412, false, Some(PlantWall::Vine([2, 0, 48]))),
            (9412, true, Some(PlantWall::Vine([4, 0, 48]))),
            (9414, false, None),
            (9414, true, Some(PlantWall::Crack { variant: 5, start: 20 })),
        ] {
            let square = map.square(10752, y, 0).unwrap();
            let body = gen.boundary_wall(tiles, &square, (10752, y), 11, [true, west], true);
            let Some(ObjectBody::ErosionWall { overlay, .. }) = body else {
                panic!("unexpected wall at {y}: {square:?}");
            };
            assert_eq!(overlay, expected);
        }
        let corner = map.square(10724, 9407, 0).unwrap();
        assert_eq!(corner.sprites.len(), 4);
        assert_eq!(gen.grass_record(&corner, base + 2, base, 2, 0), Some((26, None)));
        let fence = map.square(10629, 10243, 0).unwrap();
        assert_eq!(Some(fence.sprites[2]), tiles.sprite_id("walls_decoration_01_91"));
        assert!(gen.grass.contains(&fence.sprites[3]));
        assert_eq!(fence.legacy_object_index(3), 2);
        assert_eq!(fence.live_object_index(2), Some(3));
        for (x, y, id) in [
            (10629, 10240, 27),
            (10631, 10240, 25),
            (10729, 9392, 43),
            (10734, 9392, 43),
            (10744, 9392, 44),
            (10773, 9392, 43),
        ] {
            let mut sq = map.square(x, y, 0).unwrap();
            let s = *sq.sprites.iter().find(|id| gen.grass.contains(id)).unwrap();
            assert_eq!(
                gen.replacement(&sq, (x, y, 0), s, 2),
                tiles.sprite_id(&format!("e_newgrass_1_{id}"))
            );
            // This pixel selects birchmix_forest. Missing cells still have no replacement.
            assert!(gen.replacement(&sq, (10375, 9403, 0), s, 2).is_some());
            assert_eq!(gen.replacement(&sq, (-256, -256, 0), s, 2), None);
            sq.stock_nature = true;
            assert_eq!(gen.replacement(&sq, (x, y, 0), s, 2), None);
        }
    }
}
