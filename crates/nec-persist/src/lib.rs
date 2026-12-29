//! nec-persist — what the server keeps between runs.
//!
//! The game asks storage a few questions ("what is in this container?", "what
//! state do the objects in this chunk have?") and needs one guarantee ("these
//! writes land together or not at all, and flush makes them durable").
//! [`Store`] is those questions; [`SqliteStore`] (`save.db`) is the answer;
//! [`MemoryStore`] is the same behaviour without a file, for tests.
//!
//! **SQLite is used here and nowhere else.** `nec-game` and `nec-server` see only
//! this trait. If a second crate starts issuing SQL the seam has failed
//! (`docs/SAVE-FORMAT-PROPOSAL.md`, decision 2).
//!
//! Values are opaque bytes: the game stores the `ItemContainer.save` payload for a
//! container (`docs/M4-PERSISTENCE.md` section 9), so the importer and the live
//! server share one encoder.

use std::collections::BTreeMap;
use std::io;

mod sqlite;

pub use sqlite::{slow_save_threshold, SqliteStore, FORMAT_VERSION, PAYLOAD_WORLD_VERSION};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CorpseSquare {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub index: i16,
}

pub struct CorpseRecord {
    pub square: CorpseSquare,
    pub appearance: Vec<u8>,
    pub inventory: Vec<u8>,
}

/// What is stored under. Ordered, so a chunk's object states are a range.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key {
    /// A container on a map object: the square, the object's index in the
    /// square's object list, and the container's index on the object. The value
    /// is `ItemContainer.save`.
    ObjectContainer {
        x: i32,
        y: i32,
        z: i32,
        object: i16,
        container: i16,
    },
    /// Items lying on one square (world items). Encoding is the game's.
    FloorItems {
        x: i32,
        y: i32,
        z: i32,
    },
    /// Immutable body data, created together with its inventory.
    CorpseAppearance(CorpseSquare),
    /// The body's current `ItemContainer.save` payload.
    CorpseInventory(CorpseSquare),
    Meta(String),
    /// A player's main inventory, by account and character slot. The value is
    /// `ItemContainer.save`.
    PlayerInventory {
        username: String,
        slot: u8,
    },
    /// The state of one object that overrides `saveState` (a door, a window,
    /// ...): chunk, square index `x + y*8 + z*64`, object index. The value is the
    /// name hash (`i32`, big endian) then the state bytes.
    ObjectState {
        wx: i32,
        wy: i32,
        xyz: i16,
        object: i16,
    },
}

/// One write in a batch: a value, or `None` to delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreWrite {
    /// Distinguish an in-place decay update from creation of a new corpse.
    update_appearance: bool,
    quarantine: Option<String>,
    pub key: Key,
    pub value: Option<Vec<u8>>,
    /// For a container on a map object: the sprite id of the object it was
    /// written for, so a later load can tell that the object at that index is no
    /// longer the one the container belonged to.
    pub sprite_id: Option<i32>,
}

impl StoreWrite {
    pub fn put(key: Key, value: Vec<u8>) -> Self {
        Self {
            update_appearance: false,
            quarantine: None,
            key,
            value: Some(value),
            sprite_id: None,
        }
    }

    pub fn update_corpse(square: CorpseSquare, appearance: Vec<u8>) -> Self {
        Self {
            update_appearance: true,
            ..Self::put(Key::CorpseAppearance(square), appearance)
        }
    }

    /// A container write that records the object's sprite.
    pub fn put_container(key: Key, value: Vec<u8>, sprite_id: i32) -> Self {
        Self {
            update_appearance: false,
            quarantine: None,
            key,
            value: Some(value),
            sprite_id: Some(sprite_id),
        }
    }

    pub fn delete(key: Key) -> Self {
        Self {
            update_appearance: false,
            quarantine: None,
            key,
            value: None,
            sprite_id: None,
        }
    }
}

/// Completion of a durable gameplay write on the ordered SQLite writer.
/// A lost sender is a failed write from the caller's point of view.
pub type CommitResult = std::sync::mpsc::Receiver<io::Result<()>>;
pub type ProfileCommit = CommitResult;

