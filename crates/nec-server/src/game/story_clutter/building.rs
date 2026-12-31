//! Whole-building passes run independently of household selection.
mod station;
use super::*;
use nec_world::{ChunkSquare, WorldMap};
type Placement<'a> = (&'a str, (f32, f32, f32));
const WRITING: [&str; 7] = [
    "Base.Pen",
    "Base.Pencil",
    "Base.Crayons",
    "Base.RedPen",
    "Base.BluePen",
    "Base.Eraser",
    "Base.CorrectionFluid",
];
const BOOKS: [&str; 4] = [
    "Base.DoodleKids",
    "Base.Book_SchoolTextbook",
    "Base.Notebook",
    "Base.SheetPaper2",
];

pub(super) fn adjacent(world: &WorldMap, chunk: &Chunk, sq: &ChunkSquare, x: i32, y: i32) -> bool {
    let stands = |s: &ChunkSquare| world.tiles().is_walkable_floor(&s.sprites);
    chunk.squares.iter().any(|s| {
        s.z == sq.z
            && (s.x, s.y) != (sq.x, sq.y)
            && s.x.abs_diff(sq.x) <= 1
            && s.y.abs_diff(sq.y) <= 1
            && stands(s)
    }) || (-1..=1).any(|dx| {
        (-1..=1).any(|dy| {
            ((x + dx).div_euclid(8) != x.div_euclid(8) || (y + dy).div_euclid(8) != y.div_euclid(8))
                && world
                    .square(x + dx, y + dy, sq.z)
                    .as_ref()
                    .is_some_and(stands)
        })
    })
}

fn school(sq: &ChunkSquare, world: &WorldMap, rng: &mut Rng) -> Vec<Placement<'static>> {
    let tiles = world.tiles();
    let mut placed = Vec::new();
    if !sq.sprites.iter().any(|&s| tiles.water_source(s).is_some()) {
        for &s in &sq.sprites {
            let Some(m) = tiles.moveable_by_id(s) else {
                continue;
            };
            if tiles.containers_of(s).is_some()
                || m.get("BedType").is_some()
                || m.get("FluidContainer").is_some()
            {
                continue;
            }
            let height = |k| {
                m.get(k)
                    .and_then(|v| v.parse::<u8>().ok())
                    .unwrap_or_default() as f32
            };
            let h = (height("Surface") + height("ItemHeight")) / 96.;
            if h <= 0. || rng.below(3) != 0 {
                continue;
            }
            // Both switch statements have intentionally empty outcomes.
            for (pool, bound) in [(WRITING.as_slice(), 8), (BOOKS.as_slice(), 6)] {
                if let Some(&name) = pool.get(rng.below(bound) as usize) {
                    placed.push((name, (offset(rng), offset(rng), h)));
                }
            }
        }
    }
    if rng.below(50) == 0 {
        let i = rng.below(10) as usize;
        let name = if i < 4 { BOOKS[i] } else { WRITING[i - 4] };
        placed.push((name, (offset(rng), offset(rng), 0.)));
    }
    if rng.below(120) == 0 {
        placed.push(("Base.Bag_Schoolbag_Kids", (offset(rng), offset(rng), 0.)));
    }
    placed
}

impl Clutter {
    fn dorm<'a>(&'a self, sq: &ChunkSquare, world: &WorldMap, rng: &mut Rng) -> Vec<Placement<'a>> {
        let mut placed = Vec::new();
        if sq.sprites.len() > 3 {
            return placed;
        }
        for &s in &sq.sprites {
            let Some((h, _)) = world.tiles().story_table(s) else {
                continue;
            };
            if rng.below(3) != 0 {
                continue;
            }
            let facing = world
                .tiles()
                .moveable_by_id(s)
                .and_then(|m| m.get("Facing"));
            let count = if rng.below(3) == 0 { 2 } else { 1 };
            for _ in 0..count {
                let item = pick(&self.dorm, rng);
                let mut random = || rng.below(65536) as f32 / 65536.;
                let pos = match facing {
                    Some("E") => (0.42, 0.34 + 0.4 * random(), h),
                    Some("W") => (0.64, 0.34 + 0.4 * random(), h),
                    Some("N") => (0.44 + 0.2 * random(), 0.67, h),
                    Some("S") => (0.44 + 0.2 * random(), 0.42, h),
                    _ => (offset(rng), offset(rng), h),
                };
                placed.push((item, pos));
            }
        }
        placed
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Pass {
    Campus,
    Farm,
    Station,
}

