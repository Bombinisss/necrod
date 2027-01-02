//! Dedicated ProcessSpottedRooms runs independently of the background cell quota.
use super::{Chunk, Game};
use crate::game::stashes::encounters::Floor;
use nec_game::{loot::Rng, population::Population};
use nec_persist::{Key, StoreWrite};
use nec_proto::zombie::ZombiePacket;
use nec_world::{BuildingId, Room, WorldMap};
use std::collections::{BTreeMap, HashSet};
use std::io;

// VirtualZombieManager.getZombieCountForRoom. In particular the large-building
// reductions are cumulative. A nonpositive result never produces an actor.
fn count(selector: u8, rooms: usize, area: i32, intensity: u8, rng: &mut Rng) -> usize {
    if selector == 6 {
        return 0;
    }
    let delta = f32::from(intensity) / 255.0;
    let density = if rng.below(300) as f32 <= delta * 10.0 {
        120.0
    } else {
        0.06 + 11.94 * delta
    };
    if rooms > 100 && area >= 20 {
        let mut n = (rooms - 95).min(20) as i32;
        n += match selector {
            1 => 10,
            2 => 7,
            3 => 5,
            5 => -10,
            _ => 0,
        };
        if area < 30 {
            n -= 6;
        }
        if area < 50 {
            n -= 10;
        }
        if area < 70 {
            n -= 13;
        }
        return (n + rng.below(10) as i32).max(0) as usize;
    }
    let mut odds = match selector {
        1 => 3,
        2 => 4,
        3 => 6,
        5 => 15,
        _ => 7,
    };
    if density > 4.0 {
        odds = (odds as f32 - (density / 2.0 - 2.0)) as i32;
    }
    if area > 100 {
        odds -= 2;
    }
    if rng.below(odds.max(2) as u32) != 0 {
        return 0;
    }
    let mut n = (1.0 + (density / 2.0 - 2.0)) as i32;
    if area < 30 {
        n -= 4;
    }
    if area > 85 {
        n += 2;
    }
    if rooms < 7 {
        n -= 2;
    }
    n += match selector {
        1 => 3,
        2 => 2,
        3 => 1,
        5 => -2,
        _ => 0,
    };
    n.clamp(0, 7) as usize + rng.below(2) as usize
}

fn interior(room: &Room) -> bool {
    !room.name.eq_ignore_ascii_case("emptyoutside")
}

fn pending_key((x, y): Chunk) -> String {
    format!("room-arrival/{x}/{y}")
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    cell: Chunk,
    building: usize,
    room: usize,
    chunk: Chunk,
    amount: usize,
}

fn pending(game: &Game, cell: Chunk) -> io::Result<Vec<Pending>> {
    match game.inventory.store().try_meta(&pending_key(cell))? {
        Some(data) => Ok(serde_json::from_slice(&data)?),
        None => Ok(Vec::new()),
    }
}

struct Batch<'a> {
    game: &'a Game,
    floor: Floor<'a>,
    cursor: i16,
    ids: HashSet<i16>,
    packets: Vec<ZombiePacket>,
    alarms: HashSet<BuildingId>,
}

impl<'a> Batch<'a> {
    fn new(game: &'a Game, world: &'a WorldMap) -> Self {
        Self {
            game,
            floor: Floor::new(game, world),
            cursor: game.next_zombie_id,
            ids: HashSet::new(),
            packets: Vec::new(),
            alarms: HashSet::new(),
        }
    }

    fn place(
        &mut self,
        building: BuildingId,
        room: &Room,
        amount: usize,
        chunk: Option<Chunk>,
        rng: &mut Rng,
    ) {
        if amount == 0 {
            return;
        }
        let mut sites = vec![];
        for &(x, y, w, h) in &room.rectangles {
            let (mut x0, mut y0, mut x1, mut y1) = (x, y, x + w, y + h);
            if let Some((wx, wy)) = chunk {
                x0 = x0.max(wx * 8);
                y0 = y0.max(wy * 8);
                x1 = x1.min(wx * 8 + 8);
                y1 = y1.min(wy * 8 + 8);
            }
            for sx in x0..x1 {
                for sy in y0..y1 {
                    if self.floor.eligible((sx, sy, room.level))
                        && !self.game.spawn_refused(sx, sy, room.level)
                    {
                        sites.push((sx, sy));
                    }
                }
            }
        }
        sites.sort_unstable();
        sites.dedup();
        for _ in 0..amount.min(sites.len()) {
            let Some(id) = self
                .game
                .allocate_population_id(&mut self.cursor, &mut self.ids)
            else {
                break;
            };
            let (x, y) = sites.swap_remove(rng.below(sites.len() as u32) as usize);
            let mut zombie = self.game.live_population.zombie_at_level(
                &self.game.sandbox,
                id,
                (x, y, i32::from(room.level)),
                Some(&room.name),
                rng,
            );
            zombie.x = x as f32 + (2 + rng.below(6)) as f32 / 10.;
            zombie.y = y as f32 + (2 + rng.below(6)) as f32 / 10.;
            zombie.z = (room.level != 0).then_some(room.level as i8);
            zombie.dir_angle_rads = rng.below(8) as f32 * std::f32::consts::FRAC_PI_4;
            self.alarms.insert(building);
            self.packets.push(zombie);
        }
    }

