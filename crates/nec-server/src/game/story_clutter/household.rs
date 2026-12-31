//! RBBasic loose items. Keep the floor records and the visited marker atomic.
mod tables;
use super::*;
use nec_world::{ChunkSquare, TileTable};

type Position = (f32, f32, f32);

fn place(facing: &str, slot: usize, pool: &str, rng: &mut Rng) -> (f32, f32) {
    let t = rng.below(65536) as f32 / 65536.;
    match pool {
        "KitchenStove" => match facing {
            "W" => (0.5703125, [0.8046875, 0.2578125][slot]),
            "E" => (0.5, [0.7890625, 0.1875][slot]),
            "S" => ([0.3125, 0.875][slot], 0.53125),
            _ => ([0.3203, 0.8907][slot], 0.523475),
        },
        "KitchenSink" | "BathroomSink" => match facing {
            "S" => [
                (0.71875, 0.125),
                (0.0935, 0.21875),
                (0.1328125, 0.589375),
                (0.7890625, 0.589375),
            ][slot],
            "N" => [
                (0.921875, 0.921875),
                (0.1640625, 0.8984375),
                (0.021875, 0.5),
                (0.8671875, 0.5),
            ][slot],
            "E" => [
                (0.234375, 0.859375),
                (0.59375, 0.875),
                (0.53125, 0.125),
                (0.210937, 0.1328125),
            ][slot],
            _ => [
                (0.515625, 0.109375),
                (0.578125, 0.890625),
                (0.8828125, 0.8984375),
                (0.8671875, 0.1653125),
            ][slot],
        },
        "KitchenCounter" => match facing {
            "S" => ([0.138, 0.383, 0.633, 0.78][slot], 0.2 + t * 0.323),
            "N" => ([0.133, 0.38, 0.625, 0.92][slot], 0.53125 + t * 0.40625),
            "E" => (0.226 + t * 0.367, [0.14, 0.33, 0.64, 0.92][slot]),
            _ => (
                0.5859375 + t * 0.3140625,
                [0.21875, 0.421875, 0.71, 0.9175][slot],
            ),
        },
        "Pillow" => match facing {
            "E" => (0.42, 0.19 + t * 0.15),
            "W" => (0.64, 0.19 + t * 0.15),
            "S" => (0.44 + t * 0.2, 0.42),
            _ => (0.44 + t * 0.2, 0.67),
        },
        _ => (offset(rng), offset(rng)),
    }
}

type DropSpec<'a> = (&'a str, Position, Option<u32>);

fn on_surface(face: &str, rng: &mut Rng) -> (f32, f32) {
    let mut t = || rng.below(65536) as f32 / 65536.;
    match face {
        "E" => (0.4 + t() * 0.02, 0.19 + t() * 0.15),
        "W" => (0.6 + t() * 0.04, 0.19 + t() * 0.15),
        "N" => (0.44 + t() * 0.2, 0.67),
        "S" => (0.44 + t() * 0.2, 0.42),
        _ => (offset(rng), offset(rng)),
    }
}

fn table_draw(
    room: &str,
    objects: usize,
    container: Option<&str>,
    non_bed_desk: bool,
    rng: &mut Rng,
) -> Option<(&'static str, usize)> {
    match room {
        "garage" | "garageStorage" | "hall" if objects <= 3 && rng.below(3) == 0 => Some((
            if room == "hall" {
                "Hall"
            } else {
                "GarageStorage"
            },
            1,
        )),
        "grocery" | "gigamart" if objects == 2 && container.is_some() && rng.below(100) < 20 => {
            Some(("Grocery", if rng.below(100) < 40 { 2 } else { 1 }))
        }
        "judgematthassset" if non_bed_desk && rng.below(100) < 80 => {
            Some(("Judge", if rng.below(100) < 50 { 3 } else { 1 }))
        }
        _ => None,
    }
}

impl Clutter {
    fn bedroom_item(&self, pool: &str, rng: &mut Rng) -> &str {
        match pool {
            "Kid" if rng.below(100) == 0 => "Base.SpiffoBig",
            "Sidetable" if rng.below(10) == 0 => pick(&self.home["Watch"], rng),
            _ => pick(&self.home[pool], rng),
        }
    }