impl Pass {
    fn room(name: &str) -> Option<Self> {
        match name {
            "policeswat" => Some(Self::Station),
            "classroom" | "livingroom" => Some(Self::Campus),
            "barn" | "stables" | "farmstorage" => Some(Self::Farm),
            _ => None,
        }
    }

    fn key(self, id: nec_world::BuildingId) -> String {
        let kind = match self {
            Self::Station => "station",
            Self::Campus => "campus",
            Self::Farm => "farm",
        };
        format!("story:{kind}:{}:{}:{}", id.cell.0, id.cell.1, id.index)
    }

    fn seed(self) -> u64 {
        match self {
            Self::Campus => 0x63616d707573,
            Self::Farm => 0x6661726d,
            Self::Station => 0x73746174696f6e,
        }
    }
}

// IsoObject.addItemToObjectSurface uses different offsets than RBDorm.
fn farm_position(facing: Option<&str>, height: f32, rng: &mut Rng) -> (f32, f32, f32) {
    let mut between = |low: f32, high: f32| low + (high - low) * (rng.below(65536) as f32 / 65536.);
    match facing {
        Some("E") => (between(0.4, 0.42), between(0.19, 0.34), height),
        Some("W") => (between(0.6, 0.64), between(0.19, 0.34), height),
        Some("N") => (between(0.44, 0.64), 0.67, height),
        Some("S") => (between(0.44, 0.64), 0.42, height),
        _ => (offset(rng), offset(rng), height),
    }
}

impl Clutter {
    fn farm<'a>(&'a self, sq: &ChunkSquare, world: &WorldMap, rng: &mut Rng) -> Vec<Placement<'a>> {
        let pool = match sq.room.as_deref() {
            Some("barn" | "stables") => &self.barn,
            Some("farmstorage") => &self.farm_storage,
            _ => return Vec::new(),
        };
        let mut placed = Vec::new();
        if sq.sprites.len() <= 3 {
            for &sprite in &sq.sprites {
                let Some((height, _)) = world.tiles().story_table(sprite) else {
                    continue;
                };
                if rng.below(3) == 0 {
                    let facing = world
                        .tiles()
                        .moveable_by_id(sprite)
                        .and_then(|m| m.get("Facing"));
                    placed.push((pick(pool, rng), farm_position(facing, height, rng)));
                }
            }
        }
        placed
    }
}

impl Game {
    // BuildingDef includes the one-square border around each room.
    pub(in crate::game) fn story_fully_loaded(&self, rooms: &[(usize, nec_world::Room)]) -> bool {
        rooms.iter().all(|(_, room)| {
            room.rectangles.iter().all(|&(a, b, w, h)| {
                ((a - 1).div_euclid(64)..=(a + w).div_euclid(64)).all(|cx| {
                    ((b - 1).div_euclid(64)..=(b + h).div_euclid(64))
                        .all(|cy| self.server_cell_loaded(cx * 64, cy * 64))
                })
            })
        })
    }

    /// Check at the time of discovery. A newly arrived player can see rooms
    /// before the first outgoing chunk even when the building is fully loaded.
    pub(in crate::game) fn stage_story_discovery(
        &self,
        id: nec_world::BuildingId,
        rooms: &[(usize, nec_world::Room)],
        writes: &mut Vec<StoreWrite>,
    ) -> io::Result<()> {
        if self.clutter.dorm.is_empty() || self.story_fully_loaded(rooms) {
            return Ok(());
        }
        let school = rooms.iter().any(|(_, r)| r.name == "classroom");
        let dorm = rooms.iter().any(|(_, r)| r.name == "livingroom") && {
            let rects = rooms.iter().flat_map(|(_, r)| r.rectangles.iter());
            let x = rects.clone().map(|r| r.0).min();
            let y = rects.map(|r| r.1).min();
            x.zip(y).is_some_and(|(x, y)| self.university_at(x, y))
        };
        let farm = rooms
            .iter()
            .any(|(_, r)| Pass::room(&r.name) == Some(Pass::Farm));
        let station = rooms.iter().any(|(_, r)| r.name == "policeswat");
        for (pass, eligible) in [
            (Pass::Campus, school || dorm),
            (Pass::Farm, farm),
            (Pass::Station, station),
        ] {
            if !eligible {
                continue;
            }
            let key = pass.key(id);
            if self.inventory.store().try_meta(&key)?.is_none() {
                writes.push(StoreWrite::put(Key::Meta(key), vec![2]));
            }
        }
        Ok(())
    }