pub trait Store {
    /// Optional nonblocking wakeup after an ordered result becomes readable.
    /// The receipt remains the only source of success or failure.
    fn set_commit_wakeup(&mut self, _wake: std::sync::Arc<dyn Fn() + Send + Sync>) {}

    /// The live record under `key`. A quarantined record is not live.
    fn get(&self, key: &Key) -> Option<Vec<u8>>;

    /// Wait for all previously accepted changes to reach stable storage.
    /// Memory fixtures and synchronous import stores need no extra work.
    fn flush(&mut self) -> io::Result<()>;

    /// Apply every write in the batch to authoritative state or none.
    /// Server reads see the new state immediately. Use flush for durability.
    fn commit(&mut self, batch: &[StoreWrite]) -> io::Result<()>;

    /// Try to queue an ordered world or container refresh. None means
    /// nothing was submitted and the caller must use the ordinary commit.
    /// Keep the staged values private until the worker reports success.
    fn queue_refresh(&mut self, _writes: Vec<StoreWrite>) -> io::Result<Option<CommitResult>> {
        Ok(None)
    }

    /// Begin an immediate profile commit. None means it already succeeded.
    /// With a receiver, keep the change private until it returns Ok(Ok(())).
    /// Stores without a writer retain their synchronous semantics.
    fn commit_profile(&mut self, write: StoreWrite) -> io::Result<Option<ProfileCommit>> {
        self.commit(&[write])?;
        Ok(None)
    }

    /// Schedule a periodic snapshot of already live state. This is not a
    /// durability acknowledgement. Preserve order with subsequent reads
    /// and commits. Flush before shutdown. Never use for an action,
    /// an explicit save or a write whose result controls publication.
    /// Adapters must explicitly preserve the underlying scheduling policy.
    fn schedule_snapshot(&mut self, writes: Vec<StoreWrite>) -> io::Result<()>;

    /// Scheduling hint for periodic simulation work that can yield a tick.
    /// A foreground commit must still enforce ordering independently.
    fn snapshots_pending(&self) -> bool;

    /// True if reading this metadata would have to wait for the writer.
    fn meta_write_pending(&self, _name: &str) -> bool {
        self.snapshots_pending()
    }

    /// Advisory only. Periodic simulation can yield before staging a batch.
    /// A later commit must still enforce ordering.
    fn periodic_write_busy(&self) -> bool {
        self.snapshots_pending()
    }

    /// Every object state recorded in chunk `(wx, wy)`, in key order, as
    /// `(xyz, object index, value)`.
    fn object_states(&self, wx: i32, wy: i32) -> Vec<(i16, i16, Vec<u8>)>;

    /// Chunks containing saved ground-level state for the given object type.
    fn ground_object_state_chunks(&self, name_hash: i32) -> io::Result<Vec<(i32, i32)>>;

    /// Live persisted map container slots, including slots the client has yet to open.
    fn object_container_slots(&self, wx: i32, wy: i32) -> io::Result<Vec<Key>>;

    /// The ground records of chunk `(wx, wy)`: `(x, y, z, value)` per square that
    /// has items, in key order.
    fn floor_squares(&self, wx: i32, wy: i32) -> Vec<(i32, i32, i32, Vec<u8>)>;

    /// Bodies in square and static-moving-object index order.
    fn corpses_in_chunk(&self, wx: i32, wy: i32) -> Vec<CorpseRecord>;
    /// Only ground appearances in one loaded 64-tile server cell.
    fn corpse_appearances_in_cell(&self, cx: i32, cy: i32) -> Vec<(CorpseSquare, Vec<u8>)> {
        let mut rows = Vec::new();
        for wx in cx * 8..cx * 8 + 8 {
            for wy in cy * 8..cy * 8 + 8 {
                rows.extend(self.corpses_in_chunk(wx, wy).into_iter()
                    .map(|r| (r.square, r.appearance)));
            }
        }
        rows
    }

    fn corpse_count(&self, x: i32, y: i32, z: i32) -> usize;

