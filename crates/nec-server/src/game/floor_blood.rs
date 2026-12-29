use std::collections::{BTreeMap, BTreeSet, HashSet};

use nec_persist::{Key, StoreWrite};
use nec_proto::{chunk::FloorBloodSplat, lifecycle::encode_floor_blood, PacketType};

use super::Game;

pub(super) struct FloorMarks(Vec<((i32, i32, i32), Vec<u8>, Option<i16>)>);

fn key(wx: i32, wy: i32) -> Key {
    Key::Meta(format!("m6:floor-blood:{wx},{wy}"))
}

type Chunk = (i32, i32);
type Changes = BTreeMap<Chunk, Vec<FloorBloodSplat>>;

#[derive(Default)]
pub(super) struct DirtyBlood {
    chunks: BTreeMap<Chunk, (u64, Vec<FloorBloodSplat>)>,
    due: BTreeSet<(u64, Chunk)>,
}

impl DirtyBlood {
    fn forget(&mut self, chunk: Chunk) {
        if let Some((deadline, _)) = self.chunks.remove(&chunk) {
            self.due.remove(&(deadline, chunk));
        }
    }
}

impl Game {
    fn flush_blood_batch(&mut self, now: u64) -> std::io::Result<bool> {
        // Keep only one deadline per chunk. A retry resolves the current marks,
        // never an old snapshot that could reverse a later clean.
        let chunks: Vec<_> = self
            .dirty_blood
            .due
            .iter()
            .take_while(|(deadline, _)| *deadline <= now)
            .take(16)
            .map(|&(_, chunk)| chunk)
            .collect();
        if chunks.is_empty() {
            return Ok(false);
        }
        let mut writes = vec![self.world_age_write()];
        for &(wx, wy) in &chunks {
            let bytes = self
                .floor_blood_splats(wx, wy)
                .iter()
                .flat_map(|m| *m.as_bytes())
                .collect();
            writes.push(StoreWrite::put(key(wx, wy), bytes));
        }
        self.inventory.store_mut().commit(&writes)?;
        for chunk in chunks {
            self.dirty_blood.forget(chunk);
        }
        Ok(true)
    }

    pub(super) fn save_all_floor_blood(&mut self) -> std::io::Result<()> {
        while self.flush_blood_batch(u64::MAX)? {}
        Ok(())
    }

    pub(super) fn checkpoint_floor_blood(&mut self, now: u64) {
        if let Err(error) = self.flush_blood_batch(now) {
            eprintln!("floor blood checkpoint pending: {error}");
        }
    }

    pub(super) fn unload_floor_blood(&mut self, cells: &HashSet<(i32, i32)>) {
        let now = self.now_ms();
        for (&chunk, (deadline, _)) in &mut self.dirty_blood.chunks {
            if cells.contains(&(chunk.0.div_euclid(8), chunk.1.div_euclid(8))) {
                self.dirty_blood.due.remove(&(*deadline, chunk));
                *deadline = (*deadline).min(now);
                self.dirty_blood.due.insert((*deadline, chunk));
            }
        }
        self.checkpoint_floor_blood(now);
    }

    pub(crate) fn floor_blood_splats(&self, wx: i32, wy: i32) -> Vec<FloorBloodSplat> {
        let expiry = f32::from(self.sandbox.blood_splat_lifespan_days) * 24.0;
        let age = self.world_age as f32;
        let fresh =
            |splat: &FloorBloodSplat| expiry == 0.0 || age - splat.world_age().min(age) < expiry;
        if let Some((_, marks)) = self.dirty_blood.chunks.get(&(wx, wy)) {
            return marks.iter().filter(|m| fresh(m)).cloned().collect();
        }
        self.inventory
            .store()
            .get(&key(wx, wy))
            .map_or_else(Vec::new, |bytes| {
                let first = bytes
                    .len()
                    .saturating_sub(FloorBloodSplat::CHUNK_LIMIT * FloorBloodSplat::LEN);
                bytes[first..]
                    .chunks_exact(FloorBloodSplat::LEN)
                    .filter_map(FloorBloodSplat::decode)
                    .filter(fresh)
                    .collect()
            })
    }

