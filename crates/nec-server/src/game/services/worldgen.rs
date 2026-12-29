//! Dedicated /worldgen. Cache immutable terrain beside the save, never
//! dynamic object states. The normal chunk sender still overlays the latter.
use super::Game;
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use nec_world::{Chunk, ChunkLookup, WorldMap};
use rusqlite::{Connection, OptionalExtension};
use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    Arc, Mutex,
};
use std::thread::JoinHandle;
use std::time::Instant;

type Cell = (i32, i32);
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const SIDE: i32 = 32;
const MAX_CHUNK: u64 = 16 * 1024 * 1024;

#[derive(Default)]
struct Cache {
    db: Mutex<Option<Connection>>,
    enabled: AtomicBool,
}
impl Cache {
    fn open(&self, path: &Path, stamp: i64) -> Result<()> {
        let mut guard = self.db.lock().unwrap();
        if guard.is_some() {
            return Ok(());
        }
        let mut db = Connection::open(path)?;
        let tx = db.transaction()?;
        // Never initialize or invalidate an unrelated database beside a save.
        const APPLICATION: i32 = i32::from_be_bytes(*b"NCWG");
        let id: i32 = tx.query_row("PRAGMA application_id", [], |row| row.get(0))?;
        if id != APPLICATION {
            if id != 0
                || tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master)", [], |row| {
                    row.get::<_, bool>(0)
                })?
            {
                return Err("unrecognized worldgen.db".into());
            }
            tx.pragma_update(None, "application_id", APPLICATION)?;
        }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS terrain(x INTEGER,y INTEGER,data BLOB NOT NULL,PRIMARY KEY(x,y)) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS identity(stamp INTEGER);")?;
        let old: Option<i64> = tx
            .query_row("SELECT stamp FROM identity", [], |row| row.get(0))
            .optional()?;
        if old != Some(stamp) {
            tx.execute_batch("DELETE FROM terrain; DELETE FROM identity;")?;
            tx.execute("INSERT INTO identity VALUES(?)", [stamp])?;
        }
        tx.commit()?;
        *guard = Some(db);
        self.enabled.store(true, Relaxed);
        Ok(())
    }

    fn get(&self, x: i32, y: i32) -> Result<Option<Chunk>> {
        let blob: Option<Vec<u8>> = {
            let guard = self.db.lock().unwrap();
            let Some(db) = guard.as_ref() else {
                return Ok(None);
            };
            let mut query = db.prepare_cached("SELECT data FROM terrain WHERE x=? AND y=?")?;
            query.query_row([x, y], |row| row.get(0)).optional()?
        };
        let Some(blob) = blob else { return Ok(None) };
        let mut bytes = Vec::new();
        if ZlibDecoder::new(blob.as_slice())
            .take(MAX_CHUNK + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_CHUNK
        {
            return Ok(None);
        }
        Ok(serde_json::from_slice(&bytes).ok())
    }

    fn generate(&self, world: &WorldMap, (cx, cy): Cell, progress: &Progress) -> Result<()> {
        let mut pending = Vec::new();
        for x in cx * SIDE..(cx + 1) * SIDE {
            for y in cy * SIDE..(cy + 1) * SIDE {
                if progress.cancel.load(Relaxed) {
                    return Ok(());
                }
                if self.get(x, y)?.is_some() {
                    continue;
                }
                let chunk = match world.pregenerate_chunk(x, y) {
                    ChunkLookup::Chunk(chunk) => chunk,
                    ChunkLookup::Failed(reason) => return Err(reason.into()),
                    ChunkLookup::NoMap => return Err(format!("Missing terrain {x},{y}").into()),
                };
                let bytes = serde_json::to_vec(&chunk)?;
                if bytes.len() as u64 > MAX_CHUNK {
                    return Err(format!("Oversized chunk {x},{y}").into());
                }
                let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
                encoder.write_all(&bytes)?;
                pending.push((x, y, encoder.finish()?));
            }
        }
        if pending.is_empty() {
            progress.done.fetch_add((SIDE * SIDE) as usize, Relaxed);
            return Ok(());
        }
        // Commit a cell as a unit so cancellation never leaves partial output.
        let mut guard = self.db.lock().unwrap();
        let tx = guard.as_mut().unwrap().transaction()?;
        {
            let mut insert = tx.prepare("INSERT OR REPLACE INTO terrain VALUES(?,?,?)")?;
            for (x, y, bytes) in pending {
                insert.execute((x, y, bytes))?;
            }
        }
        tx.commit()?;
        progress.done.fetch_add((SIDE * SIDE) as usize, Relaxed);
        Ok(())
    }
}

#[derive(Default)]
struct Progress {
    done: AtomicUsize,
    cancel: AtomicBool,
}

#[derive(Default)]
pub(super) struct Generator {
    config: Option<Config>,
    cache: Arc<Cache>,
    job: Option<JoinHandle<Result<()>>>,
    progress: Arc<Progress>,
    total: usize,
    started: Option<Instant>,
    previous: usize,
    threads: usize,
}

struct Config {
    path: PathBuf,
    media: PathBuf,
    seed: u64,
    cells: BTreeSet<Cell>,
}