    /// Ground bodies on one level, grouped by square across a stock 3-by-3 chunk neighborhood.
    fn nearby_corpse_squares(&self, wx: i32, wy: i32, z: i32) -> Vec<(i32, i32, usize)> {
        let mut squares = std::collections::BTreeMap::new();
        for cy in wy - 1..=wy + 1 {
            for cx in wx - 1..=wx + 1 {
                for corpse in self.corpses_in_chunk(cx, cy) {
                    if corpse.square.z == z {
                        *squares.entry((corpse.square.x, corpse.square.y)).or_insert(0) += 1;
                    }
                }
            }
        }
        squares.into_iter().map(|((x, y), count)| (x, y, count)).collect()
    }

    /// The sprite id a container record was written for, if it recorded one.
    fn sprite_id(&self, key: &Key) -> Option<i32>;

    /// Set a live container record aside: it stops being returned by [`get`], is
    /// kept untouched with the reason, and the key becomes free for a new record.
    /// **Items are never deleted because their container vanished.**
    ///
    /// [`get`]: Store::get
    fn quarantine(&mut self, key: &Key, reason: &str) -> io::Result<()>;

    /// Quarantined records and their reasons.
    fn quarantined(&self) -> Vec<(Key, String)>;

    /// World-level values (the loot seed, ...), by name.
    fn meta(&self, name: &str) -> Option<Vec<u8>>;

    /// Read one metadata value, distinguishing a missing key from a read failure.
    fn try_meta(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(self
            .meta_entries(name)?
            .into_iter()
            .find_map(|(key, bytes)| (key == name).then_some(bytes)))
    }

    fn meta_entries(&self, prefix: &str) -> io::Result<Vec<(String, Vec<u8>)>>;

    /// Write a world-level value, durably, before returning.
    fn set_meta(&mut self, name: &str, value: &[u8]) -> io::Result<()>;
}

