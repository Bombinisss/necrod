//! Authored forest generation in aligned 16-square regions (IsoChunk.LoadBrandNew).
mod wilderness;
use super::*;
use nec_world::{map::ForestLayout, ChunkLookup, ObjectClass, WorldMap};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq)]
enum Patch {
    Keep,
    Any,
    Understory,
    Sprite(i32),
}
struct Feature {
    weight: f32,
    groups: Vec<Group>,
}
struct Group {
    width: usize,
    height: usize,
    cells: Vec<Patch>,
}
struct Rules {
    features: Vec<Feature>,
    understory: Vec<i32>,
}
#[derive(Clone)]
pub(super) struct Clay {
    source: HashSet<i32>,
    variants: Vec<i32>,
    option: String,
    chance: f32,
}

impl Clay {
    pub(super) fn load(root: &Path, tiles: &TileTable, name: &str) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid {name} replacement"),
            )
        };
        let src = fs::read_to_string(root.join(format!("biomes/map/{name}.lua")))?;
        let rows = table_after(&src, "replacements =").ok_or_else(invalid)?;
        let mut source = HashSet::new();
        let mut definition = None;
        for (floor, row) in &rows.fields {
            let Value::Table(list) = row else {
                return Err(invalid());
            };
            let [Value::Table(rule)] = list.array.as_slice() else {
                return Err(invalid());
            };
            let Some(Value::Reference(feature)) = rule.get("f") else {
                return Err(invalid());
            };
            let option = rule
                .string("p")
                .and_then(|s| s.strip_prefix("Sandbox."))
                .ok_or_else(invalid)?;
            let pair = (feature, option);
            if definition.replace(pair).is_some_and(|prev| prev != pair) {
                return Err(invalid());
            }
            source.insert(tiles.sprite_id(floor).ok_or_else(invalid)?);
        }
        let (feature, option) = definition.ok_or_else(invalid)?;
        let src = fs::read_to_string(root.join(feature_path(feature).ok_or_else(invalid)?))?;
        let choices = table_after(&src, "main =").ok_or_else(invalid)?;
        let mut variants = Vec::new();
        for choice in choices.array {
            let Value::Str(id) = choice else {
                return Err(invalid());
            };
            variants.push(tiles.sprite_id(&id).ok_or_else(invalid)?);
        }
        if variants.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            source,
            variants,
            option: option.to_owned(),
            chance: 0.05,
        })
    }

    fn replace(&self, sprites: &[i32], mut rng: Random) -> Option<(i32, i32)> {
        let floor = sprites.iter().find(|id| self.source.contains(*id))?;
        if rng.bits(24) as f32 / 16777216. >= self.chance {
            return None;
        }
        Some((*floor, self.variants[rng.index(self.variants.len())]))
    }
}

impl TownPlants {
    pub fn overlay_clay(&mut self, lua: &str) {
        if let Some(vars) =
            table_after(lua, "SandboxVars =").or_else(|| crate::lua_table::returned_table(lua))
        {
            for rule in self.clay.values_mut() {
                if let Some(value) = vars.number(&rule.option) {
                    rule.chance = value.clamp(0., 1.) as f32;
                }
            }
        }
    }
}

struct Forest {
    wilderness: Option<Arc<wilderness::Generator>>,
    rules: HashMap<usize, Rules>,
    ore: wilderness::Ore,
    passable: HashSet<i32>,
    plants: TownPlants,
    cache: VecDeque<((i32, i32), Arc<ForestLayout>)>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid farm forest feature")
}