impl Config {
    fn scan(&mut self, world: &WorldMap) -> io::Result<i64> {
        // Cache schema and installed terrain inputs. A changed map, tile
        // definition, world seed or nature import invalidates the sidecar.
        let mut hash = DefaultHasher::new();
        ("terrain-v1", self.seed).hash(&mut hash);
        let mut inputs = Vec::new();
        self.cells.clear();
        for map in world.authored_maps() {
            map.hash(&mut hash);
            for item in std::fs::read_dir(map)? {
                let path = item?.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if let Some((x, y)) = name
                    .strip_prefix("world_")
                    .and_then(|v| v.strip_suffix(".lotpack"))
                    .and_then(|v| v.split_once('_'))
                {
                    if let (Ok(x), Ok(y)) = (x.parse::<i32>(), y.parse::<i32>()) {
                        if x.checked_mul(SIDE * 8).is_some()
                            && y.checked_mul(SIDE * 8).is_some()
                            && map.join(format!("{x}_{y}.lotheader")).is_file()
                        {
                            self.cells.insert((x, y));
                        }
                    }
                }
                if path.is_file() {
                    inputs.push(path);
                }
            }
        }
        let mut dirs = vec![
            self.media.join("tile_definitions"),
            self.media.join("lua/server/WorldGen"),
        ];
        while let Some(dir) = dirs.pop() {
            if !dir.is_dir() {
                continue;
            }
            for item in std::fs::read_dir(dir)? {
                let item = item?;
                if item.file_type()?.is_dir() {
                    dirs.push(item.path());
                } else {
                    inputs.push(item.path());
                }
            }
        }
        for file in [
            "lua/server/Map/MapObjects/MORandomPottedPlant.lua",
            "lua/shared/Sandbox/Apocalypse.lua",
        ] {
            let path = self.media.join(file);
            if path.is_file() {
                inputs.push(path);
            }
        }
        for file in ["SandboxVars.lua", "map_worldgen.bin", "StockNature.tsv"] {
            let path = self.path.with_file_name(file);
            if path.exists() {
                inputs.push(path);
            }
        }
        inputs.sort();
        for path in inputs {
            path.hash(&mut hash);
            let meta = path.metadata()?;
            meta.len().hash(&mut hash);
            meta.modified()?.hash(&mut hash);
        }
        Ok(hash.finish() as i64)
    }
}
impl Generator {
    pub(super) fn running(&self) -> bool {
        self.job.is_some()
    }
    fn prepare(&mut self, world: &WorldMap, recheck: bool) -> Result<Vec<Cell>> {
        let config = self.config.as_mut().ok_or("no world save configured")?;
        if self.cache.db.lock().unwrap().is_none() {
            let stamp = config.scan(world)?;
            self.cache.open(&config.path, stamp)?;
        }
        let mut cells = config.cells.clone();
        if !recheck {
            // Stock excludes a metacell on start, not a cell whose chunks
            // merely exist. Recheck includes both, retaining valid rows.
            let grid = config.path.with_file_name("metagrid");
            if grid.is_dir() {
                cells.retain(|(x, y)| !grid.join(format!("metacell_{x}_{y}.bin")).is_file());
            }
        }
        Ok(cells.into_iter().collect())
    }

    fn launch(&mut self, world: Arc<WorldMap>, cells: Vec<Cell>, threads: usize) -> io::Result<()> {
        self.total = cells.len() * (SIDE * SIDE) as usize;
        // The dedicated status numerator is cumulative for this process.
        self.previous = self.progress.done.load(Relaxed);
        self.threads = threads;
        self.progress.cancel.store(false, Relaxed);
        let progress = self.progress.clone();
        let cache = self.cache.clone();
        self.started = Some(Instant::now());
        self.job = Some(
            std::thread::Builder::new()
                .name("worldgen".into())
                .spawn(move || {
                    let next = AtomicUsize::new(0);
                    std::thread::scope(|scope| {
                        let mut handles = Vec::new();
                        for _ in 0..threads.min(cells.len()) {
                            handles.push(
                                std::thread::Builder::new()
                                    .name("worldgen-cell".into())
                                    .spawn_scoped(scope, || -> Result<()> {
                                        while !progress.cancel.load(Relaxed) {
                                            let Some(&cell) = cells.get(next.fetch_add(1, Relaxed))
                                            else {
                                                break;
                                            };
                                            if let Err(e) = cache.generate(&world, cell, &progress)
                                            {
                                                progress.cancel.store(true, Relaxed);
                                                return Err(e);
                                            }
                                        }
                                        Ok(())
                                    })?,
                            );
                        }
                        for h in handles {
                            h.join().map_err(|_| "generation worker panicked")??;
                        }
                        Ok(())
                    })
                })?,
        );
        Ok(())
    }
}

impl Drop for Generator {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            self.progress.cancel.store(true, Relaxed);
            let _ = job.join();
        }
    }
}

