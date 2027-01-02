//! Dedicated ZoneGenerator.genAnimalsPath, evaluated once per streamed meta cell.
use super::{animal_chunk_at, Definition, Game, Group, HashMap, Key, Rng, StoreWrite};
use nec_game::{
    lua_table::{table_after, Table, Value},
    world_random::Random,
};
use nec_proto::inventory::java_string_hash;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, io, path::Path};

type Cell = (i32, i32);
type Tile = [i32; 2];

#[derive(Default)]
pub(in crate::game::animals) struct Generator {
    seed: i64,
    configs: Vec<Config>,
    excluded: HashSet<Cell>,
    loaded: HashSet<Cell>,
}
struct Config {
    kind: String,
    definition: Definition,
    count: usize,
    points: [usize; 2],
    radius: [usize; 2],
    extension: [usize; 2],
    branch: f32,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Route {
    kind: String,
    vertices: Vec<Tile>,
    // Stock alternates Eat, Sleep from the first extension.
    branches: Vec<[Tile; 2]>,
    seed: u64,
}

fn bounds(row: &Table, name: &str) -> Option<[usize; 2]> {
    let n = |v: &Value| match v {
        Value::Number(x) if *x >= 0. && *x <= 256. => Some(*x as usize),
        _ => None,
    };
    let (a, b) = match row.get(name)? {
        Value::Table(t) => (
            n(t.array.first()?)?,
            n(t.array.get(1).or(t.array.first())?)?,
        ),
        v => (n(v)?, n(v)?),
    };
    (a <= b && b > 0).then_some([a, b])
}

fn parse(row: &Table, defs: &HashMap<String, Definition>) -> Option<Config> {
    let kind = row.string("animal")?.to_owned();
    Some(Config {
        definition: defs.get(&kind)?.clone(),
        kind,
        count: row.number("count").unwrap_or(1.).clamp(0., 256.) as usize,
        points: bounds(row, "points")?,
        radius: bounds(row, "radius")?,
        extension: bounds(row, "extension")?,
        branch: row.number("extension_chance")? as f32,
    })
}

fn cell_random(seed: i64, (x, y): Cell, offset: i64) -> Random {
    let mut r = Random::new(seed + offset);
    Random::new(i64::from(x).wrapping_mul(r.long()) ^ i64::from(y).wrapping_mul(r.long()) ^ seed)
}

fn draw(r: &mut Random, [low, high]: [usize; 2]) -> usize {
    low + r.index(high - low + 1)
}
fn unit(r: &mut Random) -> f32 {
    r.bits(24) as f32 / 16777216.
}

impl Generator {
    pub(super) fn load(
        media: &Path,
        terrain: &str,
        defs: &HashMap<String, Definition>,
    ) -> io::Result<Self> {
        let file = media.join("lua/server/metazones/AnimalsPathConfig.lua");
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid animal path config {}", file.display()),
            )
        };
        let table = table_after(&text, "animals_path_config =").ok_or_else(invalid)?;
        let configs = table
            .array
            .iter()
            .map(|value| {
                let Value::Table(row) = value else {
                    return Err(invalid());
                };
                parse(row, defs).ok_or_else(invalid)
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Self {
            configs,
            seed: java_string_hash(terrain).into(),
            ..Default::default()
        })
    }

    // IsoMetaGrid registers the whole bounding box, including non-spawning
    // routes and feeding/rest zones, before procedural paths are attempted.
    pub(super) fn exclude_authored(&mut self, source: &str) {
        for line in source.lines().filter(|l| l.contains("type = \"Animal\"")) {
            let Some((raw, _)) = line
                .split_once("points = {")
                .and_then(|(_, v)| v.split_once('}'))
            else {
                continue;
            };
            let coords: Vec<_> = raw
                .split(',')
                .filter_map(|s| s.trim().parse::<i32>().ok())
                .collect();
            let vertices: Vec<_> = coords.chunks_exact(2).map(|p| [p[0], p[1]]).collect();
            if let Some(([x, y], [right, bottom])) = bounds_of(&vertices) {
                for cx in x.div_euclid(256)..=right.div_euclid(256) {
                    for cy in y.div_euclid(256)..=bottom.div_euclid(256) {
                        self.excluded.insert((cx, cy));
                    }
                }
            }
        }
    }