    fn side_items<'a>(
        &'a self,
        tiles: &TileTable,
        sq: &ChunkSquare,
        room: &str,
        blocked: bool,
        rng: &mut Rng,
    ) -> Vec<DropSpec<'a>> {
        let mut results = Vec::new();
        let mut sink_done = false;
        let mut counter_done = false;
        for &id in &sq.sprites {
            let kind = tiles.containers_of(id).and_then(|c| c.primary.as_deref());
            let m = tiles.moveable_by_id(id);
            let face = m.and_then(|m| m.get("Facing")).unwrap_or("");
            let table = tiles.story_table(id);
            if room == "laundry" {
                let counter = kind == Some("counter");
                let sink = tiles.is_sink_sprite(id);
                let layout = if !sink_done && sink && rng.below(4) == 0 {
                    if face.is_empty() {
                        continue;
                    }
                    sink_done = true;
                    Some(("KitchenSink", 3))
                } else if !counter_done
                    && counter
                    && rng.below(6) == 0
                    && !blocked
                    && !face.is_empty()
                {
                    counter_done = true;
                    Some(("KitchenCounter", 4))
                } else {
                    None
                };
                let pool = &self.home["LaundryRoom"];
                if let Some((layout, max)) = layout {
                    let height = |key| {
                        m.and_then(|v| v.get(key))
                            .and_then(|s| s.parse::<u8>().ok())
                            .unwrap_or_default() as f32
                    };
                    let h = (height("Surface") + height("ItemHeight")) / 96.;
                    let mut slots = vec![0, 1, 2, 3];
                    let mut names: Vec<_> = pool.iter().map(String::as_str).collect();
                    for _ in 0..=rng.below(max) {
                        if names.is_empty() {
                            break;
                        }
                        let name = names[rng.below(names.len() as u32) as usize];
                        names.retain(|n| *n != name);
                        let slot = slots.swap_remove(rng.below(slots.len() as u32) as usize);
                        let (u, v) = place(face, slot, layout, rng);
                        results.push((name, (u, v, h), None));
                    }
                } else if let Some((h, _)) = table {
                    if !counter && sq.sprites.len() <= 3 && rng.below(3) == 0 {
                        let (u, v) = on_surface(face, rng);
                        results.push((pick(pool, rng), (u, v, h), None));
                    }
                }
            } else if let Some((h, desk)) = table {
                if let Some((pool, n)) = table_draw(room, sq.sprites.len(), kind, desk, rng) {
                    for _ in 0..n {
                        let (u, v) = if matches!(pool, "Hall" | "GarageStorage") {
                            on_surface(face, rng)
                        } else {
                            (offset(rng), offset(rng))
                        };
                        results.push((pick(&self.home[pool], rng), (u, v, h), None));
                    }
                }
            }
        }
        results
    }

    fn household<'a>(
        &'a self,
        tiles: &TileTable,
        sq: &ChunkSquare,
        kids: bool,
        rng: &mut Rng,
    ) -> Vec<DropSpec<'a>> {
        let mut results = Vec::new();
        let kind = |id| tiles.containers_of(id).and_then(|c| c.primary.as_deref());
        let room = if kids {
            "bedroom"
        } else {
            sq.room.as_deref().unwrap_or("")
        };
        let blocked = sq.sprites.iter().any(|id| {
            tiles.is_sink_sprite(*id)
                || tiles.moveable_by_id(*id).is_some_and(|m| {
                    m.get("CustomName").is_some_and(|s| s.contains("Sink"))
                        || m.get("signal").is_some()
                })
                || matches!(kind(*id), Some("stove" | "microwave"))
        });
        if matches!(
            room,
            "garage"
                | "garageStorage"
                | "hall"
                | "laundry"
                | "grocery"
                | "gigamart"
                | "judgematthassset"
        ) {
            return self.side_items(tiles, sq, room, blocked, rng);
        }
        for &id in &sq.sprites {
            let Some(m) = tiles.moveable_by_id(id) else {
                continue;
            };
            let face = m.get("Facing").unwrap_or("");
            let custom = m.get("CustomName").unwrap_or("");
            let surface = |k| {
                m.get(k)
                    .and_then(|s| s.parse::<u8>().ok())
                    .unwrap_or_default() as f32
            };
            let h = (surface("Surface") + surface("ItemHeight")) / 96.;
            if room == "bathroom"
                && custom.contains("Toilet")
                && !face.is_empty()
                && rng.below(5) == 0
            {
                let item = if rng.below(10) == 0 {
                    "Base.ToiletPaper"
                } else if rng.below(2) == 0 {
                    "Base.Plunger"
                } else {
                    "Base.ToiletBrush"
                };
                let other = if rng.below(2) == 0 { 0.16 } else { 0.84 };
                let (u, v) = match face {
                    "W" => (0.84, other),
                    "N" => (other, 0.84),
                    "E" => (0.16, 0.84),
                    _ => (0.84, 0.16),
                };
                results.push((item, (u, v, 0.), None));
                break;
            }
            if h <= 0. {
                continue;
            }
            let pool = match room {
                "livingroom"
                    if !blocked
                        && h < 30. / 96.
                        && m.get("BedType").is_none()
                        && rng.below(5) == 0 =>
                {
                    "Livingroom"
                }
                "bedroom"
                    if !face.is_empty() && kind(id) == Some("sidetable") && rng.below(7) == 0 =>
                {
                    if kids {
                        "Kid"
                    } else {
                        "Sidetable"
                    }
                }
                "bedroom"
                    if m.get("BedType").is_some()
                        && tiles
                            .name_of(id)
                            .is_some_and(|(s, _)| s.contains("bedding")) =>
                {
                    let pillow = m
                        .get("SpriteGridPos")
                        .and_then(|g| g.split_once(','))
                        .is_some_and(|(x, y)| {
                            matches!(
                                (face, x.trim(), y.trim()),
                                ("E", "0", _) | ("W", "1", _) | ("N", _, "1") | ("S", _, "0")
                            )
                        });
                    if rng.below(if pillow { 3 } else { 7 }) != 0 {
                        continue;
                    }
                    if pillow {
                        let special = rng.below(if kids { 20 } else { 100 }) == 0;
                        let name = if special {
                            self.bedroom_item(if kids { "Kid" } else { "Pillow" }, rng)
                        } else {
                            "Base.Pillow"
                        };
                        let (u, mut v) = place(face, 0, "Pillow", rng);
                        if kids && matches!(face, "E" | "W") {
                            v = 0.34 + rng.below(400) as f32 / 1000.;
                        }
                        let rotation = match face {
                            "E" => 85,
                            "W" => 265,
                            "S" => 175,
                            _ => 355,
                        } + rng.below(10);
                        results.push((name, (u, v, h), Some(rotation)));
                        break;
                    } else if kids && rng.below(3) == 0 {
                        "Kid"
                    } else {
                        "Bed"
                    }
                }
                "kitchen" | "bathroom" if !face.is_empty() => {
                    let bath = room == "bathroom";
                    if custom.contains("Sink") && rng.below(if bath { 5 } else { 400 }) == 0 {
                        if bath {
                            "BathroomSink"
                        } else {
                            "KitchenSink"
                        }
                    } else if !blocked
                        && kind(id) == Some("counter")
                        && rng.below(if bath { 5 } else { 6 }) == 0
                    {
                        if bath {
                            "BathroomSink"
                        } else {
                            "KitchenCounter"
                        }
                    } else if !bath && kind(id) == Some("stove") && rng.below(4) == 0 {
                        "KitchenStove"
                    } else {
                        continue;
                    }
                }
                _ => continue,
            };
            if room == "bedroom" {
                let (u, v) = on_surface(face, rng);
                results.push((self.bedroom_item(pool, rng), (u, v, h), None));
                break;
            }
            let max = match pool {
                "KitchenSink" | "BathroomSink" => 3,
                "KitchenCounter" => 4,
                _ => 1,
            };
            let mut slots: Vec<_> = (0..if pool == "KitchenStove" { 2 } else { 4 }).collect();
            let mut items: Vec<_> = self.home[pool].iter().map(String::as_str).collect();
            for _ in 0..=rng.below(max) {
                if items.is_empty() {
                    break;
                }
                let name = items[rng.below(items.len() as u32) as usize];
                items.retain(|v| *v != name);
                let slot = slots.swap_remove(rng.below(slots.len() as u32) as usize);
                let (u, v) = place(face, slot, pool, rng);
                results.push((name, (u, v, h), None));
            }
            break;
        }
        results
    }
}