impl Game {
    pub(crate) fn terrain_reader(
        &mut self,
        world: Arc<WorldMap>,
        options: Option<&Path>,
        media: Option<&Path>,
        seed: u64,
    ) -> impl Fn(nec_proto::chunk::ChunkRequest) -> ChunkLookup + Send + Sync + 'static + use<>
    {
        let state = &mut self.services.generator;
        if let (Some(path), Some(media)) = (options, media) {
            let mut config = Config {
                path: path.with_file_name("worldgen.db"),
                media: media.to_owned(),
                seed,
                cells: Default::default(),
            };
            if config.path.exists() {
                let loaded = config
                    .scan(&world)
                    .map_err(Into::into)
                    .and_then(|stamp| state.cache.open(&config.path, stamp));
                if let Err(e) = loaded {
                    eprintln!("worldgen: ignoring unavailable cache: {e}");
                }
            }
            state.config = Some(config);
        }
        let cache = state.cache.clone();
        move |request| {
            let (x, y) = (request.wx, request.wy);
            if cache.enabled.load(Relaxed) && world.chunk_layout_revision(x, y) == 0 {
                if let Ok(Some(chunk)) = cache.get(x, y) {
                    return ChunkLookup::Chunk(chunk);
                }
            }
            nec_game::read_chunk_terrain(&world, x, y)
        }
    }

    pub(in crate::game) fn poll_worldgen(&mut self, stop: bool) {
        let state = &mut self.services.generator;
        let Some(job) = state.job.as_ref() else {
            return;
        };
        if stop {
            state.progress.cancel.store(true, Relaxed);
        } else if !job.is_finished() {
            return;
        }
        let result = state.job.take().unwrap().join();
        let cumulative = state.progress.done.load(Relaxed);
        let count = cumulative - state.previous;
        let seconds = state.started.take().unwrap().elapsed().as_secs();
        let message = match &result {
            Ok(Ok(())) if stop => format!("World Generate: stopped after {count} chunks"),
            Ok(Ok(())) => {
                format!("World Generate: {count} chunks were generated on {seconds} seconds")
            }
            Ok(Err(e)) => format!("World Generate: failed after {count} chunks: {e}"),
            Err(_) => "World Generate: worker failed".to_owned(),
        };
        if !stop && matches!(result, Ok(Ok(()))) {
            eprintln!(
                "Preparing for generating map: {cumulative}/{} using {} threads",
                state.total, state.threads
            );
        }
        eprintln!("{message}");
        self.append_server_log("admin.log", &message);
        self.admin_chat_notice(&message);
    }

    pub(in crate::game) fn worldgen_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        if !line
            .split_whitespace()
            .next()?
            .eq_ignore_ascii_case("worldgen")
        {
            return None;
        }
        if let Some(id) = caller {
            if !self.has_capability(id, "SaveWorld") {
                let name = &self.services.online.get(&id)?.username;
                return Some(format!(
                    "Player \"{name}\" has not right to execute \"{line}\" command"
                ));
            }
        }
        let args = nec_game::commands::split_words(line);
        if !(2..=3).contains(&args.len()) {
            return Some(self.services.help.description("Worldgen"));
        }
        let threads = if args.get(2).is_some_and(|v| v == "slow") {
            1
        } else {
            std::thread::available_parallelism().map_or(1, usize::from)
        };
        let operation = args[1].as_str();
        self.poll_worldgen(operation == "stop");
        let prefix = match operation {
            "stop" => return Some("Stopped".into()),
            "status" => "Generating map",
            "start" | "recheck" => {
                let Some(world) = self.map.clone() else {
                    return Some("World generation unavailable".into());
                };
                let state = &mut self.services.generator;
                if state.job.is_some() {
                    return Some("World generation already running".into());
                }
                let cells = match state.prepare(&world, operation == "recheck") {
                    Ok(cells) => cells,
                    Err(e) => return Some(format!("World generation failed: {e}")),
                };
                if let Err(e) = state.launch(world, cells, threads) {
                    return Some(format!("World generation failed: {e}"));
                }
                let message = format!(
                    "World Generate: Generating map started. Chunks:{} using {threads} threads",
                    state.total
                );
                self.append_server_log("admin.log", &message);
                self.admin_chat_notice(&message);
                let ids: Vec<_> = self.services.online.keys().copied().collect();
                for id in ids {
                    self.queue_service_disconnect(id, "UI_Policy_Kick", "server-closed");
                    self.session_gone(id);
                }
                "Preparing for generating map"
            }
            _ => return Some(self.services.help.description("Worldgen")),
        };
        let state = &self.services.generator;
        Some(format!(
            "{prefix}: {}/{} using {threads} threads",
            state.progress.done.load(Relaxed),
            state.total
        ))
    }
}

#[cfg(test)]
#[test]
fn worldgen_preserves_unrelated_database() {
    let path = std::env::temp_dir().join(format!("necrod-unrelated-{}.db", std::process::id()));
    std::fs::File::create_new(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE terrain(value); INSERT INTO terrain VALUES(7);")
        .unwrap();
    assert!(Cache::default().open(&path, 42).is_err());
    assert_eq!(
        db.query_row("SELECT value FROM terrain", [], |row| row.get::<_, i32>(0))
            .unwrap(),
        7
    );
    drop(db);
    std::fs::remove_file(path).unwrap();
}