#[derive(Debug, Default, Clone)]
pub struct MemoryStore {
    entries: BTreeMap<Key, (Vec<u8>, Option<i32>)>,
    quarantined: Vec<(Key, Vec<u8>, String)>,
    meta: BTreeMap<String, Vec<u8>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl Store for MemoryStore {
    fn flush(&mut self) -> io::Result<()> { Ok(()) }

    fn snapshots_pending(&self) -> bool {
        false
    }

    fn schedule_snapshot(&mut self, writes: Vec<StoreWrite>) -> io::Result<()> {
        self.commit(&writes)
    }

    fn get(&self, key: &Key) -> Option<Vec<u8>> {
        if let Key::Meta(name) = key {
            return self.meta(name);
        }
        self.entries.get(key).map(|(value, _)| value.clone())
    }

    fn commit(&mut self, batch: &[StoreWrite]) -> io::Result<()> {
        for write in batch {
            if let Key::Meta(name) = &write.key {
                match &write.value {
                    Some(value) => self.meta.insert(name.clone(), value.clone()),
                    None => self.meta.remove(name),
                };
                continue;
            }
            match &write.value {
                Some(value) => {
                    self.entries
                        .insert(write.key.clone(), (value.clone(), write.sprite_id));
                }
                None => {
                    self.entries.remove(&write.key);
                }
            }
        }
        Ok(())
    }

    fn object_states(&self, wx: i32, wy: i32) -> Vec<(i16, i16, Vec<u8>)> {
        let low = Key::ObjectState {
            wx,
            wy,
            xyz: i16::MIN,
            object: i16::MIN,
        };
        let high = Key::ObjectState {
            wx,
            wy,
            xyz: i16::MAX,
            object: i16::MAX,
        };
        self.entries
            .range(low..=high)
            .filter_map(|(key, (value, _))| match key {
                Key::ObjectState { xyz, object, .. } => Some((*xyz, *object, value.clone())),
                _ => None,
            })
            .collect()
    }

    fn ground_object_state_chunks(&self, name_hash: i32) -> io::Result<Vec<(i32, i32)>> {
        let hash = name_hash.to_be_bytes();
        let chunks: std::collections::BTreeSet<_> = self.entries.iter().filter_map(|(key, (value, _))| {
            match key {
                Key::ObjectState { wx, wy, xyz, .. } if (0..64).contains(xyz) && value.starts_with(&hash) => Some((*wx, *wy)),
                _ => None,
            }
        }).collect();
        Ok(chunks.into_iter().collect())
    }

    fn object_container_slots(&self, wx: i32, wy: i32) -> io::Result<Vec<Key>> {
        Ok(self
            .entries
            .keys()
            .filter(|key| {
                matches!(key, Key::ObjectContainer { x, y, .. }
                if x.div_euclid(8) == wx && y.div_euclid(8) == wy)
            })
            .cloned()
            .collect())
    }

    fn floor_squares(&self, wx: i32, wy: i32) -> Vec<(i32, i32, i32, Vec<u8>)> {
        self.entries
            .iter()
            .filter_map(|(key, (value, _))| match key {
                Key::FloorItems { x, y, z } if x.div_euclid(8) == wx && y.div_euclid(8) == wy => {
                    Some((*x, *y, *z, value.clone()))
                }
                _ => None,
            })
            .collect()
    }

    fn corpses_in_chunk(&self, wx: i32, wy: i32) -> Vec<CorpseRecord> {
        self.entries
            .iter()
            .filter_map(|(key, (appearance, _))| {
                let Key::CorpseAppearance(square) = key else {
                    return None;
                };
                if (square.x.div_euclid(8), square.y.div_euclid(8)) != (wx, wy) {
                    return None;
                }
                Some(CorpseRecord {
                    square: *square,
                    appearance: appearance.clone(),
                    inventory: self.get(&Key::CorpseInventory(*square))?,
                })
            })
            .collect()
    }

    fn corpse_count(&self, x: i32, y: i32, z: i32) -> usize {
        let key = |index| Key::CorpseAppearance(CorpseSquare { x, y, z, index });
        self.entries.range(key(0)..=key(i16::MAX)).count()
    }

    fn sprite_id(&self, key: &Key) -> Option<i32> {
        self.entries.get(key).and_then(|(_, sprite)| *sprite)
    }

    fn quarantine(&mut self, key: &Key, reason: &str) -> io::Result<()> {
        if let Some((value, _)) = self.entries.remove(key) {
            self.quarantined
                .push((key.clone(), value, reason.to_owned()));
        }
        Ok(())
    }

    fn quarantined(&self) -> Vec<(Key, String)> {
        self.quarantined
            .iter()
            .map(|(key, _, reason)| (key.clone(), reason.clone()))
            .collect()
    }

    fn meta(&self, name: &str) -> Option<Vec<u8>> {
        self.meta.get(name).cloned()
    }

    fn try_meta(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(self.meta(name))
    }

    fn meta_entries(&self, prefix: &str) -> io::Result<Vec<(String, Vec<u8>)>> {
        Ok(self
            .meta
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(key, bytes)| (key.clone(), bytes.clone()))
            .collect())
    }

