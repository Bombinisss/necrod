//! Dedicated room discovery. Being explored at spawn does not imply that
//! ProcessSpottedRooms has populated the building's overlapping chunks.
use super::{building_keys::room_visit, Game};
use nec_persist::{Key, StoreWrite};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

type Chunk = (i32, i32);
type Sight = (i32, i32, i32, Option<u32>);

#[derive(Default)]
pub(super) struct Discovery {
    prejoin_cells: HashSet<(i32, i32)>,
    load_generation: u64,
    arrival: HashMap<(i32, i32), u64>,
    last: HashMap<i16, Sight>,
    checked: HashSet<(nec_world::BuildingId, i32)>,
}

fn key((x, y): Chunk) -> String {
    format!("spawned-rooms/{x}/{y}")
}

impl Game {
    pub(super) fn note_story_arrivals(&mut self, arriving: &[(i32, i32)]) {
        self.discovery.arrival.retain(|cell, _| self.loaded_server_cells.contains(cell));
        if !arriving.is_empty() {
            self.discovery.load_generation += 1;
            for &cell in arriving {
                self.discovery.arrival.insert(cell, self.discovery.load_generation);
            }
        }
    }

    pub(super) fn story_arrival(&self, cell: (i32, i32)) -> u64 {
        // A position update can trigger discovery before the next cell tick.
        self.discovery.arrival.get(&cell).copied().unwrap_or_else(|| {
            if self.loaded_server_cells.contains(&cell) { 0 } else { self.discovery.load_generation + 1 }
        })
    }

    // Dedicated ChunkLoaded skips stories while GameServer.Players is empty.
    // Once a character joins, walking across the initial cells isn't another
    // first load. Buildings extending into a new cell remain eligible.
    pub(super) fn note_prejoin_chunk(&mut self, wx: i32, wy: i32) {
        self.discovery.prejoin_cells.insert((wx.div_euclid(8), wy.div_euclid(8)));
    }

    pub(super) fn loaded_before_join(&self, rooms: &[(usize, nec_world::Room)]) -> bool {
        rooms.iter().all(|(_, room)| room.rectangles.iter().all(|&(x, y, w, h)| {
            ((x - 1).div_euclid(64)..=(x + w).div_euclid(64)).all(|cx| {
                ((y - 1).div_euclid(64)..=(y + h).div_euclid(64))
                    .all(|cy| self.discovery.prejoin_cells.contains(&(cx, cy)))
            })
        }))
    }

    pub(crate) fn spawned_rooms(&self, x: i32, y: i32) -> io::Result<Vec<i64>> {
        let Some(bytes) = self.inventory.store().try_meta(&key((x, y)))? else {
            return Ok(Vec::new());
        };
        if bytes.len() % 8 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid spawned room list",
            ));
        }
        Ok(bytes
            .chunks_exact(8)
            .map(|id| i64::from_be_bytes(id.try_into().unwrap()))
            .collect())
    }

    fn discover_building(
        &mut self,
        building: nec_world::BuildingId,
        level: i32,
        seen: usize,
    ) -> io::Result<()> {
        if self.discovery.checked.contains(&(building, level)) {
            return Ok(());
        }
        let Some(world) = &self.map else {
            return Ok(());
        };
        if self
            .inventory
            .store()
            .try_meta(&room_visit(building.cell, seen))?
            .is_some()
        {
            return Ok(());
        }
        let mut rooms = world.building_rooms(building);
        // A sight update can precede the outgoing terrain request. Run the
        // fully streamed story before setting the explored flags in that case.
        if let Some((x, y, z)) = rooms.iter().find(|(i, _)| *i == seen).and_then(|(_, room)| {
            room.rectangles.first().map(|&(x, y, _, _)| (x, y, room.level))
        }) {
            self.prepare_trashed_building(building, (x, y, z))?;
        }
        // BuildingDef keeps the outside entries after its interior list.
        rooms.sort_by_key(|(_, room)| room.name.eq_ignore_ascii_case("emptyoutside"));
        let mut additions = BTreeMap::<Chunk, Vec<i64>>::new();
        let mut writes = Vec::new();
        self.stage_story_discovery(building, &rooms, &mut writes)?;
        let (cx, cy) = building.cell;
        for (index, room) in rooms {
            if room.level.abs_diff(level) > 1 {
                continue;
            }
            let id = (i64::from((cy << 16) | cx) << 32) | index as i64;
            for (x, y, w, h) in room.rectangles {
                if w <= 0 || h <= 0 {
                    continue;
                }
                for wy in y.div_euclid(8)..=(y + h - 1).div_euclid(8) {
                    for wx in x.div_euclid(8)..=(x + w - 1).div_euclid(8) {
                        let ids = additions.entry((wx, wy)).or_default();
                        if !ids.contains(&id) {
                            ids.push(id);
                        }
                    }
                }
            }
            writes.push(StoreWrite::put(
                Key::Meta(room_visit(building.cell, index)),
                vec![1],
            ));
        }
        for (chunk, extra) in additions {
            let mut ids = self.spawned_rooms(chunk.0, chunk.1)?;
            for id in extra {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            writes.push(StoreWrite::put(
                Key::Meta(key(chunk)),
                ids.into_iter().flat_map(i64::to_be_bytes).collect(),
            ));
        }
        self.inventory.store_mut().commit(&writes)?;
        self.discovery.checked.insert((building, level));
        Ok(())
    }

    pub(super) fn observe_rooms(
        &mut self,
        player: i16,
        position: (f32, f32, f32),
        facing: Option<f32>,
    ) -> io::Result<()> {
        if self.player_invisible(player) || self.dead.contains(&player) {
            return Ok(());
        }
        let (x, y, z) = position;
        let (px, py, level) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let sample = (px, py, level, facing.map(f32::to_bits));
        if self.discovery.last.get(&player) == Some(&sample) {
            return Ok(());
        }
        let Some(world) = self.map.as_ref() else {
            return Ok(());
        };
        let mut visible = HashMap::new();
        let direction = facing.map(f32::sin_cos);
        let dot = self.loot_min_dot(player);
        {
            let mut clear = self.zombie_sight_checker((px, py, level));
            // An interior square identifies the entire building, so only
            // other buildings need the shorter outdoor visibility search.
            if let (Some(b), Some((_, index))) = (
                world.building_id_at(px, py, level),
                world.room_id_at(px, py, level),
            ) {
                visible.insert(b, index);
            }
            if let Some((sin, cos)) = direction {
                for (tx, ty) in world.room_tiles_in([px - 10, py - 10, px + 11, py + 11], level) {
                    let (dx, dy) = (tx as f32 + 0.5 - x, ty as f32 + 0.5 - y);
                    if dx.abs() + dy.abs() >= 10.0 || dx * cos + dy * sin < dot * dx.hypot(dy) {
                        continue;
                    }
                    let Some(b) = world.building_id_at(tx, ty, level) else {
                        continue;
                    };
                    if visible.contains_key(&b) || self.discovery.checked.contains(&(b, level)) {
                        continue;
                    }
                    if let Some((_, index)) = world.room_id_at(tx, ty, level) {
                        if clear((tx, ty, level)) {
                            visible.insert(b, index);
                        }
                    }
                }
            }
        }
        for (building, index) in visible {
            self.discover_building(building, level, index)?;
        }
        self.discovery.last.insert(player, sample);
        Ok(())
    }
}