pub(in crate::game) fn story_item(
    inv: &nec_game::inventory::Inventory,
    name: &str,
    id: i32,
    cooked: bool,
) -> Option<nec_proto::item::ItemRecord> {
    let mut item = inv.story_prop(name, id)?;
    if cooked {
        let mut food = item.food()?;
        food.cooked = true;
        item = item.with_food(&food)?;
    }
    Some(item)
}

impl Game {
    fn clear_table_sites(
        &self,
        world: &nec_world::WorldMap,
        current: (i32, i32),
        level: i32,
        scene: &[tables::Placement],
    ) -> io::Result<bool> {
        // Never retrofit a previously streamed chunk in an older save.
        let mut checked = std::collections::HashSet::new();
        for p in scene {
            let (x, y) = p.square;
            if !checked.insert(p.square) {
                continue;
            }
            let chunk = (x.div_euclid(8), y.div_euclid(8));
            let (cx, cy) = chunk;
            if chunk != current
                && self
                    .inventory
                    .store()
                    .try_meta(&format!("story:house:{cx}:{cy}"))?
                    .is_some()
            {
                return Ok(false);
            }
            let occupied =
                self.inventory
                    .floor_items_in_chunk(cx, cy)
                    .iter()
                    .any(|((u, v, l), _)| {
                        (
                            cx * 8 + i32::from(*u),
                            cy * 8 + i32::from(*v),
                            i32::from(*l),
                        ) == (x, y, level)
                    });
            if occupied
                || world.square(x, y, level).is_none_or(|sq| {
                    (0..sq.sprites.len())
                        .any(|i| self.fires.burnt_sprite((x, y, level), i).is_some())
                })
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub(crate) fn prepare_house_items(
        &mut self,
        wx: i32,
        wy: i32,
        chunk: &Chunk,
    ) -> io::Result<()> {
        let Some(world) = self.map.clone() else {
            return Ok(());
        };
        if self.clutter.home.is_empty() || self.sandbox.survivor_house_chance == 1 {
            return Ok(());
        }
        let mut squares = chunk
            .squares
            .iter()
            .filter(|s| {
                s.sprites.len() > 1
                    && matches!(
                        s.room.as_deref(),
                        Some(
                            "kitchen"
                                | "bathroom"
                                | "bedroom"
                                | "livingroom"
                                | "kidsbedroom"
                                | "garage"
                                | "garageStorage"
                                | "hall"
                                | "laundry"
                                | "grocery"
                                | "gigamart"
                                | "judgematthassset"
                        )
                    )
            })
            .peekable();
        if squares.peek().is_none() {
            return Ok(());
        }
        let marker = format!("story:house:{wx}:{wy}");
        if self.inventory.store().try_meta(&marker)?.is_some() {
            return Ok(());
        }
        let existing = self.inventory.floor_items_in_chunk(wx, wy);
        let mut rng = Rng::new(self.zombie_seed ^ 0x686f757365 ^ ((wx as u64) << 32) ^ wy as u64);
        let mut edits = Vec::new();
        let mut positions = HashMap::new();
        let mut fills = HashMap::new();
        let mut houses = HashMap::new();
        let mut children = HashMap::new();
        let mut selected = std::collections::HashSet::new();
        let mut records = vec![StoreWrite::put(Key::Meta(marker), vec![1])];
        for sq in squares {
            let (x, y, z) = (wx * 8 + i32::from(sq.x), wy * 8 + i32::from(sq.y), sq.z);
            let Some(id) = world.building_id_at(x, y, z) else {
                continue;
            };
            if let std::collections::hash_map::Entry::Vacant(e) = houses.entry(id) {
                e.insert(self.basic_house(&world, id)?);
            }
            if !houses[&id]
                || existing
                    .iter()
                    .any(|((sx, sy, sz), _)| (*sx, *sy, i32::from(*sz)) == (sq.x, sq.y, z))
                || (0..sq.sprites.len()).any(|i| self.fires.burnt_sprite((x, y, z), i).is_some())
            {
                continue;
            }
            let kids = sq.room.as_deref() == Some("kidsbedroom")
                || (sq.room.as_deref() == Some("bedroom")
                    && world.room_id_at(x, y, z).is_some_and(|(_, idx)| {
                        children
                            .entry(id)
                            .or_insert_with(|| self.child_rooms(&world, id))
                            .contains(&idx)
                    }));
            let ordinary = self.clutter.household(world.tiles(), sq, kids, &mut rng);
            let mut scene_items = Vec::new();
            if selected.insert(id) {
                let key = format!("story:table:{}:{}:{}", id.cell.0, id.cell.1, id.index);
                if self.inventory.store().try_meta(&key)?.is_none() {
                    if let Some((level, scene)) = tables::building(&world, id, self.zombie_seed) {
                        if self.clear_table_sites(&world, (wx, wy), level, &scene)? {
                            scene_items.extend(scene.into_iter().map(|p| {
                                ((p.square.0, p.square.1, level), p.drop, p.cooked, false)
                            }));
                        }
                    }
                    records.push(StoreWrite::put(
                        Key::Meta(key),
                        vec![u8::from(!scene_items.is_empty())],
                    ));
                }
            }
            let drops = ordinary
                .into_iter()
                .map(|drop| ((x, y, z), drop, false, true))
                .chain(scene_items);
            for ((x, y, z), (name, pos, angle), cooked, fill) in drops {
                if !self.inventory.story_item_allowed(&self.sandbox, name) {
                    continue;
                }
                let id = self.inventory.allocate_container_id();
                let Some(item) = story_item(&self.inventory, name, id, cooked) else {
                    continue;
                };
                if fill && item.bag().is_some() {
                    fills.insert(id, nec_game::inventory::SceneBag::Ground([x as f32, y as f32, z as f32]));
                }
                let mut item = item;
                let angle =
                    angle.unwrap_or_else(|| Rng::new(self.zombie_seed ^ id as u64).below(360));
                let _ = item.set_world_z_rotation(angle as f32);
                positions.insert(id, pos);
                edits.push(ItemEdit {
                    container: ContainerId::Floor {
                        x,
                        y,
                        z: z as i8,
                        squares: vec![],
                    },
                    remove: None,
                    insert: Some(item),
                });
            }
        }
        self.commit_clutter(&mut edits, &fills, records, &positions)
            .map_err(|e| io::Error::other(format!("house clutter: {e:?}")))
    }
}

#[test]
fn household_rolls_survive_reentry_and_retry() {
    use nec_world::ChunkLookup;
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 82));
    game.set_world(data.world.clone());
    game.set_spawn_buildings(&data);
    game.clutter = Clutter::load(&media).unwrap();
    game.set_zombie_seed(4242);
    let mut checked = false;
    let mut count = 0;
    for wx in 1006..1011 {
        for wy in 1449..1454 {
            let ChunkLookup::Chunk(chunk) = data.world.lookup_chunk(wx, wy) else {
                continue;
            };
            game.prepare_chunk_apertures(wx, wy, &chunk).unwrap();
            for sq in &chunk.squares {
                let x = wx * 8 + i32::from(sq.x);
                let y = wy * 8 + i32::from(sq.y);
                let Some(id) = data.world.building_id_at(x, y, sq.z) else {
                    continue;
                };
                if game.basic_house(&data.world, id).unwrap()
                    && !checked
                    && sq.room.as_deref() == Some("kitchen")
                {
                    game.positions.insert(1, (x as f32, y as f32, sq.z as f32));
                    game.sandbox.survivor_house_chance = 1;
                    assert!(game.basic_house(&data.world, id).unwrap());
                    game.sandbox.survivor_house_chance = 3;
                    fail();
                    assert!(game.prepare_house_items(wx, wy, &chunk).is_err());
                    assert!(game.inventory.floor_items_in_chunk(wx, wy).is_empty());
                    assert!(game
                        .inventory
                        .store()
                        .meta(&format!("story:house:{wx}:{wy}"))
                        .is_none());
                    checked = true;
                }
            }
            game.prepare_house_items(wx, wy, &chunk).unwrap();
            let items = game.inventory.floor_items_in_chunk(wx, wy);
            count += items.iter().map(|(_, v)| v.len()).sum::<usize>();
            game.prepare_house_items(wx, wy, &chunk).unwrap();
            assert_eq!(items, game.inventory.floor_items_in_chunk(wx, wy));
        }
    }
    assert!(checked && count > 0, "{checked} {count}");
}