    fn finish(self, writes: &mut Vec<StoreWrite>) -> (Vec<ZombiePacket>, i16) {
        for building in self.alarms {
            let key = Game::building_alarm_key(building);
            if !writes.iter().any(|w| w.key == key) {
                writes.push(StoreWrite::put(key, vec![1]));
            }
        }
        (self.packets, self.cursor)
    }
}

fn shares(room: &Room, amount: usize, area: i32) -> BTreeMap<Chunk, usize> {
    let mut overlap = BTreeMap::<Chunk, i32>::new();
    for &(x, y, w, h) in &room.rectangles {
        for wx in x.div_euclid(8)..=(x + w - 1).div_euclid(8) {
            for wy in y.div_euclid(8)..=(y + h - 1).div_euclid(8) {
                let dx = (x + w).min(wx * 8 + 8) - x.max(wx * 8);
                let dy = (y + h).min(wy * 8 + 8) - y.max(wy * 8);
                *overlap.entry((wx, wy)).or_default() += dx * dy;
            }
        }
    }
    overlap
        .into_iter()
        .map(|(chunk, n)| {
            (
                chunk,
                (amount as f32 * (n as f32 / area as f32)).ceil() as usize,
            )
        })
        .collect()
}

impl Game {
    fn commit_rooms(
        &mut self,
        packets: Vec<ZombiePacket>,
        cursor: i16,
        writes: Vec<StoreWrite>,
    ) -> io::Result<()> {
        for p in &packets {
            self.assign_zombie_key(p);
        }
        self.commit_population_batch(packets, writes)
            .map_err(io::Error::other)?;
        self.next_zombie_id = cursor;
        Ok(())
    }

    pub(super) fn populate_discovered_rooms(
        &mut self,
        building: BuildingId,
        rooms: &[(usize, Room)],
        new: &HashSet<usize>,
        mut writes: Vec<StoreWrite>,
    ) -> io::Result<()> {
        let selector = self.sandbox.zombies.stock_options().0;
        if selector == 6 || new.is_empty() {
            return self.inventory.store_mut().commit(&writes);
        }
        let world = self.map.as_ref().unwrap();
        let full = self.story_fully_loaded(rooms);
        let mut batch = Batch::new(self, world);
        let mut later = BTreeMap::<Chunk, Vec<Pending>>::new();
        let building_size = rooms.iter().filter(|(_, r)| interior(r)).count();
        let mut densities = BTreeMap::new();
        for (index, room) in rooms {
            if !new.contains(index) || !interior(room) {
                continue;
            }
            let Some(x) = room.rectangles.iter().map(|r| r.0).min() else {
                continue;
            };
            let y = room.rectangles.iter().map(|r| r.1).min().unwrap();
            let area: i32 = room.rectangles.iter().map(|r| r.2 * r.3).sum();
            if area <= 0 {
                continue;
            }
            let at = (x.div_euclid(256), y.div_euclid(256));
            let cell = densities
                .entry(at)
                .or_insert_with(|| world.population_cell(at.0, at.1));
            let raw = cell.as_ref().map_or(0, |v| {
                v[(x.rem_euclid(256) / 8 * 32 + y.rem_euclid(256) / 8) as usize]
            });
            let intensity = Population::room_intensity(
                self.population_terrain_seed(),
                (x.div_euclid(8), y.div_euclid(8)),
                self.population_config().population_timing.voronoi_noise,
                raw,
            );
            let mut rng = self.aperture_rng((x, y, room.level), *index as i16 ^ 0x26ac);
            let wanted = count(selector, building_size, area, intensity, &mut rng);
            if wanted == 0 {
                continue;
            }
            if full {
                batch.place(building, room, wanted, None, &mut rng);
                continue;
            }
            for (chunk, amount) in shares(room, wanted, area) {
                let (wx, wy) = chunk;
                if self.server_cell_loaded(wx * 8, wy * 8) {
                    batch.place(building, room, amount, Some(chunk), &mut rng);
                } else {
                    later
                        .entry((wx.div_euclid(8), wy.div_euclid(8)))
                        .or_default()
                        .push(Pending {
                            cell: building.cell,
                            building: building.index,
                            room: *index,
                            chunk,
                            amount,
                        });
                }
            }
        }
        for (cell, mut extra) in later {
            extra.extend(pending(self, cell)?);
            writes.push(StoreWrite::put(
                Key::Meta(pending_key(cell)),
                serde_json::to_vec(&extra)?,
            ));
        }
        let (packets, cursor) = batch.finish(&mut writes);
        self.commit_rooms(packets, cursor, writes)
    }