    pub(super) fn prepare_building_items(
        &mut self,
        wx: i32,
        wy: i32,
        chunk: &Chunk,
    ) -> io::Result<()> {
        let Some(world) = &self.map.clone() else {
            return Ok(());
        };
        if self.clutter.dorm.is_empty() {
            return Ok(());
        }
        let mut squares = chunk
            .squares
            .iter()
            .filter(|s| !s.stock_nature && s.room.as_deref().and_then(Pass::room).is_some())
            .peekable();
        if squares.peek().is_none() {
            return Ok(());
        }
        let mut seen = std::collections::HashSet::new();
        for sq in squares {
            let (x, y, z) = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y), sq.z);
            let Some(id) = world.building_id_at(x, y, z) else {
                continue;
            };
            let Some(pass) = sq.room.as_deref().and_then(Pass::room) else {
                continue;
            };
            if !seen.insert((id, pass)) {
                continue;
            }
            let uni = pass == Pass::Campus
                && world
                    .building_bounds_at(x, y, z)
                    .is_some_and(|(a, b, _, _)| self.university_at(a, b));
            if !uni && sq.room.as_deref() == Some("livingroom") {
                seen.remove(&(id, pass));
                continue;
            }
            let key = pass.key(id);
            if self.inventory.store().try_meta(&key)?.is_some() {
                continue;
            }
            let rooms = world.building_rooms(id);
            if rooms.len() > 500 {
                continue;
            }
            if !self.story_fully_loaded(&rooms) {
                continue;
            }
            let mut chunks = std::collections::BTreeSet::new();
            for (_, room) in &rooms {
                for &(a, b, w, h) in &room.rectangles {
                    if Pass::room(&room.name) == Some(pass) && (room.name != "livingroom" || uni) {
                        for cx in a.div_euclid(8)..=(a + w - 1).div_euclid(8) {
                            for cy in b.div_euclid(8)..=(b + h - 1).div_euclid(8) {
                                chunks.insert((cx, cy));
                            }
                        }
                    }
                }
            }
            let mut edits = Vec::new();
            let mut offsets = HashMap::new();
            let mut fills = HashMap::new();
            for (wx, wy) in chunks {
                let Some(chunk) = world.chunk(wx, wy) else {
                    continue;
                };
                let mut rng =
                    Rng::new(self.zombie_seed ^ pass.seed() ^ ((wx as u64) << 32) ^ wy as u64);
                for sq in &chunk.squares {
                    let classroom = sq.room.as_deref() == Some("classroom");
                    if sq.room.as_deref().and_then(Pass::room) != Some(pass)
                        || (!uni && sq.room.as_deref() == Some("livingroom"))
                    {
                        continue;
                    }
                    let (x, y, z) = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y), sq.z);
                    if world.building_id_at(x, y, z) != Some(id) {
                        continue;
                    }
                    if (0..sq.sprites.len())
                        .any(|i| self.fires.burnt_sprite((x, y, z), i).is_some())
                    {
                        continue;
                    }
                    let placed = if pass == Pass::Station {
                        Vec::new()
                    } else if pass == Pass::Farm {
                        self.clutter.farm(sq, world, &mut rng)
                    } else if classroom {
                        if !adjacent(world, &chunk, sq, x, y) {
                            continue;
                        }
                        school(sq, world, &mut rng)
                    } else {
                        self.clutter.dorm(sq, world, &mut rng)
                    };
                    let display = if pass == Pass::Station {
                        station::display(sq, world, &mut rng)
                    } else {
                        Vec::new()
                    };
                    let drops = placed
                        .into_iter()
                        .map(|(name, pos)| (name, pos, None))
                        .chain(
                            display
                                .into_iter()
                                .map(|d| (d.name, d.position, Some(d.rotation))),
                        );
                    for (name, pos, rotation) in drops {
                        if pass != Pass::Station
                            && !self.inventory.story_item_allowed(&self.sandbox, name)
                        {
                            continue;
                        }
                        let Some(reg) = self.inventory.catalog().lookup(name) else {
                            continue;
                        };
                        let id = self.inventory.allocate_container_id();
                        let Some(item) = self.inventory.build_table_item(reg, id) else {
                            continue;
                        };
                        if item.bag().is_some() {
                            fills.insert(id, nec_game::inventory::SceneBag::Ground([x as f32, y as f32, z as f32]));
                        }
                        let mut item = item;
                        if pass == Pass::Farm {
                            if let Some(mut bag) = item.bag() {
                                bag.contents.explored = true;
                                if let Some(filled) = item.with_bag(&bag) {
                                    item = filled;
                                }
                            }
                            if let Some(info) = self.inventory.catalog().info(reg) {
                                let script = &info.script;
                                if script.tags.iter().any(|tag| {
                                    tag.rsplit(':')
                                        .next()
                                        .is_some_and(|s| s.eq_ignore_ascii_case("showcondition"))
                                }) {
                                    let condition =
                                        rng.below(u32::from(script.condition_max) + 1).max(1);
                                    let _ = item.set_condition(condition as u8);
                                }
                            }
                        }
                        if let Some(axes) = rotation {
                            item.set_world_rotation(axes)
                                .ok_or_else(|| io::Error::other("station item rotation"))?;
                        } else {
                            let _ = item.set_world_z_rotation(rng.below(360) as f32);
                        }
                        offsets.insert(id, pos);
                        edits.push(ItemEdit {
                            container: ContainerId::Floor {
                                x,
                                y,
                                z: z as i8,
                                squares: Vec::new(),
                            },
                            remove: None,
                            insert: Some(item),
                        });
                    }
                }
            }
            let records = vec![StoreWrite::put(Key::Meta(key), vec![1])];
            self.commit_clutter(&mut edits, &fills, records, &offsets)
                .map_err(|e| io::Error::other(format!("building items: {e:?}")))?;
        }
        Ok(())
    }
}