#[test]
fn side_tables_preserve_room_case_and_object_limits() {
    let rolls = |room, count, kind, desk| {
        (1..=512)
            .filter_map(|seed| table_draw(room, count, kind, desk, &mut Rng::new(seed)))
            .collect::<std::collections::BTreeSet<_>>()
    };
    for (room, pool) in [
        ("garage", "GarageStorage"),
        ("garageStorage", "GarageStorage"),
        ("hall", "Hall"),
    ] {
        assert_eq!(rolls(room, 3, None, false), [(pool, 1)].into());
        assert!(rolls(room, 4, None, false).is_empty());
    }
    assert!(rolls("garagestorage", 2, None, true).is_empty());
    for name in ["grocery", "gigamart"] {
        assert_eq!(
            rolls(name, 2, Some("counter"), false),
            [("Grocery", 1), ("Grocery", 2)].into()
        );
        assert!(rolls(name, 2, None, true).is_empty());
        assert!(rolls(name, 3, Some("counter"), false).is_empty());
    }
    assert_eq!(
        rolls("judgematthassset", 5, Some("desk"), true),
        [("Judge", 1), ("Judge", 3)].into()
    );
    assert!(rolls("judgematthassset", 2, None, false).is_empty());
}

#[test]
fn installed_household_side_rooms_use_their_own_pools() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let clutter = Clutter::load(&media).unwrap();
    let tiles = data.world.tiles();
    let mut found = std::collections::BTreeSet::new();
    let mut rng = Rng::new(8274);
    // The five residential grocery sites can legitimately draw nothing.
    // Exercise both successful counts on a real counter from that route.
    let counter = data.world.square(8119, 11604, 0).unwrap();
    assert_eq!(counter.room.as_deref(), Some("grocery"));
    let sizes = (1..=512)
        .map(|seed| {
            let draws = clutter.household(tiles, &counter, false, &mut Rng::new(seed));
            for (name, (u, v, h), _) in &draws {
                assert!(clutter.home["Grocery"].iter().any(|entry| entry == name));
                assert!((0.4..0.8).contains(u) && (0.4..0.8).contains(v) && *h > 0.);
            }
            draws.len()
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(sizes, [0, 1, 2].into());
    let mut rare = Rng::new(97);
    assert!((0..2048).any(|_| clutter.bedroom_item("Kid", &mut rare) == "Base.SpiffoBig"));
    assert!((0..512).any(|_| {
        let draw = clutter.bedroom_item("Sidetable", &mut rare);
        clutter.home["Watch"].iter().any(|name| name == draw)
    }));
    for (x, y) in [
        (9936, 13056),
        (7648, 11792),
        (10688, 9552),
        (12512, 1888),
        (1744, 14656),
        (12208, 3152),
    ] {
        for cx in (x - 32) / 8..=(x + 32) / 8 {
            for cy in (y - 32) / 8..=(y + 32) / 8 {
                let Some(chunk) = data.world.chunk(cx, cy) else {
                    continue;
                };
                for sq in chunk.squares {
                    let pool = match sq.room.as_deref() {
                        Some("garage") => "GarageStorage",
                        Some("hall") => "Hall",
                        Some("kidsbedroom") => "Kid",
                        Some("laundry") => "LaundryRoom",
                        _ => continue,
                    };
                    if found.contains(pool) {
                        continue;
                    }
                    for _ in 0..48 {
                        for (name, (u, v, h), _) in
                            clutter.household(tiles, &sq, pool == "Kid", &mut rng)
                        {
                            if pool == "Kid"
                                && (name == "Base.Pillow"
                                    || clutter.home["Bed"].iter().any(|s| s == name))
                            {
                                continue;
                            }
                            assert!(
                                (pool == "Kid" && name == "Base.SpiffoBig")
                                    || clutter.home[pool].iter().any(|s| s == name),
                                "{pool}: {name}"
                            );
                            assert!((0.0..1.0).contains(&u) && (0.0..1.0).contains(&v) && h >= 0.);
                            found.insert(pool);
                        }
                    }
                }
            }
        }
        if found.len() == 4 {
            break;
        }
    }
    assert_eq!(
        found,
        ["Kid", "LaundryRoom", "Hall", "GarageStorage"].into()
    );
}