#[test]
fn spotted_kitchen_matches_stock_room_ids_and_explored_spawn_stays_empty() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 19));
    game.set_world(data.world.clone());
    game.positions.insert(1, (10779.5, 9424.5, 0.0));
    let mut writes = vec![];
    game.stage_spawn_building_exploration(1, &mut writes);
    game.inventory.store_mut().commit(&writes).unwrap();
    game.observe_rooms(1, (10779.5, 9424.5, 0.), None).unwrap();
    assert!(game.spawned_rooms(1347, 1178).unwrap().is_empty());
    let at = (10744.5, 9410.5, 0.);
    fail();
    assert!(game.observe_rooms(1, at, None).is_err());
    assert!(game.spawned_rooms(1343, 1176).unwrap().is_empty());
    game.observe_rooms(1, at, None).unwrap();
    game.discovery = Discovery::default();
    game.observe_rooms(2, at, None).unwrap();
    for (x, y, expected) in [
        (
            1343,
            1176,
            vec![5, 6, 8, 9, 111, 112, 113, 10, 11, 114, 115],
        ),
        (1343, 1175, vec![10]),
        (1343, 1177, vec![5, 6, 111]),
        (1344, 1176, vec![7, 10]),
        (1344, 1175, vec![10]),
    ] {
        let ids = expected
            .into_iter()
            .map(|n| (36_i64 << 48) | (41_i64 << 32) | n)
            .collect::<Vec<_>>();
        assert_eq!(game.spawned_rooms(x, y).unwrap(), ids, "{x},{y}");
    }
}

#[test]
fn discovery_checks_first_load_before_marking_visible_station_explored() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let at = (8127, 11730, 0);
    for preloaded in [true, false] {
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        game.sandbox.maximum_looted = 100;
        game.sandbox.days_until_maximum_looted = 0;
        let id = data.world.building_id_at(at.0, at.1, at.2).unwrap();
        let (_, seen) = data.world.room_id_at(at.0, at.1, at.2).unwrap();
        if preloaded {
            for cx in 126..=128 {
                for cy in 182..=184 {
                    game.note_prejoin_chunk(cx * 8, cy * 8);
                }
            }
        }
        game.positions.insert(1, (8121., 11735., 0.));
        game.discover_building(id, 0, seen).unwrap();
        let key = format!("story:trashed:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        assert_eq!(game.inventory.store().meta(&key).unwrap()[0], u8::from(!preloaded));
        assert!(game.inventory.store().meta(&room_visit(id.cell, seen)).is_some());
    }
}