    fn populate_arriving_rooms(&mut self, cell: Chunk) -> io::Result<()> {
        let Some(world) = &self.map else {
            return Ok(());
        };
        let rows = pending(self, cell)?;
        if rows.is_empty() {
            return Ok(());
        }
        let mut batch = Batch::new(self, world);
        let mut remaining = Vec::new();
        let mut rooms = std::collections::HashMap::new();
        let size = rows.len();
        for row in rows {
            let building = BuildingId {
                cell: row.cell,
                index: row.building,
            };
            let list = rooms
                .entry(building)
                .or_insert_with(|| world.building_rooms(building));
            let Some((_, room)) = list.iter().find(|(i, _)| *i == row.room) else {
                remaining.push(row);
                continue;
            };
            if !self
                .positions
                .values()
                .any(|pos| room.level.abs_diff(pos.2.floor() as i32) <= 1)
            {
                remaining.push(row);
                continue;
            }
            if self.sandbox.zombies.stock_options().0 == 6 {
                continue;
            }
            let mut rng = self.aperture_rng(
                (row.chunk.0, row.chunk.1, room.level),
                row.room as i16 ^ 0x26ad,
            );
            batch.place(building, room, row.amount, Some(row.chunk), &mut rng);
        }
        if remaining.len() == size {
            return Ok(());
        }
        let key = Key::Meta(pending_key(cell));
        let mut writes = vec![if remaining.is_empty() {
            StoreWrite::delete(key)
        } else {
            StoreWrite::put(key, serde_json::to_vec(&remaining)?)
        }];
        let (packets, cursor) = batch.finish(&mut writes);
        self.commit_rooms(packets, cursor, writes)
    }

