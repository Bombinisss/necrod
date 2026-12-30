//! State of world objects that differs from the map: which doors are open, which
//! windows are locked. Served by `ChunkObjectStateResponse` (215) after the
//! client asks with `ChunkObjectStateRequest` (216).
//!
//! Only four object types override `saveState`, so only they appear here; a
//! container's contents are **not** object state (see `crate::inventory`).
//! The value stored is the object's name hash followed by its state bytes: the
//! hash is what the client checks before it applies the state, so a state that
//! was recorded for a different kind of object is ignored rather than misread.

use std::io;

use nec_persist::{Key, Store, StoreWrite};
use nec_proto::inventory::{
    door_state, encode_chunk_object_state, java_string_hash, window_state, DoorSync, ObjectState,
};
use nec_proto::map_object::WindowSync;

/// `getObjectName()` of the four types that have state.
pub const DOOR: &str = "Door";
pub const WINDOW: &str = "Window";
pub const CURTAIN: &str = "Curtain";

pub fn curtain_open(value: &[u8]) -> Option<bool> {
    (value.len() == 5 && value[..4] == java_string_hash(CURTAIN).to_be_bytes())
        .then(|| value[4] != 0)
}

pub fn curtain_write(square: (i32,i32,i32), object: i16, open: bool) -> StoreWrite {
    state_write(square, object, CURTAIN, &[u8::from(open)])
}

pub fn curtain_of(store: &dyn Store, (x, y, z): (i32, i32, i32), object: i16) -> bool {
    store.get(&key_for(x, y, z, object)).and_then(|v| curtain_open(&v)).unwrap_or(true)
}
pub const MANNEQUIN: &str = "Mannequin";
pub const WAVE_SIGNAL: &str = "WaveSignal";

fn key_for(x: i32, y: i32, z: i32, object: i16) -> Key {
    Key::ObjectState {
        wx: x.div_euclid(8),
        wy: y.div_euclid(8),
        xyz: (x.rem_euclid(8) + y.rem_euclid(8) * 8 + z * 64) as i16,
        object,
    }
}

/// Record the state of the `object`-th object on square `(x, y, z)`.
pub fn set_state(
    store: &mut dyn Store,
    square: (i32, i32, i32),
    object: i16,
    name: &str,
    state: &[u8],
) -> io::Result<()> {
    store.commit(&[state_write(square, object, name, state)])
}

fn state_write(
    (x, y, z): (i32, i32, i32),
    object: i16,
    name: &str,
    state: &[u8],
) -> StoreWrite {
    let mut value = java_string_hash(name).to_be_bytes().to_vec();
    value.extend_from_slice(state);
    StoreWrite::put(key_for(x, y, z, object), value)
}

pub fn set_door(
    store: &mut dyn Store,
    square: (i32, i32, i32),
    object: i16,
    open: bool,
    locked: bool,
) -> io::Result<()> {
    set_door_status(store, square, object, (open, locked, false, -1), None)
}

pub fn set_window(
    store: &mut dyn Store,
    square: (i32, i32, i32),
    object: i16,
    locked: bool,
) -> io::Result<()> {
    set_state(store, square, object, WINDOW, &window_state(locked))
}

/// A client opened, closed, locked or smashed a window: what it sent in
/// `SyncIsoObject` (open, destroyed, locked, permaLocked, glassRemoved, health).
/// **All six fields are kept**, not only the `locked` byte `IsoWindow.saveState`
/// writes: `open` is what the next chunk of that square is built from, because the
/// state response cannot carry it (6f).
pub fn set_window_sync(
    store: &mut dyn Store,
    square: (i32, i32, i32),
    object: i16,
    window: &WindowSync,
) -> io::Result<()> {
    store.commit(&[window_sync_write(square, object, window)])
}

pub fn window_sync_write(
    square: (i32, i32, i32),
    object: i16,
    window: &WindowSync,
) -> StoreWrite {
    state_write(square, object, WINDOW, &window.encode())
}

/// The stored window state of an object, if a window sync was recorded for it.
pub fn window_sync_of(
    store: &dyn Store,
    (x, y, z): (i32, i32, i32),
    object: i16,
) -> Option<WindowSync> {
    let value = store.get(&key_for(x, y, z, object))?;
    if value.len() != 4 + WindowSync::LEN || value[..4] != java_string_hash(WINDOW).to_be_bytes() {
        return None;
    }
    WindowSync::parse(&value[4..])
}

