//! Server state is a private in-memory database. Only the ordered writer
//! owns the save file after boot. No action re-reads the durable prefix.
use super::{apply, io_error, snapshots, Key, SqliteStore, StoreWrite, Timer};
use rusqlite::{params, Connection};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CAPACITY: usize = 32 * 1024 * 1024;
const TARGET: usize = 256 * 1024;
const DELAY: Duration = Duration::from_millis(16);

pub(super) fn open(path: &Path) -> io::Result<SqliteStore> {
    let mut name = path.as_os_str().to_owned();
    name.push(".server-lock");
    let lease = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(name)?;
    lease
        .try_lock()
        .map_err(|e| io::Error::other(format!("cannot own save {}: {e}", path.display())))?;
    let disk = SqliteStore::open(path)?;
    let mut ram = SqliteStore::open_in_memory()?;
    // Import one consistent generation, including quarantined rows and IDs.
    // Never install disk triggers or extra tables in the simulation.
    let filename = path
        .to_str()
        .ok_or_else(|| io::Error::other("invalid world path"))?;
    ram.conn
        .execute("ATTACH DATABASE ?1 AS boot", params![filename])
        .map_err(io_error)?;
    let tx = ram.conn.transaction().map_err(io_error)?;
    for table in [
        "meta",
        "containers",
        "floor_items",
        "player_inventories",
        "object_states",
        "corpses",
    ] {
        tx.execute(
            &format!("INSERT INTO main.{table} SELECT * FROM boot.{table}"),
            [],
        )
        .map_err(io_error)?;
    }
    tx.commit().map_err(io_error)?;
    ram.conn
        .execute_batch("DETACH DATABASE boot")
        .map_err(io_error)?;
    ram.live = Some(Writeback::start(disk, lease)?);
    Ok(ram)
}

#[derive(Default)]
struct State {
    pending: Vec<StoreWrite>,
    bytes: usize, // includes the writer's private retry batch
    force: bool,
    closing: bool,
    failure: Option<String>,
    failures: u64,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

pub(super) struct Writeback {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    _lease: std::fs::File,
}

fn weight(write: &StoreWrite) -> usize {
    let name = match &write.key {
        Key::PlayerInventory { username, .. } | Key::Meta(username) => username.len(),
        _ => 0,
    };
    size_of::<StoreWrite>()
        + name
        + write.value.as_ref().map_or(0, Vec::len)
        + write.quarantine.as_ref().map_or(0, String::len)
}

impl Writeback {
    fn start(disk: SqliteStore, lease: std::fs::File) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let target = shared.clone();
        let worker = snapshots::ordered_writer(disk, move |mut writer| target.run(&mut writer))?;
        Ok(Self {
            shared,
            worker: Some(worker),
            _lease: lease,
        })
    }

    pub(super) fn accept(&self, conn: &mut Connection, batch: &[StoreWrite]) -> io::Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let bytes = batch.iter().map(weight).sum::<usize>();
        if bytes > CAPACITY {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "transaction exceeds writeback capacity",
            ));
        }
        let mut state = self.shared.state.lock().unwrap();
        if self.worker.as_ref().unwrap().is_finished() {
            return Err(io::Error::other("save writer stopped"));
        }
        if state.bytes > CAPACITY - bytes {
            state.force = true;
            self.shared.changed.notify_one();
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "save backlog full, retry action",
            ));
        }
        // Reserve before publication. The worker never holds this lock
        // while waiting on SQLite, sleeping on a retry or flushing a WAL.
        state.pending.reserve(batch.len());
        let tx = conn.transaction().map_err(io_error)?;
        for w in batch {
            apply(&tx, w)?;
        }
        tx.commit().map_err(io_error)?;
        state.pending.extend_from_slice(batch);
        state.bytes += bytes;
        self.shared.changed.notify_one();
        Ok(())
    }

    pub(super) fn flush(&self) -> io::Result<()> {
        let mut state = self.shared.state.lock().unwrap();
        let failures = state.failures;
        while state.bytes != 0 {
            if state.failures != failures {
                if let Some(message) = &state.failure {
                    return Err(io::Error::other(message.clone()));
                }
            }
            if self.worker.as_ref().unwrap().is_finished() {
                return Err(io::Error::other("save writer stopped"));
            }
            state.force = true;
            self.shared.changed.notify_one();
            state = self
                .shared
                .changed
                .wait_timeout(state, Duration::from_secs(1))
                .unwrap()
                .0;
        }
        Ok(())
    }
}

impl Shared {
    fn run(&self, disk: &mut SqliteStore) {
        loop {
            let mut state = self.state.lock().unwrap();
            while state.pending.is_empty() {
                if state.closing {
                    return;
                }
                state = self.changed.wait(state).unwrap();
            }
            let deadline = Instant::now() + DELAY;
            while !state.closing && !state.force && state.bytes < TARGET {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                state = self.changed.wait_timeout(state, left).unwrap().0;
            }
            state.force = false;
            let batch = std::mem::take(&mut state.pending);
            let bytes = state.bytes;
            drop(state);
            let started = super::timing::slow_save_threshold().map(|_| Instant::now());
            let mut retry = Duration::from_millis(25);
            loop {
                match disk.commit_timed(&batch, Timer::start("writeback")) {
                    Ok(()) => break,
                    Err(error) => {
                        let mut state = self.state.lock().unwrap();
                        let reason = error.to_string();
                        if state.failure.as_ref() != Some(&reason) {
                            eprintln!(
                                "save write failed, retaining dirty batch for retry: {reason}"
                            );
                        }
                        state.failures += 1;
                        state.failure = Some(reason);
                        self.changed.notify_all();
                        if state.closing {
                            eprintln!("server dropped without a successful flush, {} dirty bytes not saved",state.bytes);
                            return;
                        }
                        drop(state);
                        std::thread::sleep(retry);
                        retry = (retry * 2).min(Duration::from_secs(1));
                    }
                }
            }
            let mut state = self.state.lock().unwrap();
            state.bytes -= bytes;
            if state.failure.take().is_some() {
                eprintln!("save writer recovered");
            }
            self.changed.notify_all();
            if let Some(started) = started {
                let waiting = state.pending.len();
                let pending = state.bytes;
                drop(state);
                // Emit only aggregate counters, outside the queue lock.
                // Includes retries but excludes the coalescing delay.
                let elapsed = started.elapsed().as_micros();
                let end = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros();
                let _ = writeln!(
                    io::stderr(),
                    "save-queue end_us={end} elapsed_us={elapsed} rows={} bytes={bytes} waiting_rows={waiting} waiting_bytes={pending}",
                    batch.len(),
                );
            }
        }
    }
}

impl Drop for Writeback {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().closing = true;
        self.shared.changed.notify_all();
        if self.worker.take().unwrap().join().is_err() {
            eprintln!("save writer panicked");
        }
    }
}

#[cfg(test)]
mod tests;