    pub(super) fn remove_blood_writes(
        &self,
        at: (i32, i32, i32),
        only_wall: bool,
    ) -> Vec<StoreWrite> {
        let mut writes: Vec<_> = self.remove_wall_blood_write(at).into_iter().collect();
        if !only_wall {
            // IsoGridSquare.removeBlood searches only this chunk and ignores floor splat Z.
            let (wx, wy) = (at.0.div_euclid(8), at.1.div_euclid(8));
            let mut marks = self.floor_blood_splats(wx, wy);
            let before = marks.len();
            marks.retain(|mark| {
                let bytes = mark.as_bytes();
                let x = wx * 8 + i32::from(bytes[0]) * 8 / 255;
                let y = wy * 8 + i32::from(bytes[1]) * 8 / 255;
                x.abs_diff(at.0) > 1 || y.abs_diff(at.1) > 1
            });
            if marks.len() != before || self.dirty_blood.chunks.contains_key(&(wx, wy)) {
                let bytes = marks.iter().flat_map(|m| *m.as_bytes()).collect();
                writes.push(StoreWrite::put(key(wx, wy), bytes));
            }
        }
        writes
    }

    pub(super) fn publish_remove_blood(&mut self, at: (i32, i32, i32), only_wall: bool) {
        // Called only after the cleaner and replacement chunk committed together.
        if !only_wall {
            self.dirty_blood
                .forget((at.0.div_euclid(8), at.1.div_euclid(8)));
        }
        let mut out = Vec::with_capacity(13);
        for axis in [at.0, at.1, at.2] {
            out.extend_from_slice(&(axis as f32).to_be_bytes());
        }
        out.push(u8::from(only_wall));
        self.announce_m8_square(at, PacketType::RemoveBlood, out);
    }

    // A death or spiked clothing contact retains its immediate save boundary.
    pub(super) fn save_impact_floor_blood(&mut self, positions: &[[f32; 3]]) {
        let mut rng = self.bite_rng.clone();
        let marks = positions.iter().map(|&at| (at, rng.below(20) as u8, None));
        if let Err(error) = self.commit_floor_marks(marks, Vec::new()) {
            eprintln!("could not save impact blood: {error}");
        }
    }

    pub(super) fn add_floor_blood(&mut self, positions: &[[f32; 3]]) {
        let mut rng = self.bite_rng.clone();
        self.add_typed_floor_blood(positions.iter().map(|&at| (at, rng.below(20) as u8, None)));
    }

    pub(super) fn add_typed_floor_blood(
        &mut self,
        marks: impl Iterator<Item = ([f32; 3], u8, Option<i16>)>,
    ) {
        let (packets, changes) = self.prepare_floor_marks(marks);
        let due = self
            .now_ms()
            .saturating_add(super::ordinary_zombies::POSE_PERIOD_MS as u64);
        for (chunk, splats) in changes {
            let entry = self.dirty_blood.chunks.entry(chunk).or_insert_with(|| {
                self.dirty_blood.due.insert((due, chunk));
                (due, Vec::new())
            });
            entry.1 = splats;
        }
        self.send_floor_marks(packets);
    }

    pub(super) fn commit_floor_marks(
        &mut self,
        marks: impl Iterator<Item = ([f32; 3], u8, Option<i16>)>,
        progress: Vec<StoreWrite>,
    ) -> std::io::Result<()> {
        let mut writes = Vec::new();
        let packets = self.stage_floor_marks(marks, &mut writes);
        if writes.is_empty() && progress.is_empty() {
            return Ok(());
        }
        if writes.is_empty() {
            writes.push(self.world_age_write());
        }
        writes.extend(progress);
        self.inventory
            .store_mut()
            .commit(&writes)
            .map_err(std::io::Error::other)?;
        self.publish_floor_marks(packets);
        Ok(())
    }

    pub(super) fn stage_floor_marks(
        &self,
        marks: impl Iterator<Item = ([f32; 3], u8, Option<i16>)>,
        writes: &mut Vec<StoreWrite>,
    ) -> FloorMarks {
        let (packets, changes) = self.prepare_floor_marks(marks);
        if !changes.is_empty() {
            for ((wx, wy), splats) in changes {
                let value = splats.iter().flat_map(|splat| *splat.as_bytes()).collect();
                writes.push(StoreWrite::put(key(wx, wy), value));
            }
            writes.push(self.world_age_write());
        }
        packets
    }