/// A door's stored `(open, locked, lockedByKey, keyId)`, if one was recorded.
pub fn door_of(
    store: &dyn Store,
    (x, y, z): (i32, i32, i32),
    object: i16,
) -> Option<(bool, bool, bool, i32)> {
    let value = store.get(&key_for(x, y, z, object))?;
    if !matches!(value.len(), 11 | 15 | 16) || value[..4] != java_string_hash(DOOR).to_be_bytes() {
        return None;
    }
    Some((
        value[4] != 0,
        value[5] != 0,
        value[6] != 0,
        i32::from_be_bytes(value[7..11].try_into().ok()?),
    ))
}

pub fn resolved_door_lock(value: &[u8]) -> Option<Vec<u8>> {
    if !matches!(value.len(), 11 | 15 | 16)
        || value[..4] != java_string_hash(DOOR).to_be_bytes()
        || value[5] == 0 || value[6] != 0 || value[7..11] == (-1i32).to_be_bytes()
    {
        return None;
    }
    let mut resolved = value.to_vec();
    resolved[6] = 1;
    Some(resolved)
}

pub fn door_health_of(store: &dyn Store, (x, y, z): (i32, i32, i32), object: i16) -> Option<i32> {
    let value = store.get(&key_for(x, y, z, object))?;
    if !matches!(value.len(), 15 | 16) || value[..4] != java_string_hash(DOOR).to_be_bytes() {
        return None;
    }
    Some(i32::from_be_bytes(value[11..15].try_into().ok()?))
}

pub fn set_door_status(
    store: &mut dyn Store,
    at: (i32, i32, i32),
    index: i16,
    (open, locked, by_key, key): (bool, bool, bool, i32),
    health: Option<i32>,
) -> io::Result<()> {
    let health = health.or_else(|| door_health_of(store, at, index));
    let sheet = door_flags(store, at, index);
    store.commit(&[door_with_sheet(at, index, (open, locked, by_key, key), health, sheet)])
}

pub fn door_status_write(
    at: (i32, i32, i32),
    index: i16,
    (open, locked, by_key, key): (bool, bool, bool, i32),
    health: Option<i32>,
) -> StoreWrite {
    door_with_sheet(at, index, (open, locked, by_key, key), health, 0)
}

/// The curtain flags are part of IsoDoor.save, never IsoDoor.saveState.
pub fn door_sheet(store: &dyn Store, at: (i32, i32, i32), index: i16) -> u8 {
    door_flags(store, at, index) & 7
}

// Keep CustomLock in the same versioned object record as the lock and sheet.
// The upper bits never go into the native curtain byte or saveState payload.
pub const CUSTOM_PRESENT: u8 = 8;
pub const CUSTOM_LOCK: u8 = 16;

pub fn door_flags(store: &dyn Store, (x, y, z): (i32, i32, i32), index: i16) -> u8 {
    store
        .get(&key_for(x, y, z, index))
        .filter(|v| v.len() == 16 && v[..4] == java_string_hash(DOOR).to_be_bytes())
        .map_or(0, |v| v[15] & (7 | CUSTOM_PRESENT | CUSTOM_LOCK))
}

pub fn custom_locked(store: &dyn Store, at: (i32, i32, i32), index: i16) -> bool {
    door_flags(store, at, index) & CUSTOM_LOCK != 0
}

pub fn door_with_sheet(
    at: (i32, i32, i32),
    index: i16,
    (open, locked, by_key, key): (bool, bool, bool, i32),
    health: Option<i32>,
    sheet: u8,
) -> StoreWrite {
    let mut state = door_state(open, locked, by_key, key);
    if let Some(health) = health {
        state.extend(health.to_be_bytes());
        if sheet & (1 | CUSTOM_PRESENT) != 0 {
            state.push(sheet & (7 | CUSTOM_PRESENT | CUSTOM_LOCK));
        }
    }
    state_write(at, index, DOOR, &state)
}

pub fn remove_authored_object_state(
    (x, y, z): (i32, i32, i32),
    removed: i16,
) -> StoreWrite {
    // MapStore translates the live index to its authored disk key. Other objects
    // keep their disk keys when the live map indexes shift after removal.
    StoreWrite::delete(key_for(x, y, z, removed))
}

/// A client opened, closed or locked a door: record what `IsoDoor.saveState`
/// writes (open, locked, locked by key, key id). The key id is not in the sync
/// body, so an existing record keeps its own and a new one has none (`-1`).
pub fn apply_door_sync(
    store: &mut dyn Store,
    square: (i32, i32, i32),
    object: i16,
    door: &DoorSync,
) -> io::Result<()> {
    let key_id = door_of(store, square, object).map_or(-1, |(_, _, _, key)| key);
    set_door_status(
        store,
        square,
        object,
        (door.open, door.locked, door.locked_by_key, key_id),
        None,
    )
}