    pub(in crate::game) fn check_arriving_rooms(&mut self, arriving: &[Chunk]) {
        let mut cells = std::mem::take(&mut self.discovery.retry);
        cells.extend(arriving.iter().copied());
        for cell in cells {
            if !self.loaded_server_cells.contains(&cell) {
                continue;
            }
            if let Err(e) = self.populate_arriving_rooms(cell) {
                self.discovery.retry.insert(cell);
                eprintln!("loading discovered room population: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::building_keys::room_visit;
    use nec_game::population::Sandbox;

    #[test]
    fn selector_and_large_building_reductions_follow_stock() {
        let mut rng = Rng::new(173);
        for (area, minimum, maximum) in [(334, 25, 34), (63, 12, 21), (49, 2, 11), (29, 0, 5)] {
            let counts = (0..256)
                .map(|_| count(3, 117, area, 0, &mut rng))
                .collect::<HashSet<_>>();
            assert_eq!(counts, (minimum..=maximum).collect());
        }
        for (selector, min) in [(1, 30), (2, 27), (3, 25), (4, 20), (5, 10)] {
            assert!((min..=min + 9).contains(&count(selector, 117, 334, 255, &mut rng)));
        }
        assert_eq!(count(6, 117, 334, 255, &mut rng), 0);
        let small = (0..512)
            .map(|_| count(1, 6, 101, 255, &mut rng))
            .collect::<HashSet<_>>();
        assert_eq!(small, HashSet::from([0, 7, 8]));
    }

    #[test]
    fn unloaded_room_rounds_up_once_per_chunk() {
        let room = Room {
            name: "hall".into(),
            level: 0,
            rectangles: vec![(7, 6, 5, 1), (7, 7, 5, 1)],
        };
        assert_eq!(
            shares(&room, 3, 10),
            BTreeMap::from([((0, 0), 1), ((1, 0), 3)])
        );
    }

    fn settings(selector: u8) -> Sandbox {
        let s = Sandbox::parse(&format!(
            "VERSION = 6, Zombies = {selector}, ZombieConfig = {{ PopulationMultiplier = 0.0 }}"
        ));
        assert_eq!(s.zombies.stock_options(), (selector, 0.));
        s
    }

    #[test]
    fn apartment_spawn_is_atomic_and_independent_of_background_quota() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let building = data.world.building_id_at(12977, 1213, 0).unwrap();
        let rooms = data.world.building_rooms(building);
        let (_, seen) = data.world.room_id_at(12977, 1213, 0).unwrap();
        assert_eq!(building.cell, (50, 4));
        assert_eq!(seen, 73);
        assert!(rooms.iter().filter(|(_, r)| interior(r)).count() > 100);
        for selector in [6, 3] {
            let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
                nec_persist::MemoryStore::new(),
            ));
            let mut game = Game::new(data.inventory(store, 19));
            game.set_world(data.world.clone());
            game.live_population = std::sync::Arc::new(data.population.clone());
            game.set_sandbox(settings(selector));
            game.positions.insert(1, (12977., 1213., 0.));
            for cx in 202..=203 {
                for cy in 18..=19 {
                    game.note_prejoin_chunk(cx * 8, cy * 8);
                }
            }
            assert!(game.story_fully_loaded(&rooms));
            let visited = room_visit(building.cell, seen);
            // Exercise the spawn transaction directly, before any story writes.
            fail();
            let writes = vec![StoreWrite::put(Key::Meta(visited.clone()), vec![1])];
            assert!(game
                .populate_discovered_rooms(building, &rooms, &HashSet::from([seen, 76]), writes)
                .is_err());
            assert!(game.inventory.store().meta(&visited).is_none());
            assert_eq!(game.zombies.len(), 0);
            assert!(game.zombie_keys.is_empty());
            assert!(game.zombie_appearances.is_empty());
            game.discover_building(building, 0, seen).unwrap();
            let n = game.zombies.len();
            assert!(game.inventory.store().meta(&visited).is_some());
            if selector == 6 {
                assert_eq!(n, 0);
            } else {
                assert!(n >= 37, "only {n} spawned");
                assert!(game
                    .inventory
                    .store()
                    .get(&Game::building_alarm_key(building))
                    .is_some());
            }
            assert!(rooms.iter().filter(|(_, r)| r.level == 2).any(|(i, _)| game
                .inventory
                .store()
                .meta(&room_visit(building.cell, *i))
                .is_none()));
            let mut reopened = Game::new(game.inventory);
            reopened.set_world(data.world.clone());
            reopened.set_sandbox(settings(3));
            assert_eq!(reopened.load_ordinary_zombies().unwrap(), n);
            reopened.positions.insert(2, (12978., 1213., 0.));
            reopened.discover_building(building, 0, seen).unwrap();
            assert_eq!(reopened.zombies.len(), n);
        }
    }

    #[test]
    fn partial_discovery_retries_failed_arrival_without_spawning_twice() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let building = data.world.building_id_at(12977, 1213, 0).unwrap();
        let rooms = data.world.building_rooms(building);
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 19));
        game.set_world(data.world.clone());
        game.live_population = std::sync::Arc::new(data.population.clone());
        game.set_sandbox(settings(3));
        game.populate_discovered_rooms(building, &rooms, &HashSet::from([73, 76]), vec![])
            .unwrap();
        assert_eq!(game.zombies.len(), 0);
        let cell = (12977 / 64, 1213 / 64);
        assert!(!pending(&game, cell).unwrap().is_empty());
        game.loaded_server_cells.insert(cell);
        game.positions.insert(1, (12977., 1213., 0.));
        fail();
        game.check_arriving_rooms(&[cell]);
        assert_eq!(game.zombies.len(), 0);
        assert!(game.discovery.retry.contains(&cell));
        game.check_arriving_rooms(&[]);
        let n = game.zombies.len();
        assert!(n > 0);
        assert!(pending(&game, cell).unwrap().is_empty());
        game.check_arriving_rooms(&[cell]);
        assert_eq!(game.zombies.len(), n);
    }
}