    fn generate(
        &self,
        cell: Cell,
        level: u8,
        mut eligible: impl FnMut(Tile) -> io::Result<bool>,
    ) -> io::Result<Vec<Route>> {
        let mut routes = vec![];
        if self.excluded.contains(&cell) || level == 1 {
            return Ok(routes);
        }
        let chance = match level {
            2 => 0.01,
            3 => 0.05,
            4 => 0.1,
            5 => 0.2,
            _ => 0.65,
        };
        let origin = [cell.0 * 256, cell.1 * 256];
        let mut boxes: Vec<(Tile, Tile)> = vec![];
        for (index, c) in self.configs.iter().enumerate() {
            let offset = java_string_hash(&c.kind).wrapping_add(index as i32) as i64;
            let mut r = cell_random(self.seed, cell, offset);
            'attempt: for attempt in 0..c.count {
                if unit(&mut r) > chance {
                    continue;
                }
                let mut center = || {
                    (c.radius[1] + r.index(256usize.saturating_sub(2 * c.radius[1]).max(1))) as f64
                };
                let center = [center(), center()];
                let count = draw(&mut r, c.points);
                let rotation = r.index(360);
                let mut vertices = vec![];
                let mut branches = vec![];
                for i in 0..count {
                    let radius = draw(&mut r, c.radius) as f64;
                    let angle = (360. / count as f64 * i as f64 + rotation as f64).to_radians();
                    let coord = |axis: usize, component: f64| {
                        let base = origin[axis];
                        (radius * component + center[axis] + base as f64)
                            .clamp((base + 1) as f64, (base + 254) as f64)
                            as i32
                    };
                    let pos = [coord(0, angle.cos()), coord(1, angle.sin())];
                    vertices.push(pos);
                    if unit(&mut r) < c.branch
                        || i + 2 == count && branches.is_empty()
                        || i + 1 == count && branches.len() == 1
                    {
                        // Dedicated getExtensionZone uses the integer directly as radians.
                        let angle = r.index(360) as f64;
                        let radius = draw(&mut r, c.extension) as f64;
                        branches.push([
                            pos,
                            [
                                pos[0] + (radius * angle.cos()) as i32,
                                pos[1] + (radius * angle.sin()) as i32,
                            ],
                        ]);
                    }
                }
                for &[x, y] in &vertices {
                    if boxes
                        .iter()
                        .any(|&([a, b], [u, v])| (a..u).contains(&x) && (b..v).contains(&y))
                        || !eligible([x, y])?
                    {
                        continue 'attempt;
                    }
                }
                let Some(rect) = bounds_of(&vertices) else {
                    continue;
                };
                boxes.push(rect);
                let seed = cell_random(self.seed, cell, offset).long() as u64 ^ attempt as u64;
                routes.push(Route {
                    kind: c.kind.clone(),
                    vertices,
                    branches,
                    seed,
                });
            }
        }
        Ok(routes)
    }
}

fn bounds_of(vertices: &[Tile]) -> Option<(Tile, Tile)> {
    let mut lo = *vertices.first()?;
    let mut hi = lo;
    for p in vertices {
        for i in 0..2 {
            lo[i] = lo[i].min(p[i]);
            hi[i] = hi[i].max(p[i]);
        }
    }
    Some((lo, hi))
}

fn cell_key((x, y): Cell) -> String {
    format!("m8:animal-paths:{x}:{y}")
}
fn extension_key((x, y): Cell) -> String {
    format!("m8:animal-branches:{x}:{y}")
}