fn read_features(root: &Path, tiles: &TileTable, biome: &str) -> io::Result<Rules> {
    let source = fs::read_to_string(root.join(format!("biomes/map/{biome}.lua")))?;
    let table = table_after(&source, &format!("local {biome} =")).ok_or_else(invalid)?;
    let rows = table
        .table("features")
        .and_then(|f| f.table("TREE"))
        .ok_or_else(invalid)?;
    let features = read_layer(root, tiles, rows)?;
    let Some(Value::Reference(key)) = table
        .table("params")
        .and_then(|v| v.table("subbiomes"))
        .and_then(|v| v.table("TREE"))
        .and_then(|v| v.table("TREE"))
        .and_then(|v| v.array.first())
    else {
        return Err(invalid());
    };
    let name = key
        .strip_prefix("worldgen.subbiomes.")
        .filter(|s| matches!(*s, "grass" | "bushes" | "bushes_dry"))
        .ok_or_else(invalid)?;
    let source = fs::read_to_string(root.join(format!("biomes/subbiomes/{name}.lua")))?;
    let sub = table_after(&source, &format!("local {name} =")).ok_or_else(invalid)?;
    let Some(Value::Table(row)) = sub
        .table("features")
        .and_then(|f| f.table("TREE"))
        .and_then(|r| r.array.first())
    else {
        return Err(invalid());
    };
    let Some(Value::Reference(key)) = row.get("f") else {
        return Err(invalid());
    };
    let script = fs::read_to_string(root.join(feature_path(key).ok_or_else(invalid)?))?;
    let mut understory = Vec::new();
    for entry in table_after(&script, "main =").ok_or_else(invalid)?.array {
        let Value::Str(name) = entry else {
            return Err(invalid());
        };
        understory.push(tiles.sprite_id(&name).ok_or_else(invalid)?);
    }
    if understory.is_empty() {
        return Err(invalid());
    }
    Ok(Rules {
        features,
        understory,
    })
}

impl TownPlants {
    pub fn install_forest(&self, media: &Path, map: &WorldMap) -> io::Result<()> {
        let root = media.join("lua/server/WorldGen");
        let tiles = map.tiles();
        let wilderness = wilderness::install(self, &root, map)?;
        let mut rules = HashMap::new();
        for (i, b) in self.biomes.iter().enumerate() {
            if let Some(name) = &b.forest {
                rules.insert(i, read_features(&root, tiles, name)?);
            }
        }
        if rules.is_empty() {
            return Ok(());
        }
        let mut passable = self.grass.clone();
        passable.extend(&self.bushes);
        for prefix in [
            "boulders",
            "crafting_ore",
            "d_generic_1",
            "d_floorleaves_1",
            "d_plants_1",
            "vegetation_groundcover_01",
            "e_newgrass_1",
        ] {
            passable.extend((0..256).filter_map(|n| tiles.sprite_id(&format!("{prefix}_{n}"))));
        }
        let state = Mutex::new(Forest {
            wilderness,
            ore: wilderness::Ore::load(&root, tiles, self.seed)?,
            rules,
            passable,
            plants: self.clone(),
            cache: VecDeque::new(),
        });
        map.install_forest(Box::new(move |world, wx, wy| {
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            let key = (wx.div_euclid(2) * 16, wy.div_euclid(2) * 16);
            if let Some((_, layout)) = state.cache.iter().find(|(pos, _)| *pos == key) {
                return layout.clone();
            }
            let mut layout = state.generate(world, key);
            state.blend_trees(world, key, &mut layout);
            let layout = Arc::new(layout);
            state.cache.push_front((key, layout.clone()));
            state.cache.truncate(128);
            layout
        }))
    }
}