    fn prepare_floor_marks(
        &self,
        marks: impl Iterator<Item = ([f32; 3], u8, Option<i16>)>,
    ) -> (FloorMarks, Changes) {
        let mut changes = BTreeMap::new();
        let mut packets = Vec::new();
        for (position, kind, viewer) in marks {
            if position.iter().any(|axis| !axis.is_finite()) {
                continue;
            }
            let [x, y, z] = position.map(|axis| axis.floor() as i32);
            let at = (x, y, z);
            if let Some(map) = &self.map {
                if !self.site(at).is_some_and(|square| {
                    square
                        .sprites
                        .iter()
                        .any(|&sprite| map.tiles().is_floor(sprite))
                }) {
                    continue;
                }
            }
            let (wx, wy) = (x.div_euclid(8), y.div_euclid(8));
            let splats = changes
                .entry((wx, wy))
                .or_insert_with(|| self.floor_blood_splats(wx, wy));
            let index = if kind < 8 {
                splats
                    .iter()
                    .rev()
                    .find(|splat| splat.kind() < 8)
                    .map_or(1, |splat| splat.index() % 10 + 1)
            } else {
                0
            };
            let relative = [
                position[0] - (wx * 8) as f32,
                position[1] - (wy * 8) as f32,
                position[2],
            ];
            splats.push(FloorBloodSplat::new(
                relative,
                kind,
                self.world_age as f32,
                index,
            ));
            packets.push((at, encode_floor_blood(position, i32::from(kind)), viewer));
        }
        for splats in changes.values_mut() {
            let start = splats.len().saturating_sub(FloorBloodSplat::CHUNK_LIMIT);
            splats.drain(..start);
        }
        (FloorMarks(packets), changes)
    }

    pub(super) fn publish_floor_marks(&mut self, marks: FloorMarks) {
        // A linked craft or story saved the complete merged list atomically.
        for &((x, y, _), _, _) in &marks.0 {
            self.dirty_blood.forget((x.div_euclid(8), y.div_euclid(8)));
        }
        self.send_floor_marks(marks);
    }

