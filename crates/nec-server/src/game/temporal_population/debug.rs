//! Multiplayer population map. Only committed changes reach the debug overlay.
use super::{cell_of, chunk_at, Coord, Game, Population, SERVER_CELL_SIDE};
use crate::game::Target;
use nec_proto::{
    services::{put_f32, put_i16},
    PacketType,
};
use std::collections::{BTreeSet, VecDeque};

#[derive(Default)]
pub(super) struct PopulationDebug {
    snapshot: Option<(u64, Vec<u8>)>,
    epoch: i16,
    events: VecDeque<(Coord, f32)>,
}
impl PopulationDebug {
    pub(super) fn record(&mut self, chunk: Coord, age: f32) {
        while self
            .events
            .front()
            .is_some_and(|(_, time)| *time + 0.5 < age)
            || self.events.len() >= i16::MAX as usize
        {
            self.events.pop_front();
        }
        self.events.push_back((chunk, age));
        self.epoch = self.epoch.wrapping_add(1);
    }
    fn repop(&self) -> Vec<u8> {
        let mut out = vec![2];
        put_i16(&mut out, self.epoch);
        put_i16(&mut out, self.events.len() as i16);
        for &((x, y), age) in &self.events {
            put_i16(&mut out, x as i16);
            put_i16(&mut out, y as i16);
            put_f32(&mut out, age);
        }
        out
    }
}
impl Game {
    pub(crate) fn on_population_debug(&mut self, player: i16, payload: &[u8]) {
        if !self.has_capability(player, "ConnectWithDebug") {
            return;
        }
        let need_events = match *payload {
            [1, hi, lo] => {
                let now = self.now_ms();
                // MPDebugInfo answers from the preceding native snapshot, then
                // requests an update. A cold client first receives empty lists.
                let debug = &self.population_history.debug;
                let reply = debug
                    .snapshot
                    .as_ref()
                    .map(|(_, data)| data.clone())
                    .unwrap_or_else(|| vec![1, 0, 0, 0, 0]);
                if debug
                    .snapshot
                    .as_ref()
                    .is_none_or(|(t, _)| now.saturating_sub(*t) >= 500)
                {
                    self.population_history.debug.snapshot =
                        Some((now, self.population_debug_snapshot()));
                }
                self.push(Target::Player(player), PacketType::ServerDebugInfo, reply);
                i16::from_be_bytes([hi, lo]) != self.population_history.debug.epoch
            }
            [2] => true,
            _ => return,
        };
        if need_events {
            self.push(
                Target::Player(player),
                PacketType::ServerDebugInfo,
                self.population_history.debug.repop(),
            );
        }
    }

    fn population_debug_snapshot(&self) -> Vec<u8> {
        let loaded = self.loaded_population_chunks();
        let cells: BTreeSet<_> = loaded.iter().copied().map(cell_of).collect();
        let counts = self.zombies.population_by_chunk();
        let mut out = vec![1, 0, 0];
        let mut n = 0i16;
        for cell in cells {
            let Some(row) = self.population_history.cells.get(&cell) else {
                continue;
            };
            let mut current = 0u32;
            let mut target = 0u32;
            if let Some(q) = &row.stock_quota {
                // Stock packet 290 reports the base quota even after peak day.
                // Age scaling affects initial placement and respawn budgets only.
                target = q.base.iter().sum();
                for (i, &initial) in q.initial.iter().enumerate() {
                    let chunk = chunk_at(cell, i as u16);
                    if !loaded.contains(&chunk) {
                        current += self.stock_virtual_chunk_count(
                            chunk,
                            initial,
                            counts.get(&chunk).copied().unwrap_or(0),
                        );
                    }
                }
            } else if let Some(intensities) = self
                .map
                .as_ref()
                .and_then(|m| m.population_cell(cell.0, cell.1))
            {
                for (i, intensity) in intensities.into_iter().enumerate() {
                    let chunk = chunk_at(cell, i as u16);
                    let initial = Population::target_count_with_terrain(
                        self.population_config(),
                        self.zombie_seed,
                        self.population_terrain_seed(),
                        chunk,
                        intensity,
                        self.world_age,
                    );
                    target += initial;
                    let initial = if row.cleared_initial { 0 } else { initial };
                    if !loaded.contains(&chunk) {
                        current += self.stock_virtual_chunk_count(
                            chunk,
                            initial,
                            counts.get(&chunk).copied().unwrap_or(0),
                        );
                    }
                }
            }
            for value in [cell.0 as i16, cell.1 as i16, current as i16, target as i16] {
                put_i16(&mut out, value);
            }
            put_f32(&mut out, row.last_respawn as f32);
            n += 1;
            if n == i16::MAX {
                break;
            }
        }
        out[1..3].copy_from_slice(&n.to_be_bytes());
        let side = SERVER_CELL_SIDE;
        let mut areas: Vec<_> = self
            .population_view_rectangles()
            .map(|((x, y), (ex, ey))| [x, y, ex - x, ey - y])
            .collect();
        areas.sort_unstable();
        let mut server: Vec<_> = self
            .loaded_server_cells
            .iter()
            .map(|&(x, y)| [x * side, y * side, side, side])
            .collect();
        server.sort_unstable();
        areas.extend(server);
        areas.truncate(64);
        put_i16(&mut out, areas.len() as i16);
        for area in areas {
            for v in area {
                put_i16(&mut out, v as i16);
            }
        }
        out
    }
}