impl Game {
    pub(in crate::game::animals) fn generate_animal_paths(&mut self, cell: Cell) -> io::Result<()> {
        let generator = &mut self.animals.paths;
        if generator.configs.is_empty() || generator.loaded.contains(&cell) {
            return Ok(());
        }
        let key = cell_key(cell);
        let routes: Vec<Route> = if let Some(bytes) = self.inventory.store().try_meta(&key)? {
            serde_json::from_slice(&bytes)?
        } else {
            let Some(forage) = self.foraging.as_mut() else {
                return Ok(());
            };
            let routes = if self
                .inventory
                .store()
                .try_meta(&extension_key(cell))?
                .is_some()
            {
                vec![]
            } else {
                generator.generate(cell, self.animals.rules.path_chance, |[x, y]| {
                    forage.animal_path_allowed(x, y)
                })?
            };
            // Persist empty decisions too. A change to AnimalPathChance must
            // only affect cells which have not yet been generated.
            let mut writes = vec![StoreWrite::put(
                Key::Meta(key),
                serde_json::to_vec(&routes)?,
            )];
            let mut spill = HashSet::new();
            for [start, end] in routes.iter().flat_map(|r| &r.branches) {
                // registerAnimalZone uses signed endpoint deltas for extensions.
                for cx in start[0] / 256..=end[0].div_euclid(256) {
                    for cy in start[1] / 256..=end[1].div_euclid(256) {
                        if (cx, cy) != cell && spill.insert((cx, cy)) {
                            writes
                                .push(StoreWrite::put(Key::Meta(extension_key((cx, cy))), vec![1]));
                        }
                    }
                }
            }
            self.inventory
                .apply_item_edits(&[], writes)
                .map_err(|_| io::Error::other("animal paths save failed"))?;
            routes
        };
        let mut staged = vec![];
        for (index, route) in routes.into_iter().enumerate() {
            let key = format!(
                "m8:migration:{}:generated:{}:{}:{index}",
                route.kind, cell.0, cell.1
            );
            if self.inventory.store().try_meta(&key)?.is_some() {
                continue;
            }
            let config = generator
                .configs
                .iter()
                .find(|c| c.kind == route.kind)
                .ok_or_else(|| io::Error::other("unknown saved migration species"))?;
            let points = route
                .vertices
                .into_iter()
                .map(|[x, y]| [x as f32, y as f32])
                .collect::<Vec<_>>();
            let mut rng = Rng::new(route.seed);
            let center_t = rng.below(1 << 24) as f32 / 16777216.;
            let center = super::point(&points, center_t)
                .ok_or_else(|| io::Error::other("invalid saved animal path"))?;
            staged.push(Group {
                key,
                center,
                center_t,
                points,
                definition: config.definition.clone(),
                seed: rng.next_u64(),
            });
        }
        for group in staged {
            let [x, y] = group.center;
            self.animals
                .migration
                .entry(animal_chunk_at(x.floor() as i32, y.floor() as i32))
                .or_default()
                .push(group);
        }
        generator.loaded.insert(cell);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::AnimalRules;
    #[test]
    fn stock_java_path_and_branch_coordinates_by_level() {
        let media = nec_game::find_media_dir().unwrap();
        let defs = super::super::definitions(
            &std::fs::read_to_string(
                media.join("lua/shared/Definitions/animal/MigrationGroupDefinitions.lua"),
            )
            .unwrap(),
        );
        let generator = Generator::load(&media, "route-probe", &defs).unwrap();
        let mut counts = [0; 6];
        let mut trace = String::new();
        // 42.23 dedicated generation loop with all vertices eligible,
        // Java Random, Java Rectangle.contains and server extension draws.
        for x in 36..44 {
            for level in 1..=6 {
                for r in generator.generate((x, 36), level, |_| Ok(true)).unwrap() {
                    counts[level as usize - 1] += 1;
                    let raw: Vec<_> = r.vertices.iter().flatten().copied().collect();
                    let branches = r
                        .branches
                        .iter()
                        .enumerate()
                        .map(|(i, b)| {
                            format!("{}{:?}", if i % 2 == 0 { "Eat" } else { "Sleep" }, b[1])
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    trace.push_str(&format!("{x},36,{level} {} {raw:?} [{branches}]", r.kind));
                }
            }
        }
        assert_eq!(counts, [0, 1, 4, 4, 5, 14]);
        assert_eq!(java_string_hash(&trace) as u32, 0x812251eb);
        assert!(generator
            .generate((36, 36), 6, |_| Ok(false))
            .unwrap()
            .is_empty());
        assert!(generator
            .generate((36, 36), 6, |_| Err(io::Error::other("missing band")))
            .is_err());
    }

    #[test]
    fn archived_stock_cell_geometry_including_eat_and_sleep_extensions() {
        let media = nec_game::find_media_dir().unwrap();
        let defs = super::super::definitions(
            &std::fs::read_to_string(
                media.join("lua/shared/Definitions/animal/MigrationGroupDefinitions.lua"),
            )
            .unwrap(),
        );
        let mut biomes =
            nec_game::foraging::biomes::BiomeZones::load(&media, "Muldraugh, KY").unwrap();
        // Unique positive terrain seed/cell samples from 42.23 map_animals.bin.
        // Hash normalized JSON of species, ordered vertices and sorted branches.
        let mut wrong = vec![];
        for (seed, level, cell, expected) in [
            ("AZGsTShQzUqnKbNS", 4, (250, 36), 0x2476a60a),
            ("LkmfuNnasXAyYTsy", 4, (41, 40), 0xc46162c3),
            ("LkmfuNnasXAyYTsy", 4, (42, 40), 0x13250a3e),
            ("BJcveuwmnNLrJRpo", 4, (43, 38), 0xa4dd62a1),
            ("ZHnUkqCnnzhRxHPY", 4, (43, 37), 0x7db3ccea),
            ("oBMaqZqjMHBJPoYR", 4, (49, 24), 0x52666f4c),
            ("OLYBpshjpUlYIOsh", 4, (41, 40), 0xb7e07729),
            ("PFtgkmSPNJzQtMeW", 4, (42, 41), 0x3c75e109),
            ("iizlUwFEStuIkGNo", 4, (43, 38), 0x1d2f1f42),
            ("yWQCDTsXDMKjHvdx", 4, (45, 34), 0xe21b657a),
        ] {
            let generator = Generator::load(&media, seed, &defs).unwrap();
            let paths = generator
                .generate(cell, level, |[x, y]| biomes.animal_path_allowed(x, y))
                .unwrap();
            let mut rows = vec![];
            for r in paths {
                let mut branches = r
                    .branches
                    .iter()
                    .enumerate()
                    .map(|(i, b)| (b[0], b[1], if i % 2 == 0 { "Eat" } else { "Sleep" }))
                    .collect::<Vec<_>>();
                branches.sort();
                rows.push((r.kind, r.vertices, branches));
            }
            rows.sort();
            let hash = java_string_hash(&serde_json::to_string(&rows).unwrap()) as u32;
            if hash != expected {
                wrong.push((cell, seed, hash, rows.len()));
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    #[test]
    fn installed_cells_obey_biome_and_authored_exclusions_and_survive_reopen() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let db = std::env::temp_dir().join(format!("paths-{}.db", crate::server_nanos()));
        let cell = (36, 36);
        let open = || {
            let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
                nec_persist::SqliteStore::open(&db).unwrap(),
            ));
            let mut game = Game::new(data.inventory(store, 41));
            game.set_world(data.world.clone());
            game.setup_m7_options("Seed=route-probe", None, Some(&media))
                .unwrap();
            assert_eq!(game.map_seed(), "route-probe");
            game.load_topology(Some(&media)).unwrap();
            game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
                .unwrap();
            game.load_foraging(Some(&media), &data.game_map, "", 41)
                .unwrap();
            (game, fail)
        };
        let saved = |game: &Game, cell| -> Vec<Route> {
            serde_json::from_slice(
                &game
                    .inventory
                    .store()
                    .try_meta(&cell_key(cell))
                    .unwrap()
                    .unwrap(),
            )
            .unwrap()
        };
        let (mut game, fail) = open();
        game.animals.rules.path_chance = 1;
        game.generate_animal_paths((37, 36)).unwrap();
        assert!(saved(&game, (37, 36)).is_empty());
        game.animals.rules.path_chance = 6;
        fail();
        assert!(game.generate_animal_paths(cell).is_err());
        assert!(!game.animals.paths.loaded.contains(&cell));
        assert!(game
            .inventory
            .store()
            .try_meta(&cell_key(cell))
            .unwrap()
            .is_none());
        game.generate_animal_paths(cell).unwrap();
        let snapshot = saved(&game, cell);
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].vertices[0], [9364, 9337]);
        assert_eq!(snapshot[0].branches[0], [[9364, 9337], [9372, 9352]]);
        assert!(game.animals.paths.excluded.contains(&(43, 36)));
        for (x, count) in [(37, 0), (40, 2), (41, 0), (42, 2), (43, 0)] {
            game.generate_animal_paths((x, 36)).unwrap();
            let paths = saved(&game, (x, 36));
            assert_eq!(paths.len(), count, "cell {x}");
            assert!(paths.iter().all(|route| route.kind == "rabbit"));
        }
        drop(game);
        let (mut reopened, fail) = open();
        reopened.animals.rules.path_chance = 1;
        reopened.generate_animal_paths(cell).unwrap();
        assert_eq!(saved(&reopened, cell), snapshot);
        let group = reopened
            .animals
            .migration
            .values()
            .flatten()
            .find(|g| g.key.contains(":generated:36:36:"))
            .unwrap()
            .clone();
        fail();
        assert!(group.populate(&mut reopened).is_err());
        assert!(reopened
            .inventory
            .store()
            .try_meta(&group.key)
            .unwrap()
            .is_none());
        group.populate(&mut reopened).unwrap();
        let ids = |g: &Game| {
            g.animals
                .records
                .iter()
                .filter(|(_, r)| r.spawn.starts_with(&group.key))
                .map(|(&id, _)| id)
                .collect::<HashSet<_>>()
        };
        let first = ids(&reopened);
        assert!(!first.is_empty());
        let tracks = serde_json::to_vec(&reopened.animals.tracks).unwrap();
        assert!(!reopened.animals.tracks.is_empty());
        drop(reopened);
        let (mut last, _) = open();
        last.animals.rules.path_chance = 6;
        for c in [cell, (37, 36)] {
            last.generate_animal_paths(c).unwrap();
        }
        assert!(saved(&last, (37, 36)).is_empty());
        assert!(!last
            .animals
            .migration
            .values()
            .flatten()
            .any(|g| g.key == group.key));
        assert_eq!(ids(&last), first);
        assert_eq!(serde_json::to_vec(&last.animals.tracks).unwrap(), tracks);
        drop(last);
        std::fs::remove_file(db).unwrap();
    }
}