    fn send_floor_marks(&mut self, FloorMarks(packets): FloorMarks) {
        for (at, payload, viewer) in packets {
            // The death camera stays at the impact after the player's live
            // position is removed. Disconnect or respawn clears dead membership.
            if let Some(id) =
                viewer.filter(|id| self.dead.contains(id) && !self.positions.contains_key(id))
            {
                self.push(
                    super::Target::Player(id),
                    PacketType::AddBlood,
                    payload.clone(),
                );
            }
            self.announce_m8_square(at, PacketType::AddBlood, payload);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{fixtures, inventory::Inventory, loot::LootTables};
    use nec_persist::MemoryStore;

    fn fixture(store: Box<dyn nec_persist::Store>) -> Game {
        let mut game = Game::new(Inventory::new(
            Box::new(fixtures::FakeMap),
            store,
            fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        game.frozen_elapsed_ms = Some(0);
        game
    }

    #[test]
    fn hot_chunk_keeps_first_deadline_order_cap_and_expiry() {
        let mut game = fixture(Box::new(MemoryStore::new()));
        game.world_age = 10.0;
        game.add_typed_floor_blood((0..1002).map(|i| ([1., 1., 0.], (i % 20) as u8, None)));
        game.frozen_elapsed_ms = Some(119_999);
        game.world_age = 11.0;
        game.add_typed_floor_blood(std::iter::once(([2., 2., 0.], 19, None)));
        let marks = game.floor_blood_splats(0, 0);
        assert_eq!(marks.len(), 1000);
        assert_eq!(marks[0].kind(), 3);
        assert_eq!(marks[999].world_age(), 11.0);
        game.checkpoint_floor_blood(119_999);
        assert_eq!(game.dirty_blood.due.len(), 1);
        assert!(game.inventory.store().get(&key(0, 0)).is_none());
        game.checkpoint_floor_blood(120_000);
        assert!(game.dirty_blood.chunks.is_empty());
        assert_eq!(game.inventory.store().get(&key(0, 0)).unwrap().len(), 9000);
        assert_eq!(game.floor_blood_splats(0, 0), marks);
        game.sandbox.blood_splat_lifespan_days = 1;
        game.world_age = 34.0;
        assert_eq!(game.floor_blood_splats(0, 0), marks[999..]);
    }

    #[test]
    fn failed_checkpoint_and_failed_clean_cannot_replay_stale_marks() {
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = fixture(store);
        game.add_floor_blood(&[[1.5, 1.5, 0.]]);
        fail();
        game.checkpoint_floor_blood(120_000);
        game.add_floor_blood(&[[5.5, 5.5, 0.]]);
        let at = (1, 1, 0);
        let clean = game.remove_blood_writes(at, false);
        fail();
        assert!(game.inventory.store_mut().commit(&clean).is_err());
        assert_eq!(game.floor_blood_splats(0, 0).len(), 2);
        game.inventory.store_mut().commit(&clean).unwrap();
        game.publish_remove_blood(at, false);
        game.checkpoint_floor_blood(120_001);
        assert!(game.dirty_blood.due.is_empty());
        assert_eq!(game.floor_blood_splats(0, 0).len(), 1);
        game.add_floor_blood(&[[3., 3., 0.]]);
        let progress = Key::Meta("story:done".into());
        let mark = ([2., 2., 0.], 4, None);
        fail();
        assert!(game
            .commit_floor_marks(
                [mark].into_iter(),
                vec![StoreWrite::put(progress.clone(), vec![1])]
            )
            .is_err());
        assert_eq!(game.floor_blood_splats(0, 0).len(), 2);
        assert!(game.inventory.store().get(&progress).is_none());
        game.commit_floor_marks(
            [mark].into_iter(),
            vec![StoreWrite::put(progress.clone(), vec![1])],
        )
        .unwrap();
        assert_eq!(game.inventory.store().get(&progress), Some(vec![1]));
        assert!(game.dirty_blood.due.is_empty());
        assert_eq!(game.floor_blood_splats(0, 0).len(), 3);
    }

    #[test]
    fn unload_retries_and_timer_bounds_work_per_pass() {
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = fixture(store);
        for i in -1..17 {
            game.add_floor_blood(&[[8.0 * i as f32 + 0.5, 2., 0.]]);
        }
        fail();
        game.unload_floor_blood(&HashSet::from([(-1, 0)]));
        assert_eq!(game.dirty_blood.chunks.len(), 18);
        game.checkpoint_floor_blood(1);
        assert!(game.inventory.store().get(&key(-1, 0)).is_some());
        assert_eq!(game.dirty_blood.chunks.len(), 17);
        game.checkpoint_floor_blood(120_000);
        assert_eq!(game.dirty_blood.chunks.len(), 1);
        game.checkpoint_floor_blood(120_001);
        assert!(game.dirty_blood.due.is_empty());
    }

    #[test]
    fn sqlite_reopen_keeps_ordered_profile_and_only_flushed_cosmetics() {
        let path = std::env::temp_dir().join(format!("floor-dirty-{}.db", std::process::id()));
        assert!(!path.exists());
        let open = || {
            fixture(Box::new(
                nec_persist::SqliteStore::open_server(&path).unwrap(),
            ))
        };
        let mut game = open();
        game.add_floor_blood(&[[1., 1., 0.]]);
        game.inventory
            .store_mut()
            .commit(&[StoreWrite::put(
                Key::Meta("profile:0:fixture".into()),
                vec![8],
            )])
            .unwrap();
        game.inventory.store_mut().flush().unwrap();
        drop(game);
        let mut game = open();
        assert_eq!(
            game.inventory.store().meta("profile:0:fixture"),
            Some(vec![8])
        );
        assert!(game.floor_blood_splats(0, 0).is_empty());
        game.setup_m7_options("SaveWorldEveryMinutes=1", None, None)
            .unwrap();
        game.add_floor_blood(&[[1., 1., 0.]]);
        game.tick_world_save(60_001);
        assert!(game.dirty_blood.due.is_empty());
        game.add_floor_blood(&[[2., 2., 0.]]);
        assert_eq!(game.console_command("save"), "World saved");
        assert!(game.dirty_blood.due.is_empty());
        game.add_floor_blood(&[[3., 3., 0.]]);
        let marks = game.floor_blood_splats(0, 0);
        assert_eq!(game.console_command("quit"), "Quit");
        drop(game);
        let game = open();
        assert_eq!(game.floor_blood_splats(0, 0), marks);
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn remove_blood_matches_stock_chunk_edges_and_only_wall_flag() {
        let mut game = Game::new(Inventory::new(
            Box::new(fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            fixtures::catalog(),
            LootTables::default(),
            1,
        ));
        game.add_floor_blood(&[
            [6.5, 2.5, 0.0],
            [7.5, 3.5, 1.0],
            [5.5, 2.5, 0.0],
            [8.5, 2.5, 0.0],
        ]);
        assert_eq!(game.floor_blood_splats(0, 0).len(), 3);
        assert!(game.remove_blood_writes((7, 2, 0), true).is_empty());
        let writes = game.remove_blood_writes((7, 2, 0), false);
        game.inventory.store_mut().commit(&writes).unwrap();
        game.publish_remove_blood((7, 2, 0), false);
        assert_eq!(game.floor_blood_splats(0, 0).len(), 1);
        assert_eq!(game.floor_blood_splats(1, 0).len(), 1);
    }
}
