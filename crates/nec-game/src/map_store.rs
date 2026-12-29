//! Keep durable save indices stable while the live map uses native object order.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::Arc;

use nec_persist::{CorpseRecord, Key, Store, StoreWrite};
use nec_world::{ChunkSquare, WorldMap};

const CACHED_LAYOUTS: usize = 128;
type ChunkLayout = HashMap<(u8, u8, i32), ChunkSquare>;

#[derive(Default)]
struct Layouts {
    chunks: HashMap<(i32, i32), (usize, ChunkLayout)>,
    order: VecDeque<(i32, i32)>,
}

pub(crate) struct MapStore {
    map: Arc<WorldMap>,
    store: Box<dyn Store>,
    layouts: RefCell<Layouts>,
}

impl MapStore {
    pub fn new(map: Arc<WorldMap>, store: Box<dyn Store>) -> Self {
        Self {
            map,
            store,
            layouts: RefCell::default(),
        }
    }

    fn with_layout<T>(
        &self,
        wx: i32,
        wy: i32,
        use_layout: impl FnOnce(Option<&ChunkLayout>) -> T,
    ) -> T {
        let at = (wx, wy);
        let revision = self.map.chunk_layout_revision(wx, wy);
        let mut cache = self.layouts.borrow_mut();
        if cache
            .chunks
            .get(&at)
            .is_none_or(|(cached, _)| *cached != revision)
        {
            let Some(chunk) = self.map.chunk(wx, wy) else {
                return use_layout(None);
            };
            let changed = chunk
                .squares
                .into_iter()
                .filter(ChunkSquare::has_index_remapping)
                .map(|square| ((square.x, square.y, square.z), square))
                .collect();
            if cache.chunks.contains_key(&at) {
                cache.order.retain(|key| *key != at);
            } else if cache.order.len() == CACHED_LAYOUTS {
                let oldest = cache.order.pop_front().expect("bounded map cache is full");
                cache.chunks.remove(&oldest);
            }
            cache.chunks.insert(at, (revision, changed));
            cache.order.push_back(at);
        }
        use_layout(cache.chunks.get(&at).map(|(_, layout)| layout))
    }

    fn disk_index(&self, at: (i32, i32, i32), object: i16) -> i16 {
        let Ok(index) = usize::try_from(object) else {
            return object;
        };
        let local = (at.0.rem_euclid(8) as u8, at.1.rem_euclid(8) as u8, at.2);
        self.with_layout(at.0.div_euclid(8), at.1.div_euclid(8), |layout| {
            layout
                .and_then(|squares| squares.get(&local))
                .and_then(|square| i16::try_from(square.legacy_object_index(index)).ok())
                .unwrap_or(object)
        })
    }

    fn disk_key(&self, key: &Key) -> Key {
        match *key {
            Key::ObjectContainer {
                x,
                y,
                z,
                object,
                container,
            } => Key::ObjectContainer {
                x,
                y,
                z,
                object: self.disk_index((x, y, z), object),
                container,
            },
            Key::ObjectState {
                wx,
                wy,
                xyz,
                object,
            } => {
                let z = i32::from(xyz.div_euclid(64));
                let local = i32::from(xyz.rem_euclid(64));
                let at = (wx * 8 + local % 8, wy * 8 + local / 8, z);
                Key::ObjectState {
                    wx,
                    wy,
                    xyz,
                    object: self.disk_index(at, object),
                }
            }
            _ => key.clone(),
        }
    }
}

impl Store for MapStore {
    fn flush(&mut self) -> io::Result<()> {
        self.store.flush()
    }

    fn set_commit_wakeup(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.store.set_commit_wakeup(wake);
    }

    fn periodic_write_busy(&self) -> bool {
        self.store.periodic_write_busy()
    }

    fn snapshots_pending(&self) -> bool {
        self.store.snapshots_pending()
    }

    fn meta_write_pending(&self, name: &str) -> bool {
        self.store.meta_write_pending(name)
    }

    fn get(&self, key: &Key) -> Option<Vec<u8>> {
        self.store.get(&self.disk_key(key))
    }

    fn queue_refresh(&mut self, mut writes: Vec<StoreWrite>) -> io::Result<Option<nec_persist::CommitResult>> {
        for write in &mut writes {
            write.key = self.disk_key(&write.key);
        }
        self.store.queue_refresh(writes)
    }

    fn commit_profile(&mut self, write: StoreWrite) -> io::Result<Option<nec_persist::ProfileCommit>> {
        if matches!(write.key, Key::Meta(_)) {
            self.store.commit_profile(write)
        } else {
            self.commit(&[write])?;
            Ok(None)
        }
    }