#[derive(Default, Clone, Copy)]
struct Site {
    valid: bool,
    tree: bool,
    plant: bool,
    bare: bool,
    open: bool,
}
impl Forest {
    // Blending.removeTrees runs on the authored side of a wilderness edge.
    // Use pristine chunks so cutting one tree cannot shift later random rolls.
    fn blend_trees(&self, world: &WorldMap, (x0, y0): (i32, i32), layout: &mut ForestLayout) {
        let side = nec_world::CELL_CHUNKS as i32;
        for wx in x0 / 8..x0 / 8 + 2 {
            for wy in y0 / 8..y0 / 8 + 2 {
                for (dx, dy) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
                    let neighbor = ((wx + dx).div_euclid(side), (wy + dy).div_euclid(side));
                    if neighbor == (wx.div_euclid(side), wy.div_euclid(side))
                        || !world.is_wilderness_cell(neighbor.0, neighbor.1)
                    {
                        continue;
                    }
                    let ChunkLookup::Chunk(chunk) = world.unmodified_edge(wx, wy, layout) else {
                        continue;
                    };
                    let seed = i64::from(wx).wrapping_mul(self.plants.factors.0)
                        ^ i64::from(wy).wrapping_mul(self.plants.factors.1)
                        ^ self.plants.seed;
                    let mut rng = Random::new(seed);
                    for x in 0..8 {
                        for y in 0..8 {
                            let depth = match (dx, dy) {
                                (0, -1) => y,
                                (0, 1) => 7 - y,
                                (-1, 0) => x,
                                _ => 7 - x,
                            };
                            if rng.index(100) < 10 * depth {
                                continue;
                            }
                            let Some(sq) = chunk
                                .squares
                                .iter()
                                .find(|s| s.z == 0 && s.x as usize == x && s.y as usize == y)
                            else {
                                continue;
                            };
                            if sq.stock_nature
                                || sq.sprites.len() != 2
                                || !matches!(
                                    world.tiles().class_of(sq.sprites[1]),
                                    Some(ObjectClass::Tree(_))
                                )
                            {
                                continue;
                            }
                            let grass = if rng.index(100) >= 25 {
                                world
                                    .tiles()
                                    .sprite_id(["e_newgrass_1_40", "e_newgrass_1_42"][rng.index(2)])
                            } else {
                                None
                            };
                            let at = (wx * 8 + x as i32, wy * 8 + y as i32);
                            if grass.is_some() {
                                layout.blended_grass.insert(at);
                            }
                            layout.vegetation.insert(at, grass);
                        }
                    }
                    if let Some(generator) = &self.wilderness {
                        generator.blend_ground(
                            &chunk,
                            (wx * 8, wy * 8),
                            (dx, dy),
                            Random::new(seed),
                            layout,
                        );
                    }
                }
            }
        }
    }

    fn generate(&mut self, world: &WorldMap, (x0, y0): (i32, i32)) -> ForestLayout {
        let mut layout = ForestLayout::default();
        let mut sites = [Site::default(); 256];
        let mut biomes = [None; 256];
        let mut ore_layers = [None; 256];
        let mut shore = [None; 256];
        for (i, b) in biomes.iter_mut().enumerate() {
            if let Some(pixel) = self.plants.pixel(x0 + i as i32 % 16, y0 + i as i32 / 16) {
                *b = self
                    .plants
                    .pixels
                    .get(&pixel)
                    .copied()
                    .filter(|b| self.rules.contains_key(b));
                ore_layers[i] = self.plants.deep_ore.get(&pixel).copied();
                if self.plants.clay.contains_key(&pixel) {
                    shore[i] = Some(pixel);
                }
            }
        }
        if biomes.iter().all(Option::is_none) && shore.iter().all(Option::is_none) {
            return layout;
        }
        let mut order = Vec::new();
        for cx in [0, 8] {
            for cy in [0, 8] {
                let ChunkLookup::Chunk(chunk) =
                    world.generation_chunk((x0 + cx) / 8, (y0 + cy) / 8)
                else {
                    return layout;
                };
                for sq in chunk.squares {
                    let pos =
                        usize::from(sq.x) + cx as usize + 16 * (usize::from(sq.y) + cy as usize);
                    if let Some(pixel) = shore[pos] {
                        if sq.z == 0 && !sq.stock_nature {
                            let at = (x0 + pos as i32 % 16, y0 + pos as i32 / 16);
                            let rule = &self.plants.clay[&pixel];
                            if let Some(pair) =
                                rule.replace(&sq.sprites, self.plants.random(at.0, at.1))
                            {
                                layout.floors.insert(at, pair);
                            }
                        }
                        // Shore squares still participate in neighboring tree footprint checks.
                    }
                    if sq.z != 0
                        || sq.stock_nature
                        || sq.room.is_some()
                        || !sq.object_attachments.is_empty()
                    {
                        continue;
                    }
                    let Some(floor) = sq.sprites.first() else {
                        continue;
                    };
                    if !self.plants.floors.contains_key(floor)
                        || biomes[pos]
                            .is_some_and(|b| self.plants.biomes[b].excluded.contains(floor))
                    {
                        continue;
                    }
                    let i = pos;
                    let tree = sq.sprites.len() == 2
                        && matches!(
                            world.tiles().class_of(sq.sprites[1]),
                            Some(ObjectClass::Tree(_))
                        );
                    let open = tree || sq.sprites[1..].iter().all(|id| self.passable.contains(id));
                    sites[i] = Site {
                        tree,
                        plant: sq.sprites.len() == 2 && self.plants.grass.contains(&sq.sprites[1]),
                        bare: sq.sprites.len() == 1,
                        open,
                        valid: (open
                            || sq
                                .sprites
                                .get(1)
                                .is_some_and(|id| world.tiles().is_authored_foliage(*id)))
                            && sq.sprites.len() <= 2,
                    };
                }
                for x in cx..cx + 8 {
                    for y in cy..cy + 8 {
                        order.push((x + 16 * y) as usize)
                    }
                }
            }
        }
        let mut pending = [Patch::Any; 256];
        let mut ore_pending = [Patch::Any; 256];
        for i in order {
            let at = (x0 + (i % 16) as i32, y0 + (i / 16) as i32);
            if let Patch::Sprite(sprite) = pending[i] {
                if sites[i].valid {
                    layout.vegetation.insert(at, Some(sprite));
                }
                continue;
            }
            let Some(rules) = biomes[i].and_then(|b| self.rules.get(&b)) else {
                continue;
            };
            let mut rng = self.plants.random(at.0, at.1);
            let ore = ore_layers[i];
            if let Patch::Sprite(id) = ore_pending[i] {
                if sites[i].valid {
                    layout.vegetation.insert(at, Some(id));
                }
                continue;
            }
            if !sites[i].tree {
                if sites[i].bare || sites[i].plant {
                    if let Some(ore) = ore.and_then(|deep| self.ore.rules(deep, at.0, at.1)) {
                        if sites[i].plant {
                            let roll = rng.bits(24) as f32 / 16777216.;
                            if let Some((_, pool)) = self.plants.biomes[biomes[i].unwrap()]
                                .features
                                .iter()
                                .find(|f| roll < f.0)
                            {
                                rng.index(pool.len());
                                rng.bits(24);
                            }
                        }
                        if let Patch::Sprite(id) = ore.place(i, &sites, &mut ore_pending, &mut rng)
                        {
                            layout.vegetation.insert(at, Some(id));
                        }
                    }
                }
                continue;
            }
            let result = if pending[i] == Patch::Understory {
                Patch::Understory
            } else {
                rules.place(i, &sites, &mut pending, &mut rng)
            };
            let sprite = match result {
                Patch::Keep => continue,
                Patch::Any => None,
                Patch::Sprite(id) => Some(id),
                Patch::Understory => {
                    rng.bits(24);
                    Some(rules.understory[rng.index(rules.understory.len())])
                }
            };
            let sprite = if let Some(ore) = ore
                .and_then(|deep| self.ore.rules(deep, at.0, at.1))
                .filter(|_| {
                    sprite.is_some_and(|id| {
                        self.passable.contains(&id) && !self.plants.bushes.contains(&id)
                    })
                }) {
                rng.bits(24);
                if let Patch::Sprite(id) = ore.place(i, &sites, &mut ore_pending, &mut rng) {
                    Some(id)
                } else {
                    sprite
                }
            } else {
                sprite
            };
            layout.vegetation.insert(at, sprite);
        }
        layout
    }
}
impl Rules {
    fn place(
        &self,
        i: usize,
        sites: &[Site; 256],
        pending: &mut [Patch; 256],
        rng: &mut Random,
    ) -> Patch {
        let total: f32 = self.features.iter().map(|f| f.weight).sum();
        // WorldGenTile retries smaller groups. An $any corner allows one
        // more choice at the same size without losing the reserved center.
        for limit in [8, 4, 2, 1] {
            let allowed = || {
                self.features
                    .iter()
                    .filter(|f| f.groups.iter().any(|g| g.width.min(g.height) <= limit))
            };
            if allowed().next().is_none() {
                break;
            }
            let sum: f32 = allowed().map(|f| f.weight).sum();
            for _ in 0..2 {
                let roll = rng.bits(24) as f32 / 16777216.0;
                let mut threshold = 0.0;
                let Some(feature) = allowed().find(|f| {
                    threshold += f.weight / sum * total;
                    roll < threshold
                }) else {
                    return Patch::Any;
                };
                let eligible = || {
                    feature
                        .groups
                        .iter()
                        .filter(|g| g.width.max(g.height) <= limit)
                };
                // WorldGenReader admits a rectangular group by its shorter
                // edge. If neither orientation fits, WorldGenTile exhausts
                // retries without deleting the original tree.
                if eligible().next().is_none() {
                    return Patch::Keep;
                }
                let group = eligible().nth(rng.index(eligible().count())).unwrap();
                let (side, height) = (group.width, group.height);
                if i % 16 + side > 16 || i / 16 + height > 16 {
                    break;
                }
                // checkFutureSquares passes chunk-local coordinates to
                // ChunksCache, which indexes from the region origin.
                let base = i % 8 + 16 * (i / 16 % 8);
                let offsets = || (0..side * height).map(|j| (j, j % side + 16 * (j / side)));
                if offsets().any(|(j, k)| {
                    (k != 0 && !sites[base + k].open)
                        || matches!(pending[i + k], Patch::Sprite(_))
                        || (matches!(group.cells[j], Patch::Sprite(_)) && !sites[i + k].valid)
                }) {
                    break;
                }
                for (j, k) in offsets() {
                    pending[i + k] = group.cells[j]
                }
                if pending[i] != Patch::Any {
                    return pending[i];
                }
            }
        }
        Patch::Any
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_shore_and_lake_clay() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let mut plants =
            TownPlants::load(&media, "Muldraugh, KY", map.tiles(), "ghLfItufDggBOdBY").unwrap();
        plants.install_forest(&media, &map).unwrap();
        let tile = |n| {
            map.tiles()
                .sprite_id(&format!("blends_natural_01_{n}"))
                .unwrap()
        };
        // Ordered by y then x within each 32x32 stock capture.
        let expected = [
            (8843, 7486, 101),
            (8834, 7488, 103),
            (8818, 7491, 96),
            (8819, 7491, 101),
            (8821, 7491, 102),
            (8822, 7491, 101),
            (8839, 7491, 103),
            (8826, 7493, 96),
            (8844, 7493, 101),
            (8829, 7494, 96),
            (8830, 7495, 103),
            (8831, 7495, 96),
            (8836, 7496, 101),
            (12767, 6753, 103),
            (12787, 6753, 101),
            (12769, 6754, 96),
            (12772, 6755, 101),
            (12779, 6755, 103),
            (12774, 6756, 103),
            (12769, 6757, 103),
            (12765, 6758, 102),
        ];
        let mut actual = Vec::new();
        for (x, y) in [(8815, 7474), (12764, 6735)] {
            let mut plot = Vec::new();
            for wx in x / 8..=(x + 31) / 8 {
                for wy in y / 8..=(y + 31) / 8 {
                    for sq in map.chunk(wx, wy).unwrap().squares {
                        let (u, v) = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y));
                        if sq.z == 0 && (x..x + 32).contains(&u) && (y..y + 32).contains(&v) {
                            for n in [96, 101, 102, 103] {
                                if sq.sprites.first() == Some(&tile(n)) {
                                    plot.push((u, v, n))
                                }
                            }
                        }
                    }
                }
            }
            plot.sort_by_key(|&(u, v, _)| (v, u));
            actual.extend(plot);
        }
        assert_eq!(actual, expected);
        for (x, y) in [(12770, 6760), (12784, 6762)] {
            let square = map.square(x, y, 0).unwrap();
            assert!(matches!(
                map.tiles().class_of(square.sprites[1]),
                Some(ObjectClass::Tree(_))
            ));
        }
        for (vars, river) in [
            ("return { ClayRiverChance = 0, ClayLakeChance = 1 }", false),
            (
                "SandboxVars = { ClayRiverChance = 1, ClayLakeChance = 0 }",
                true,
            ),
        ] {
            plants.overlay_clay(vars);
            for (pixel, enabled) in [(59, river), (79, !river)] {
                let rule = &plants.clay[&pixel];
                assert_eq!(rule.replace(&[tile(70)], Random::new(1)).is_some(), enabled);
                assert!(rule.replace(&[tile(53)], Random::new(1)).is_none());
            }
        }
    }

    #[test]
    fn farm_pixels_do_not_inherit_farmmix_ore() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let plants =
            TownPlants::load(&media, "Muldraugh, KY", map.tiles(), "ghLfItufDggBOdBY").unwrap();
        for pixel in [128, 141] {
            assert_eq!(plants.pixels[&pixel], plants.pixels[&192]);
            assert!(!plants.deep_ore.contains_key(&pixel));
        }
        assert!(!plants.deep_ore[&192]);
        assert!(plants.deep_ore[&255]);
        plants.install_forest(&media, &map).unwrap();
        let chunk = map.chunk(3590 / 8, 13996 / 8).unwrap();
        let mut count = 0;
        for sq in chunk.squares {
            if sq.z == 0 && sq.x >= 6 && (4..=5).contains(&sq.y) {
                count += 1;
                assert!(sq.sprites.len() == 2 && plants.grass.contains(&sq.sprites[1]));
            }
        }
        assert_eq!(count, 4);
    }

    #[test]
    fn stock_western_road_treeline() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let plants =
            TownPlants::load(&media, "Muldraugh, KY", map.tiles(), "evhTnMzYvFoUKCDl").unwrap();
        plants.install_forest(&media, &map).unwrap();
        let square = map.square(1, 9889, 0).unwrap();
        let names = |s: &ChunkSquare| {
            s.sprites
                .iter()
                .map(|&id| map.tiles().name_of(id).unwrap().0)
                .collect::<Vec<_>>()
        };
        let ChunkLookup::Chunk(raw) = map.generation_chunk(0, 1236) else {
            panic!()
        };
        assert_eq!(
            names(raw.squares.iter().find(|s| s.x == 1 && s.y == 1).unwrap())[1],
            "vegetation_trees_01_9"
        );
        assert_eq!(names(&square), ["blends_natural_01_23", "e_newgrass_1_40"]);
        for y in [9889, 9890] {
            let sq = map.square(0, y, 0).unwrap();
            let mut selector = plants.clone();
            let grass = selector.pre_blend_grass(&map, &sq, (0, y, 0), sq.sprites[1], 2).unwrap();
            assert_eq!(map.tiles().name_of(grass).unwrap().0,
                if y == 9889 { "e_newgrass_1_44" } else { "e_newgrass_1_43" });
            assert_eq!(selector.pre_blend_grass(&map, &sq, (0, y, 0), sq.sprites[1], 4), None);
            assert_eq!(
                names(&map.square(0, y, 0).unwrap())[0],
                "blends_natural_01_32"
            );
        }
        for (y, floor) in [
            (9889, "blends_natural_01_64"),
            (9890, "blends_natural_01_71"),
            (9891, "blends_street_01_86"),
        ] {
            assert_eq!(names(&map.square(-1, y, 0).unwrap()), [floor]);
        }
        let neighbor = map.square(0, 9889, 0).unwrap();
        map.record_removed_object(nec_world::RemovedMapObject {
            square: (1, 9889, 0),
            authored_index: 1,
            sprite: square.sprites[1],
        });
        assert_eq!(
            names(&map.square(1, 9889, 0).unwrap()),
            ["blends_natural_01_23"]
        );
        assert_eq!(map.square(0, 9889, 0).unwrap(), neighbor);
    }

    #[test]
    fn stock_forest_plots() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let plants =
            TownPlants::load(&media, "Muldraugh, KY", map.tiles(), "ghLfItufDggBOdBY").unwrap();
        plants.install_forest(&media, &map).unwrap();
        for (x, y, expected) in [
            (10544, 10256, 48),
            (10256, 10256, 50),
            (10384, 10256, 57),
            (10512, 9904, 101),
            (10736, 11120, 69),
            (9552, 10320, 82),
            (10832, 9232, 116),
        ] {
            let mut trees = 0;
            let mut rocks = 0;
            let boulders: HashSet<_> = (0..128)
                .filter_map(|i| map.tiles().sprite_id(&format!("boulders_{i}")))
                .collect();
            for wx in x / 8 - 2..x / 8 + 2 {
                for wy in y / 8 - 2..y / 8 + 2 {
                    for sq in map.chunk(wx, wy).unwrap().squares {
                        if sq.z != 0 {
                            continue;
                        }
                        for s in sq.sprites {
                            if matches!(map.tiles().class_of(s), Some(ObjectClass::Tree(_))) {
                                trees += 1
                            }
                            if boulders.contains(&s) {
                                rocks += 1
                            }
                        }
                    }
                }
            }
            println!("{x},{y}: {trees}/{expected} rocks {rocks}");
            assert_eq!(trees, expected, "plot at {x},{y}");
            if x == 10256 {
                assert_eq!(rocks, 33);
            }
            if x == 10736 {
                assert_eq!(rocks, 102);
            }
        }
        for (x, y, n) in [
            (10249, 10250, 34),
            (10265, 10252, 35),
            (10271, 10257, 116),
            (10248, 10264, 46),
            (10259, 10265, 37),
            (10258, 10266, 39),
            (10261, 10266, 43),
            (10398, 10251, 38),
            (10723, 11121, 113),
        ] {
            let sq = map.square(x, y, 0).unwrap();
            let id = map.tiles().sprite_id(&format!("crafting_ore_{n}")).unwrap();
            assert!(sq.sprites.contains(&id), "ore at {x},{y} {sq:?}");
        }
        let mixed = map.square(10827, 9229, 0).unwrap();
        assert_eq!(
            mixed.sprites[1],
            map.tiles().sprite_id("vegetation_foliage_01_13").unwrap()
        );
        assert_eq!(
            mixed.sprites[2],
            map.tiles().sprite_id("e_redmapleJUMBOXL_1_0").unwrap()
        );
        assert_eq!(
            mixed.live_object_index(mixed.legacy_object_index(2)),
            Some(2)
        );
    }
    #[test]
    fn farm_layout_matches_stock_across_chunk_boundaries() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = WorldMap::open(&media, "Muldraugh, KY").unwrap();
        let plants =
            TownPlants::load(&media, "Muldraugh, KY", map.tiles(), "ghLfItufDggBOdBY").unwrap();
        plants.install_forest(&media, &map).unwrap();
        let mut trees = Vec::new();
        for x in 10750..10776 {
            for y in 9392..9399 {
                let square = map.square(x, y, 0).unwrap();
                for id in square.sprites {
                    if matches!(map.tiles().class_of(id), Some(ObjectClass::Tree(_))) {
                        trees.push((x, y, map.tiles().name_of(id).unwrap().0));
                    }
                }
            }
        }
        assert_eq!(trees.len(), 9, "{trees:?}");
        for (x, y, name) in [
            (10753, 9395, "e_redmapleJUMBO_1_0"),
            (10760, 9394, "e_carolinasilverbellJUMBO_1_1"),
            (10762, 9396, "e_redmapleJUMBOXXL_1_0"),
            (10765, 9392, "e_yellowwoodJUMBO_1_0"),
            (10768, 9393, "e_carolinasilverbellJUMBO_1_0"),
            (10770, 9393, "e_redmapleJUMBOXL_1_0"),
            (10770, 9395, "e_redmapleJUMBOXXL_1_0"),
            (10772, 9392, "e_carolinasilverbellJUMBO_1_0"),
            (10774, 9394, "e_redmapleJUMBO_1_1"),
        ] {
            assert!(trees.contains(&(x, y, name.to_owned())), "{trees:?}");
        }
        let mut removed = Vec::new();
        for (x, y) in [(10770, 9393), (10765, 9392)] {
            let square = map.square(x, y, 0).unwrap();
            assert_eq!(square.generated_nature, usize::from(x == 10770));
            let slot = square.legacy_object_index(1);
            assert_eq!(square.live_object_index(slot), Some(1));
            removed.push(nec_world::RemovedMapObject {
                square: (x, y, 0),
                authored_index: slot,
                sprite: square.sprites[1],
            });
        }
        let reloaded = WorldMap::open(&media, "Muldraugh, KY").unwrap();
        plants.install_forest(&media, &reloaded).unwrap();
        for removal in removed {
            reloaded.record_removed_object(removal);
            let (x, y, z) = removal.square;
            assert_eq!(reloaded.square(x, y, z).unwrap().sprites.len(), 1);
        }
        assert_eq!(reloaded.square(10770, 9395, 0), map.square(10770, 9395, 0));
    }
}

