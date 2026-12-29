//! `save.db`: the world's SQLite file (`docs/SAVE-FORMAT-PROPOSAL.md`).
//!
//! Offline stores use WAL and FULL synchronization. When [`Store::commit`] returns, the batch
//! is on disk for those stores. The server commits in RAM and drains whole
//! transactions in order to the same SQLite format. Flush is the durability fence.
//! `PRAGMA user_version` is the format version; a file with a **newer** version
//! than this build knows is refused rather than opened.
//!
//! Every reference-format payload carries the `worldVersion` it was written at
//! (`payload_world_version`): those bytes are the wire format at that version, and
//! a later version is served from them as they are until a migration exists.

use std::io;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::{CorpseRecord, CorpseSquare, Key, Store, StoreWrite};

mod snapshots;
mod live;
mod timing;
pub use timing::slow_save_threshold;
use timing::Timer;
#[cfg(any(test, feature = "writer-fixtures"))]
use snapshots::Snapshots;

/// Necrod's own layout version, in `PRAGMA user_version`.
pub const FORMAT_VERSION: i32 = 2;
/// The reference `worldVersion` the stored payloads are in.
pub const PAYLOAD_WORLD_VERSION: i32 = 253;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (
    name  TEXT PRIMARY KEY,
    value BLOB NOT NULL
) WITHOUT ROWID;

-- A container on a map object. `quarantine` is NULL for a live record; a record
-- whose object is gone is kept, set aside with the reason, and never deleted.
CREATE TABLE IF NOT EXISTS containers (
    id                    INTEGER PRIMARY KEY,
    x                     INTEGER NOT NULL,
    y                     INTEGER NOT NULL,
    z                     INTEGER NOT NULL,
    object                INTEGER NOT NULL,
    container             INTEGER NOT NULL,
    sprite_id             INTEGER,
    payload               BLOB    NOT NULL,
    payload_world_version INTEGER NOT NULL,
    quarantine            TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS containers_live
    ON containers (x, y, z, object, container) WHERE quarantine IS NULL;

CREATE TABLE IF NOT EXISTS floor_items (
    x                     INTEGER NOT NULL,
    y                     INTEGER NOT NULL,
    z                     INTEGER NOT NULL,
    payload               BLOB    NOT NULL,
    payload_world_version INTEGER NOT NULL,
    PRIMARY KEY (x, y, z)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS player_inventories (
    username              TEXT    NOT NULL CHECK (length(username) > 0),
    slot                  INTEGER NOT NULL,
    payload               BLOB    NOT NULL,
    payload_world_version INTEGER NOT NULL,
    PRIMARY KEY (username, slot)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS object_states (
    wx        INTEGER NOT NULL,
    wy        INTEGER NOT NULL,
    xyz       INTEGER NOT NULL,
    object    INTEGER NOT NULL,
    name_hash INTEGER NOT NULL,
    state     BLOB    NOT NULL,
    PRIMARY KEY (wx, wy, xyz, object)
) WITHOUT ROWID;
";

const SCHEMA_V2: &str = "
CREATE TABLE corpses (
    x                     INTEGER NOT NULL,
    y                     INTEGER NOT NULL,
    z                     INTEGER NOT NULL,
    body_index            INTEGER NOT NULL,
    appearance            BLOB    NOT NULL,
    inventory             BLOB    NOT NULL DEFAULT X'',
    payload_world_version INTEGER NOT NULL,
    PRIMARY KEY (x, y, z, body_index)
) WITHOUT ROWID;
";

pub struct SqliteStore {
    live: Option<live::Writeback>,
    #[cfg(any(test, feature = "writer-fixtures"))]
    snapshots: Option<Snapshots>,
    conn: Connection,
}

impl std::fmt::Debug for SqliteStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SqliteStore")
    }
}

fn io_error(error: rusqlite::Error) -> io::Error {
    io::Error::other(error)
}

impl SqliteStore {
    /// Only needed to identify worlds created before registry persistence.
    pub fn payload_versions(&self) -> io::Result<Vec<i32>> {
        self.finish_snapshots();
        let mut query = self.conn.prepare(
            "SELECT payload_world_version FROM containers
             UNION SELECT payload_world_version FROM floor_items
             UNION SELECT payload_world_version FROM player_inventories
             UNION SELECT payload_world_version FROM corpses"
        ).map_err(io_error)?;
        let rows = query.query_map([], |row| row.get(0)).map_err(io_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(io_error)
    }

    /// Include committed WAL pages without pausing the gameplay writer.
    pub fn snapshot(source: &Path, destination: &Path) -> io::Result<()> {
        let reader = Connection::open_with_flags(source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(io_error)?;
        let output = destination.to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid snapshot path"))?;
        drop(std::fs::OpenOptions::new().write(true).create_new(true).open(destination)?);
        if let Err(error) = reader.execute("VACUUM INTO ?1", params![output]) {
            let _ = std::fs::remove_file(destination);
            return Err(io_error(error));
        }
        Ok(())
    }

    /// Open (or create) `save.db` at `path`.
    pub fn open(path: &Path) -> io::Result<Self> {
        let conn = Connection::open(path).map_err(io_error)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(io_error)?;
        Self::prepare(conn, Some(path))
    }

    /// The server has one authoritative RAM image and one ordered disk writer.
    pub fn open_server(path: &Path) -> io::Result<Self> {
        live::open(path)
    }

    /// Exercise receipt-based adapters and their fault injection in isolation.
    /// Not available in the server executable.
    #[cfg(any(test, feature = "writer-fixtures"))]
    pub fn open_writer_fixture(path: &Path) -> io::Result<Self> {
        let mut store = Self::open(path)?;
        let mode: String = store.conn.pragma_query_value(None, "journal_mode", |r| r.get(0))
            .map_err(io_error)?;
        if mode.eq_ignore_ascii_case("wal") {
            store.snapshots = Some(Snapshots::start(Self::open(path)?)?);
        }
        Ok(store)
    }

    fn commit_timed(&mut self, batch: &[StoreWrite], timer: Option<Timer>) -> io::Result<()> {
        self.finish_snapshots();
        if batch.is_empty() {
            return Ok(());
        }
        let mut steps = [None; 3];
        let result = (|| {
            steps[0] = timer.as_ref().map(Timer::elapsed);
            let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(io_error)?;
            steps[1] = timer.as_ref().map(Timer::elapsed);
            // Dropping tx on error rolls the whole batch back.
            for write in batch {
                apply(&tx, write)?;
            }
            steps[2] = timer.as_ref().map(Timer::elapsed);
            tx.commit().map_err(io_error)
        })();
        if let Some(timer) = timer {
            timer.finish(batch, steps, result.is_ok());
        }
        result
    }

    fn finish_snapshots(&self) {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.finish();
        }
    }

    /// A store that lives only as long as the value: for tests.
    pub fn open_in_memory() -> io::Result<Self> {
        Self::prepare(Connection::open_in_memory().map_err(io_error)?, None)
    }

    fn prepare(mut conn: Connection, path: Option<&Path>) -> io::Result<Self> {
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(io_error)?;
        let version: i32 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(io_error)?;
        if version > FORMAT_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "save.db is format version {version}; this build understands up to \
                     {FORMAT_VERSION} and will not open it"
                ),
            ));
        }
        if version < FORMAT_VERSION {
            if let Some(path) = path.filter(|_| version != 0) {
                backup_for_migration(&conn, path, version)?;
            }
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(io_error)?;
            let version: i32 = tx
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .map_err(io_error)?;
            if version == 0 {
                tx.execute_batch(SCHEMA).map_err(io_error)?;
            }
            if version < 2 {
                tx.execute_batch(SCHEMA_V2).map_err(io_error)?;
                tx.pragma_update(None, "user_version", FORMAT_VERSION)
                    .map_err(io_error)?;
            }
            tx.commit().map_err(io_error)?;
        }
        Ok(Self { conn, live: None, #[cfg(any(test, feature = "writer-fixtures"))] snapshots: None })
    }

    #[cfg(test)]
    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }
}