    fn set_meta(&mut self, name: &str, value: &[u8]) -> io::Result<()> {
        self.meta.insert(name.to_owned(), value.to_vec());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn container(n: i32) -> Key {
        Key::ObjectContainer {
            x: n,
            y: 2,
            z: 0,
            object: 1,
            container: 0,
        }
    }

    /// The behaviour every store must have, run against both.
    pub(crate) fn behaves_like_a_store(store: &mut dyn Store) {
        // A batch lands together; a delete removes.
        store
            .commit(&[
                StoreWrite::put(container(1), vec![1]),
                StoreWrite::put(container(2), vec![2]),
            ])
            .unwrap();
        assert_eq!(store.get(&container(1)), Some(vec![1]));
        store.commit(&[StoreWrite::delete(container(1))]).unwrap();
        assert_eq!(store.get(&container(1)), None);
        assert_eq!(store.get(&container(2)), Some(vec![2]));
        // A later put replaces.
        store
            .commit(&[StoreWrite::put(container(2), vec![9])])
            .unwrap();
        assert_eq!(store.get(&container(2)), Some(vec![9]));

        // Object states are a per-chunk range in key order.
        let state = |wx, wy, xyz, object| {
            StoreWrite::put(
                Key::ObjectState {
                    wx,
                    wy,
                    xyz,
                    object,
                },
                vec![0, 0, 0, 1, xyz as u8],
            )
        };
        store
            .commit(&[
                state(1, 1, 5, 0),
                state(1, 1, 3, 2),
                state(1, 2, 9, 0),
                state(2, 1, 9, 0),
            ])
            .unwrap();
        assert_eq!(
            store.object_states(1, 1),
            [(3, 2, vec![0, 0, 0, 1, 3]), (5, 0, vec![0, 0, 0, 1, 5])],
            "only chunk (1, 1), in key order"
        );
        assert!(store.object_states(7, 7).is_empty());
        store.commit(&[state(3, 1, 64, 0), state(4, 1, -64, 0)]).unwrap();
        assert_eq!(store.ground_object_state_chunks(1).unwrap(), [(1, 1), (1, 2), (2, 1)]);
        assert!(store.ground_object_state_chunks(2).unwrap().is_empty());

        // Ground records are found by chunk.
        let floor = |x, y| StoreWrite::put(Key::FloorItems { x, y, z: 0 }, vec![x as u8]);
        store
            .commit(&[floor(8, 8), floor(15, 9), floor(16, 8), floor(8, 16)])
            .unwrap();
        let found: Vec<(i32, i32)> = store
            .floor_squares(1, 1)
            .into_iter()
            .map(|(x, y, _, _)| (x, y))
            .collect();
        assert_eq!(found, [(8, 8), (15, 9)], "only chunk (1, 1)");
        store
            .commit(&[StoreWrite::delete(Key::FloorItems { x: 8, y: 8, z: 0 })])
            .unwrap();
        assert_eq!(store.floor_squares(1, 1).len(), 1);

        let body = |x, y, z, index| CorpseSquare { x, y, z, index };
        let same_square = body(-8, -8, 0, 0);
        let bodies = [
            same_square,
            body(-8, -8, 0, 1),
            body(15, 15, 0, 0),
            body(16, 15, 0, 0),
            body(15, 15, 1, 0),
        ];
        let writes: Vec<_> = bodies.into_iter().flat_map(|square| [
            StoreWrite::put(Key::CorpseAppearance(square), vec![0]),
            StoreWrite::put(Key::CorpseInventory(square), vec![0]),
        ]).collect();
        store.commit(&writes).unwrap();
        assert_eq!(store.nearby_corpse_squares(0, 0, 0), [(-8, -8, 2), (15, 15, 1)]);
        store.commit(&[StoreWrite::delete(Key::CorpseAppearance(same_square))]).unwrap();
        assert_eq!(store.nearby_corpse_squares(0, 0, 0), [(-8, -8, 1), (15, 15, 1)]);

        // A container remembers the sprite it was written for.
        store
            .commit(&[StoreWrite::put_container(container(5), vec![5], 2000)])
            .unwrap();
        assert_eq!(store.sprite_id(&container(5)), Some(2000));
        assert_eq!(store.sprite_id(&container(2)), None);

        // Quarantine keeps the record, frees the key, and says why.
        store.quarantine(&container(5), "sprite changed").unwrap();
        assert_eq!(store.get(&container(5)), None);
        assert_eq!(
            store.quarantined(),
            [(container(5), "sprite changed".to_owned())]
        );
        store
            .commit(&[StoreWrite::put(container(5), vec![6])])
            .unwrap();
        assert_eq!(store.get(&container(5)), Some(vec![6]), "the key is free");
        assert_eq!(store.quarantined().len(), 1, "and the old record is kept");

        // World values.
        assert_eq!(store.meta("loot_seed"), None);
        store.set_meta("loot_seed", &[1, 2, 3]).unwrap();
        assert_eq!(store.meta("loot_seed"), Some(vec![1, 2, 3]));
    }

    #[test]
    fn the_memory_store_behaves_like_a_store() {
        behaves_like_a_store(&mut MemoryStore::new());
    }
}