#[test]
fn campus_items_use_map_zones_and_fill_schoolbags_once() {
    use crate::game::animals::AnimalRules;
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
    game.set_world(data.world.clone());
    game.clutter = Clutter::load(&media).unwrap();
    game.load_animals(Some(&media), "Muldraugh, KY", AnimalRules::default())
        .unwrap();
    assert!(game.university_at(12325, 2241));
    assert!(!game.university_at(10744, 9410));
    // Loading just the northern end of the university leaves the far edge unseen.
    game.positions.insert(1, (12390., 2213., 0.));
    let wx = 12382 / 8;
    let wy = 2203 / 8;
    let chunk = data.world.chunk(wx, wy).unwrap();
    game.prepare_building_items(wx, wy, &chunk).unwrap();
    let building = data.world.building_id_at(12382, 2203, 0).unwrap();
    let key = format!(
        "story:campus:{}:{}:{}",
        building.cell.0, building.cell.1, building.index
    );
    assert_eq!(game.inventory.store().meta(&key), None);
    game.observe_rooms(1, (12382., 2203., 0.)).unwrap();
    game.positions.insert(1, (12385., 2260., 0.));
    game.prepare_building_items(wx, wy, &chunk).unwrap();
    assert_eq!(game.inventory.store().meta(&key), Some(vec![2]));
    assert!(game.inventory.floor_items_in_chunk(wx, wy).is_empty());
    game.positions.insert(1, (12332., 2271., 0.));
    game.observe_rooms(1, (12334., 2274., 0.)).unwrap();
    let mut counts = [0; 2];
    for (group, x, y) in [(0, 10645, 9905), (1, 12332, 2271), (2, 10744, 9410)] {
        game.positions.insert(1, (x as f32, y as f32, 0.));
        for wx in x / 8 - 2..=x / 8 + 2 {
            for wy in y / 8 - 2..=y / 8 + 2 {
                let Some(chunk) = data.world.chunk(wx, wy) else {
                    continue;
                };
                game.prepare_building_items(wx, wy, &chunk).unwrap();
                let floor = game.inventory.floor_items_in_chunk(wx, wy);
                if group == 2 {
                    assert!(floor.is_empty());
                    continue;
                }
                for (_, items) in &floor {
                    for item in items {
                        assert!(item.ignore_remove_sandbox);
                        let (u, v, h) = item.offset;
                        if group == 0 {
                            assert!((0.4..0.8).contains(&u) && (0.4..0.8).contains(&v));
                        } else {
                            assert!(h > 0.);
                        }
                        counts[group] += 1;
                    }
                }
                game.prepare_building_items(wx, wy, &chunk).unwrap();
                assert_eq!(floor, game.inventory.floor_items_in_chunk(wx, wy));
            }
        }
    }
    assert!(counts.iter().all(|n| *n > 0), "{counts:?}");
    let reg = game
        .inventory
        .catalog()
        .lookup("Base.Bag_Schoolbag_Kids")
        .unwrap();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..32 {
        let id = game.inventory.allocate_container_id();
        let item = game.inventory.build_table_item(reg, id).unwrap();
        let full = game.inventory.fill_story_bag(item, [10642., 9903., 0.]);
        assert_eq!(full.id(), id);
        for child in full.bag().unwrap().contents.items {
            assert_ne!(child.id(), id);
            assert!(seen.insert(child.id()));
        }
    }
    assert!(!seen.is_empty());
}