fn backup_for_migration(conn: &Connection, path: &Path, version: i32) -> io::Result<()> {
    for attempt in 0.. {
        let suffix = if attempt == 0 {
            format!(".v{version}.bak")
        } else {
            format!(".v{version}.{attempt}.bak")
        };
        let mut backup = path.as_os_str().to_os_string();
        backup.push(suffix);
        let backup = backup
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "save path is not UTF-8"))?;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(backup)
        {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            result => drop(result?),
        }
        if let Err(error) = conn.execute("VACUUM INTO ?1", params![backup]) {
            let _ = std::fs::remove_file(backup);
            return Err(io_error(error));
        }
        return Ok(());
    }
    unreachable!("the backup name iterator is unbounded")
}

impl Store for SqliteStore {
    #[cfg(any(test, feature = "writer-fixtures"))]
    fn periodic_write_busy(&self) -> bool {
        if self.snapshots_pending() {
            return true;
        }
        if self.snapshots.is_none() {
            return false;
        }
        // A separate writer can hold the WAL even when our queue is empty.
        // Probe only at periodic admission, without waiting or writing pages.
        // Restore the foreground connection's timeout before any real work.
        let Ok(ms) = self.conn.pragma_query_value(None, "busy_timeout", |row| row.get::<_, u32>(0)) else {
            return false;
        };
        if self.conn.busy_timeout(std::time::Duration::ZERO).is_err() {
            return false;
        }
        let probe = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate);
        if let Err(error) = self.conn.busy_timeout(std::time::Duration::from_millis(ms.into())) {
            eprintln!("could not restore SQLite busy timeout: {error}");
        }
        // An empty transaction rolls back on drop. Surface genuine storage
        // errors through the regular commit instead of hiding them as busy.
        probe.is_err_and(|e| e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy))
    }

    #[cfg(any(test, feature = "writer-fixtures"))]
    fn set_commit_wakeup(&mut self, wake: std::sync::Arc<dyn Fn() + Send + Sync>) {
        if let Some(queue) = &mut self.snapshots {
            queue.wake = Some(wake);
        }
    }

    #[cfg(any(test, feature = "writer-fixtures"))]
    fn snapshots_pending(&self) -> bool {
        self.snapshots.as_ref().is_some_and(Snapshots::busy)
    }

    #[cfg(any(test, feature = "writer-fixtures"))]
    fn meta_write_pending(&self, name: &str) -> bool {
        self.snapshots.as_ref().is_some_and(|queue| queue.meta_pending(name))
    }

    fn get(&self, key: &Key) -> Option<Vec<u8>> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let (Some(queue), Key::ObjectContainer { .. } | Key::CorpseInventory(_) | Key::CorpseAppearance(_)) = (&self.snapshots, key) {
            queue.before_read(|pending| pending == key);
        }
        match key {
            Key::ObjectContainer {
                x,
                y,
                z,
                object,
                container,
            } => self.conn.query_row(
                "SELECT payload FROM containers
                 WHERE x=?1 AND y=?2 AND z=?3 AND object=?4 AND container=?5
                   AND quarantine IS NULL",
                params![x, y, z, object, container],
                |row| row.get(0),
            ),
            Key::FloorItems { x, y, z } => self.conn.query_row(
                "SELECT payload FROM floor_items WHERE x=?1 AND y=?2 AND z=?3",
                params![x, y, z],
                |row| row.get(0),
            ),
            Key::CorpseAppearance(square) | Key::CorpseInventory(square) => {
                let column = if matches!(key, Key::CorpseAppearance(_)) {
                    "appearance"
                } else {
                    "inventory"
                };
                self.conn.query_row(
                    &format!("SELECT {column} FROM corpses WHERE x=?1 AND y=?2 AND z=?3 AND body_index=?4"),
                    params![square.x, square.y, square.z, square.index],
                    |row| row.get(0),
                )
            }
            Key::Meta(name) => return self.meta(name),
            Key::PlayerInventory { username, slot } => self.conn.query_row(
                "SELECT payload FROM player_inventories WHERE username=?1 AND slot=?2",
                params![username, slot],
                |row| row.get(0),
            ),
            Key::ObjectState {
                wx,
                wy,
                xyz,
                object,
            } => self.conn.query_row(
                "SELECT name_hash, state FROM object_states
                     WHERE wx=?1 AND wy=?2 AND xyz=?3 AND object=?4",
                params![wx, wy, xyz, object],
                |row| {
                    let hash: i32 = row.get(0)?;
                    let state: Vec<u8> = row.get(1)?;
                    Ok(joined_state(hash, &state))
                },
            ),
        }
        .optional()
        .ok()
        .flatten()
    }

    #[cfg(any(test, feature = "writer-fixtures"))]
    fn queue_refresh(&mut self, writes: Vec<StoreWrite>) -> io::Result<Option<crate::CommitResult>> {
        let Some(queue) = &mut self.snapshots else { return Ok(None) };
        let animal = matches!(writes.as_slice(), [record, allocator]
            if matches!(&record.key, Key::Meta(k) if k.starts_with("m8:animal:"))
            && matches!(&allocator.key, Key::Meta(k) if k == "item_id_rng")
            && record.value.is_some() && allocator.value.is_some());
        let corpse_fill = matches!(writes.as_slice(), [body, rest @ .., allocator]
            if matches!(body.key, Key::CorpseInventory(_)) && body.value.is_some()
            && matches!(&allocator.key, Key::Meta(k) if k == "item_id_rng") && allocator.value.is_some()
            && rest.iter().all(|w| matches!(w.key, Key::Meta(_))));
        let corpse_create = matches!(writes.as_slice(), [retired @ .., skin, items, cursor, allocator]
            if matches!((&skin.key, &items.key),
                (Key::CorpseAppearance(a), Key::CorpseInventory(b)) if a == b)
            && !skin.update_appearance && skin.value.is_some() && items.value.is_some()
            && matches!(&cursor.key, Key::Meta(k) if k == "last_corpse_id")
            && matches!(&allocator.key, Key::Meta(k) if k == "item_id_rng")
            && cursor.value.is_some() && allocator.value.is_some()
            && {
                let retired = match retired {
                    [rest @ .., profile] if profile.value.is_some()
                        && matches!(&profile.key, Key::Meta(k) if k.starts_with("profile:")) => rest,
                    other => other,
                };
                match retired {
                    [] => true,
                    [record] => record.value.is_none()
                        && matches!(&record.key, Key::Meta(k) if k.starts_with("zombie:ordinary:")),
                    [record, appearance] => record.value.is_none() && appearance.value.is_none()
                        && matches!((&record.key, &appearance.key), (Key::Meta(k), Key::Meta(a))
                            if k.strip_prefix("zombie:ordinary:").is_some_and(|id|
                                a.strip_prefix("zombie:appearance:") == Some(id))),
                    _ => false,
                }
            });
        let containers = writes.iter().any(|w| matches!(w.key, Key::ObjectContainer { .. }))
            && writes.iter().all(|w| matches!(w.key, Key::ObjectContainer { .. } | Key::Meta(_)));
        let weather = matches!(writes.as_slice(), [climate, age]
            if matches!(&climate.key, Key::Meta(k) if k == "m8:climate")
            && matches!(&age.key, Key::Meta(k) if k == "m6:world_age_hours")
            && climate.value.is_some() && age.value.is_some());
        let plots = matches!(writes.as_slice(), [records @ .., allocator]
            if matches!(&allocator.key, Key::Meta(k) if k == "item_id_rng") && allocator.value.is_some()
            && records.iter().any(|w| matches!(&w.key, Key::Meta(k) if k.starts_with("m8:plot:")))
            && records.iter().all(|w| w.value.is_some() && matches!(&w.key, Key::Meta(k)
                if k.starts_with("m8:plot:") || k.starts_with("m8:square:"))));
        let object = matches!(writes.as_slice(), [record]
            if matches!(record.key, Key::ObjectState { .. }) && record.value.is_some());
        let wear = matches!(writes.as_slice(), [inventory, worn, allocator]
            if matches!((&inventory.key, &worn.key),
                (Key::PlayerInventory { username, slot }, Key::Meta(name))
                    if *name == format!("worn:{username}:{slot}"))
            && matches!(&allocator.key, Key::Meta(k) if k == "item_id_rng")
            && writes.iter().all(|w| w.value.is_some()));
        if !animal && !corpse_fill && !corpse_create && !containers && !weather && !plots && !object && !wear {
            return Ok(None);
        }
        let (report, result) = std::sync::mpsc::channel();
        queue.submit(writes, Some(report))?;
        Ok(Some(result))
    }

    #[cfg(any(test, feature = "writer-fixtures"))]
    fn commit_profile(&mut self, write: StoreWrite) -> io::Result<Option<crate::ProfileCommit>> {
        if let Some(queue) = &mut self.snapshots {
            if matches!(&write.key, Key::Meta(name) if name.starts_with("profile:")) && write.value.is_some() {
                let (report, result) = std::sync::mpsc::channel();
                queue.submit(vec![write], Some(report))?;
                return Ok(Some(result));
            }
        }
        self.commit(&[write])?;
        Ok(None)
    }

    #[cfg(not(any(test, feature = "writer-fixtures")))]
    fn snapshots_pending(&self) -> bool { false }

    fn schedule_snapshot(&mut self, writes: Vec<StoreWrite>) -> io::Result<()> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &mut self.snapshots {
            if !writes.is_empty() && writes.iter().all(snapshots::periodic_record) {
                return queue.submit(writes, None);
            }
        }
        self.commit(&writes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.finish_snapshots();
        if let Some(live) = &self.live { live.flush()?; }
        Ok(())
    }

    fn commit(&mut self, batch: &[StoreWrite]) -> io::Result<()> {
        if let Some(live) = &self.live {
            return live.accept(&mut self.conn, batch);
        }
        self.commit_timed(batch, Timer::start("foreground"))
    }

    fn object_states(&self, wx: i32, wy: i32) -> Vec<(i16, i16, Vec<u8>)> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.before_read(|key| matches!(key, Key::ObjectState { wx: x, wy: y, .. }
                if (*x, *y) == (wx, wy)));
        }
        let Ok(mut statement) = self.conn.prepare_cached(
            "SELECT xyz, object, name_hash, state FROM object_states
             WHERE wx=?1 AND wy=?2 ORDER BY xyz, object",
        ) else {
            return Vec::new();
        };
        let rows = statement.query_map(params![wx, wy], |row| {
            let hash: i32 = row.get(2)?;
            let state: Vec<u8> = row.get(3)?;
            Ok((row.get(0)?, row.get(1)?, joined_state(hash, &state)))
        });
        match rows {
            Ok(rows) => rows.filter_map(Result::ok).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn ground_object_state_chunks(&self, name_hash: i32) -> io::Result<Vec<(i32, i32)>> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.before_read(|key| matches!(key, Key::ObjectState { xyz: 0..=63, .. }));
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT DISTINCT wx, wy FROM object_states WHERE name_hash = ?1
             AND xyz BETWEEN 0 AND 63 ORDER BY wx, wy",
        ).map_err(io_error)?;
        let rows = statement.query_map([name_hash], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(io_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(io_error)
    }

    fn object_container_slots(&self, wx: i32, wy: i32) -> io::Result<Vec<Key>> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.before_read(|key| matches!(key, Key::ObjectContainer { x, y, .. }
                if x.div_euclid(8) == wx && y.div_euclid(8) == wy));
        }
        let mut statement = self
            .conn
            .prepare_cached(
                "SELECT x, y, z, object, container FROM containers
             WHERE quarantine IS NULL AND x BETWEEN ?1 AND ?2 AND y BETWEEN ?3 AND ?4
             ORDER BY x, y, z, object, container",
            )
            .map_err(io_error)?;
        let (x0, y0) = (i64::from(wx) * 8, i64::from(wy) * 8);
        let rows = statement
            .query_map(params![x0, x0 + 7, y0, y0 + 7], |row| {
                Ok(Key::ObjectContainer {
                    x: row.get(0)?,
                    y: row.get(1)?,
                    z: row.get(2)?,
                    object: row.get(3)?,
                    container: row.get(4)?,
                })
            })
            .map_err(io_error)?;
        rows.collect::<Result<_, _>>().map_err(io_error)
    }

    fn floor_squares(&self, wx: i32, wy: i32) -> Vec<(i32, i32, i32, Vec<u8>)> {
        let Ok(mut statement) = self.conn.prepare(
            "SELECT x, y, z, payload FROM floor_items
             WHERE x BETWEEN ?1 AND ?2 AND y BETWEEN ?3 AND ?4 ORDER BY x, y, z",
        ) else {
            return Vec::new();
        };
        let (x0, y0) = (wx * 8, wy * 8);
        let rows = statement.query_map(params![x0, x0 + 7, y0, y0 + 7], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        });
        match rows {
            Ok(rows) => rows.filter_map(Result::ok).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn corpses_in_chunk(&self, wx: i32, wy: i32) -> Vec<CorpseRecord> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.before_read(|key| matches!(key, Key::CorpseInventory(s)
                if s.x.div_euclid(8) == wx && s.y.div_euclid(8) == wy));
        }
        let Ok(mut statement) = self.conn.prepare_cached(
            "SELECT x, y, z, body_index, appearance, inventory FROM corpses
             WHERE x BETWEEN ?1 AND ?2 AND y BETWEEN ?3 AND ?4
             ORDER BY x, y, z, body_index",
        ) else {
            return Vec::new();
        };
        let (x, y) = (i64::from(wx) * 8, i64::from(wy) * 8);
        let rows = statement.query_map(params![x, x + 7, y, y + 7], |row| {
            Ok(CorpseRecord {
                square: CorpseSquare {
                    x: row.get(0)?,
                    y: row.get(1)?,
                    z: row.get(2)?,
                    index: row.get(3)?,
                },
                appearance: row.get(4)?,
                inventory: row.get(5)?,
            })
        });
        match rows {
            Ok(rows) => rows.filter_map(Result::ok).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn corpse_appearances_in_cell(&self, cx: i32, cy: i32) -> Vec<(CorpseSquare, Vec<u8>)> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.before_read(|key| matches!(key, Key::CorpseAppearance(s)
                if s.x.div_euclid(64) == cx && s.y.div_euclid(64) == cy));
        }
        let Ok(mut statement) = self.conn.prepare_cached(
            "SELECT x, y, z, body_index, appearance FROM corpses
             WHERE x BETWEEN ?1 AND ?2 AND y BETWEEN ?3 AND ?4",
        ) else {
            return Vec::new();
        };
        let (x, y) = (i64::from(cx) * 64, i64::from(cy) * 64);
        let rows = statement.query_map(params![x, x + 63, y, y + 63], |row| {
            Ok((CorpseSquare {
                x: row.get(0)?,
                y: row.get(1)?,
                z: row.get(2)?,
                index: row.get(3)?,
            }, row.get(4)?))
        });
        match rows {
            Ok(rows) => rows.filter_map(Result::ok).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn nearby_corpse_squares(&self, wx: i32, wy: i32, z: i32) -> Vec<(i32, i32, usize)> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.before_read(|key| matches!(key, Key::CorpseAppearance(s)
                if s.z == z && s.x.div_euclid(8).abs_diff(wx) <= 1 && s.y.div_euclid(8).abs_diff(wy) <= 1));
        }
        let Ok(mut statement) = self.conn.prepare_cached(
            "SELECT x, y, COUNT(*) FROM corpses WHERE x BETWEEN ?1 AND ?2
             AND y BETWEEN ?3 AND ?4 AND z = ?5 GROUP BY x, y",
        ) else {
            return Vec::new();
        };
        let (x, y) = (i64::from(wx) * 8, i64::from(wy) * 8);
        let rows = statement.query_map(params![x - 8, x + 15, y - 8, y + 15, z], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)? as usize))
        });
        match rows {
            Ok(rows) => rows.filter_map(Result::ok).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn corpse_count(&self, x: i32, y: i32, z: i32) -> usize {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.before_read(|key| matches!(key, Key::CorpseAppearance(s) if (s.x, s.y, s.z) == (x, y, z)));
        }
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM corpses WHERE x=?1 AND y=?2 AND z=?3",
                params![x, y, z],
                |row| row.get::<_, u32>(0),
            )
            .unwrap_or(0) as usize
    }

    fn sprite_id(&self, key: &Key) -> Option<i32> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.before_read(|pending| pending == key);
        }
        let Key::ObjectContainer {
            x,
            y,
            z,
            object,
            container,
        } = key
        else {
            return None;
        };
        self.conn
            .query_row(
                "SELECT sprite_id FROM containers
                 WHERE x=?1 AND y=?2 AND z=?3 AND object=?4 AND container=?5
                   AND quarantine IS NULL",
                params![x, y, z, object, container],
                |row| row.get::<_, Option<i32>>(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten()
    }

    fn quarantine(&mut self, key: &Key, reason: &str) -> io::Result<()> {
        let mut write = StoreWrite::delete(key.clone());
        write.quarantine = Some(reason.to_owned());
        self.commit(&[write])
    }

    fn quarantined(&self) -> Vec<(Key, String)> {
        let Ok(mut statement) = self.conn.prepare(
            "SELECT x, y, z, object, container, quarantine FROM containers
             WHERE quarantine IS NOT NULL ORDER BY id",
        ) else {
            return Vec::new();
        };
        let rows = statement.query_map([], |row| {
            Ok((
                Key::ObjectContainer {
                    x: row.get(0)?,
                    y: row.get(1)?,
                    z: row.get(2)?,
                    object: row.get(3)?,
                    container: row.get(4)?,
                },
                row.get::<_, String>(5)?,
            ))
        });
        match rows {
            Ok(rows) => rows.filter_map(Result::ok).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn meta(&self, name: &str) -> Option<Vec<u8>> {
        self.try_meta(name).ok().flatten()
    }

    fn try_meta(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.before_read(|key| matches!(key, Key::Meta(k) if k == name));
        }
        self.conn
            .prepare_cached("SELECT value FROM meta WHERE name=?1")
            .map_err(io_error)?
            .query_row(params![name], |row| row.get(0))
            .optional()
            .map_err(io_error)
    }

    fn set_meta(&mut self, name: &str, value: &[u8]) -> io::Result<()> {
        self.commit(&[StoreWrite::put(Key::Meta(name.to_owned()), value.to_vec())])
    }

    fn meta_entries(&self, prefix: &str) -> io::Result<Vec<(String, Vec<u8>)>> {
        #[cfg(any(test, feature = "writer-fixtures"))]
        if let Some(queue) = &self.snapshots {
            queue.before_read(|key| matches!(key, Key::Meta(k) if k.starts_with(prefix)));
        }
        let mut query = self
            .conn
            .prepare(
                "SELECT name, value FROM meta WHERE substr(name,1,length(?1)) = ?1 ORDER BY name",
            )
            .map_err(io_error)?;
        let rows = query
            .query_map(params![prefix], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(io_error)?;
        rows.collect::<Result<_, _>>().map_err(io_error)
    }
}

/// The trait's object-state value: the name hash, big endian, then the state.
fn joined_state(hash: i32, state: &[u8]) -> Vec<u8> {
    let mut value = hash.to_be_bytes().to_vec();
    value.extend_from_slice(state);
    value
}

fn apply(tx: &rusqlite::Transaction<'_>, write: &StoreWrite) -> io::Result<()> {
    if let Some(reason) = &write.quarantine {
        let Key::ObjectContainer { x, y, z, object, container } = &write.key else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "only map containers can be quarantined"));
        };
        return tx.execute("UPDATE containers SET quarantine=?6
            WHERE x=?1 AND y=?2 AND z=?3 AND object=?4 AND container=?5 AND quarantine IS NULL",
            params![x, y, z, object, container, reason]).map(|_| ()).map_err(io_error);
    }
    let version = PAYLOAD_WORLD_VERSION;
    match (&write.key, &write.value) {
        (Key::CorpseAppearance(square), Some(value)) if write.update_appearance => {
            let changed = tx.execute(
                "UPDATE corpses SET appearance=?5 WHERE x=?1 AND y=?2 AND z=?3 AND body_index=?4",
                params![square.x, square.y, square.z, square.index, value],
            ).map_err(io_error)?;
            if changed == 0 {
                return Err(io::Error::new(io::ErrorKind::NotFound, "no such body"));
            }
        }
        (Key::CorpseAppearance(square), Some(value)) => {
            tx.execute(
                "INSERT INTO corpses (x, y, z, body_index, appearance, payload_world_version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![square.x, square.y, square.z, square.index, value, version],
            )
            .map_err(io_error)?;
        }
        (Key::CorpseInventory(square), Some(value)) => {
            let changed = tx.execute(
                "UPDATE corpses SET inventory=?5 WHERE x=?1 AND y=?2 AND z=?3 AND body_index=?4",
                params![square.x, square.y, square.z, square.index, value],
            ).map_err(io_error)?;
            if changed == 0 {
                return Err(io::Error::new(io::ErrorKind::NotFound, "no such body"));
            }
        }
        (Key::CorpseAppearance(square) | Key::CorpseInventory(square), None) => {
            tx.execute(
                "DELETE FROM corpses WHERE x=?1 AND y=?2 AND z=?3 AND body_index=?4",
                params![square.x, square.y, square.z, square.index],
            )
            .map_err(io_error)?;
        }
        (Key::Meta(name), Some(value)) => {
            tx.execute(
                "INSERT INTO meta (name, value) VALUES (?1, ?2)
                 ON CONFLICT(name) DO UPDATE SET value = excluded.value",
                params![name, value],
            )
            .map_err(io_error)?;
        }
        (Key::Meta(name), None) => {
            tx.execute("DELETE FROM meta WHERE name=?1", params![name])
                .map_err(io_error)?;
        }
        (
            Key::ObjectContainer {
                x,
                y,
                z,
                object,
                container,
            },
            Some(value),
        ) => {
            let changed = tx
                .execute(
                    "UPDATE containers SET payload=?6, sprite_id=?7, payload_world_version=?8
                     WHERE x=?1 AND y=?2 AND z=?3 AND object=?4 AND container=?5
                       AND quarantine IS NULL",
                    params![x, y, z, object, container, value, write.sprite_id, version],
                )
                .map_err(io_error)?;
            if changed == 0 {
                tx.execute(
                    "INSERT INTO containers
                     (x, y, z, object, container, payload, sprite_id, payload_world_version)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![x, y, z, object, container, value, write.sprite_id, version],
                )
                .map_err(io_error)?;
            }
        }
        (
            Key::ObjectContainer {
                x,
                y,
                z,
                object,
                container,
            },
            None,
        ) => {
            tx.execute(
                "DELETE FROM containers
                 WHERE x=?1 AND y=?2 AND z=?3 AND object=?4 AND container=?5
                   AND quarantine IS NULL",
                params![x, y, z, object, container],
            )
            .map_err(io_error)?;
        }
        (Key::FloorItems { x, y, z }, Some(value)) => {
            tx.execute(
                "INSERT INTO floor_items (x, y, z, payload, payload_world_version)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(x, y, z) DO UPDATE SET
                    payload = excluded.payload,
                    payload_world_version = excluded.payload_world_version",
                params![x, y, z, value, version],
            )
            .map_err(io_error)?;
        }
        (Key::FloorItems { x, y, z }, None) => {
            tx.execute(
                "DELETE FROM floor_items WHERE x=?1 AND y=?2 AND z=?3",
                params![x, y, z],
            )
            .map_err(io_error)?;
        }
        (Key::PlayerInventory { username, slot }, Some(value)) => {
            tx.execute(
                "INSERT INTO player_inventories
                 (username, slot, payload, payload_world_version)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(username, slot) DO UPDATE SET
                    payload = excluded.payload,
                    payload_world_version = excluded.payload_world_version",
                params![username, slot, value, version],
            )
            .map_err(io_error)?;
        }
        (Key::PlayerInventory { username, slot }, None) => {
            tx.execute(
                "DELETE FROM player_inventories WHERE username=?1 AND slot=?2",
                params![username, slot],
            )
            .map_err(io_error)?;
        }
        (
            Key::ObjectState {
                wx,
                wy,
                xyz,
                object,
            },
            Some(value),
        ) => {
            let hash = value
                .get(..4)
                .map(|bytes| i32::from_be_bytes(bytes.try_into().expect("4 bytes")))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "an object state starts with its 4-byte name hash",
                    )
                })?;
            tx.execute(
                "INSERT INTO object_states (wx, wy, xyz, object, name_hash, state)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(wx, wy, xyz, object) DO UPDATE SET
                    name_hash = excluded.name_hash, state = excluded.state",
                params![wx, wy, xyz, object, hash, &value[4..]],
            )
            .map_err(io_error)?;
        }
        (
            Key::ObjectState {
                wx,
                wy,
                xyz,
                object,
            },
            None,
        ) => {
            tx.execute(
                "DELETE FROM object_states WHERE wx=?1 AND wy=?2 AND xyz=?3 AND object=?4",
                params![wx, wy, xyz, object],
            )
            .map_err(io_error)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{behaves_like_a_store, container};

    fn scratch(name: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("nec-persist-{}-{name}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        path
    }

    fn cleanup(path: &Path) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn interrupted_pose_batch_recovers_previous_complete_pair() {
        const CHILD: &str = "NEC_TEST_POSE_PARENT";
        let pose = Key::Meta("zombie:ordinary:42".into());
        let skin = Key::Meta("zombie:appearance:42".into());
        if let Ok(parent) = std::env::var(CHILD) {
            let pid = parent.parse::<u32>().unwrap();
            let path = std::env::temp_dir().join(format!("nec-persist-{pid}-pose-interrupt.db"));
            let mut store = SqliteStore::open_server(&path).unwrap();
            store.commit(&[
                StoreWrite::put(pose.clone(), vec![1]),
                StoreWrite::put(skin.clone(), vec![2]),
            ]).unwrap();
            store.flush().unwrap();
            let mut other = Connection::open(&path).unwrap();
            let _lock = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
            store.schedule_snapshot(vec![StoreWrite::put(pose.clone(), vec![3])]).unwrap();
            assert_eq!(store.get(&pose), Some(vec![3]));
            store.commit(&[StoreWrite::delete(pose.clone()), StoreWrite::delete(skin.clone())]).unwrap();
            assert_eq!(store.get(&pose), None);
            assert_eq!(store.get(&skin), None);
            // End the child with the writer blocked. No destructors or flush.
            std::process::exit(73);
        }
        let path = scratch("pose-interrupt");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("interrupted_pose_batch_recovers_previous_complete_pair")
            .env(CHILD, std::process::id().to_string())
            .status().unwrap();
        assert_eq!(status.code(), Some(73));
        let store = SqliteStore::open_server(&path).unwrap();
        assert_eq!(store.get(&pose), Some(vec![1]));
        assert_eq!(store.get(&skin), Some(vec![2]));
        drop(store);
        cleanup(&path);
    }

    #[test]
    fn queued_object_state_orders_chunk_and_ground_reads() {
        let path = scratch("object-queue");
        let mut store = SqliteStore::open_writer_fixture(&path).unwrap();
        let mut other = Connection::open(&path).unwrap();
        let key = Key::ObjectState { wx: 23, wy: 34, xyz: 7, object: 1 };
        assert!(store.queue_refresh(vec![StoreWrite::delete(key.clone())]).unwrap().is_none());
        for hash in 1_i32..=2 {
            let lock = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
            let value = hash.to_be_bytes().to_vec();
            let receipt = store.queue_refresh(vec![StoreWrite::put(key.clone(), value.clone())])
                .unwrap().unwrap();
            assert!(store.object_states(23, 35).is_empty());
            assert!(matches!(receipt.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
            lock.rollback().unwrap();
            if hash == 1 {
                assert_eq!(store.object_states(23, 34), [(7, 1, value)]);
            } else {
                assert_eq!(store.ground_object_state_chunks(hash).unwrap(), [(23, 34)]);
                assert!(store.ground_object_state_chunks(1).unwrap().is_empty());
            }
            receipt.recv().unwrap().unwrap();
        }
        drop((other, store));
        cleanup(&path);
    }

    #[test]
    fn appliance_commit_orders_container_reads_and_later_loot_changes() {
        let path = scratch("appliance-queue");
        let mut store = SqliteStore::open_writer_fixture(&path).unwrap();
        let mut other = Connection::open(&path).unwrap();
        let lock = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        let age = Key::Meta("m6:world_age_hours".into());
        let receipt = store.queue_refresh(vec![
            StoreWrite::put_container(container(1), vec![3], 2051),
            StoreWrite::put(age.clone(), vec![7]),
        ]).unwrap().unwrap();
        assert!(store.snapshots_pending());
        assert_eq!(store.get(&container(2)), None);
        assert!(store.object_container_slots(1, 0).unwrap().is_empty());
        assert!(matches!(receipt.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        lock.rollback().unwrap();
        assert_eq!(store.object_container_slots(0, 0).unwrap(), [container(1)]);
        assert_eq!(store.get(&container(1)), Some(vec![3]));
        assert_eq!(store.get(&age), Some(vec![7]));
        assert_eq!(store.sprite_id(&container(1)), Some(2051));
        receipt.recv().unwrap().unwrap();
        let receipt = store.queue_refresh(vec![
            StoreWrite::put_container(container(1), vec![4], 2051),
        ]).unwrap().unwrap();
        store.commit(&[StoreWrite::delete(container(1))]).unwrap();
        receipt.recv().unwrap().unwrap();
        assert_eq!(store.get(&container(1)), None);
        drop(other);
        drop(store);
        cleanup(&path);
    }

    #[test]
    fn queued_corpse_creation_fences_only_matching_reads_and_reopens_atomically() {
        let path = scratch("corpse-create");
        let mut store = SqliteStore::open_writer_fixture(&path).unwrap();
        let square = CorpseSquare { x: -1, y: 8, z: 0, index: 0 };
        let old = "zombie:ordinary:7";
        store.commit(&[StoreWrite::put(Key::Meta(old.into()), vec![7])]).unwrap();
        let mut writes = vec![
            StoreWrite::delete(Key::Meta(old.into())),
            StoreWrite::put(Key::CorpseAppearance(square), vec![1]),
            StoreWrite::put(Key::CorpseInventory(CorpseSquare { index: 1, ..square }), vec![2]),
            StoreWrite::put(Key::Meta("last_corpse_id".into()), vec![0, 3]),
            StoreWrite::put(Key::Meta("item_id_rng".into()), vec![4]),
        ];
        assert!(store.queue_refresh(writes.clone()).unwrap().is_none());
        writes[2] = StoreWrite::put(Key::CorpseInventory(square), vec![2]);
        let mut other = Connection::open(&path).unwrap();
        let lock = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        let receipt = store.queue_refresh(writes).unwrap().unwrap();
        assert_eq!(store.corpse_count(0, 8, 0), 0);
        assert!(store.corpse_appearances_in_cell(0, 0).is_empty());
        assert!(store.nearby_corpse_squares(1, 1, 0).is_empty());
        assert!(matches!(receipt.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        lock.rollback().unwrap();
        assert_eq!(store.corpse_count(-1, 8, 0), 1);
        receipt.recv().unwrap().unwrap();
        drop(other);
        drop(store);
        let store = SqliteStore::open_writer_fixture(&path).unwrap();
        assert_eq!(store.meta(old), None);
        assert_eq!(store.meta("last_corpse_id"), Some(vec![0, 3]));
        assert_eq!(store.meta("item_id_rng"), Some(vec![4]));
        assert_eq!(store.corpse_appearances_in_cell(-1, 0), [(square, vec![1])]);
        assert_eq!(store.nearby_corpse_squares(-1, 1, 0), [(-1, 8, 1)]);
        assert_eq!(store.corpses_in_chunk(-1, 1)[0].inventory, [2]);
        drop(store);
        cleanup(&path);
    }

    #[test]
    fn queued_loot_fences_body_and_chunk_reads_but_never_creates_a_corpse() {
        let path = scratch("loot-queue");
        let mut store = SqliteStore::open_writer_fixture(&path).unwrap();
        let square = CorpseSquare { x: -1, y: 8, z: 0, index: 0 };
        let inventory = Key::CorpseInventory(square);
        let create = vec![
            StoreWrite::put(Key::CorpseAppearance(square), vec![1]),
            StoreWrite::put(inventory.clone(), vec![2]),
        ];
        assert!(store.queue_refresh(create.clone()).unwrap().is_none());
        store.commit(&create).unwrap();
        let mut other = Connection::open(&path).unwrap();
        for n in [3, 4] {
            let lock = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
            let receipt = store.queue_refresh(vec![
                StoreWrite::put(inventory.clone(), vec![n]),
                StoreWrite::put(Key::Meta("item_id_rng".into()), vec![n]),
            ]).unwrap().unwrap();
            assert!(store.corpses_in_chunk(0, 1).is_empty());
            assert_eq!(store.get(&Key::CorpseAppearance(square)), Some(vec![1]));
            assert!(matches!(receipt.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
            lock.rollback().unwrap();
            if n == 3 {
                assert_eq!(store.corpses_in_chunk(-1, 1)[0].inventory, [n]);
            } else {
                assert_eq!(store.get(&inventory), Some(vec![n]));
            }
            receipt.recv().unwrap().unwrap();
            assert_eq!(store.meta("item_id_rng"), Some(vec![n]));
        }
        drop(other);
        drop(store);
        cleanup(&path);
    }

    #[test]
    fn periodic_writer_probe_preserves_timeout_and_releases_the_wal() {
        let path = scratch("periodic-probe");
        let store = SqliteStore::open_writer_fixture(&path).unwrap();
        let mut other = Connection::open(&path).unwrap();
        store.conn.busy_timeout(std::time::Duration::from_millis(317)).unwrap();
        let timeout = || store.conn.pragma_query_value(None, "busy_timeout", |row| row.get::<_, u32>(0)).unwrap();
        assert!(!store.periodic_write_busy());
        assert_eq!(timeout(), 317);
        assert!(store.conn.is_autocommit());
        let lock = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        assert!(!store.snapshots_pending());
        assert!(store.periodic_write_busy());
        assert_eq!(timeout(), 317);
        lock.rollback().unwrap();
        assert!(!store.periodic_write_busy());
        assert!(store.conn.is_autocommit());
        drop(other);
        drop(store);
        cleanup(&path);
    }

    #[test]
    fn periodic_snapshots_do_not_block_unrelated_reads_or_overtake_durable_actions() {
        let path = scratch("periodic");
        let mut store = SqliteStore::open_writer_fixture(&path).unwrap();
        let profile = Key::Meta("profile:0:peer".into());
        let zombie = Key::Meta("zombie:ordinary:17".into());
        store.set_meta("weather", b"cloudy").unwrap();

        // Hold the writer lock so the checkpoint cannot finish by accident.
        // No timing or scheduler assumption is needed.
        let mut other = Connection::open(&path).unwrap();
        let lock = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        store.schedule_snapshot(vec![StoreWrite::put(profile.clone(), vec![1])]).unwrap();
        store.schedule_snapshot(vec![StoreWrite::put(zombie.clone(), vec![2])]).unwrap();
        let age = Key::Meta("m6:world_age_hours".into());
        store.schedule_snapshot(vec![StoreWrite::put(age.clone(), 42f64.to_be_bytes().to_vec())]).unwrap();
        assert!(store.snapshots_pending());
        assert_eq!(store.meta("weather").as_deref(), Some(&b"cloudy"[..]));
        lock.rollback().unwrap();
        assert_eq!(store.get(&profile), Some(vec![1]));
        assert_eq!(store.meta_entries("zombie:ordinary:").unwrap(),
                   vec![("zombie:ordinary:17".into(), vec![2])]);
        assert_eq!(store.get(&age), Some(42f64.to_be_bytes().to_vec()));
        assert!(!store.snapshots_pending());
        drop(other);

        store.schedule_snapshot(vec![
            StoreWrite::put(profile.clone(), vec![3]),
            StoreWrite::put(zombie.clone(), vec![4]),
        ]).unwrap();
        store.commit(&[
            StoreWrite::put(profile.clone(), vec![5]),
            StoreWrite::delete(zombie.clone()),
        ]).unwrap();
        store.schedule_snapshot(vec![StoreWrite::put(Key::Meta("profile:1:b".into()), vec![6])]).unwrap();
        drop(store);

        let restored = SqliteStore::open(&path).unwrap();
        assert_eq!(restored.get(&profile), Some(vec![5]));
        assert_eq!(restored.get(&zombie), None);
        assert_eq!(restored.meta("profile:1:b"), Some(vec![6]));
        drop(restored);
        cleanup(&path);
    }

    #[test]
    fn profile_result_survives_read_fences_and_orders_after_a_full_snapshot_burst() {
        let path = scratch("profile-order");
        let mut store = SqliteStore::open_writer_fixture(&path).unwrap();
        let profile = Key::Meta("profile:0:peer".into());
        let save = |value| StoreWrite::put(profile.clone(), vec![value]);
        let mut other = Connection::open(&path).unwrap();
        let lock = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        for i in 1..=3 {
            store.schedule_snapshot(vec![save(i)]).unwrap();
        }
        let result = store.commit_profile(save(4)).unwrap().unwrap();
        assert!(matches!(result.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        assert_eq!(store.meta("other"), None);
        lock.rollback().unwrap();
        assert_eq!(store.get(&profile), Some(vec![4]));
        result.recv().unwrap().unwrap();

        other.execute_batch(
            "CREATE TRIGGER reject_profile BEFORE INSERT ON meta WHEN NEW.name='profile:0:peer'
             BEGIN SELECT RAISE(ABORT, 'rejected profile'); END;"
        ).unwrap();
        let failed = store.commit_profile(save(5)).unwrap().unwrap();
        assert!(failed.recv().unwrap().is_err());
        assert_eq!(store.get(&profile), Some(vec![4]));
        other.execute_batch("DROP TRIGGER reject_profile").unwrap();
        let earlier = store.commit_profile(save(6)).unwrap().unwrap();
        store.commit(&[save(7)]).unwrap();
        earlier.recv().unwrap().unwrap();
        drop(other);
        drop(store);
        let restored = SqliteStore::open(&path).unwrap();
        assert_eq!(restored.get(&profile), Some(vec![7]));
        drop(restored);
        cleanup(&path);
    }

    #[test]
    fn failed_periodic_snapshot_is_atomic_and_never_replayed_after_a_newer_write() {
        let path = scratch("periodic-failure");
        let mut store = SqliteStore::open_writer_fixture(&path).unwrap();
        let profile = Key::Meta("profile:0:a".into());
        let blocked = Key::Meta("profile:0:b".into());
        store.conn.execute_batch(
            "CREATE TRIGGER reject_b BEFORE INSERT ON meta WHEN NEW.name='profile:0:b'
             BEGIN SELECT RAISE(ABORT, 'rejected test profile'); END;"
        ).unwrap();
        store.schedule_snapshot(vec![
            StoreWrite::put(profile.clone(), vec![1]),
            StoreWrite::put(blocked.clone(), vec![2]),
        ]).unwrap();
        assert!(store.meta_entries("profile:").unwrap().is_empty());
        // Mixed batches include a gameplay change and must return the error.
        assert!(store.schedule_snapshot(vec![
            StoreWrite::put(Key::Meta("craft:knowledge:profile:0:b".into()), vec![4]),
            StoreWrite::put(blocked, vec![5]),
        ]).is_err());
        assert_eq!(store.meta("craft:knowledge:profile:0:b"), None);
        store.conn.execute_batch("DROP TRIGGER reject_b").unwrap();
        store.schedule_snapshot(vec![StoreWrite::put(profile.clone(), vec![7])]).unwrap();
        store.set_meta("profile:0:a", &[8]).unwrap();
        assert_eq!(store.get(&profile), Some(vec![8]));
        drop(store);
        cleanup(&path);
    }

    fn player(name: &str) -> Key {
        Key::PlayerInventory {
            username: name.to_owned(),
            slot: 0,
        }
    }

    #[test]
    fn the_sqlite_store_behaves_like_a_store() {
        behaves_like_a_store(&mut SqliteStore::open_in_memory().unwrap());
    }

    #[test]
    fn exact_metadata_read_distinguishes_missing_values_and_storage_errors() {
        let mut store = SqliteStore::open_in_memory().unwrap();
        store.set_meta("queue:other", &[8]).unwrap();
        assert_eq!(store.try_meta("queue").unwrap(), None);
        store.set_meta("queue", &[1, 2]).unwrap();
        assert_eq!(store.try_meta("queue").unwrap(), Some(vec![1, 2]));
        store
            .conn
            .execute("UPDATE meta SET value = 42 WHERE name = 'queue'", [])
            .unwrap();
        assert!(store.try_meta("queue").is_err());
        assert_eq!(store.try_meta("queue:other").unwrap(), Some(vec![8]));
    }

    #[test]
    fn a_record_comes_back_after_the_connection_is_dropped_and_reopened() {
        let path = scratch("reopen");
        {
            let mut store = SqliteStore::open(&path).unwrap();
            store
                .commit(&[
                    StoreWrite::put_container(container(1), vec![1, 2, 3], 2000),
                    StoreWrite::put(player("bob"), vec![9]),
                    StoreWrite::put(Key::FloorItems { x: 1, y: 2, z: 0 }, vec![7]),
                    StoreWrite::put(
                        Key::ObjectState {
                            wx: 1343,
                            wy: 1176,
                            xyz: 33,
                            object: 3,
                        },
                        vec![0, 0, 0, 5, 1, 0, 0],
                    ),
                ])
                .unwrap();
            store.set_meta("loot_seed", &42u64.to_be_bytes()).unwrap();
        }
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(store.get(&container(1)), Some(vec![1, 2, 3]));
        assert_eq!(store.sprite_id(&container(1)), Some(2000));
        assert_eq!(store.get(&player("bob")), Some(vec![9]));
        assert_eq!(
            store.get(&Key::FloorItems { x: 1, y: 2, z: 0 }),
            Some(vec![7])
        );
        assert_eq!(
            store.object_states(1343, 1176),
            [(33, 3, vec![0, 0, 0, 5, 1, 0, 0])]
        );
        assert_eq!(store.meta("loot_seed"), Some(42u64.to_be_bytes().to_vec()));
        drop(store);
        cleanup(&path);
    }

    #[test]
    fn a_version_one_save_preserves_its_containers_when_body_storage_is_added() {
        let path = scratch("upgrade-v1");
        let backup = format!("{}.v1.bak", path.display());
        let _ = std::fs::remove_file(&backup);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            let mut old = SqliteStore { conn, snapshots: None, live: None };
            old.commit(&[StoreWrite::put_container(container(1), vec![7], 2000)])
                .unwrap();
        }
        let mut store = SqliteStore::open(&path).unwrap();
        let old = Connection::open(&backup).unwrap();
        assert_eq!(
            old.pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
                .unwrap(),
            1
        );
        assert_eq!(SqliteStore { conn: old, snapshots: None, live: None }.get(&container(1)), Some(vec![7]));
        assert_eq!(store.get(&container(1)), Some(vec![7]));
        assert_eq!(store.sprite_id(&container(1)), Some(2000));
        let square = CorpseSquare {
            x: 1,
            y: 2,
            z: 0,
            index: 0,
        };
        let appearance = StoreWrite::put(Key::CorpseAppearance(square), vec![1]);
        store
            .commit(&[
                appearance.clone(),
                StoreWrite::put(Key::CorpseInventory(square), vec![2]),
            ])
            .unwrap();
        // A duplicate body rolls back changes to other containers and metadata.
        assert!(store
            .commit(&[
                StoreWrite::delete(container(1)),
                StoreWrite::put(Key::Meta("last_corpse_id".into()), vec![9]),
                appearance,
            ])
            .is_err());
        assert_eq!(store.get(&container(1)), Some(vec![7]));
        assert!(store.meta("last_corpse_id").is_none());
        let records = store.corpses_in_chunk(0, 0);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].inventory, [2]);
        store.commit(&[StoreWrite::update_corpse(square, vec![3])]).unwrap();
        let rows = store.corpse_appearances_in_cell(0, 0);
        assert_eq!(rows, vec![(square, vec![3])]);
        assert_eq!(store.get(&Key::CorpseInventory(square)), Some(vec![2]));
        drop(store);
        cleanup(&path);
        std::fs::remove_file(backup).unwrap();
    }

    #[test]
    fn a_batch_that_fails_part_way_leaves_nothing_behind() {
        let path = scratch("atomic");
        let mut store = SqliteStore::open(&path).unwrap();
        store
            .commit(&[StoreWrite::put(container(1), vec![1])])
            .unwrap();
        // The third write violates the schema (an account name cannot be empty).
        let result = store.commit(&[
            StoreWrite::put(container(2), vec![2]),
            StoreWrite::put(container(1), vec![99]),
            StoreWrite::put(player(""), vec![3]),
            StoreWrite::put(container(3), vec![4]),
        ]);
        assert!(result.is_err());
        assert_eq!(
            store.get(&container(2)),
            None,
            "an earlier write was undone"
        );
        assert_eq!(
            store.get(&container(1)),
            Some(vec![1]),
            "so was an overwrite"
        );
        assert_eq!(store.get(&container(3)), None);
        // Nothing is left on disk either.
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(store.get(&container(1)), Some(vec![1]));
        assert_eq!(store.get(&container(2)), None);
        drop(store);
        cleanup(&path);
    }

    #[test]
    fn a_short_object_state_value_fails_the_batch() {
        let mut store = SqliteStore::open_in_memory().unwrap();
        let bad = StoreWrite::put(
            Key::ObjectState {
                wx: 0,
                wy: 0,
                xyz: 0,
                object: 0,
            },
            vec![1, 2],
        );
        let result = store.commit(&[StoreWrite::put(container(1), vec![1]), bad]);
        assert!(result.is_err());
        assert_eq!(store.get(&container(1)), None);
    }

    #[test]
    fn a_newer_format_is_refused_not_opened() {
        let path = scratch("newer");
        drop(SqliteStore::open(&path).unwrap());
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", FORMAT_VERSION + 1)
                .unwrap();
        }
        let error = SqliteStore::open(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("will not open it"), "{error}");
        cleanup(&path);
    }

    #[test]
    fn a_new_file_records_its_versions() {
        let mut store = SqliteStore::open_in_memory().unwrap();
        let version: i32 = store
            .connection()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, FORMAT_VERSION);
        store
            .commit(&[StoreWrite::put(container(1), vec![1])])
            .unwrap();
        store
            .commit(&[StoreWrite::put(player("bob"), vec![1])])
            .unwrap();
        let versions: Vec<i32> = ["containers", "player_inventories"]
            .iter()
            .map(|table| {
                store
                    .connection()
                    .query_row(
                        &format!("SELECT payload_world_version FROM {table}"),
                        [],
                        |row| row.get(0),
                    )
                    .unwrap()
            })
            .collect();
        assert_eq!(versions, [PAYLOAD_WORLD_VERSION; 2]);
    }

    #[test]
    fn durability_is_full_synchronous() {
        let store = SqliteStore::open_in_memory().unwrap();
        let level: i32 = store
            .connection()
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .unwrap();
        assert_eq!(level, 2, "FULL");
    }

    #[test]
    fn a_file_is_in_wal_mode() {
        let path = scratch("wal");
        let store = SqliteStore::open(&path).unwrap();
        let mode: String = store
            .connection()
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
        drop(store);
        cleanup(&path);
    }
}