impl Game {
    pub(crate) fn on_population_command(&mut self, player: i16, payload: &[u8]) {
        if !self.has_capability(player, "ConnectWithDebug")
            || !self.has_capability(player, "PopmanManage")
        {
            return;
        }
        let [op @ 3..=5, xh, xl, yh, yl] = *payload else {
            return;
        };
        let cell = (
            i32::from(i16::from_be_bytes([xh, xl])),
            i32::from(i16::from_be_bytes([yh, yl])),
        );
        if let Err(e) = self.apply_population_command(cell, op) {
            eprintln!("population command failed for {cell:?}: {e}");
        }
    }

    fn apply_population_command(&mut self, cell: Coord, op: u8) -> Result<(), &'static str> {
        let Some(mut row) = self.population_history.cells.get(&cell).cloned() else {
            return Ok(());
        };
        let loaded = self.loaded_population_chunks();
        if !loaded.iter().any(|&chunk| cell_of(chunk) == cell) {
            return Ok(());
        }
        let mut ids = Vec::new();
        row.debug_respawn = false;
        row.respawn_cycle = None;
        match op {
            3 => row.last_respawn = 0.,
            4 => {
                // Native Popman clears virtual population only. Loaded zombies
                // remain under simulation, as do player reanimations.
                row.cleared_initial = true;
                if let Some(q) = row.stock_quota.as_mut() {
                    q.initial.fill(0);
                    if let Some(tiles) = &mut q.tiles {
                        for chunk in tiles {
                            chunk.clear()
                        }
                    }
                }
                for (z, _) in self.zombies.living() {
                    let chunk = (
                        (z.x.floor() as i32).div_euclid(8),
                        (z.y.floor() as i32).div_euclid(8),
                    );
                    if cell_of(chunk) == cell
                        && !loaded.contains(&chunk)
                        && self.zombies.ordinary_identity(z.id).is_some()
                        && self.zombies.owner_of(z.id).is_none()
                        && !self.zombie_death_pending(z.id)
                    {
                        ids.push(z.id);
                    }
                }
            }
            5 => {
                row.last_respawn = self.world_age;
                row.debug_respawn = self.population_config().population_timing.respawn_hours > 0.;
            }
            _ => return Ok(()),
        }
        let writes = vec![row.write(cell), self.world_age_write()];
        self.retire_ordinary_with_writes(&ids, writes)?;
        self.population_history.respawn_paths.cancel(cell);
        self.population_history.cells.insert(cell, row);
        if !ids.is_empty() {
            let connections = self.zombie_connections();
            let events = self.zombies.remove_many(&ids, &connections);
            for id in ids {
                self.zombie_appearances.remove(&id);
                self.zombie_keys.remove(&id);
                self.story_keys.remove(&id);
                self.pending_spawn_removals
                    .retain(|&(pending, _)| pending != id);
            }
            self.push_zombie_events(events);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CellHistory, StockCellQuota};
    use super::*;

