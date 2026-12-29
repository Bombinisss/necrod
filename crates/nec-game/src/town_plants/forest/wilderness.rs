//! Stock WorldGenSimplexGenerator and first-load terrain beyond lotpacks.
mod roads;
use super::*;
use crate::lua_table::Table;
use nec_world::Chunk;

fn simplex(x: f64, y: f64, z: f64) -> f64 {
    let skew = (x + y + z) / 3.;
    let cell = [x, y, z].map(|v| (v + skew).floor() as i32);
    let unskew = cell.iter().sum::<i32>() as f64 / 6.;
    let delta: [f64; 3] = std::array::from_fn(|i| [x, y, z][i] - (cell[i] as f64 - unskew));
    let mut order = [0, 1, 2];
    order.sort_unstable_by(|&a, &b| delta[b].total_cmp(&delta[a]).then(a.cmp(&b)));
    let mut step = [0; 3];
    let mut result = 0.;
    for n in 0..4 {
        if n > 0 {
            step[order[n - 1]] = 1
        }
        let mut h = 0;
        for i in (0..3).rev() {
            h = i32::from(PERMUTATION[((cell[i] + step[i] + h) & 255) as usize])
        }
        let d: [f64; 3] = std::array::from_fn(|i| delta[i] - step[i] as f64 + n as f64 / 6.);
        let w = (0.6 - d.iter().map(|v| v * v).sum::<f64>()).max(0.);
        let [a, b] = [[0, 1], [0, 2], [1, 2]][(h % 12 / 4) as usize];
        let dot = if h & 1 == 0 { d[a] } else { -d[a] } + if h & 2 == 0 { d[b] } else { -d[b] };
        result += w.powi(4) * dot;
    }
    result * 32.
}