#[test]
fn farm_tables_follow_stock_faces_and_use_the_correct_pool() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 77));
    game.set_world(data.world.clone());
    game.clutter = Clutter::load(&media).unwrap();
    let mut fixture = None;
    for (x, y, room) in [(4033, 10773, "barn"), (8065, 11905, "farmstorage")] {
        game.positions.insert(1, (x as f32, y as f32, 0.));
        let mut count = 0;
        for wx in x / 8 - 2..=x / 8 + 2 {
            for wy in y / 8 - 2..=y / 8 + 2 {
                let Some(chunk) = data.world.chunk(wx, wy) else {
                    continue;
                };
                game.prepare_building_items(wx, wy, &chunk).unwrap();
                let floor = game.inventory.floor_items_in_chunk(wx, wy);
                for ((a, b, z), items) in &floor {
                    let sq = chunk
                        .squares
                        .iter()
                        .find(|s| (s.x, s.y, s.z) == (*a, *b, i32::from(*z)))
                        .unwrap();
                    if sq.room.as_deref() != Some(room) {
                        continue;
                    }
                    assert!(sq.sprites.len() <= 3);
                    fixture = Some(sq.clone());
                    let pool = if room == "barn" {
                        &game.clutter.barn
                    } else {
                        &game.clutter.farm_storage
                    };
                    for item in items {
                        count += 1;
                        assert!(item.ignore_remove_sandbox);
                        assert!(pool.iter().any(|name| game.inventory.catalog().lookup(name)
                            == Some(item.record.registry_id())));
                        assert!(sq.sprites.iter().any(|&s| data
                            .world
                            .tiles()
                            .story_table(s)
                            .is_some_and(|(h, _)| h == item.offset.2)));
                    }
                }
                game.prepare_building_items(wx, wy, &chunk).unwrap();
                assert_eq!(floor, game.inventory.floor_items_in_chunk(wx, wy));
            }
        }
        assert!(count > 0, "{room}");
    }
    let mut sq = fixture.unwrap();
    let mut rng = Rng::new(109);
    let mut picks = 0;
    for _ in 0..256 {
        let seed = rng.below(1_000_000) as u64 + 1;
        sq.room = Some("stables".into());
        let stable = game.clutter.farm(&sq, &data.world, &mut Rng::new(seed));
        sq.room = Some("barn".into());
        assert_eq!(
            stable,
            game.clutter.farm(&sq, &data.world, &mut Rng::new(seed))
        );
        picks += stable.len();
        for dir in ["E", "W", "N", "S", ""] {
            let (u, v, h) = farm_position(Some(dir), 0.25, &mut rng);
            assert_eq!(h, 0.25);
            assert!(match dir {
                "E" => (0.4..0.42).contains(&u) && (0.19..0.34).contains(&v),
                "W" => (0.6..0.64).contains(&u) && (0.19..0.34).contains(&v),
                "N" => (0.44..0.64).contains(&u) && v == 0.67,
                "S" => (0.44..0.64).contains(&u) && v == 0.42,
                _ => (0.4..0.8).contains(&u) && (0.4..0.8).contains(&v),
            });
        }
    }
    assert!(picks > 0);
    // Installed lots use the singular name. RBBarn explicitly matches the plural.
    assert_eq!(
        data.world.square(7108, 9094, 0).unwrap().room.as_deref(),
        Some("stable")
    );
    assert!(Pass::room("stable").is_none());
    assert!(Pass::room("stables") == Some(Pass::Farm));
    sq.room = Some("stable".into());
    for _ in 0..64 {
        assert!(game.clutter.farm(&sq, &data.world, &mut rng).is_empty());
    }
    sq.room = Some("barn".into());
    sq.sprites.resize(4, sq.sprites[0]);
    for _ in 0..64 {
        assert!(game.clutter.farm(&sq, &data.world, &mut rng).is_empty());
    }
}