    fn schedule_snapshot(&mut self, writes: Vec<StoreWrite>) -> io::Result<()> {
        // Snapshot metadata has no map indices to
        // translate. Keep the underlying writer's scheduling semantics.
        if writes.iter().all(|w| matches!(w.key, Key::Meta(_))) {
            self.store.schedule_snapshot(writes)
        } else {
            self.commit(&writes)
        }
    }

    fn commit(&mut self, batch: &[StoreWrite]) -> io::Result<()> {
        let mut translated = None;
        for (index, write) in batch.iter().enumerate() {
            if matches!(
                write.key,
                Key::ObjectContainer { .. } | Key::ObjectState { .. }
            ) {
                let disk = self.disk_key(&write.key);
                if disk != write.key {
                    let writes = translated.get_or_insert_with(|| batch.to_vec());
                    writes[index].key = disk;
                }
            }
        }
        self.store.commit(translated.as_deref().unwrap_or(batch))
    }

    fn object_states(&self, wx: i32, wy: i32) -> Vec<(i16, i16, Vec<u8>)> {
        let mut states = self.store.object_states(wx, wy);
        if !states.is_empty() {
            self.with_layout(wx, wy, |layout| {
                let Some(layout) = layout else { return };
                states.retain_mut(|(xyz, object, _)| {
                    let local = xyz.rem_euclid(64) as u8;
                    let at = (local % 8, local / 8, i32::from(xyz.div_euclid(64)));
                    let Some(square) = layout.get(&at) else {
                        return true;
                    };
                    let Ok(old) = usize::try_from(*object) else {
                        return true;
                    };
                    if let Some(new) = square.live_object_index(old) {
                        *object = new as i16;
                        true
                    } else {
                        false
                    }
                });
            });
        }
        states
    }

    fn ground_object_state_chunks(&self, name_hash: i32) -> io::Result<Vec<(i32, i32)>> {
        self.store.ground_object_state_chunks(name_hash)
    }

    fn object_container_slots(&self, wx: i32, wy: i32) -> io::Result<Vec<Key>> {
        let mut keys = self.store.object_container_slots(wx, wy)?;
        if !keys.is_empty() {
            self.with_layout(wx, wy, |layout| {
                let Some(layout) = layout else { return };
                keys.retain_mut(|key| {
                    let Key::ObjectContainer {
                        x, y, z, object, ..
                    } = key
                    else {
                        return false;
                    };
                    let local = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, *z);
                    let Some(square) = layout.get(&local) else {
                        return true;
                    };
                    let Some(index) = usize::try_from(*object)
                        .ok()
                        .and_then(|old| square.live_object_index(old))
                        .and_then(|new| i16::try_from(new).ok())
                    else {
                        return false;
                    };
                    *object = index;
                    true
                });
            });
        }
        Ok(keys)
    }

    fn floor_squares(&self, wx: i32, wy: i32) -> Vec<(i32, i32, i32, Vec<u8>)> {
        self.store.floor_squares(wx, wy)
    }

    fn corpses_in_chunk(&self, wx: i32, wy: i32) -> Vec<CorpseRecord> {
        self.store.corpses_in_chunk(wx, wy)
    }

    fn corpse_count(&self, x: i32, y: i32, z: i32) -> usize {
        self.store.corpse_count(x, y, z)
    }

    fn nearby_corpse_squares(&self, wx: i32, wy: i32, z: i32) -> Vec<(i32, i32, usize)> {
        self.store.nearby_corpse_squares(wx, wy, z)
    }

    fn sprite_id(&self, key: &Key) -> Option<i32> {
        self.store.sprite_id(&self.disk_key(key))
    }

    fn quarantine(&mut self, key: &Key, reason: &str) -> io::Result<()> {
        self.store.quarantine(&self.disk_key(key), reason)
    }

    fn quarantined(&self) -> Vec<(Key, String)> {
        self.store.quarantined()
    }

    fn meta(&self, name: &str) -> Option<Vec<u8>> {
        self.store.meta(name)
    }

    fn try_meta(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        self.store.try_meta(name)
    }

    fn meta_entries(&self, prefix: &str) -> io::Result<Vec<(String, Vec<u8>)>> {
        self.store.meta_entries(prefix)
    }

    fn set_meta(&mut self, name: &str, value: &[u8]) -> io::Result<()> {
        self.store.set_meta(name, value)
    }
}