/// The `ChunkObjectStateResponse` body for chunk `(wx, wy)`, or `None` when no
/// object in it has state (the reference cancels the packet instead of sending an
/// empty list, and the client asks again later).
pub fn chunk_response(store: &dyn Store, wx: i32, wy: i32) -> Option<Vec<u8>> {
    chunk_response_for_states(wx, wy, store.object_states(wx, wy))
}

pub fn chunk_response_for_states(
    wx: i32,
    wy: i32,
    states: Vec<(i16, i16, Vec<u8>)>,
) -> Option<Vec<u8>> {
    let states: Vec<ObjectState> = states
        .into_iter()
        // IsoCurtain.load reads its pose in the full object, not loadState.
        .filter(|(_, _, value)| value.len() > 4 && curtain_open(value).is_none())
        .map(|(xyz, object_index, value)| {
            let name_hash = i32::from_be_bytes(value[..4].try_into().expect("4 bytes"));
            let mut state = value[4..].to_vec();
            // A window is stored whole (see `set_window_sync`); `IsoWindow.saveState`
            // is only its `locked` byte, which is what the client reads back.
            if name_hash == java_string_hash(WINDOW) && state.len() == WindowSync::LEN {
                state = window_state(state[2] != 0);
            }
            if name_hash == java_string_hash(DOOR) && matches!(state.len(), 11 | 12) {
                state.truncate(7);
            }
            ObjectState {
                xyz,
                object_index,
                name_hash,
                state,
            }
        })
        .collect();
    encode_chunk_object_state(wx as i16, wy as i16, &states)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_persist::{MemoryStore, SqliteStore};

    #[test]
    fn a_toggled_door_is_in_its_chunks_response() {
        let mut store = MemoryStore::new();
        assert_eq!(chunk_response(&store, 1343, 1176), None, "nothing to say");
        // Square (10_745, 9_412, 0) is chunk (1343, 1176), local (1, 4).
        set_door(&mut store, (10_745, 9_412, 0), 3, true, false).unwrap();
        let bytes = chunk_response(&store, 1343, 1176).unwrap();
        assert_eq!(&bytes[..4], [0x05, 0x3f, 0x04, 0x98]);
        assert_eq!(i16::from_be_bytes([bytes[4], bytes[5]]), 1 + 4 * 8);
        assert_eq!(i16::from_be_bytes([bytes[6], bytes[7]]), 3, "object index");
        assert_eq!(
            i32::from_be_bytes(bytes[8..12].try_into().unwrap()),
            java_string_hash("Door")
        );
        assert_eq!(&bytes[12..14], [0, 7]);
        assert_eq!(&bytes[14..21], [1, 0, 0, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(&bytes[bytes.len() - 2..], [0xff, 0xff]);
        // Another chunk has nothing.
        assert_eq!(chunk_response(&store, 1344, 1176), None);
    }

    #[test]
    fn levels_use_the_xyz_formula() {
        let mut store = MemoryStore::new();
        set_window(&mut store, (8, 16, 2), 0, true).unwrap();
        let bytes = chunk_response(&store, 1, 2).unwrap();
        assert_eq!(i16::from_be_bytes([bytes[4], bytes[5]]), 2 * 64);
    }

    #[test]
    fn a_door_toggled_back_replaces_its_record() {
        let mut store = MemoryStore::new();
        set_door(&mut store, (1, 1, 0), 0, true, false).unwrap();
        set_door(&mut store, (1, 1, 0), 0, false, true).unwrap();
        let bytes = chunk_response(&store, 0, 0).unwrap();
        // One record: open 0, locked 1.
        assert_eq!(&bytes[14..17], [0, 1, 0]);
        assert_eq!(bytes.len(), 4 + 2 + 2 + 4 + 2 + 7 + 2);
    }

    #[test]
    fn door_state_survives_a_restart() {
        let path = std::env::temp_dir().join(format!("nec-doors-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let mut store = SqliteStore::open(&path).unwrap();
            set_door(&mut store, (10_745, 9_412, 0), 3, true, false).unwrap();
            set_window(&mut store, (10_746, 9_412, 0), 2, true).unwrap();
        }
        let store = SqliteStore::open(&path).unwrap();
        let bytes = chunk_response(&store, 1343, 1176).unwrap();
        // Two records, in square-index order: the door at local x 1, the window at 2.
        assert_eq!(i16::from_be_bytes([bytes[4], bytes[5]]), 1 + 4 * 8);
        assert_eq!(
            i16::from_be_bytes([
                bytes[4 + 2 + 2 + 4 + 2 + 7],
                bytes[4 + 2 + 2 + 4 + 2 + 7 + 1]
            ]),
            2 + 4 * 8
        );
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
}