struct Climate {
    offsets: [[f64; 3]; 7],
    bands: Vec<Vec<(f64, f64, String)>>,
}
impl Climate {
    fn load(root: &Path, seed: i64) -> io::Result<Self> {
        let offsets = std::array::from_fn(|i| {
            let mut rng = Random::new(seed + (i as i64 + 1) * 100);
            std::array::from_fn(|_| {
                (((rng.bits(26) as u64) << 27) | rng.bits(27) as u64) as f64 / 9007199254740992.
            })
        });
        let s = fs::read_to_string(root.join("Selection.lua"))?;
        let t = table_after(&s, "worldgen[\"selection\"] =").ok_or_else(invalid)?;
        let mut bands = Vec::new();
        for name in [
            "landscape",
            "plant",
            "bush",
            "temperature",
            "hygrometry",
            "ore_level",
        ] {
            let mut ranges = Vec::new();
            for (key, value) in &t.table(name).ok_or_else(invalid)?.fields {
                let Value::Table(row) = value else {
                    return Err(invalid());
                };
                let [Value::Number(lo), Value::Number(hi)] = row.array.as_slice() else {
                    return Err(invalid());
                };
                ranges.push((*lo, *hi, key.clone()));
            }
            bands.push(ranges);
        }
        Ok(Self { offsets, bands })
    }
    fn value(&self, n: usize, x: i32, y: i32) -> f64 {
        let [a, b, c] = self.offsets[n];
        let scale = if n == 6 { 16. } else { 128. };
        simplex((x as f64 + a) / scale, (y as f64 + b) / scale, c)
    }
    fn band(&self, n: usize, x: i32, y: i32) -> &str {
        let v = self.value(n, x, y);
        self.bands[n]
            .iter()
            .find(|(lo, hi, _)| (*lo..*hi).contains(&v))
            .map_or("NONE", |r| r.2.as_str())
    }
}
struct BiomeRules {
    filters: Vec<Vec<String>>,
    layers: Vec<Rules>,
    ore: HashMap<String, Vec<Rules>>,
}
fn strings(t: &Table, name: &str) -> Vec<String> {
    t.table(name)
        .map(|t| {
            t.array
                .iter()
                .filter_map(|v| {
                    if let Value::Str(s) = v {
                        Some(s.clone())
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}
impl BiomeRules {
    fn load(root: &Path, tiles: &TileTable, name: &str) -> io::Result<Self> {
        let dir = if name.starts_with("map_") {
            "map"
        } else {
            "worldgen"
        };
        let src = fs::read_to_string(root.join(format!("biomes/{dir}/{name}.lua")))?;
        let mut definitions = src
            .split("local ")
            .skip(1)
            .filter_map(|s| Some((s.split_once('=')?.0.trim(), table_after(s, "=")?)));
        let (_, base) = definitions.next().ok_or_else(invalid)?;
        let params = base.table("params").ok_or_else(invalid)?;
        let filters = ["landscape", "plant", "bush", "temperature", "hygrometry"]
            .iter()
            .map(|n| strings(params, n))
            .collect();
        let mut layers = Vec::new();
        let mut ore: HashMap<String, Vec<Rules>> = HashMap::new();
        let layer = |t: &Table, name: &str| -> io::Result<Rules> {
            let features = match t.table("features").and_then(|f| f.table(name)) {
                Some(rows) => read_layer(root, tiles, rows)?,
                None => Vec::new(),
            };
            Ok(Rules {
                features,
                understory: vec![],
            })
        };
        for key in ["GROUND", "PLANT", "BUSH", "TREE"] {
            layers.push(layer(&base, key)?)
        }
        if dir == "worldgen" && layers[0].features.is_empty() {
            return Err(invalid());
        }
        // The two installed WorldGenChunk registries are Java HashMaps
        // with 128 buckets. BiomeRegistry filters in bucket order.
        let mut variants: Vec<_> = definitions.collect();
        variants.sort_by_key(|(name, _)| {
            let h = nec_proto::inventory::java_string_hash(name) as u32;
            (h ^ (h >> 16)) & 127
        });
        for (_, t) in variants {
            if let Some(p) = t.table("params") {
                for level in strings(p, "ore_level") {
                    ore.entry(level).or_default().push(layer(&t, "ORE")?)
                }
            }
        }
        Ok(Self {
            filters,
            layers,
            ore,
        })
    }
}

pub(super) struct Ore {
    climate: Climate,
    normal: BiomeRules,
    deep: BiomeRules,
}
impl Ore {
    pub(super) fn load(root: &Path, tiles: &TileTable, seed: i64) -> io::Result<Self> {
        Ok(Self {
            climate: Climate::load(root, seed)?,
            normal: BiomeRules::load(root, tiles, "map_forest")?,
            deep: BiomeRules::load(root, tiles, "map_deep_forest")?,
        })
    }
    pub(super) fn rules(&self, deep: bool, x: i32, y: i32) -> Option<&Rules> {
        let b = if deep { &self.deep } else { &self.normal };
        let group = b.ore.get(self.climate.band(5, x, y))?;
        let i = ((self.climate.value(6, x, y) + 1.) * 0.5 * group.len() as f64) as usize;
        group.get(i).filter(|r| !r.features.is_empty())
    }
}
struct Module {
    min: [i32; 2],
    max: [i32; 2],
    kind: ModuleKind,
}
enum ModuleKind {
    Water,
    Road(Vec<Vec<RoadTile>>),
}
#[derive(Clone, Default)]
struct RoadTile {
    floor: Option<i32>,
    overlays: Vec<i32>,
    objects: Vec<i32>,
}

fn road(root: &Path, tiles: &TileTable, name: &str) -> io::Result<Vec<Vec<RoadTile>>> {
    if !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return Err(invalid());
    }
    let source = fs::read_to_string(root.join(format!("prefabs/{name}.lua")))?;
    let table = table_after(&source, "=").ok_or_else(invalid)?;
    let names = strings(&table, "tiles");
    let schema = table.table("schematic").ok_or_else(invalid)?;
    let mut rows = Vec::new();
    for layer in ["Floor", "FloorFurniture", "FloorOverlay", "Furniture"] {
        if schema.table(layer).is_none() {
            continue;
        }
        let lines = strings(schema, layer);
        if layer == "Floor" {
            let width = lines.first().ok_or_else(invalid)?.split(',').count();
            rows = vec![vec![RoadTile::default(); width]; lines.len()];
        }
        if rows.len() != lines.len() {
            return Err(invalid());
        }
        for (row, line) in rows.iter_mut().zip(lines) {
            if row.len() != line.split(',').count() {
                return Err(invalid());
            }
            for (tile, cell) in row.iter_mut().zip(line.split(',')) {
                let idx = cell.trim().parse::<usize>().map_err(|_| invalid())?;
                if idx == 0 {
                    continue;
                }
                let id = names
                    .get(idx - 1)
                    .and_then(|s| tiles.sprite_id(s))
                    .ok_or_else(invalid)?;
                if layer == "Floor" {
                    tile.floor = Some(id);
                } else if tiles.is_floor_overlay(id) {
                    tile.overlays.push(id);
                } else {
                    tile.objects.push(id);
                }
            }
        }
    }
    if rows.is_empty() {
        return Err(invalid());
    }
    Ok(rows)
}

fn modules(plants: &TownPlants, root: &Path, tiles: &TileTable) -> io::Result<Vec<Module>> {
    let mut result = Vec::new();
    for dir in &plants.directories {
        let path = dir
            .parent()
            .ok_or_else(invalid)?
            .join("WorldGenOverride.lua");
        if !path.try_exists()? {
            continue;
        }
        let src = fs::read_to_string(path)?;
        let table = table_after(&src, "worldgen[\"static_modules\"] =").ok_or_else(invalid)?;
        for entry in table.array {
            let Value::Table(t) = entry else {
                return Err(invalid());
            };
            let pos = t.table("position").ok_or_else(invalid)?;
            let kind = match (t.get("biome"), t.get("prefab")) {
                (Some(Value::Reference(s)), _) if s == "worldgen.biomes.water" => ModuleKind::Water,
                (_, Some(Value::Reference(s))) => ModuleKind::Road(road(
                    root,
                    tiles,
                    s.strip_prefix("worldgen.prefabs.").ok_or_else(invalid)?,
                )?),
                _ => return Err(invalid()),
            };
            result.push(Module {
                min: ["xmin", "ymin"].map(|k| pos.number(k).map_or(i32::MIN, |v| v as i32)),
                max: ["xmax", "ymax"].map(|k| pos.number(k).map_or(i32::MAX, |v| v as i32)),
                kind,
            });
        }
    }
    Ok(result)
}

pub(super) struct Generator {
    natural: HashSet<i32>,
    roads: roads::Roads,
    modules: Vec<Module>,
    water_index: usize,
    reappend: HashSet<i32>,
    litter: HashSet<i32>,
    grass_sprites: HashSet<i32>,
    trees: HashSet<i32>,
    grass: Rules,
    climate: Climate,
    biomes: Vec<BiomeRules>,
    plants: TownPlants,
}
impl Generator {
    fn biome(&self, bands: [&str; 6], selector: f64) -> &BiomeRules {
        let valid = || {
            self.biomes.iter().filter(|b| {
                b.filters
                    .iter()
                    .zip(bands)
                    .all(|(f, k)| f.is_empty() || f.iter().any(|a| a == k))
            })
        };
        let n = valid().count();
        valid()
            .nth(((n as f64 * selector) as usize).min(n.saturating_sub(1)))
            .unwrap_or(&self.biomes[0])
    }

    // Blending.changeGround starts a fresh chunk stream after removeTrees.
    pub(super) fn blend_ground(
        &self,
        chunk: &Chunk,
        origin: (i32, i32),
        dir: (i32, i32),
        mut rng: Random,
        layout: &mut ForestLayout,
    ) {
        let (ox, oy) = origin;
        let (dx, dy) = dir;
        for i in 0..8 {
            let x = ox
                + match dx {
                    -1 => -1,
                    1 => 8,
                    _ => i,
                };
            let y = oy
                + match dy {
                    -1 => -1,
                    1 => 8,
                    _ => i,
                };
            let biome = self.biome(
                std::array::from_fn(|n| self.climate.band(n, x, y)),
                (self.climate.value(6, x, y) + 1.) * 0.5,
            );
            let ground = &biome.layers[0].features;
            let feature = &ground[rng.index(ground.len())];
            // WorldGenTile.getGround uses the feature count for both draws.
            let Some(Patch::Sprite(tile)) = feature
                .groups
                .get(rng.index(ground.len()))
                .and_then(|g| g.cells.first())
            else {
                continue;
            };
            for j in 0..rng.index(4) as u8 {
                let col = if dx == 0 { i as u8 } else { j };
                let row = if dy == 0 { i as u8 } else { j };
                let Some(sq) = chunk
                    .squares
                    .iter()
                    .find(|s| s.x == col && s.y == row && s.z == 0)
                else {
                    continue;
                };
                let Some(&floor) = sq.sprites.first().filter(|id| self.natural.contains(id)) else {
                    continue;
                };
                let at = (ox + col as i32, oy + row as i32);
                if sq.stock_nature {
                    continue;
                }
                layout.pre_blend.entry(at).or_insert(floor);
                layout
                    .floors
                    .entry(at)
                    .and_modify(|pair| pair.1 = *tile)
                    .or_insert((floor, *tile));
                let plants = &biome.layers[1].features;
                let mut plant = None;
                if !plants.is_empty() {
                    let f = &plants[rng.index(plants.len())];
                    if rng.bits(24) as f32 / 16777216. <= f.weight && !f.groups.is_empty() {
                        if let Some(Patch::Sprite(id)) =
                            f.groups[rng.index(f.groups.len())].cells.first()
                        {
                            plant = Some(*id);
                        }
                    }
                }
                // Only replace the temporary grass produced by removeTrees.
                // Keep all pre-existing object indices on populated squares.
                if layout.blended_grass.remove(&at) || (sq.sprites.len() == 1 && plant.is_some()) {
                    layout.vegetation.insert(at, plant);
                }
            }
        }
    }

    fn region(&self, x0: i32, y0: i32) -> [Chunk; 4] {
        let mut chunks = std::array::from_fn(|_| Chunk {
            wilderness: true,
            squares: Vec::with_capacity(64),
            intensity: 0,
            unresolved: 0,
        });
        let sites = [Site {
            valid: true,
            open: true,
            tree: false,
            plant: false,
            bare: true,
        }; 256];
        let mut reserved = [[Patch::Any; 256]; 5];
        for (c, chunk) in chunks.iter_mut().enumerate() {
            for dx in 0..8 {
                for dy in 0..8 {
                    let u = dx + (c / 2) * 8;
                    let v = dy + (c % 2) * 8;
                    let i = u + v * 16;
                    let (x, y) = (x0 + u as i32, y0 + v as i32);
                    let mut rng = self.plants.random(x, y);
                    let bands: [&str; 6] = std::array::from_fn(|n| self.climate.band(n, x, y));
                    let selector = (self.climate.value(6, x, y) + 1.) * 0.5;
                    let pick =
                        |len: usize| ((len as f64 * selector) as usize).min(len.saturating_sub(1));
                    let module = self.modules.iter().find(|m| {
                        (m.min[0]..=m.max[0]).contains(&x) && (m.min[1]..=m.max[1]).contains(&y)
                    });
                    let dirt = if module.is_none() {
                        self.roads
                            .floor(x, y, self.plants.random(x, y))
                            .map(|floor| RoadTile {
                                floor: Some(floor),
                                ..RoadTile::default()
                            })
                    } else {
                        None
                    };
                    let mut road_tile = dirt.as_ref();
                    let biome = match module {
                        Some(Module {
                            kind: ModuleKind::Water,
                            ..
                        }) => &self.biomes[self.water_index],
                        other => {
                            if let Some(Module {
                                kind: ModuleKind::Road(rows),
                                min,
                                ..
                            }) = other
                            {
                                // WorldGenChunk.applyPrefab uses Java int subtraction and Math.abs.
                                let row = &rows
                                    [y.wrapping_sub(min[1]).unsigned_abs() as usize % rows.len()];
                                road_tile = Some(
                                    &row[x.wrapping_sub(min[0]).unsigned_abs() as usize
                                        % row.len()],
                                );
                            }
                            self.biome(bands, selector)
                        }
                    };
                    let ore = biome.ore.get(bands[5]).and_then(|v| v.get(pick(v.len())));
                    let mut sprites = Vec::new();
                    let mut in_grass = false;
                    for (n, rules) in biome.layers.iter().chain(ore).enumerate() {
                        // A zero Floor reference uses only the local biome's ground layer.
                        if in_grass || road_tile.is_some_and(|t| n > 0 || t.floor.is_some()) {
                            break;
                        }
                        if rules.features.is_empty() {
                            continue;
                        }
                        let was_reserved = reserved[n][i] == Patch::Understory;
                        let patch = match reserved[n][i] {
                            Patch::Sprite(id) => Patch::Sprite(id),
                            Patch::Understory => Patch::Understory,
                            _ => rules.place(i, &sites, &mut reserved[n], &mut rng),
                        };
                        let patch = if patch == Patch::Understory && n == 3 {
                            // WorldGenChunk switches the current biome for the
                            // remaining layers. A new reservation replays pending
                            // plants. Non-grass litter is not removed by getGrass.
                            in_grass = true;
                            if let Patch::Sprite(id) = reserved[1][i] {
                                if self.litter.contains(&id) && reserved[2][i] == Patch::Any {
                                    // Only re-run doPending on the first placement.
                                    if !was_reserved {
                                        sprites.push(id)
                                    }
                                }
                            }
                            // A newly pending TREE reruns doPending. Replaying a
                            // BUSH deletes getGrass(), even when the PLANT was
                            // just replayed. A preselected subbiome skips this.
                            if !was_reserved && matches!(reserved[2][i], Patch::Sprite(_)) {
                                sprites.retain(|id| !self.grass_sprites.contains(id));
                            }
                            self.grass.place(i, &sites, &mut reserved[n], &mut rng)
                        } else {
                            patch
                        };
                        if let Patch::Sprite(id) = patch {
                            sprites.push(id);
                            rng.bits(24); // generateZombies draw following a successful placement
                        }
                    }
                    // Match the native erosion pass while keeping server and
                    // client square indices identical on mixed vegetation.
                    // ErosionWorld stops after NatureTrees succeeds, before NatureBush.
                    if sprites.len() > 2 && !sprites.iter().any(|id| self.trees.contains(id)) {
                        if let Some(i) = sprites.iter().position(|id| self.reappend.contains(id)) {
                            sprites[i..].rotate_left(1);
                        }
                    }
                    let mut floor_overlays = None;
                    if let Some(tile) = road_tile {
                        sprites.extend(tile.floor);
                        sprites.extend_from_slice(&tile.objects);
                        if !tile.overlays.is_empty() {
                            floor_overlays = Some((0, tile.overlays.clone()));
                        }
                    }
                    chunk.squares.push(ChunkSquare {
                        x: dx as u8,
                        y: dy as u8,
                        z: 0,
                        sprites,
                        room: None,
                        stock_nature: false,
                        forest_replacement: true,
                        object_attachments: vec![],
                        wall_vine: None,
                        removed_object_indices: vec![],
                        panel_slots: Vec::new(),
                        stock_plant: None, generated_nature: 0,
                        moved_plant: None,
                        floor_overlays,
                    });
                }
            }
        }
        chunks
    }
}
pub(super) fn install(
    plants: &TownPlants,
    root: &Path,
    map: &WorldMap,
) -> io::Result<Option<Arc<Generator>>> {
    if !root.join("Selection.lua").try_exists()? {
        return Ok(None);
    }
    let climate = Climate::load(root, plants.seed)?;
    let mut biomes = Vec::new();
    for name in [
        "grass_plain",
        "flower_plain",
        "birch_forest",
        "light_birch_forest",
        "maple_forest",
        "light_maple_forest",
        "pine_forest",
        "light_pine_forest",
        "sand_bank",
    ] {
        biomes.push(BiomeRules::load(root, map.tiles(), name)?);
    }
    let water_index = biomes.len();
    biomes.push(BiomeRules::load(root, map.tiles(), "water")?);
    let grass_src = fs::read_to_string(root.join("biomes/subbiomes/grass.lua"))?;
    let sub = table_after(&grass_src, "local grass =").ok_or_else(invalid)?;
    let rows = sub
        .table("features")
        .and_then(|t| t.table("TREE"))
        .ok_or_else(invalid)?;
    let family = |prefix: &str| {
        (0..256)
            .filter_map(|n| map.tiles().sprite_id(&format!("{prefix}_{n}")))
            .collect::<HashSet<_>>()
    };
    let mut reappend = family("d_plants_1");
    reappend.extend(&plants.bushes);
    let mut litter = family("d_generic_1");
    litter.extend(family("d_floorleaves_1"));
    // TREE groups can also place debris. Only real trees claim the erosion pass.
    let trees = biomes
        .iter()
        .flat_map(|b| &b.layers[3].features)
        .flat_map(|f| &f.groups)
        .flat_map(|g| &g.cells)
        .filter_map(|&patch| match patch {
            Patch::Sprite(id) if matches!(map.tiles().class_of(id), Some(ObjectClass::Tree(_))) => {
                Some(id)
            }
            _ => None,
        })
        .collect();
    let generator = Arc::new(Generator {
        natural: family("blends_natural_01"),
        roads: roads::Roads::load(root, map.tiles(), plants.seed)?,
        modules: modules(plants, root, map.tiles())?,
        water_index,
        trees,
        grass_sprites: family("e_newgrass_1"),
        reappend,
        litter,
        grass: Rules {
            features: read_layer(root, map.tiles(), rows)?,
            understory: vec![],
        },
        climate,
        biomes,
        plants: plants.clone(),
    });
    let shared = generator.clone();
    let cache = Mutex::new(VecDeque::<((i32, i32), [Chunk; 4])>::new());
    map.install_wilderness(Box::new(move |wx, wy| {
        let key = (wx.div_euclid(2) * 16, wy.div_euclid(2) * 16);
        let idx = (wx.rem_euclid(2) * 2 + wy.rem_euclid(2)) as usize;
        let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, chunks)) = c.iter().find(|(k, _)| *k == key) {
            return chunks[idx].clone();
        }
        c.push_front((key, generator.region(key.0, key.1)));
        c.truncate(128);
        c[0].1[idx].clone()
    }))?;
    Ok(Some(shared))
}
#[test]
fn stock_map_extensions() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let map = WorldMap::open(&media, "Muldraugh, KY").unwrap();
    let plants =
        TownPlants::load(&media, "Muldraugh, KY", map.tiles(), "ghLfItufDggBOdBY").unwrap();
    plants.install_forest(&media, &map).unwrap();
    let square = |x: i32, y: i32| {
        map.chunk(x.div_euclid(8), y.div_euclid(8))
            .unwrap()
            .squares
            .into_iter()
            .find(|sq| sq.x == x.rem_euclid(8) as u8 && sq.y == y.rem_euclid(8) as u8)
            .unwrap()
    };
    let id = |s| map.tiles().sprite_id(s).unwrap();
    for (x, y) in [(12599, 608), (12599, -1), (-16, 9894)] {
        assert_eq!(square(x, y).sprites[0], id("blends_street_01_86"));
    }
    for (x, y, overlay) in [
        (12591, 606, "street_curbs_01_9"),
        (12595, 606, "street_trafficlines_01_4"),
        (12599, 608, "street_trafficlines_01_16"),
        (-5, 9894, "street_trafficlines_01_22"),
        (-5, 9895, "street_trafficlines_01_18"),
    ] {
        assert_eq!(square(x, y).floor_overlays, Some((0, vec![id(overlay)])));
    }
    assert!(square(12595, 607).floor_overlays.is_none());
    for x in [12590, 12609] {
        let s = square(x, 606);
        assert!(map.tiles().is_floor(s.sprites[0]));
        assert_eq!(&s.sprites[1..], &[id("walls_garage_02_20")]);
    }
    for (x, y) in [(-8, 4800), (-8, 5119), (20480, 0), (20480, 299)] {
        assert!(map
            .tiles()
            .name_of(square(x, y).sprites[0])
            .unwrap()
            .0
            .starts_with("blends_natural_02_"));
    }
}

#[test]
fn wilderness_edges() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let map = WorldMap::open(&media, "Muldraugh, KY").unwrap();
    let plants =
        TownPlants::load(&media, "Muldraugh, KY", map.tiles(), "ghLfItufDggBOdBY").unwrap();
    plants.install_forest(&media, &map).unwrap();
    for (x, y, count, hash, ordered_hash) in [
        (20368, 10256, 40, 3983871150u32, 3630798949u32),
        (10544, 18704, 25, 4182154758u32, 3494080914u32),
    ] {
        let mut squares = vec![Vec::new(); 1024];
        let mut trees = 0;
        for wx in x / 8 - 2..x / 8 + 2 {
            for wy in y / 8 - 2..y / 8 + 2 {
                let c = map.chunk(wx, wy).unwrap();
                assert_eq!(c.squares.len(), 64);
                for s in c.squares {
                    assert!(map.tiles().is_floor(s.sprites[0]));
                    let dx = wx * 8 + i32::from(s.x) - x + 16;
                    let dy = wy * 8 + i32::from(s.y) - y + 16;
                    squares[(dx + 32 * dy) as usize] = s.sprites.clone();
                    trees += s
                        .sprites
                        .iter()
                        .filter(|id| {
                            matches!(map.tiles().class_of(**id), Some(ObjectClass::Tree(_)))
                        })
                        .count();
                }
            }
        }
        assert_eq!(trees, count);
        // FNV-1a of row-major stock floor sprite names separated by semicolons.
        let mut names = HashMap::new();
        let mut value = 2166136261u32;
        for id in squares.iter().map(|s| s[0]) {
            let name = names
                .entry(id)
                .or_insert_with(|| map.tiles().name_of(id).unwrap().0);
            for b in name.bytes().chain([b';']) {
                value = (value ^ u32::from(b)).wrapping_mul(16777619)
            }
        }
        assert_eq!(value, hash);
        // Stock sprite families in object order. Client erosion changes the
        // final frame number after streaming, so compare those separately live.
        let mut ordered = 2166136261u32;
        for square in squares {
            for id in square {
                let name = names
                    .entry(id)
                    .or_insert_with(|| map.tiles().name_of(id).unwrap().0);
                let (family, _) = name.rsplit_once('_').unwrap();
                for b in [b';'].into_iter().chain(family.bytes()) {
                    ordered = (ordered ^ u32::from(b)).wrapping_mul(16777619);
                }
            }
            ordered = (ordered ^ u32::from(b'|')).wrapping_mul(16777619);
        }
        assert_eq!(ordered, ordered_hash);
        let before = map.chunk(x / 8, y / 8).unwrap();
        let sq = before
            .squares
            .iter()
            .find(|sq| sq.sprites.len() > 1)
            .unwrap();
        let at = (x + i32::from(sq.x), y + i32::from(sq.y), 0);
        map.record_removed_object(nec_world::RemovedMapObject {
            square: at,
            authored_index: 1,
            sprite: sq.sprites[1],
        });
        let after = map.square(at.0, at.1, 0).unwrap();
        assert_eq!(after.sprites.len() + 1, sq.sprites.len());
        assert_eq!(after.live_object_index(1), None);
    }
}