    #[test]
    fn population_map_displays_base_target_through_peak_day() {
        let mut game = crate::game::tests::game();
        game.loaded_server_cells.insert((0, 0));
        let mut row = CellHistory::new(0.0);
        let mut base = vec![0; 1024];
        let mut initial = vec![0; 1024];
        base[512] = 80;
        initial[512] = 20;
        row.stock_quota = Some(StockCellQuota { base, initial, tiles: None });
        game.population_history.cells.insert((0, 0), row);
        let timing = &mut game.sandbox.population_timing;
        timing.start_multiplier = 0.25;
        timing.peak_multiplier = 0.75;
        timing.peak_day = 1;
        for (age, budget) in [(0.0, 20), (12.0, 40), (24.0, 60), (30.0, 60)] {
            game.world_age = age;
            assert_eq!(game.sandbox.population_timing.stock_cell_target(80, age), budget);
            assert_eq!(&game.population_debug_snapshot()[7..11], &[0, 20, 0, 80]);
        }
    }

    #[test]
    fn population_debug_clear_is_atomic_and_preserves_loaded_zombies() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 29));
        game.world_age = 5.;
        game.loaded_server_cells.insert((0, 0));
        for (id, x) in [(1, 10.5), (2, 120.5), (3, 270.5)] {
            let mut packet = nec_proto::zombie::ZombiePacket::new(id, x, 20.5);
            packet.health = 1000;
            game.zombies.insert(packet);
            game.save_ordinary_zombie(id).unwrap();
        }
        let mut row = CellHistory::new(1.);
        let mut initial = vec![0; 1024];
        initial[512] = 12;
        row.stock_quota = Some(StockCellQuota {
            base: initial.clone(),
            initial,
            tiles: None,
        });
        game.population_history.cells.insert((0, 0), row);
        let snap = game.population_debug_snapshot();
        assert_eq!(&snap[..9], &[1, 0, 1, 0, 0, 0, 0, 0, 13]);
        game.apply_population_command((0, 0), 3).unwrap();
        assert_eq!(game.population_history.cells[&(0, 0)].last_respawn, 0.);
        fail();
        assert!(game.apply_population_command((0, 0), 4).is_err());
        assert_eq!(game.population_debug_snapshot()[8], 13);
        assert!(game.zombies.zombie(2).is_some());
        game.apply_population_command((0, 0), 4).unwrap();
        assert_eq!(game.population_debug_snapshot()[8], 0);
        assert!(game.zombies.zombie(2).is_none());
        for id in [1, 3] {
            assert!(game.zombies.zombie(id).is_some());
        }
        game.apply_population_command((0, 0), 5).unwrap();
        let mut reopened = Game::new(game.inventory);
        reopened.world_age = 5.;
        reopened.load_population_history().unwrap();
        assert_eq!(reopened.restore_ordinary_zombies().unwrap(), 2);
        let row = &reopened.population_history.cells[&(0, 0)];
        assert!(row.cleared_initial);
        assert_eq!(row.last_respawn, 5.);
        assert_eq!(row.stock_quota.as_ref().unwrap().base[512], 12);
        assert_eq!(row.stock_quota.as_ref().unwrap().initial[512], 0);
    }
    #[test]
    fn population_debug_repop_uses_signed_epoch_and_half_hour_window() {
        let mut state = PopulationDebug {
            epoch: i16::MAX,
            ..Default::default()
        };
        state.record((9, 10), 2.);
        assert_eq!(state.epoch, i16::MIN);
        state.record((12, 13), 2.5);
        assert_eq!(&state.repop()[..5], &[2, 128, 1, 0, 2]);
        state.record((15, 16), 2.51);
        let bytes = state.repop();
        assert_eq!(&bytes[..9], &[2, 128, 2, 0, 2, 0, 12, 0, 13]);
        assert_eq!(bytes.len(), 21);
    }
}