fn read_layer(
    root: &Path,
    tiles: &TileTable,
    rows: &crate::lua_table::Table,
) -> io::Result<Vec<Feature>> {
    let mut features = Vec::new();
    for row in &rows.array {
        let Value::Table(row) = row else {
            return Err(invalid());
        };
        let Some(Value::Reference(key)) = row.get("f") else {
            return Err(invalid());
        };
        let source = fs::read_to_string(root.join(feature_path(key).ok_or_else(invalid)?))?;
        let main = table_after(&source, "main =").ok_or_else(invalid)?;
        let mut groups = Vec::new();
        for group in main.array {
            let rows = match group {
                Value::Str(id) => {
                    groups.push(Group {
                        width: 1,
                        height: 1,
                        cells: vec![Patch::Sprite(tiles.sprite_id(&id).ok_or_else(invalid)?)],
                    });
                    continue;
                }
                Value::Table(t) => t.array,
                _ => return Err(invalid()),
            };
            let height = rows.len();
            let Some(Value::Table(first)) = rows.first() else {
                return Err(invalid());
            };
            let width = first.array.len();
            if !(1..=8).contains(&width) || !(1..=8).contains(&height) {
                return Err(invalid());
            }
            let mut cells = Vec::new();
            for line in rows {
                let Value::Table(line) = line else {
                    return Err(invalid());
                };
                if line.array.len() != width {
                    return Err(invalid());
                }
                for item in line.array {
                    let Value::Str(id) = item else {
                        return Err(invalid());
                    };
                    cells.push(match id.as_str() {
                        "$any" => Patch::Any,
                        "$subbiome" => Patch::Understory,
                        _ => Patch::Sprite(tiles.sprite_id(&id).ok_or_else(invalid)?),
                    });
                }
            }
            groups.push(Group {
                width,
                height,
                cells,
            });
        }
        if groups.is_empty() {
            return Err(invalid());
        }
        features.push(Feature {
            weight: row.number("p").ok_or_else(invalid)? as f32,
            groups,
        });
    }
    Ok(features)
}
