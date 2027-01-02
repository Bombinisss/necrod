//! Minimal Build 42 server: the login/checksum gate, the world-data requests and
//! chunk delivery.
//!
//! The server accepts the stock client's Login packet, acknowledges the total
//! checksum, emits the spawn-region list and a structurally-valid minimal
//! `ConnectionDetails` payload, answers `LoadPlayerProfile` with "no saved
//! character", and replies to the client's `CreatePlayer` with an
//! `IsoPlayer.save` character followed by `PlayerConnect`. World content is M3.

mod backups;
mod chunk_cache;
mod chunk_stream;
mod checksum;
mod diagnostics;
mod game;
mod ingress;
mod movement_egress;
mod ack_batch;
mod admin_queue;
mod movement_pacing;
mod packet_checks;
mod ping;
mod rcon;
mod statistics;

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use nec_game::{find_media_dir, ChunkSource, GameData};
use nec_persist::{MemoryStore, SqliteStore, Store};
use nec_proto::{chunk, join, world_data};
use nec_proto::{
    encode_connected_coop, AppPacket, ConnectCoop, CreatePlayer,
    CreatePlayerRequest, LoadPlayerProfile, Login, PacketType, PlayerCharacter, PlayerConnect,
    RequestData, RequestId, RequestKind, SpawnRegion,
};
use nec_raknet::{
    build_acknowledge, build_connection_request_accepted, build_open_connection_reply_1,
    build_open_connection_reply_2, connected_pong, ConnectedPacket, Connection, OfflineMessage,
    ServerConfig, SnapshotOrder,
};
use nec_world::ChunkLookup;

use chunk_stream::{ChunkQueue, ChunkWorkers};
use movement_egress::{MovementEgress, Route};

const DEFAULT_GAME_MAP: &str = "Muldraugh, KY";
/// Seeds the container loot. A world's loot is a function of this and the
/// container, so it belongs with the save; until the save format says where, it
/// is a constant (or `NECROD_SEED`).
const DEFAULT_LOOT_SEED: u64 = 0x4e45_4352_4f44;
/// Where a session is placed until its character exists (the `ConnectionDetails` of the
/// login, which precede `CreatePlayer`), and when a region lists no points. A character
/// itself is placed from its region's spawn points (`M5-ZOMBIES.md` 6d).
const FALLBACK_LOCATION: (i32, i32, i32) = (10_745, 9_412, 0);
/// `IsoChunkMap.chunkGridWidth` to report until the client tells us its own.
const DEFAULT_CHUNK_GRID_WIDTH: u8 = 21;
const PLAYER_MOVEMENT_CHANNEL: u8 = 5;
/// Stock RakNet sends a heartbeat during character loading and when a player is idle.
const CONNECTION_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the world is kept: `NECROD_SAVE`, else `necrod-save/save.db`
/// (`docs/SAVE-FORMAT-PROPOSAL.md`).
fn save_path() -> std::path::PathBuf {
    std::env::var_os("NECROD_SAVE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("necrod-save").join("save.db"))
}

fn loot_seed() -> u64 {
    std::env::var("NECROD_SEED")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(DEFAULT_LOOT_SEED)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionState {
    Handshaking,
    AwaitingLogin,
    AwaitingConnectionDetails,
    AwaitingCharacter,
    /// The client left the connect screen; `LoadingQueueState` has exited and
    /// the loading screen is up.
    Loading,
    Connected,
    Closing,
}

#[derive(Debug)]
struct Session {
    checksum: checksum::Comparison,
    voice_open: bool,
    stats: statistics::Subscription,
    ping: ping::Monitor,
    connection: Connection,
    state: SessionState,
    username: String,
    bootstrap_sent: bool,
    chunk_grid_width: u8,
    /// `RequestType.Request` packets received so far, in arrival order.
    requests_seen: u32,
    chunks: ChunkQueue,
    chunks_served: u32,
    /// Of those, chunks the map could not supply (see `GameData::chunk_blob`).
    placeholder_chunks: u32,
    ready_server_cells: HashSet<(i32, i32)>,
    map_object_cursor: i32,
    server_map_view: Option<ServerMapView>,
    /// `IsoPlayer.onlineId` this connection's player is given.
    online_id: i16,
    /// The first `ConnectedPlayer` reply has been sent on this connection.
    joined: bool,
    respawn: Option<PendingRespawn>,
    latest_player_update: Option<SnapshotOrder>,
    movement_pacing: Option<movement_pacing::SnapshotBudget>,
    vehicle_pacing: Option<movement_pacing::VehicleBudget>,
    /// Where this session's current character was placed, and the square of the one
    /// before it (a respawn avoids it).
    spawn: (i32, i32, i32),
    previous_spawn: Option<(i32, i32)>,
    restored_position: Option<(u8, (f32, f32, f32))>,
}

#[derive(Debug)]
struct ServerMapView {
    corrupt: std::collections::BTreeSet<(i32, i32)>,
    slot: u8,
    width: u8,
    last: Option<((i32, i32), Vec<u8>)>,
}

#[derive(Debug)]
struct PendingRespawn {
    slot: u8,
    reserved: bool,
}

impl Session {
    fn new(connection: Connection, online_id: i16) -> Self {
        Self {
            checksum: checksum::Comparison::default(),
            voice_open: false,
            stats: statistics::Subscription::default(),
            ping: ping::Monitor::default(),
            connection,
            state: SessionState::Handshaking,
            username: String::new(),
            bootstrap_sent: false,
            chunk_grid_width: DEFAULT_CHUNK_GRID_WIDTH,
            requests_seen: 0,
            chunks: ChunkQueue::new(),
            chunks_served: 0,
            placeholder_chunks: 0,
            ready_server_cells: HashSet::new(),
            map_object_cursor: 0,
            server_map_view: None,
            online_id,
            joined: false,
            respawn: None,
            spawn: FALLBACK_LOCATION,
            previous_spawn: None,
            restored_position: None,
            latest_player_update: None,
            movement_pacing: None,
            vehicle_pacing: None,
        }
    }

    fn accepts_player_update(&mut self, packet: &ConnectedPacket, now: Instant) -> bool {
        let movement_channel = packet.ordering_channel == Some(PLAYER_MOVEMENT_CHANNEL);
        if !self.joined || (!movement_channel && self.movement_pacing.is_none()) {
            return true;
        }
        let Ok(app) = AppPacket::decode(&packet.payload) else {
            return true;
        };
        if !matches!(
            app.kind,
            PacketType::PlayerUpdateReliable | PacketType::PlayerUpdateUnreliable
        ) {
            return true;
        }
        let order = packet.snapshot_order().filter(|_| movement_channel);
        if let Some(order) = order {
            if self
                .latest_player_update
                .is_some_and(|previous| !order.is_newer_than(previous))
            {
                return false;
            }
        }
        if app.kind == PacketType::PlayerUpdateUnreliable
            && self
                .movement_pacing
                .as_mut()
                .is_some_and(|budget| !budget.take(now))
        {
            return false;
        }
        if order.is_some() {
            self.latest_player_update = order;
        }
        true
    }

    fn spawn_position(&self) -> (f32, f32, f32) {
        if let Some((_, position)) = self.restored_position {
            return position;
        }
        (
            self.spawn.0 as f32 + 0.5,
            self.spawn.1 as f32 + 0.5,
            self.spawn.2 as f32,
        )
    }
}

/// Nanoseconds on the server's monotonic clock, the `serverTime` of `TimeSync`.
/// The client keeps only the difference to its own clock, so any fixed origin works.
fn server_nanos() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    // Leave zero available to distinguish a request from the server's reply.
    1 + START.get_or_init(Instant::now).elapsed().as_nanos() as i64
}

fn main() {
    let explicit_bind = std::env::args().nth(1).map(|arg| {
        arg.parse::<SocketAddr>().expect("bind address must be a socket address")
    });
    let Some(media) = find_media_dir() else {
        eprintln!(
            "necrod: cannot find the game's media; set NECROD_MEDIA or run from a tree containing assets or Client/media"
        );
        std::process::exit(1);
    };
    let path = save_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(error) = nec_game::language::initialize(&media, &path.with_file_name("options.ini")) {
        eprintln!("necrod: reading language options: {error}");
        std::process::exit(1);
    }
    let options_path = path.with_file_name("ServerOptions.ini");
    let options = match std::fs::read_to_string(&options_path) {
        Ok(options) => options,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            eprintln!("necrod: reading server options: {error}");
            std::process::exit(1);
        }
    };
    let (port, policy) = game::Game::startup_settings(&options, &options_path, &media)
        .unwrap_or_else(|error| {
            eprintln!("necrod: reading startup options: {error}");
            std::process::exit(1);
        });
    let bind_address = explicit_bind.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], port)));
    let mut backups = backups::Backups::new(path.clone());
    let existing = path.metadata().is_ok_and(|info| info.len() > 0);
    if existing {
        backups.start(policy);
    }
    let mut store = match SqliteStore::open_server(&path) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("necrod: opening the world at {}: {error}", path.display());
            std::process::exit(1);
        }
    };
    let data = match std::env::var("NECROD_MAP") {
        Ok(game_map) => GameData::load_world(&media, &game_map, false, &mut store),
        Err(_) => GameData::load_world(&media, DEFAULT_GAME_MAP, true, &mut store),
    };
    let mut data = match data {
        Ok(data) => data,
        Err(error) => {
            eprintln!(
                "necrod: loading game data from {}: {error}",
                media.display()
            );
            std::process::exit(1);
        }
    };
    eprintln!(
        "necrod: game data from {}: {}",
        media.display(),
        data.summary
    );
    match load_stock_nature(&path, &mut data, &mut store) {
        Ok(Some(count)) => eprintln!("necrod: loaded {count} stock nature baseline rows"),
        Ok(None) => (),
        Err(error) => {
            eprintln!("necrod: loading stock nature: {error}");
            std::process::exit(1);
        }
    }
    eprintln!("necrod: world {}", path.display());
    // A server's own sandbox options (`SandboxVars.lua`, kept next to the world) sit on top of the
    // preset the install ships: `Zombies = 0` is a world with no zombies in it.
    let sandbox_file = path.with_file_name("SandboxVars.lua");
    if let Ok(text) = std::fs::read_to_string(&sandbox_file) {
        data.population.sandbox = data.population.sandbox.clone().overridden_by(&text);
        eprintln!(
            "necrod: sandbox options from {}: zombie population multiplier = {}",
            sandbox_file.display(),
            data.population.sandbox.zombies.multiplier()
        );
    }
    if !existing {
        backups.start(policy);
    }
    data.condition.apply_server_options(&options);
    let result = UdpSocket::bind(bind_address).and_then(|socket| {
        eprintln!("necrod listening on {}", socket.local_addr()?);
        serve_world(
            socket,
            ServerConfig::default(),
            data,
            Box::new(store),
            &options,
            Some(&options_path),
            Some(&media),
            Some(backups),
        )
    });
    if let Err(error) = result {
        eprintln!("necrod server error: {error}");
        std::process::exit(1);
    }
}

fn load_stock_nature(
    save: &std::path::Path,
    data: &mut GameData,
    store: &mut dyn Store,
) -> io::Result<Option<usize>> {
    const KEY: &str = "terrain:stock-nature:v1";
    let export_path = save.with_file_name("StockNature.tsv");
    let installed = store.meta(KEY);
    let export = match std::fs::read_to_string(&export_path) {
        Ok(export) => export,
        Err(error) if error.kind() == io::ErrorKind::NotFound && installed.is_none() => {
            return Ok(None)
        }
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!("{}: {error}", export_path.display()),
            ))
        }
    };
    let worldgen = std::fs::read(save.with_file_name("map_worldgen.bin"))?;
    let identity = stock_nature_identity(export.as_bytes(), &worldgen, installed.as_deref())?;
    let world = std::sync::Arc::get_mut(&mut data.world).expect("world has not started");
    let count = world.install_stock_nature(&export, &worldgen, &data.game_map)?;
    if installed.as_deref() != Some(identity.as_slice()) {
        store.set_meta(KEY, &identity)?;
    }
    Ok(Some(count))
}

fn stock_nature_identity(
    export: &[u8],
    worldgen: &[u8],
    installed: Option<&[u8]>,
) -> io::Result<[u8; 24]> {
    // Durable indices depend on the already-installed rows. New square rows may
    // be appended, but all prior bytes and the stock world seed must still match.
    let fingerprint = |bytes: &[u8]| {
        bytes
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            })
            .to_be_bytes()
    };
    let world = fingerprint(worldgen);
    if let Some(installed) = installed {
        let matches = (|| {
            let (saved_world, remainder) = installed.split_at_checked(8)?;
            let (len, saved_hash) = remainder.split_at_checked(8)?;
            let len = usize::try_from(u64::from_be_bytes(len.try_into().ok()?)).ok()?;
            let prefix = export.get(..len)?;
            let row_boundary = len == export.len()
                || prefix.last() == Some(&b'\n')
                || export.get(len) == Some(&b'\n')
                || export.get(len..len.saturating_add(2)) == Some(b"\r\n");
            (saved_world == world && saved_hash == fingerprint(prefix) && row_boundary)
                .then_some(())
        })();
        if matches.is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidData,
                "requires the original stock seed file and existing StockNature.tsv rows; only new rows may be appended"));
        }
    }
    let mut identity = [0; 24];
    identity[..8].copy_from_slice(&world);
    identity[8..16].copy_from_slice(&(export.len() as u64).to_be_bytes());
    identity[16..].copy_from_slice(&fingerprint(export));
    Ok(identity)
}

#[cfg(test)]
#[test]
fn stock_nature_allows_only_appended_rows_under_the_same_seed() {
    let first = b"header\nrow";
    let added = b"header\nrow\nnew";
    let saved = stock_nature_identity(first, b"seed", None).unwrap();
    let extended = stock_nature_identity(added, b"seed", Some(&saved)).unwrap();
    assert_eq!(
        stock_nature_identity(added, b"seed", Some(&extended)).unwrap(),
        extended
    );
    assert!(stock_nature_identity(b"header\nrow-next", b"seed", Some(&saved)).is_err());
    assert!(stock_nature_identity(first, b"seed", Some(&extended)).is_err());
    assert!(stock_nature_identity(added, b"new-seed", Some(&saved)).is_err());
    assert!(stock_nature_identity(b"header\nedit\nnew", b"seed", Some(&saved)).is_err());
}

pub fn run_server(
    bind_address: SocketAddr,
    config: ServerConfig,
    data: GameData,
    store: Box<dyn Store>,
) -> io::Result<()> {
    let socket = UdpSocket::bind(bind_address)?;
    eprintln!("necrod M2 listening on {bind_address}");
    serve_with(socket, config, data, store)
}

/// How often the retransmission timers are checked when no datagram arrives.
const TICK: Duration = Duration::from_millis(10);
/// Check for finished terrain reads sooner while a chunk stream can advance.
const CHUNK_POLL: Duration = Duration::from_millis(1);

pub fn serve(socket: UdpSocket, config: ServerConfig, data: GameData) -> io::Result<()> {
    serve_with(socket, config, data, Box::new(MemoryStore::new()))
}

pub fn serve_with(
    socket: UdpSocket,
    config: ServerConfig,
    data: GameData,
    store: Box<dyn Store>,
) -> io::Result<()> {
    serve_world(socket, config, data, store, "", None, None, None)
}

fn install_basements(media: &std::path::Path, world: &nec_world::WorldMap, game: &mut game::Game) -> io::Result<()> {
    use nec_world::basements::{Library, Placement};
    const KEY: &str = "terrain:basements:v1";
    let Some(map) = world.authored_maps().iter().find(|dir| dir.join("basements.lua").is_file()) else {
        return Ok(());
    };
    let library = Library::load(media, map, world.tiles()).map_err(io::Error::other)?;
    let saved = game.inventory.store().try_meta(KEY)?;
    let placements: Vec<Placement> = match &saved {
        Some(bytes) => serde_json::from_slice(bytes)?,
        None => library.select(map, game.map_seed()).map_err(io::Error::other)?,
    };
    world.install_basements(&library, &placements).map_err(io::Error::other)?;
    if saved.is_none() {
        game.inventory.store_mut().set_meta(KEY, &serde_json::to_vec(&placements)?)?;
    }
    Ok(())
}

fn serve_world(
    socket: UdpSocket,
    config: ServerConfig,
    mut data: GameData,
    store: Box<dyn Store>,
    options: &str,
    options_path: Option<&std::path::Path>,
    media: Option<&std::path::Path>,
    mut backups: Option<backups::Backups>,
) -> io::Result<()> {
    diagnostics::initialize(options_path);
    // The seed is written before anything can be filled from it.
    let mut store = store;
    let seed = nec_game::inventory::persisted_seed(store.as_mut(), loot_seed())?;
    if let Some(media) = media {
        let world = std::sync::Arc::get_mut(&mut data.world)
            .ok_or_else(|| io::Error::other("world already shared before plant initialization"))?;
        nec_game::tile_overlays::load_potted_plants(media, world, seed)?;
    }
    nec_game::foraging::WildFood::load_or_create(store.as_mut(), seed)?;
    let outfit_seeds = nec_game::outfit_table::load_or_create(store.as_mut(), seed)?;
    let mut game = game::Game::new(data.inventory(store, seed));
    game.load_world_start(&data.population.sandbox)?;
    game.client_mods = client_mod_ids(options);
    game.checksum_index = checksum::Index::load(options_path)?;
    game.load_attachment_locations(media);
    game.outfit_seeds = outfit_seeds;
    game.set_zombie_seed(seed);
    if let Some(media) = media {
        game.radio = nec_game::radio::Radio::load(media, seed, data.items.recordings.clone())?;
    }
    game.set_health_rules(data.condition.clone());
    game.setup_m7_options(options, options_path, media)?;
    game.publish_bound_port(socket.local_addr()?.port());
    game.publish_loaded_map(&data.game_map);
    if let Some(media) = media {
        install_basements(media, &data.world, &mut game)?;
        game.town_plants = nec_game::town_plants::TownPlants::load(
            media, &data.game_map, data.world.tiles(), game.map_seed(),
        )?;
        game.tile_overlays = data.tile_overlays.clone();
        game.load_story_zones(media, &data.game_map)?;
        game.clutter = game::story_clutter::Clutter::load(media)?;
    }
    let mut vehicle_rules = game::VehicleRules::default();
    let mut farm_rules = game::FarmRules::default();
    let mut animal_rules = game::AnimalRules::default();
    if let Some(lua) = media.and_then(|media| {
        std::fs::read_to_string(media.join("lua/shared/Sandbox/Apocalypse.lua")).ok()
    }) {
        game.town_plants.overlay_clay(&lua);
        vehicle_rules = vehicle_rules.overlay(&lua);
        farm_rules = farm_rules.overlay(&lua);
        animal_rules = animal_rules.overlay(&lua);
    }
    if let Some(lua) = options_path
        .and_then(|path| std::fs::read_to_string(path.with_file_name("SandboxVars.lua")).ok())
    {
        game.town_plants.overlay_clay(&lua);
        vehicle_rules = vehicle_rules.overlay(&lua);
        farm_rules = farm_rules.overlay(&lua);
        animal_rules = animal_rules.overlay(&lua);
    }
    if let Some(media) = media {
        game.town_plants.install_forest(media, &data.world)?;
        game.town_plants.install_tree_growth(&data.world)?;
    }
    game.set_world(data.world.clone());
    if let Some(media) = media {
        game.storage_overlays = nec_game::tile_overlays::ContainerOverlays::load(media, data.world.tiles())?;
    }
    game.set_vehicle_content(data.vehicles.clone(), vehicle_rules)?;
    game.load_topology(media)?;
    game.load_laundry_appliances()?;
    game.load_farming(media, farm_rules)?;
    game.load_fishing(media, seed)?;
    game.load_sound_content(media);
    game.load_animals(media, &data.game_map, animal_rules)?;
    let sandbox_file = options_path
        .and_then(|path| std::fs::read_to_string(path.with_file_name("SandboxVars.lua")).ok());
    game.load_climate(seed, media, sandbox_file.as_deref().unwrap_or(""))?;
    let bounds = options_path
        .and_then(|path| std::fs::read(path.with_file_name("map_worldgen.bin")).ok())
        .and_then(|bytes| nec_world::worldgen_bounds(&bytes));
    game.set_weather_bounds(bounds);
    if let Some(path) = options_path {
        match std::fs::read_to_string(path.with_file_name("erosion.ini")) {
            Ok(ini) => game.load_erosion_season(&ini),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    game.load_foraging(media, &data.game_map, sandbox_file.as_deref().unwrap_or(""), seed)?;
    if let Some(lua) = &sandbox_file {
        game.configure_fishing(lua);
        game.load_sandbox_fields(lua);
    }
    game.load_fires(sandbox_file.as_deref().unwrap_or(""))?;
    game.key_names = data.key_names.clone();
    game.set_sandbox(data.population.sandbox.clone());
    game.live_population = std::sync::Arc::new(data.population.clone());
    game.load_experience(media, sandbox_file.as_deref());
    game.load_services()?;
    game.load_building_alarms()?;
    game.set_spawn_buildings(&data);
    game.rebuild_generator_power()?;
    game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
    game.load_ordinary_zombies()?;
    game.load_population_history()?;
    if let Some(name) = options_path
        .and_then(std::path::Path::parent)
        .and_then(std::path::Path::file_name)
        .and_then(|name| name.to_str())
    {
        game.set_services_world_name(name.to_owned());
    }
    let rcon = game
        .rcon_config()
        .map(|(address, password)| {
            let listener = rcon::Listener::start(address, password)?;
            eprintln!("necrod: RCON listening on {address}");
            Ok::<_, io::Error>(listener)
        })
        .transpose()?;
    let reader = game.terrain_reader(data.world.clone(), options_path, media, seed);
    let mut chunks = ChunkWorkers::with_terrain(reader)?;
    let mut statistics = statistics::Publisher::default();
    let mut sessions: HashMap<SocketAddr, Session> = HashMap::new();
    let movement_rate = game.movement_egress_bytes_per_second();
    let mut movement_egress = (movement_rate > 0.0).then(|| {
        eprintln!(
            "movement egress: {:.3} kbps of declared upload (startup setting)",
            movement_rate / 125.0
        );
        MovementEgress::new(movement_rate, Instant::now())
    });
    let mut read_timeout = TICK;
    let mut next_pass = None;
    let mut world_due = Instant::now();
    let mut refresh_occupied = Instant::now();
    let mut ingress = ingress::Ingress::start(&socket)?;
    game.inventory.store_mut().set_commit_wakeup(ingress.commit_wakeup());
    // The server console: a line typed on standard input is a command with every
    // capability (`M5-ZOMBIES.md` 6e). A closed standard input ends the reader quietly.
    let (console, console_lines) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            if console.send(line).is_err() {
                break;
            }
        }
    });
    let mut local = admin_queue::Queue::new(&console_lines);
    let mut remote = rcon.as_ref().map(|(_, commands)| admin_queue::Queue::new(commands));
    let trace = nec_persist::slow_save_threshold().is_some();
    let mut loop_log = diagnostics::LoopLog::new(trace)?;
    let mut previous_finish = None;
    let mut next_transport_sample = Instant::now();
    'server: loop {
        let mut admin_work = false;
        while !game.shutdown_requested && !game.write_pending() {
            let Some(line) = local.next(game.inventory.store(), String::as_str) else { break };
            admin_work = true;
            let output = game.console_command(&line);
            if !output.is_empty() {
                eprintln!("console: {output}");
            }
        }
        if let Some(commands) = &mut remote {
            for _ in 0..5 {
                if game.shutdown_requested || game.write_pending() { break }
                let Some(request) = commands.next(game.inventory.store(), |r| &r.line) else { break };
                admin_work = true;
                let output = game.console_command(&request.line);
                let _ = request.response.send(output);
            }
        }
        if game.shutdown_requested {
            drop(ingress);
            game.close_services();
            flush(&socket, &mut sessions, &mut game, None)?;
            return drain_shutdown(&socket, &mut sessions, &mut [0; 1500]);
        }
        if game.contact_needs_flush() {
            flush(&socket, &mut sessions, &mut game, movement_egress.as_mut())?;
            continue;
        }
        let wait_start = trace.then(Instant::now);
        let ready = ingress.next(read_timeout)?;
        let cycle = Instant::now();
        let mut timing = diagnostics::LoopTiming::new(cycle, ready.len(), ready.first().map(|d| d.arrival));
        if let (Some(first), Some(wait)) = (ready.first(), wait_start) {
            timing.queue_phases(first.ready_at, previous_finish, wait);
        }
        let mut controls_only = !ready.is_empty();
        let through = ready.last().map_or(cycle, |d| d.arrival);
        let busy = ready.len() >= RECEIVE_BATCH && !admin_work;
        // A full reader batch can arrive many times within TICK. Share
        // the previous tick's sample until the next boundary under load.
        let mut sample_conditions = !busy || cycle >= world_due;
        for ingress::Datagram { peer, datagram, arrival, receipt, .. } in ready {
            // Transport acknowledgements do not change a gameplay source.
            // Drain the bounded ready batch before the next full simulation pass.
            if !matches!(datagram.first(),Some(0xc0 | 0xa0)) {
                controls_only = false;
                // A slow body/visibility pass can itself exceed TICK. Rechecking
                // wall time after every fragment would trigger another pass
                // before the next fragment can even reach reassembly. Service
                // writes per packet, then settle elapsed time at the full tick.
                if take_input_sample(&mut sample_conditions, game.write_pending()) {
                    game.advance_received_clock();
                }
                if game.contact_needs_flush() {
                    flush(&socket, &mut sessions, &mut game, movement_egress.as_mut())?;
                    game.advance_received_clock();
                }
            }
            handle_datagram(&socket, &config, &mut sessions, &data, &mut game, peer,
                &datagram, arrival, receipt, movement_egress.as_mut())?;
            if game.shutdown_requested {
                continue 'server;
            }
        }
        let pending = game.write_pending();
        timing.dispatched();
        // RakNet has already freed the send window or retransmitted a NAK.
        // Control traffic alone must not multiply world passes. Keep the
        // original deadline, even when acknowledgements never stop arriving.
        if controls_only && !admin_work && !pending && game.outbox.is_empty()
            && movement_egress.as_ref().is_none_or(MovementEgress::is_empty)
        {
            if let Some(remaining) = control_wait(next_pass.map(|d: Instant| d.min(world_due)), Instant::now()) {
                previous_finish = timing.finish(&mut loop_log, "control");
                read_timeout = remaining;
                continue;
            }
        }
        next_pass = None;
        if pending {
            // Only independent messages have run since the write. Keep
            // the world clock and checkpoints behind the durability fence.
            flush(&socket, &mut sessions, &mut game, movement_egress.as_mut())?;
            timing.flushed();
            ingress.refresh(&sessions);
            previous_finish = timing.finish(&mut loop_log, "pending");
            continue;
        }
        game.drain_physics(|| cycle.elapsed());
        // Even when another full batch is ready, keep draining input,
        // emitting movement and serving map requests. World-wide timer
        // and simulation scans need only one pass per tick under pressure.
        let now = Instant::now();
        let simulate = world_pass_due(&mut world_due, now, busy);
        if simulate {
            run_timers_through(&socket, &mut sessions, &mut game, now, through);
        }
        if trace && now >= next_transport_sample {
            loop_log.transport(sessions.values().map(|session| &session.connection));
            next_transport_sample = now + Duration::from_secs(1);
        }
        timing.ran_timers();
        game.zombie_phase_us = [0; 2];
        if simulate {
            game.tick();
        }
        let pending = game.write_pending();
        timing.ticked(game.zombie_phase_us);
        if pending {
            flush(&socket, &mut sessions, &mut game, movement_egress.as_mut())?;
            timing.flushed();
            ingress.refresh(&sessions);
            previous_finish = timing.finish(&mut loop_log, "tick-pending");
            read_timeout = CHUNK_POLL;
            continue;
        }
        if simulate {
            if let Some(backups) = &mut backups {
                backups.tick(Instant::now(), game.backup_schedule());
            }
            game.advance_zombie_population(&game.live_population.clone());
        }
        timing.advanced_population();
        flush(&socket, &mut sessions, &mut game, movement_egress.as_mut())?;
        timing.flushed();
        if cycle >= refresh_occupied {
            data.world.set_occupied_squares(game.occupied_squares());
            refresh_occupied = cycle + Duration::from_millis(250);
        }
        let streaming = chunks.progress(&socket, &mut sessions, &data, &mut game)?;
        for session in sessions.values_mut().filter(|session| session.joined) {
            if let Some(center) = game.player_square_xy(session.online_id) {
                send_session_server_map(&socket, session, center)?;
            }
        }
        statistics.update(&socket, &mut sessions, &mut game, cycle, Instant::now())?;
        ingress.refresh(&sessions);
        previous_finish = timing.finish(&mut loop_log, "full");
        read_timeout = if streaming { CHUNK_POLL } else { TICK };
        // Respect the shorter chunk deadline without ticking the whole
        // world on every ACK received while a chunk worker is busy.
        let finished = Instant::now();
        if busy {
            read_timeout = read_timeout.min(world_due.saturating_duration_since(finished));
        }
        next_pass = Some(finished + read_timeout);
    }
}

fn world_pass_due(deadline: &mut Instant, now: Instant, busy: bool) -> bool {
    if busy && now < *deadline {
        return false;
    }
    *deadline = now + TICK;
    true
}

fn take_input_sample(due: &mut bool, pending: bool) -> bool {
    !pending && std::mem::take(due)
}

fn control_wait(deadline: Option<Instant>, now: Instant) -> Option<Duration> {
    let remaining = deadline?.checked_duration_since(now)?;
    (!remaining.is_zero()).then_some(remaining)
}

// Keep reliable ServerQuit delivery alive for up to stock's five-second
// grace period. No gameplay messages may mutate the checkpointed world.
fn drain_shutdown(
    socket: &UdpSocket,
    sessions: &mut HashMap<SocketAddr, Session>,
    buffer: &mut [u8],
) -> io::Result<()> {
    // On Windows SO_RCVTIMEO on the reader's clone does not apply to
    // this handle. A departed client must not hold shutdown indefinitely.
    socket.set_read_timeout(Some(TICK))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        sessions.retain(|_, session| {
            let c = &session.connection;
            !c.is_dead() && (c.in_flight() != 0 || c.queued() != 0)
        });
        if sessions.is_empty() {
            break;
        }
        match socket.recv_from(buffer) {
            Ok((n, peer)) => {
                if let Some(session) = sessions.get_mut(&peer) {
                    session.connection.handle_control(socket, &buffer[..n], Instant::now())?;
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                | io::ErrorKind::ConnectionReset) => {}
            Err(e) => return Err(e),
        }
        let now = Instant::now();
        for session in sessions.values_mut() {
            session.connection.tick(socket, now)?;
        }
    }
    Ok(())
}

fn receive_first(
    socket: &UdpSocket,
    buffer: &mut [u8; 1500],
    _timeout: Duration,
) -> io::Result<Option<(usize, SocketAddr)>> {
    // On Windows a receive expiring just as a datagram arrives can lose
    // that datagram. Wait for readiness without posting a receive. The
    // gameplay loop is the only reader. Retain the socket timeout as a
    // fallback for spurious readiness and for the shutdown drain.
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{POLLRDNORM, WSAPOLLFD, WSAPoll};
        let mut fd = WSAPOLLFD {
            fd: socket.as_raw_socket() as _,
            events: POLLRDNORM,
            revents: 0,
        };
        let ms = _timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: fd is one writable entry borrowing a live UDP socket.
        match unsafe { WSAPoll(&mut fd, 1, ms) } {
            0 => return Ok(None),
            -1 => return Err(io::Error::last_os_error()),
            _ => {}
        }
    }
    match socket.recv_from(buffer) {
        Ok(received) => Ok(Some(received)),
        // Windows also reports ICMP port unreachable from an earlier send
        // to a client that has gone away on the next receive.
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock
            | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Bound ingress work so both queued acknowledgements and simulation make progress.
const RECEIVE_BATCH: usize = 64;
fn receive_batch(socket:&UdpSocket,buffer:&mut [u8;1500],first:Option<(usize,SocketAddr)>) -> io::Result<Vec<(SocketAddr,Vec<u8>,Instant)>> {
    let Some((length,peer))=first else {return Ok(Vec::new());};
    let mut batch=vec![(peer,buffer[..length].to_vec(),Instant::now())];
    // A cloned UDP socket shares its blocking mode with the gameplay
    // sender. Probe readiness without changing that mode under a send.
    for _ in 1..RECEIVE_BATCH {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let mut fd = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: fd is a single writable entry borrowing a live socket.
            match unsafe { libc::poll(&mut fd, 1, 0) } {
                0 => break,
                -1 => return Err(io::Error::last_os_error()),
                _ => {}
            }
        }
        #[cfg(not(any(unix, windows)))]
        break;
        let Some((length, peer)) = receive_first(socket, buffer, Duration::ZERO)? else { break };
        batch.push((peer, buffer[..length].to_vec(), Instant::now()));
    }
    Ok(batch)
}

fn deliver(socket: &UdpSocket, session: &mut Session, outgoing: &game::Outgoing) -> io::Result<()> {
    if outgoing.kind == PacketType::LoginQueueRequest
        && outgoing.payload == [nec_proto::QueueMessage::ConnectionImmediate as u8]
        && session.state != SessionState::Closing
    {
        session.state = SessionState::Loading;
    }
    if outgoing.ordered_with_profile {
        let message = AppPacket::message(outgoing.kind, &outgoing.payload);
        diagnostics::packet(outgoing.kind, true, session.online_id, message.len());
        session.connection.send_reliable_ordered(socket, &message)?;
    } else {
        send_app(socket, session, outgoing.kind, &outgoing.payload)?;
    }
    if outgoing.kind == PacketType::Teleport {
        // Use the command's destination even when an in-flight movement
        // update still reports the old position.
        if let Ok((_, x, y, _)) = nec_proto::command::decode_teleport(&outgoing.payload) {
            send_session_server_map(socket, session, (x.floor() as i32, y.floor() as i32))?;
        }
    }
    if matches!(outgoing.kind, PacketType::Kicked | PacketType::AccessDenied) {
        session.joined = false;
        session.state = SessionState::Closing;
    }
    Ok(())
}

// The game already expands player motion to one packet per visible observer.
// Resolve each owner once instead of rescanning every session for each packet.
// Fall back to the full match if two joined sessions share an ID during churn.
fn player_routes(sessions: &HashMap<SocketAddr, Session>) -> HashMap<i16, Option<SocketAddr>> {
    let mut routes = HashMap::with_capacity(sessions.len());
    for (&peer, session) in sessions.iter().filter(|(_, s)| s.joined) {
        routes.entry(session.online_id).and_modify(|v| *v = None).or_insert(Some(peer));
    }
    routes
}

/// Deliver what the game queued. A packet for a player or a place goes to every
/// joined connection it concerns; one for a peer goes to that connection only.
fn flush(
    socket: &UdpSocket,
    sessions: &mut HashMap<SocketAddr, Session>,
    game: &mut game::Game,
    mut movement_egress: Option<&mut MovementEgress>,
) -> io::Result<()> {
    let now = Instant::now();
    let index_players = game.outbox.len() >= 8;
    let dense = sessions.len() >= 8;
    let mut queued_frames = false;
    let mut routes = None;
    for outgoing in std::mem::take(&mut game.outbox) {
        let outgoing = if let Some(egress) = movement_egress.as_deref_mut() {
            let Some(outgoing) = egress.stage(outgoing, now) else {
                continue;
            };
            outgoing
        } else {
            outgoing
        };
        // First-load farming can register hundreds of global positions.
        // Keep every ordered message and every joined recipient. Pack
        // adjacent small messages within this flush using the same priority
        // and channel as SGlobalObjectNetwork.endPacketImmediate.
        if dense && outgoing.kind == PacketType::GlobalObjects
            && matches!(outgoing.target, game::Target::Near)
            && !outgoing.ordered_with_profile && outgoing.payload.len() <= 512
        {
            let message = AppPacket::message(outgoing.kind, &outgoing.payload);
            for session in sessions.values_mut().filter(|s| s.joined) {
                diagnostics::packet(outgoing.kind, true, session.online_id, message.len());
                session.stats.sent(message.len());
                session.connection.queue_ordered(0, &message, 0)?;
                queued_frames = true;
            }
            continue;
        }
        if let game::Target::Player(id) = outgoing.target {
            if index_players {
                let owner = game.connection_owner(id);
                let index = routes.get_or_insert_with(|| player_routes(sessions));
                match index.get(&owner) {
                    None => continue,
                    Some(Some(peer)) => {
                        // A previous kick in this flush can have closed the session.
                        if let Some(session) = sessions.get_mut(peer).filter(|s| s.joined) {
                            if dense && outgoing.kind == PacketType::PlayerUpdateReliable
                                && !outgoing.ordered_with_profile && outgoing.payload.len() <= 512
                            {
                                let kind = outgoing.kind;
                                let message = AppPacket::message(kind, &outgoing.payload);
                                diagnostics::packet(kind, true, session.online_id, message.len());
                                session.stats.sent(message.len());
                                session.connection.queue_ordered(
                                    kind.ordering_channel(), &message, kind.send_priority(),
                                )?;
                                queued_frames = true;
                            } else {
                                deliver(socket, session, &outgoing)?;
                            }
                        }
                        continue;
                    }
                    Some(None) => {}
                }
            }
        }
        for (peer, session) in sessions.iter_mut() {
            let wanted = match outgoing.target {
                game::Target::Peer(target) => *peer == target,
                game::Target::Connection(id) => session.online_id == id,
                game::Target::Player(id) => session.joined && session.online_id == game.connection_owner(id),
                game::Target::Others(except) => session.joined && *peer != except,
                game::Target::OthersOfPlayer(except) => {
                    session.joined && session.online_id != game.connection_owner(except)
                }
                game::Target::Near => session.joined,
            };
            if !wanted {
                continue;
            }
            deliver(socket, session, &outgoing)?;
        }
    }
    if queued_frames {
        let sent_at = Instant::now();
        for session in sessions.values_mut() {
            if session.connection.queued() > 0 {
                session.connection.flush(socket, sent_at)?;
            }
        }
    }
    if let Some(egress) = movement_egress.filter(|egress| !egress.is_empty()) {
        // Snapshot the reliable queues after all the stock messages had their turn.
        let routes: HashMap<_, _> = sessions
            .iter()
            .filter(|(_, session)| session.joined && !session.connection.is_dead())
            .map(|(&peer, session)| {
                let backlogged = session.connection.queued() > 0
                    || session.connection.in_flight() >= session.connection.send_window();
                (session.online_id, (peer, backlogged))
            })
            .collect();
        egress.drain(
            now,
            |pair, payload| {
                let Some(&(peer, backlogged)) = routes.get(&pair.observer) else {
                    return Route::Discard;
                };
                let current = if pair.vehicle {
                    game.vehicle_relay_is_current(pair.observer, pair.mover, payload)
                } else {
                    routes.contains_key(&pair.mover)
                        && game.movement_relay_is_current(pair.observer, pair.mover, payload)
                };
                if !current {
                    Route::Discard
                } else if backlogged {
                    Route::Backlogged
                } else {
                    Route::Ready(peer)
                }
            },
            |peer, kind, payload| {
                let session = sessions.get_mut(&peer).expect("route names a joined peer");
                send_app(socket, session, kind, payload)
            },
        )?;
    }
    Ok(())
}

// GameServer removes backslashes in the INI before advertising the list.
fn client_mod_ids(options: &str) -> Vec<String> {
    options.lines()
        .filter_map(|line| line.trim().split_once('='))
        .filter(|(name, _)| name.trim() == "Mods")
        .next_back()
        .map(|(_, value)| value.replace('\\', "").split(';').map(str::trim)
            .filter(|id| !id.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default()
}

#[cfg(test)]
fn run_timers(
    socket: &UdpSocket,
    sessions: &mut HashMap<SocketAddr, Session>,
    game: &mut game::Game,
    now: Instant,
) {
    run_timers_through(socket, sessions, game, now, now);
}

/// Only reliable timeout decisions follow the receive frontier. Idle,
/// safety, ping and checksum policy keep using the current time.
fn run_timers_through(
    socket: &UdpSocket,
    sessions: &mut HashMap<SocketAddr, Session>,
    game: &mut game::Game,
    now: Instant,
    through: Instant,
) {
    sessions.retain(|peer, session| {
        game.flush_packet_rates(session.online_id, session.state == SessionState::Closing);
        let idle = now.saturating_duration_since(session.connection.last_received());
        if idle >= CONNECTION_IDLE_TIMEOUT {
            if session.state != SessionState::Closing {
                game.transport_gone(session.online_id);
                eprintln!("raknet: dropping {peer}: no incoming traffic for {idle:?}");
            }
            game.release_transport_id(session.online_id);
            return false;
        }
        if session.state != SessionState::Closing {
            if let Some(probe) = session.ping.probe(now, server_nanos() / 1_000_000) {
                if let Err(error) = session.connection.send_unreliable(socket, &probe) {
                    eprintln!("raknet: ping to {peer} failed: {error}");
                }
            }
            if session.joined && game.checksum_policy_enabled() && session.checksum.expired(now) {
                game.checksum_timeout(session.online_id);
            }
            if session.ping.violation(now, game.ping_limit()) {
                game.kick_for_ping(session.online_id);
            }
        }
        if let Some(ping) = session.ping.average() {
            game.record_latency(session.online_id, ping.min(i16::MAX as i32) as i16);
        } else if let Some(rtt) = session.connection.smoothed_round_trip() {
            game.record_latency(
                session.online_id,
                rtt.as_millis().min(i16::MAX as u128) as i16,
            );
        }
        if let Err(error) = session.connection.tick_through(socket, now, through) {
            eprintln!(
                "raknet: resend to {} failed: {error}",
                session.connection.address
            );
        }
        if session.state == SessionState::Closing {
            let keep = !session.connection.is_dead()
                && (session.connection.in_flight() != 0 || session.connection.queued() != 0);
            if !keep {
                game.release_transport_id(session.online_id);
            }
            return keep;
        }
        let alive = !session.connection.is_dead();
        if !alive {
            game.transport_gone(session.online_id);
            game.release_transport_id(session.online_id);
            eprintln!(
                "raknet: dropping {peer}: no acknowledgement after every retry ({:?})",
                session.connection.stats()
            );
        }
        alive
    });
}

fn handle_datagram(
    socket: &UdpSocket,
    config: &ServerConfig,
    sessions: &mut HashMap<SocketAddr, Session>,
    data: &GameData,
    game: &mut game::Game,
    peer: SocketAddr,
    datagram: &[u8],
    now: Instant,
    receipt: Option<ingress::Receipt>,
    mut movement_egress: Option<&mut MovementEgress>,
) -> io::Result<()> {
    if let Ok(offline) = OfflineMessage::decode(datagram) {
        return handle_offline(socket, config, sessions, game, peer, offline);
    }
    let Some(session) = sessions.get_mut(&peer) else {
        return Ok(());
    };
    session.stats.wire_received += datagram.len() as u64;
    // ACKs free the send window; NAKs trigger an immediate resend.
    // A control can unblock a send or resend. Timestamp it at dispatch:
    // using the queued datagram's age can expire a fresh send immediately.
    if matches!(datagram.first(), Some(0xc0 | 0xa0))
        && session.connection.handle_control(socket, datagram, Instant::now())?
    {
        return Ok(());
    }
    let packets = if let Some(receipt) = receipt {
        if receipt.guid != session.connection.guid {
            return Ok(());
        }
        session.stats.ack_bytes += receipt.bytes;
        receipt.packets
    } else {
        // Offline and loading peers still need the handshake processed
        // in order before any connected frames can be acknowledged.
        let Some(packets) = nec_raknet::decode_connected_packets(datagram)
            .filter(|packets| !packets.is_empty()) else { return Ok(()) };
        let sequence = ingress::sequence(datagram);
        session.stats.ack_bytes += socket.send_to(&build_acknowledge(sequence), peer)? as u64;
        packets
    };
    // A message the client resent because our ACK was lost is handled once.
    let packets: Vec<ConnectedPacket> = packets
        .into_iter()
        .filter(|packet| {
            !packet.reliable || session.connection.accept_reliable(packet.reliable_index)
        })
        .collect();
    let packets = assemble(&mut session.connection, packets);
    for packet in packets {
        // This pre-login query needs the transport roster, including peers
        // still loading. Count only on demand, before borrowing the sender.
        if let [nec_proto::MARKER, hi, lo, payload @ ..] = packet.payload.as_slice() {
            if u16::from_be_bytes([*hi, *lo]) == PacketType::Ping.id() {
                let count = sessions.values().filter(|s| accepts_ping(s.state)).count() as i32;
                let sender = sessions.get_mut(&peer).expect("peer retained during dispatch");
                if accepts_ping(sender.state) {
                    sender.connection.note_received(now);
                    sender.stats.received(packet.payload.len());
                    diagnostics::packet(PacketType::Ping, false, sender.online_id, packet.payload.len());
                    if !game.admit_packet(sender.online_id, PacketType::Ping, now) {
                        continue;
                    }
                    if let Ok(reply) = nec_proto::ping_reply(payload, count, game.max_players()) {
                        send_app(socket, sender, PacketType::Ping, &reply)?;
                    }
                }
                continue;
            }
        }
        let session = sessions.get_mut(&peer).expect("peer retained during dispatch");
        if packet.payload.first() == Some(&47) {
            if session.voice_open && session.joined && session.state == SessionState::Connected {
                let sender = session.online_id;
                if game.accept_voice_frame(sender, &packet.payload) {
                    session.stats.voice_received(packet.payload.len());
                    for recipient in sessions.values_mut() {
                        if recipient.joined && recipient.voice_open && recipient.state == SessionState::Connected
                            && game.voice_audible(sender, recipient.online_id)
                        {
                            recipient.connection.send_unreliable(socket, &packet.payload)?;
                            recipient.stats.voice_sent(packet.payload.len());
                        }
                    }
                }
            }
            continue;
        }
        if packet.payload.as_slice() == [0x15] {
            game.finish_exertion();
            if session.state != SessionState::Closing {
                game.transport_gone(session.online_id);
            }
            game.release_transport_id(session.online_id);
            sessions.remove(&peer);
            return Ok(());
        }
        if session.state != SessionState::Closing && is_peer_activity(&packet.payload) {
            session.connection.note_received(now);
        }
        if !session.accepts_player_update(&packet, now) {
            continue;
        }
        let before = session.state;
        let queued = game.outbox.len();
        handle_connected(socket, peer, session, data, game, packet.payload)?;
        if game.shutdown_requested {
            break;
        }
        if before != session.state {
            match session.state {
                SessionState::Loading => eprintln!(
                    "m2: {peer} left the connect screen for the loading screen ({})",
                    session.username
                ),
                SessionState::Connected => {
                    eprintln!("m2: {peer} has a live character ({})", session.username)
                }
                _ => {}
            }
        }
        // Ordered delivery can release the appearance and the hit together.
        // Send the committed appearance before handling a later corpse or
        // stats transaction, keeping earlier messages and pacing in order.
        if game.outbox.len() > queued && game.outbox.last().is_some_and(|m|
            matches!(m.kind, PacketType::SyncClothing | PacketType::SyncVisuals))
        {
            flush(socket, sessions, game, movement_egress.as_deref_mut())?;
        }
    }
    Ok(())
}

fn accepts_ping(state: SessionState) -> bool {
    !matches!(state, SessionState::Handshaking | SessionState::Closing)
}

fn is_peer_activity(payload: &[u8]) -> bool {
    match payload {
        [nec_proto::MARKER, _, _, ..] | [0x04] => true,
        [0x00, ..] => payload.len() == 9,
        [0x03, ..] => payload.len() == 17,
        [0x09 | 0x13, ..] => payload.len() >= 17,
        _ => false,
    }
}

// Request 1 is padded to probe the path. Don't undo a peer's smaller
// successful probe, or assume a full-sized probe will keep working across
// the internet. A stalled reliable split can block unrelated player actions.
fn negotiated_mtu(peer: SocketAddr, limit: u16, offered: usize) -> u16 {
    let ceiling = if peer.ip().is_loopback() { nec_raknet::DEFAULT_MTU_SIZE } else { 1400 };
    // RakNet's smallest IPv4 probe is 576. That also leaves room for
    // the largest unsplit dense batch entry (512 bytes + application header).
    let floor = if peer.is_ipv4() { 576 } else { 1280 };
    offered.clamp(floor, usize::from(limit.min(ceiling)).max(floor)) as u16
}

fn handle_offline(
    socket: &UdpSocket,
    config: &ServerConfig,
    sessions: &mut HashMap<SocketAddr, Session>,
    game: &mut game::Game,
    peer: SocketAddr,
    message: OfflineMessage,
) -> io::Result<()> {
    match message {
        OfflineMessage::UnconnectedPing { timestamp } => {
            socket.send_to(&nec_raknet::unconnected_pong(config, timestamp), peer)?;
        }
        OfflineMessage::OpenConnectionRequest1 { padding } => {
            let ip_udp = if peer.is_ipv4() { 28 } else { 48 };
            let mtu_size = negotiated_mtu(peer, config.mtu_size, padding.len() + 18 + ip_udp);
            let reply = ServerConfig { mtu_size, ..*config };
            socket.send_to(&build_open_connection_reply_1(&reply), peer)?;
        }
        OfflineMessage::OpenConnectionRequest2 {
            mtu_size,
            client_guid,
            ..
        } => {
            if let Some(session) = sessions.get(&peer) {
                if session.connection.guid == client_guid {
                    let reply = ServerConfig { mtu_size: session.connection.mtu_size, ..*config };
                    socket.send_to(&build_open_connection_reply_2(&reply, peer), peer)?;
                    return Ok(());
                }
                if session.bootstrap_sent {
                    // A new offline request must not orphan the authenticated identity.
                    return Ok(());
                }
            }
            let mtu_size = negotiated_mtu(peer, config.mtu_size, usize::from(mtu_size));
            let reply = ServerConfig { mtu_size, ..*config };
            let Some(id) = game.claim_transport_id() else { return Ok(()) };
            if let Err(error) = socket.send_to(&build_open_connection_reply_2(&reply, peer), peer) {
                game.release_transport_id(id);
                return Err(error);
            }
            let new = Session::new(Connection::new(peer, client_guid, mtu_size), id);
            if let Some(old) = sessions.insert(peer, new) {
                game.release_transport_id(old.online_id);
            }
            eprintln!("raknet: offline handshake complete for {peer} (MTU {mtu_size})");
        }
    }
    Ok(())
}

fn assemble(connection: &mut Connection, packets: Vec<ConnectedPacket>) -> Vec<ConnectedPacket> {
    let mut messages = Vec::new();
    for mut packet in packets {
        if let Some((split_id, count, index)) = packet.split {
            if let Some(message) =
                connection.accept_fragment(split_id, count, index, &packet.payload)
            {
                packet.payload = message;
                packet.split = None;
                connection.deliver_complete(packet, &mut messages);
            }
        } else {
            connection.deliver_complete(packet, &mut messages);
        }
    }
    messages
}

fn handle_connected(
    socket: &UdpSocket,
    peer: SocketAddr,
    session: &mut Session,
    data: &GameData,
    game: &mut game::Game,
    message: Vec<u8>,
) -> io::Result<()> {
    if session.state == SessionState::Closing {
        return Ok(());
    }
    let Some(first) = message.first().copied() else {
        return Ok(());
    };
    if first != nec_proto::MARKER {
        if message == [44, 0, 0, 0, 0] {
            let reply = game.voice_open_reply();
            session.voice_open = reply[4] != 0;
            session.connection.send_reliable_ordered(socket, &reply)?;
        } else if first == 46 {
            session.voice_open = false;
        } else if let Some(pong) = connected_pong(&message, server_nanos() / 1_000_000) {
            session.connection.send_unreliable(socket, &pong)?;
        } else if first == 0x03 {
            session.ping.pong(Instant::now(), &message);
        } else if first == 0x09 && session.state == SessionState::Handshaking {
            let Some(request_time) = message.get(9..17) else { return Ok(()) };
            let stamp = server_nanos() / 1_000_000;
            let accepted = build_connection_request_accepted(
                peer, 0, request_time.try_into().unwrap(), stamp,
            );
            session
                .connection
                .send_reliable_ordered(socket, &accepted)?;
            session.state = SessionState::AwaitingLogin;
            session.ping.accepted(Instant::now(), stamp);
        } else if first == 0x13 && session.state == SessionState::AwaitingLogin {
            session.ping.incoming(Instant::now(), &message);
        } else if first > nec_proto::MARKER {
            // RakNet itself consumes internal control IDs below the user range.
            game.packet_failure(session.online_id, "PacketRakNet", &format!("{first}: unknown RakNet packet"));
        }
        return Ok(());
    }
    let packet = match AppPacket::decode(&message) {
        Ok(packet) => packet,
        Err(nec_proto::DecodeError::UnknownPacket(id)) => {
            // 42.23.0 PacketTypes.PacketType ordinals run from Checksum (0)
            // through DebugRemoveItem (305), including unimplemented handlers.
            if id > PacketType::DebugRemoveItem.id() {
                game.packet_failure(session.online_id, "PacketType", &format!("{}: unknown Zed packet", id as i16));
            }
            if session.bootstrap_sent && game.has_login(session.online_id) {
                game.authorize_packet(session.online_id, id);
            }
            diagnostics::network_warning(format_args!("m2: ignoring unsupported packet {id}"));
            return Ok(());
        }
        Err(_) => return Ok(()),
    };
    diagnostics::packet(packet.kind, false, session.online_id, message.len());
    session.stats.received(message.len());
    if packet.kind != PacketType::Login
        && (!session.bootstrap_sent || !game.has_login(session.online_id))
    {
        return Ok(());
    }
    if !session.joined && game.waiting_for_login(session.online_id) {
        return Ok(());
    }
    let wait = nec_persist::slow_save_threshold().map(|limit| (limit, Instant::now()));
    let defer = session.joined && game.can_defer_contact(session.online_id, packet.kind, packet.payload);
    if !defer {
        game.before_game_packet(session.online_id, packet.kind, packet.payload);
    }
    if let Some((limit, start)) = wait {
        let elapsed = start.elapsed();
        if elapsed >= limit {
            // Includes simulation catch-up after waiting for a write.
            use std::io::Write;
            let end = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            let _ = writeln!(std::io::stderr().lock(),
                "packet-wait end_us={} kind={:?} total_us={}",
                end.as_micros(), packet.kind, elapsed.as_micros());
        }
    }
    if !game.authorize_packet(session.online_id, packet.kind.id())
        || !game.admit_packet(session.online_id, packet.kind, session.connection.last_received())
    {
        return Ok(());
    }
    if packet_checks::stock_parse_error(packet.kind, packet.payload) {
        game.packet_failure(
            session.online_id,
            "PacketException",
            &format!("{:?}: exception occurred", packet.kind),
        );
        return Ok(());
    }
    if defer {
        game.defer_contact(packet.kind, packet.payload);
        return Ok(());
    }
    match packet.kind {
        PacketType::Login => {
            if session.state != SessionState::AwaitingLogin || session.bootstrap_sent {
                return Ok(());
            }
            let Ok(login) = Login::decode(packet.payload) else {
                eprintln!("m2: could not decode Login");
                return Ok(());
            };
            session.ping.start(Instant::now());
            match game.login_with_ping(session.online_id, peer.ip(), &login, session.ping.average()) {
                Ok(username) => {
                    session.username = username;
                    session.bootstrap_sent = true;
                    send_login_bootstrap(socket, session, data, game)?;
                }
                Err(reason) => {
                    let mut body = Vec::new();
                    nec_proto::services::put_utf(&mut body, &reason);
                    send_app(socket, session, PacketType::AccessDenied, &body)?;
                    session.state = SessionState::Closing;
                }
            }
        }
        PacketType::Checksum => {
            let bypass = game.bypass_checksum(session.online_id);
            let index = game.checksum_index.as_ref().unwrap_or_else(|| checksum::index());
            match session.checksum.reply(index, packet.payload, bypass, Instant::now()) {
                Ok(Some(reply)) => {
                    if reply.starts_with(&[0, 1]) && reply[2..].contains(&0) {
                        game.record_checksum_difference(session.online_id, &reply[2..]);
                    }
                    send_app(socket, session, PacketType::Checksum, &reply)?;
                }
                Ok(None) => {}
                Err(_) => eprintln!("m2: could not decode Checksum"),
            }
            if !session.joined {
                game.loading_checksum(session.online_id, session.checksum.validated || bypass);
            }
        }
        PacketType::LoginQueueRequest => {
            if !session.joined {
                game.request_login_queue(session.online_id);
            }
        }
        PacketType::LoadPlayerProfile => {
            let player_index = packet.payload.first().copied().unwrap_or(0);
            // The client scans saved slots until the first missing profile
            // before sending PlayerConnect. Keep the primary spawn untouched.
            let primary_loaded = matches!(session.restored_position, Some((0, _)));
            if (session.joined || primary_loaded) && game.secondary_slot(session.online_id, player_index) {
                let owner = session.online_id;
                let profile = game.available_local(owner, player_index, &session.username, true)
                    .and_then(|id| {
                        let mut saved = game.resume_profile(id, &session.username, player_index)?;
                        saved.position = game.admitted_spawn(owner, saved.position);
                        game.stage_local(owner, id, player_index, saved.position);
                        let alias = game.saved_local_alias(id, player_index);
                        saved.display_name.clone_from(&alias);
                        Some(LoadPlayerProfile::encode_present(player_index, &alias, &saved))
                    })
                    .unwrap_or_else(|| LoadPlayerProfile::encode_missing(player_index));
                return send_app(socket, session, PacketType::LoadPlayerProfile, &profile);
            }
            let profile = if !session.joined
                && player_index < 4
                && session
                    .restored_position
                    .is_none_or(|(slot, _)| slot == player_index)
            {
                game.resume_profile(session.online_id, &session.username, player_index)
            } else {
                None
            };
            let profile = match profile {
                Some(mut character) => {
                    character.position = game.admitted_spawn(session.online_id, character.position);
                    let (x, y, z) = character.position;
                    session.spawn = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
                    session.previous_spawn = Some((session.spawn.0, session.spawn.1));
                    session.restored_position = Some((player_index, character.position));
                    LoadPlayerProfile::encode_present(player_index, &session.username, &character)
                }
                None => LoadPlayerProfile::encode_missing(player_index),
            };
            send_app(socket, session, PacketType::LoadPlayerProfile, &profile)?;
        }
        PacketType::CreatePlayer => {
            let request = match CreatePlayerRequest::decode(packet.payload) {
                Ok(request) => request,
                Err(error) => {
                    eprintln!("m2: could not decode CreatePlayer: {error}");
                    return Ok(());
                }
            };
            let secondary = session.joined && game.secondary_slot(session.online_id, request.player_index);
            let player_id = if secondary {
                let Some(id) = game.available_local(session.online_id, request.player_index, &session.username, false)
                else { return Ok(()) };
                id
            } else {
                session.online_id
            };
            if request.player_index >= 4
                || (session.joined && !secondary
                    && (!game.can_respawn(session.online_id, request.player_index)
                        || session.respawn.is_some()))
            {
                eprintln!(
                    "m3: CreatePlayer for unavailable slot {}",
                    request.player_index
                );
                return Ok(());
            }
            if !game.admit_character_creation(session.online_id) {
                return Ok(());
            }
            eprintln!(
                "m2: CreatePlayer slot {} spawn region {:?} ({} descriptor bytes)",
                request.player_index,
                request.spawn_region_name,
                request.descriptor.len()
            );
            // Where: the chosen region's points for the character's profession, one per
            // character, and not the square the previous character started on.
            let requested_region = data
                .spawn_regions
                .iter()
                .find(|region| region.name == request.spawn_region_name);
            let region = requested_region.or_else(|| data.spawn_regions.first());
            let fixed_spawn = game.safehouse_spawn(session.online_id)
                .or_else(|| game.replacement_spawn(session.online_id, request.player_index, &request.spawn_region_name))
                .or_else(|| if request.spawn_region_name.starts_with("WithPlayer") {
                    None
                } else {
                    game.configured_spawn()
                });
            if fixed_spawn.is_none() && requested_region.is_none()
                && (!request.spawn_region_name.is_empty() || data.spawn_regions.len() > 1)
            {
                eprintln!(
                    "m2: spawn region {:?} unavailable, using {:?}",
                    request.spawn_region_name,
                    region.map(|region| region.name.as_str()),
                );
            }
            let profession =
                nec_proto::survivor_desc_profession(&request.descriptor).unwrap_or_default();
            let roll = game.spawn_roll();
            let spawn = fixed_spawn
                .or_else(|| {
                    region.and_then(|region| {
                        nec_game::spawn_points::choose(
                            &region.points,
                            &profession,
                            session.previous_spawn,
                            roll,
                        )
                    })
                })
                .unwrap_or(FALLBACK_LOCATION);
            let admitted = game.admitted_spawn(
                session.online_id,
                (spawn.0 as f32 + 0.5, spawn.1 as f32 + 0.5, spawn.2 as f32),
            );
            let spawn = (
                admitted.0.floor() as i32,
                admitted.1.floor() as i32,
                admitted.2.floor() as i32,
            );
            // What: the request's worn-item descriptions become inventory items.
            let worn: &[nec_proto::lifecycle::WornItemDesc] = request
                .tail
                .as_ref()
                .map(|tail| tail.worn.as_slice())
                .unwrap_or(&[]);
            let start = game.prepare_character_at(
                player_id,
                &session.username,
                request.player_index,
                worn,
                &request.descriptor,
                request
                    .tail
                    .as_ref()
                    .map_or(&[][..], |tail| tail.traits.as_slice()),
                Some(spawn),
            );
            let start = match start {
                Ok(start) => start,
                Err(error) => {
                    eprintln!(
                        "m5: could not save character for {:?}: {error:?}",
                        session.username
                    );
                    return Ok(());
                }
            };
            // No zombie in the building the character wakes up in, for ten seconds
            // (`PlayerSpawns`, `M5-ZOMBIES.md` 6b).
            let building = data.world.building_bounds_at(spawn.0, spawn.1, spawn.2);
            game.player_spawned_at(player_id, game.spawn_removal(), building, Some(spawn));
            if secondary {
                game.stage_local(session.online_id, player_id, request.player_index, admitted);
            } else {
                session.previous_spawn = Some((spawn.0, spawn.1));
                session.spawn = spawn;
                session.restored_position = None;
            }
            if let Some(tail) = &request.tail {
                game.set_visual(player_id, tail.visual.clone());
            }
            eprintln!(
                "m5: new character {} ({profession:?}) at {:?} from region {:?}: {} worn ({} items, {} not built){}",
                player_id,
                spawn,
                region.filter(|_| fixed_spawn.is_none()).map(|region| region.name.as_str()),
                start.worn.len(),
                start.inventory.items.len(),
                start.skipped,
                if request.tail.is_none() { "; the request's worn items did not decode" } else { "" },
            );
            let mut character = PlayerCharacter::new(
                admitted,
                &session.username,
                request.descriptor,
            )
            .with_inventory(&start.inventory)
            .with_worn(start.worn);
            if let Some(tail) = &request.tail {
                character = character.with_visual(tail.visual.clone());
            }
            game.copy_creation_experience(player_id, &mut character);
            let reply = CreatePlayer::encode(request.player_index, &character);
            send_app(socket, session, PacketType::CreatePlayer, &reply)?;
            eprintln!(
                "m2: sent CreatePlayer for slot {} ({} byte character)",
                request.player_index,
                reply.len() - 1
            );
            if secondary { return Ok(()); }
            if session.joined {
                game.clear_population_view_reservation(session.online_id);
                session.respawn = Some(PendingRespawn {
                    slot: request.player_index,
                    reserved: false,
                });
            } else {
                let connect =
                    PlayerConnect::encode(request.player_index, session.chunk_grid_width);
                send_app(socket, session, PacketType::PlayerConnect, &connect)?;
                session.state = SessionState::Connected;
            }
        }
        PacketType::Equip | PacketType::SyncClothing | PacketType::SyncItemActivated
        | PacketType::SyncVisuals | PacketType::HumanVisual
        | PacketType::BuildAction
        | PacketType::GeneralAction | PacketType::NetTimedAction if session.joined => {
            game.on_local_action_packet(peer, session.online_id, packet.kind, packet.payload);
        }
        PacketType::GameCharacterAttachedItem if session.joined => {
            game.on_attach_item(session.online_id, packet.payload);
        }
        PacketType::SyncItemFields if session.joined => {
            game.on_hotbar_fields(session.online_id, packet.payload);
        }
        PacketType::ItemStats if session.joined => {
            game.on_light_stats(session.online_id, packet.payload);
        }
        PacketType::PlayerHit => {
            game.on_player_hit(session.online_id, packet.payload);
        }
        PacketType::AddBrokenGlass if session.joined => {
            game.on_add_broken_glass(session.online_id, packet.payload);
        }
        PacketType::ChangeTextColor if session.joined => {
            game.on_text_color(session.online_id, packet.payload);
        }
        PacketType::PlayerEmptyShot if session.joined => {
            game.on_empty_shot(session.online_id, packet.payload);
        }
        PacketType::EatBody if session.joined => {
            game.on_eat_body(packet.payload);
        }
        PacketType::BurnCorpse if session.joined => {
            game.on_burn_corpse(session.online_id, packet.payload);
        }
        PacketType::PlayerSteppedOnGlass if session.joined => {
            game.on_stepped_on_glass(session.online_id, packet.payload);
        }
        PacketType::AttackCollisionCheck if session.joined => {
            game.on_attack_collision(session.online_id, packet.payload);
        }
        PacketType::ChangeSafety => {
            game.on_change_safety(session.online_id, packet.payload);
        }
        PacketType::RequestTrading
        | PacketType::AcceptTrading
        | PacketType::RejectTrading
        | PacketType::TradingUIAddItem
        | PacketType::TradingUIRemoveItem
        | PacketType::TradingUIUpdateState
            if session.joined =>
        {
            game.on_trade(session.online_id, packet.kind, packet.payload);
        }
        PacketType::RequestMedicalCheck
        | PacketType::AcceptMedicalCheck
        | PacketType::RejectMedicalCheck
            if session.joined =>
        {
            game.on_medical_request(packet.kind, session.online_id, packet.payload);
        }
        PacketType::BodyDamageUpdate if session.joined => {
            game.on_medical_subscription(session.online_id, packet.payload);
        }
        PacketType::ReceiveCommand => {
            game.on_receive_command(session.online_id, packet.payload);
        }
        PacketType::PlayerDeath => {
            // Server to client only: the client never sends it (`M5-ZOMBIES.md` 6d).
            eprintln!(
                "m5: a client sent PlayerDeath ({} bytes); ignored",
                packet.payload.len()
            );
        }
        PacketType::ZombieHitPlayer => {
            game.on_zombie_hit_player(session.online_id, packet.payload);
        }
        PacketType::ZombieDeath => {
            eprintln!(
                "m5: a client sent ZombieDeath ({} bytes); ignored",
                packet.payload.len()
            );
        }
        // 42.23 AddCorpseToMap has only a client handler (handlingType 2).
        PacketType::AddCorpseToMap => {}
        PacketType::RemoveCorpseFromMap => {
            game.on_remove_corpse(session.online_id, packet.payload);
        }
        PacketType::RadioServerData if packet.payload.is_empty() => {
            send_app(socket, session, PacketType::RadioServerData, &game.radio.directory(game.post_radio_silence()))?;
        }
        PacketType::RequestData => {
            let request = match RequestData::decode_client(packet.payload) {
                Ok(request) => request,
                Err(error) => {
                    eprintln!("m2: could not decode RequestData: {error}");
                    return Ok(());
                }
            };
            match request.kind {
                RequestKind::PartDataAck if request.id == RequestId::ConnectionDetails => {
                    session.state = SessionState::AwaitingCharacter;
                }
                RequestKind::Request => {
                    session.requests_seen += 1;
                    eprintln!(
                        "m2: request #{} from the client: {:?}",
                        session.requests_seen, request.id
                    );
                    match world_data_body(request.id, session.online_id, game) {
                        Some(body) => {
                            send_request_data(socket, session, request.id, &body)?;
                            eprintln!("m2: answered {:?} with {} bytes", request.id, body.len());
                        }
                        None => eprintln!("m2: {:?} is not answered yet", request.id),
                    }
                }
                _ => {}
            }
        }
        PacketType::RequestZipList => {
            let requests = match chunk::decode_request_zip_list(packet.payload) {
                Ok(requests) => requests,
                Err(error) => {
                    eprintln!("m3: could not decode RequestZipList: {error}");
                    return Ok(());
                }
            };
            // A neighboring chunk can generate a whole building before the
            // worker returns this request. Retire stale indices at admission.
            for request in &requests {
                if request.crc == 0 {
                    game.begin_chunk_baseline(session.online_id, request.wx, request.wy);
                }
            }
            let deferred = session.chunks.enqueue(requests);
            if !deferred.is_empty() {
                let response = chunk::encode_chunk_not_ready(&deferred);
                send_app(socket, session, PacketType::ChunkNotReady, &response)?;
            }
        }
        PacketType::NotRequiredInZip => match chunk::decode_not_required_in_zip(packet.payload) {
            Ok(numbers) => session.chunks.cancel(numbers),
            Err(error) => eprintln!("m3: could not decode NotRequiredInZip: {error}"),
        },
        PacketType::PlayerConnect => {
            if session.joined {
                return Ok(());
            }
            let Ok(connect) = PlayerConnect::decode(packet.payload) else {
                eprintln!(
                    "m3: invalid PlayerConnect with {} bytes",
                    packet.payload.len()
                );
                return Ok(());
            };
            if session
                .restored_position
                .is_some_and(|(slot, _)| slot != connect.player_index)
            {
                return Ok(());
            }
            if validate_join_checksum(socket, session, game)? {
                complete_player_connect(socket, session, game, connect)?;
            }
        }
        PacketType::ConnectCoop => match ConnectCoop::decode(packet.payload) {
            Ok(connect) => handle_connect_coop(socket, session, game, connect)?,
            Err(error) => eprintln!("m3: invalid ConnectCoop: {error}"),
        },
        PacketType::ConnectedCoop => {}
        PacketType::LoginQueueDone => {
            game.login_queue_done(session.online_id);
            let load_ms = packet
                .payload
                .get(..8)
                .map(|bytes| i64::from_be_bytes(bytes.try_into().expect("8 bytes")));
            eprintln!(
                "m3: {} finished loading after {:?} ms; releasing the loading screen",
                session.username, load_ms
            );
            send_app(
                socket,
                session,
                PacketType::LoginQueueDone,
                &join::encode_login_queue_done(),
            )?;
            // The last step of the world load: report what the transport
            // had to repair along the way.
            eprintln!(
                "raknet: {} {:?}, {} in flight, {} queued",
                peer,
                session.connection.stats(),
                session.connection.in_flight(),
                session.connection.queued()
            );
        }
        PacketType::VehiclePhysicsReliable | PacketType::VehiclePhysicsUnreliable if session.joined => {
            if packet.kind == PacketType::VehiclePhysicsReliable
                || session.vehicle_pacing.as_mut().is_none_or(|b| b.take(packet.payload, Instant::now()))
            {
                game.queue_physics(session.online_id, packet.kind, packet.payload);
            }
        }
        PacketType::VehicleRequest
        | PacketType::VehicleCollide
        | PacketType::VehiclePassengerPosition
        | PacketType::VehiclePassengerRequest
        | PacketType::VehicleEnter
        | PacketType::VehicleExit
        | PacketType::VehicleSwitchSeat
            if session.joined =>
        {
            game.on_vehicle_packet(
                session.online_id,
                packet.kind,
                packet.payload,
                server_nanos() / 1_000_000,
            );
        }
        PacketType::Statistics if session.joined && packet.payload.is_empty()
            && game.can_get_statistics(session.online_id) => {
            session.stats.enabled = !session.stats.enabled;
        }
        PacketType::ClientCommand if session.joined => {
            if let Some(interval) = session
                .server_map_view
                .as_ref()
                .and_then(|view| movement_pacing::requested_interval(view.slot, packet.payload))
            {
                if session.movement_pacing.is_none() {
                    send_app(
                        socket,
                        session,
                        PacketType::ClientCommand,
                        &interval.acknowledgment(),
                    )?;
                    session.movement_pacing = Some(movement_pacing::SnapshotBudget::new(
                        interval,
                        Instant::now(),
                    ));
                    game.offer_swing_previews(session.online_id);
                    eprintln!(
                        "movement pacing: enabled {} ms for {}",
                        interval.millis(),
                        session.username
                    );
                }
            } else if let Some(interval) = session.server_map_view.as_ref()
                .and_then(|view| movement_pacing::vehicle_interval(view.slot, packet.payload))
            {
                if session.vehicle_pacing.is_none() {
                    send_app(socket, session, PacketType::ClientCommand, &interval.vehicle_acknowledgment())?;
                    session.vehicle_pacing = Some(movement_pacing::VehicleBudget::new(interval));
                    eprintln!("vehicle pacing: enabled {} ms for {}", interval.millis(), session.username);
                }
            } else {
                game.on_client_command(session.online_id, packet.payload);
            }
        }
        PacketType::ClimateManagerPacket if session.joined => {
            game.on_climate_command(session.online_id, packet.payload);
        }
        PacketType::FishingData if packet.payload.is_empty() => {
            // The stock client asks during loading, before it has a player.
            // The application-level login gate above already authenticated this peer.
            game.send_fishing_data(game::Target::Peer(peer));
        }
        PacketType::FishingAction | PacketType::StartFishSplash | PacketType::ReceiveModData
            if session.joined =>
        {
            game.on_fishing_packet(session.online_id, packet.kind, packet.payload, session.ping.average());
        }
        PacketType::GlobalObjects if session.joined => {
            game.on_global_objects(session.online_id, packet.payload)
        }
        PacketType::SyncThumpable
        | PacketType::UpdateItemSprite
        | PacketType::AddObjectToMap
        | PacketType::SledgehammerDestroy
        | PacketType::ZombieHitThumpable
            if session.joined =>
        {
            game.on_thumpable_packet(session.online_id, packet.kind, packet.payload);
        }
        PacketType::AnimalUpdateReliable
        | PacketType::AnimalUpdateUnreliable
        | PacketType::SyncZone
        | PacketType::AnimalTracks
        | PacketType::AnimalEvent
        | PacketType::AnimalCommand
            if session.joined =>
        {
            game.on_animal_packet(session.online_id, packet.kind, packet.payload);
        }
        PacketType::VehicleHitZombie
        | PacketType::VehicleHitPlayer
        | PacketType::VehicleHitAnimal
            if session.joined =>
        {
            game.on_vehicle_impact(session.online_id, packet.kind, packet.payload);
        }
        PacketType::StopFire if session.joined => {
            game.on_stop_fire(session.online_id, packet.payload)
        }
        PacketType::PlaySound
        | PacketType::PlayWorldSound
        | PacketType::StopSound
        | PacketType::RangedWeaponSound
        | PacketType::LoopedRangedWeaponSound
        | PacketType::WorldSoundPacket
        | PacketType::SyncPlayerAlarmClock
        | PacketType::SyncWorldAlarmClock
            if session.joined =>
        {
            game.on_sound_packet(session.online_id, packet.kind, packet.payload);
        }
        PacketType::TimeSync => {
            let Ok(request) = join::TimeSync::decode(packet.payload) else {
                // TimeSyncPacket.parse reads two longs unconditionally. Only
                // report confirmed stock parse errors, not unsupported variants.
                game.packet_failure(session.online_id, "PacketException", "TimeSync: exception occurred");
                return Ok(());
            };
            let reply = join::TimeSync {
                client_time: request.client_time,
                server_time: server_nanos(),
            };
            send_app(socket, session, PacketType::TimeSync, &reply.encode())?;
        }
        PacketType::ItemTransaction if session.joined => {
            game.on_item_transaction(peer, session.online_id, packet.payload);
        }
        PacketType::VariableSync if session.joined => {
            game.on_variable_sync(session.online_id, packet.payload);
        }
        PacketType::HiddenAuthors if session.joined => {
            game.on_hidden_authors(session.online_id, packet.payload);
        }
        PacketType::PopmanDebugCommand if session.joined => {
            game.on_population_command(session.online_id, packet.payload);
        }
        PacketType::DebugStory if session.joined => {
            if let Err(error) = game.on_debug_story(session.online_id, packet.payload) {
                eprintln!("debug story: {error}");
            }
        }
        PacketType::ServerLOS if session.joined => {
            if let Some(line) = game.server_los_report(session.online_id, packet.payload) {
                println!("{line}");
            }
        }
        PacketType::ServerDebugInfo if session.joined => {
            game.on_population_debug(session.online_id, packet.payload);
        }
        PacketType::ForageItemFound if session.joined => {
            game.on_forage_item_found(session.online_id, packet.payload);
        }
        PacketType::ForageRequestZone if session.joined => {
            game.on_forage_request(session.online_id, packet.payload);
        }
        PacketType::SyncCompost if session.joined => {
            game.on_sync_compost(session.online_id, packet.payload);
        }
        PacketType::ForageSpot if session.joined => {
            game.on_forage_spot(session.online_id, packet.payload);
        }
        PacketType::ConstructedZone if session.joined => {
            game.on_constructed_zone(session.online_id, packet.payload);
        }
        PacketType::RequestItemsForContainer if session.joined => {
            game.on_request_items(peer, session.online_id, packet.payload);
        }
        PacketType::ReceiveContainerModData if session.joined => {
            game.on_container_label(session.online_id, packet.payload);
        }
        PacketType::ObjectModData if session.joined => {
            game.on_player_object_data(session.online_id, packet.payload);
        }
        PacketType::SyncPerks | PacketType::SyncEquippedRadioFreq => {
            // Reliable hints can precede ordered PlayerConnect in the same datagram.
            // Stock has no player to relay for that slot until entry completes.
            if session.joined {
                game.on_peer_metadata(packet.kind, session.online_id, packet.payload);
            }
        }
        PacketType::PlayerUpdateReliable | PacketType::PlayerUpdateUnreliable if session.joined => {
            game.on_player_motion(packet.kind, session.online_id, packet.payload);
        }
        PacketType::ReadAnnotedMap if session.joined => {
            game.on_read_annotated_map(packet.payload)?;
        }
        PacketType::WakeUpPlayer if session.joined => {
            game.on_wake_up_player(session.online_id, packet.payload);
        }
        PacketType::State if session.joined => {
            game.on_player_state(session.online_id, packet.payload);
        }
        PacketType::PlayerDropHeldItems if session.joined => {
            game.on_drop_held_items(session.online_id, packet.payload);
        }
        PacketType::PlayerDataRequest if session.joined => {
            game.on_player_data_request(session.online_id, packet.payload);
        }
        PacketType::Thump | PacketType::ZombieStagger | PacketType::ZombieFall if session.joined => {
            game.on_zombie_reaction(packet.kind, session.online_id, packet.payload);
        }
        PacketType::ZombieSimulationReliable
        | PacketType::ZombieSimulationUnreliable
        | PacketType::ZombieRequest
        | PacketType::ZombieList
        | PacketType::ZombieSynchronizationReliable
        | PacketType::ZombieSynchronizationUnreliable
        | PacketType::ZombieDeleteOnClient
        | PacketType::ZombieControl => {
            game.on_zombie_packet(packet.kind, session.online_id, packet.payload);
        }
        PacketType::GameEntity if session.joined => {
            game.on_craft_bench_claim(session.online_id, &session.username, packet.payload);
            game.on_drying_request(session.online_id, packet.payload);
        }
        PacketType::SyncRadioData if session.joined => {
            game.sync_voice_routes(session.online_id, packet.payload);
        }
        PacketType::PlayerListensChannel if session.joined => {
            game.listen_channel(packet.payload);
        }
        PacketType::WaveSignal if session.joined => {
            game.on_wave_signal(session.online_id, packet.payload);
        }
        PacketType::RadioDeviceDataState if session.joined => {
            game.on_television_state(session.online_id, packet.payload);
        }
        PacketType::SyncExtendedPlacement if session.joined => {
            game.on_extended_placement(session.online_id, packet.payload);
        }
        PacketType::SyncCustomLightSettings if session.joined => {
            game.on_lamp_bulb_loss(session.online_id, packet.payload);
        }
        PacketType::SyncIsoObject if session.joined => {
            game.on_sync_iso_object(
                peer,
                session.joined.then_some(session.online_id),
                packet.payload,
            );
        }
        PacketType::SmashWindow if session.joined => {
            game.on_smash_window(session.online_id, packet.payload);
        }
        PacketType::IsoRegionClientRequestFullUpdate
            if session.bootstrap_sent && packet.payload.is_empty() =>
        {
            for body in game.region_baseline(
                session.online_id,
                session.spawn_position(),
                session.chunk_grid_width,
            ) {
                send_app(socket, session, PacketType::IsoRegionServerPacket, &body)?;
            }
        }
        PacketType::ChunkObjectStateRequest => {
            game.on_chunk_object_state_request(peer, packet.payload);
        }
        PacketType::RequestRoles | PacketType::RolesEdit | PacketType::Cheats
            if session.joined =>
        {
            game.on_role_packet(session.online_id, packet.kind, packet.payload);
        }
        PacketType::ChatMessageFromPlayer | PacketType::PlayerStartPMChat if session.joined => {
            game.on_chat(session.online_id, packet.kind, packet.payload);
        }
        PacketType::SandboxOptions if session.joined => {
            game.on_sandbox_options(session.online_id, packet.payload);
        }
        PacketType::WorldMap if session.joined => {
            game.on_map_symbol(session.online_id, packet.payload);
        }
        PacketType::WorldMapPlayerPosition if session.joined => {
            game.on_map_request(session.online_id, packet.payload);
        }
        PacketType::PlayerInventory
        | PacketType::InventoryRequestItem
        | PacketType::InventoryRemoveItem
        | PacketType::InventoryUpdateItem
        | PacketType::DebugRemoveItem
        | PacketType::RemoveInventoryItemFromContainer if session.joined => {
            game.staff_inventory(session.online_id, packet.kind, packet.payload);
        }
        // Stock asks once during loading and again after joining.
        // The login and queue checks above apply before a player exists.
        PacketType::ScoreboardUpdate => {
            game.on_admin_packet(session.online_id, packet.kind, packet.payload);
        }
        PacketType::PVPEvents
        | PacketType::ChangePlayerStats
        | PacketType::PlayerXp
        | PacketType::SyncPlayerStats
        | PacketType::RequestNetworkUsers
        | PacketType::NetworkUserAction
        | PacketType::BanUnbanUserAction
        | PacketType::TeleportUserAction
        | PacketType::TeleportToHimUserAction
        | PacketType::RequestUserLog
        | PacketType::AddUserlog
        | PacketType::RemoveUserlog
        | PacketType::AddWarningPoint
        | PacketType::AddTicket
        | PacketType::ViewedTicket
        | PacketType::ViewTickets
        | PacketType::RemoveTicket
        | PacketType::ViewBannedIPs
        | PacketType::ViewBannedSteamIDs
            if session.joined =>
        {
            game.on_admin_packet(session.online_id, packet.kind, packet.payload);
        }
        PacketType::SyncNonPvpZone
        | PacketType::FactionInvite
        | PacketType::FactionAccept
        | PacketType::FactionRemoveMember
        | PacketType::FactionChangeOwner
        | PacketType::FactionChangeTag
        | PacketType::FactionChangeTitle
        | PacketType::FactionDisband
        | PacketType::FactionCreate
        | PacketType::FactionStats
        | PacketType::WarStateSync
        | PacketType::SafehouseInvite
        | PacketType::SafehouseAccept
        | PacketType::SafehouseChangeMember
        | PacketType::SafehouseChangeOwner
        | PacketType::SafehouseChangeRespawn
        | PacketType::SafehouseChangeTitle
        | PacketType::SafehouseRelease
        | PacketType::SafehouseClaim
        | PacketType::SafezoneClaim
            if session.joined =>
        {
            game.on_group_packet(session.online_id, packet.kind, packet.payload);
        }
        other => diagnostics::network_warning(format_args!("m2: no handler for {other:?}")),
    }
    Ok(())
}

fn handle_connect_coop(
    socket: &UdpSocket,
    session: &mut Session,
    game: &mut game::Game,
    connect: ConnectCoop,
) -> io::Result<()> {
    if matches!(&connect, ConnectCoop::Enter(_)) && !validate_join_checksum(socket, session, game)? {
        return Ok(());
    }
    let owner = session.online_id;
    let slot = match &connect {
        ConnectCoop::Reserve { slot, .. } => *slot,
        ConnectCoop::Enter(c) => c.player_index,
    };
    if session.joined && game.secondary_slot(owner, slot) {
        let denial = match connect {
            ConnectCoop::Reserve { username, position, .. } => {
                game.reserve_local(owner, slot, username, position, session.chunk_grid_width).err()
            }
            ConnectCoop::Enter(c) => match game.enter_local(owner, slot, c.chunk_grid_width) {
                Err(reason) => Some(reason),
                Ok((id, position, name)) => {
                    let mut player = join::ConnectedPlayer::new(slot, id, position, &name);
                    player.clock = game.network_clock();
                    game.effective_role(id).apply(&mut player);
                    game.apply_player_identity(id, &mut player);
                    player.safety = game.restore_join_safety(id);
                    send_app(socket, session, PacketType::ConnectedPlayer, &player.encode())?;
                    return send_app(socket, session, PacketType::PlayerRole, &game.player_role_body(id));
                }
            },
        };
        if denial.is_some() {
            game.cancel_pending_local(owner, slot);
        }
        return send_app(socket, session, PacketType::ConnectedCoop,
            &encode_connected_coop(slot, denial.as_deref()));
    }
    match connect {
        ConnectCoop::Reserve {
            slot,
            username,
            position,
        } => {
            let (x, y, _) = session.spawn_position();
            let denial = match session.respawn.as_mut().filter(|entry| entry.slot == slot) {
                None => Some("No replacement character for this slot"),
                Some(_) if username != session.username => Some("Wrong account for this slot"),
                Some(_) if position != (x, y) => Some("Incorrect replacement spawn position"),
                Some(entry) => {
                    entry.reserved = true;
                    game.reserve_population_view(
                        session.online_id,
                        position,
                        session.chunk_grid_width,
                    );
                    None
                }
            };
            send_app(
                socket,
                session,
                PacketType::ConnectedCoop,
                &encode_connected_coop(slot, denial),
            )?;
        }
        ConnectCoop::Enter(connect) => {
            if !session
                .respawn
                .as_ref()
                .is_some_and(|entry| entry.slot == connect.player_index && entry.reserved)
            {
                eprintln!("m3: ConnectCoop enter without a reserved slot");
                return Ok(());
            }
            game.finish_respawn(session.online_id);
            complete_player_connect(socket, session, game, connect)?;
            session.respawn = None;
        }
    }
    Ok(())
}

// Both primary and coop entry use GameServer.receivePlayerConnect in 42.23.
fn validate_join_checksum(
    socket: &UdpSocket,
    session: &mut Session,
    game: &mut game::Game,
) -> io::Result<bool> {
    if !session.checksum.validated && !game.bypass_checksum(session.online_id) {
        session.state = SessionState::Closing;
        game.session_gone(session.online_id);
        let mut body = Vec::new();
        nec_proto::services::put_utf(&mut body, "AccessDenied");
        nec_proto::services::put_utf(&mut body, "invalid-checksum");
        session.joined = false;
        send_app(socket, session, PacketType::Kicked, &body)?;
        return Ok(false);
    }
    Ok(true)
}

fn complete_player_connect(
    socket: &UdpSocket,
    session: &mut Session,
    game: &mut game::Game,
    connect: PlayerConnect,
) -> io::Result<()> {
    session.chunk_grid_width = connect.chunk_grid_width.clamp(12, 20);
    let width = session.server_map_view.as_ref().map_or_else(
        || connect.chunk_grid_width.clamp(1, 32),
        |previous| previous.width,
    );
    session.server_map_view = Some(ServerMapView {
        slot: connect.player_index,
        width,
        corrupt: Default::default(),
        last: None,
    });
    game.set_relevant_range(session.online_id, session.chunk_grid_width);
    game.set_animal_view_width(session.online_id, connect.chunk_grid_width);
    if !game.player_ready(session.online_id, session.spawn_position()) {
        session.joined = false;
        session.state = SessionState::Closing;
        game.session_gone(session.online_id);
        let mut body = Vec::new();
        nec_proto::services::put_utf(&mut body, "UI_Policy_Kick");
        nec_proto::services::put_utf(
            &mut body,
            "Could not save your character. Reconnect to retry.",
        );
        if let Err(error) = send_app(socket, session, PacketType::Kicked, &body) {
            eprintln!(
                "could not send character save failure to {}: {error}",
                session.connection.address
            );
        }
        return Ok(());
    }
    // Returning players skip CreatePlayer. Complete the same transport
    // transition for them before exposing either side of the voice channel.
    session.state = SessionState::Connected;
    session.joined = true;
    session.ping.joined(Instant::now());
    game.mark_services_joined(session.online_id);
    send_join(socket, session, connect.player_index, game)?;
    game.introduce_joined_player(session.online_id);
    game.send_fishing_schools(session.online_id);
    game.send_new_map_crops(session.online_id, session.map_object_cursor);
    game.send_new_campfires(session.online_id, session.map_object_cursor);
    Ok(())
}

/// Everything the server sends when the client enters: the
/// `ConnectedPlayer` reply that gives the player an online id (the gate), then
/// the server map, the clock, the climate and the empty metadata lists.
fn send_join(
    socket: &UdpSocket,
    session: &mut Session,
    player_index: u8,
    game: &mut game::Game,
) -> io::Result<()> {
    let clock = game.network_clock();
    let mut player = join::ConnectedPlayer::new(
        player_index,
        session.online_id,
        session.spawn_position(),
        &session.username,
    );
    player.clock = clock;
    game.effective_role(session.online_id).apply(&mut player);
    game.apply_player_identity(session.online_id, &mut player);
    // Chat first: `ConnectedPlayer` shows the welcome message, which needs it.
    for (kind, body) in game.initial_chat(session.online_id) {
        send_app(socket, session, kind, &body)?;
    }
    player.safety = game.restore_join_safety(session.online_id);
    send_app(
        socket,
        session,
        PacketType::ConnectedPlayer,
        &player.encode(),
    )?;
    send_app(socket, session, PacketType::PlayerRole, &game.player_role_body(session.online_id))?;
    if let Some(roles) = game.editor_role_snapshot(session.online_id) {
        send_app(socket, session, PacketType::Roles, &roles)?;
    }
    let position = session.spawn_position();
    send_session_server_map(
        socket,
        session,
        (position.0.floor() as i32, position.1.floor() as i32),
    )?;
    let sync_clock = join::encode_sync_clock(false, clock.time_of_day, clock.nights_survived);
    send_app(socket, session, PacketType::SyncClock, &sync_clock)?;
    send_app(
        socket,
        session,
        PacketType::ClimateManagerPacket,
        &game.climate_payload(),
    )?;
    send_app(socket, session, PacketType::MetaData, &game.metadata())?;
    for (kind, payload) in game.initial_weather() {
        send_app(socket, session, kind, &payload)?;
    }
    eprintln!(
        "m3: sent the join sequence to {} (onlineId {}, grid width {})",
        session.username, session.online_id, session.chunk_grid_width
    );
    Ok(())
}

fn send_session_server_map(
    socket: &UdpSocket,
    session: &mut Session,
    center: (i32, i32),
) -> io::Result<()> {
    let Some(view) = session.server_map_view.as_mut() else {
        return Ok(());
    };
    let origin = join::server_map_origin(center, view.width);
    let body = join::encode_server_map_cells(
        view.slot, center, view.width,
        |x, y| session.ready_server_cells.contains(&(x, y)),
        view.corrupt.iter().copied(),
    );
    let loaded = &body[10..];
    if view
        .last
        .as_ref()
        .is_some_and(|(sent, flags)| *sent == origin && flags == loaded)
    {
        return Ok(());
    }
    view.last = Some((origin, loaded.to_vec()));
    send_app(socket, session, PacketType::ServerMap, &body)
}

// PlayerDownloadServer sends one NotRequiredInZip result per request.
fn chunk_result(
    socket: &UdpSocket,
    session: &mut Session,
    request: chunk::ChunkRequest,
    corrupt: bool,
) -> io::Result<()> {
    if corrupt {
        if let Some(view) = &mut session.server_map_view {
            view.corrupt.insert((request.wx, request.wy));
        }
    }
    let mut reply = [0u8; 9];
    reply[..4].copy_from_slice(&1i32.to_be_bytes());
    reply[4..8].copy_from_slice(&request.request_number.to_be_bytes());
    reply[8] = if corrupt { 2 } else { 1 }; // Corrupt or SameOnServer
    send_app(socket, session, PacketType::NotRequiredInZip, &reply)
}

/// Answer one chunk request: the chunk blob, deflated as one zlib stream and
/// cut into `SentChunk` slices that all echo the client's `requestNumber`.
fn send_loaded_chunk(
    socket: &UdpSocket,
    session: &mut Session,
    data: &GameData,
    game: &mut game::Game,
    request: chunk::ChunkRequest,
    terrain: &ChunkLookup,
) -> io::Result<()> {
    let (wx, wy) = (request.wx, request.wy);
    if let ChunkLookup::Chunk(chunk) = terrain {
        game.prepare_floor_items(wx, wy)?;
        game.prepare_erosion_cell(wx, wy)?;
        game.prepare_authored_generators(wx, wy, chunk)?;
        // A road scene can change terrain and add loose items and bodies.
        // Generate it before taking the snapshots for the first chunk reply.
        game.vehicle_chunk(session.online_id, wx, wy);
        // A cone or loose item can land in this baseline even if its road
        // origin is one of the client's later requests.
        game.prepare_adjacent_roads(session.chunks.adjacent_requests(wx, wy));
        game.prepare_story_zones(wx, wy)?;
        game.prepare_trash_vermin(wx, wy, chunk)?;
        game.prepare_trashed_apertures(wx, wy, chunk)?;
    }
    // A worker may have read authored terrain before a pickup committed on the
    // game thread. Stream the current layout of any edited chunk.
    let edited;
    let terrain = if data.world.chunk_layout_revision(wx, wy) != 0 {
        edited = data.world.lookup_chunk(wx, wy);
        &edited
    } else {
        terrain
    };
    if let ChunkLookup::Failed(reason) = terrain {
        eprintln!("m3: quarantining unreadable chunk ({wx},{wy}): {reason}");
        return chunk_result(socket, session, request, true);
    }
    if let ChunkLookup::Chunk(chunk) = terrain {
        game.prepare_map_troughs(wx, wy, chunk)?;
        game.prepare_chunk_apertures(wx, wy, chunk)?;
        game.prepare_room_lights(wx, wy, chunk)?;
        game.prepare_table_items(wx, wy, chunk)?;
        game.prepare_house_items(wx, wy, chunk)?;
        game.prepare_room_generators(wx, wy, chunk)?;
    }
    let mut floor = game.inventory.floor_items_in_chunk(wx, wy);
    game.recover_dropped_animals(wx, wy, &mut floor);
    let mut states = game.inventory.store().object_states(wx, wy);
    let corpses = game.inventory.corpses_in_chunk(wx, wy);
    let (mut dynamic, square_data) = match terrain {
        ChunkLookup::Chunk(chunk) => (
            game.dynamic_chunk_objects(wx, wy, chunk),
            game.fishing_net_square_data(wx, wy),
        ),
        _ => (Vec::new(), Vec::new()),
    };
    let hour = if let ChunkLookup::Chunk(chunk) = terrain {
        let hour = game.prepare_loot_hour(wx, wy)?;
        // Container reconciliation and aging resolve the same authored
        // indices repeatedly. Keep this snapshot local to storage only.
        data.world.with_square_reads(|| {
            game.prepare_storage(session.online_id, wx, wy, chunk, &mut dynamic)
        })?;
        hour
    } else { -1 };
    let pasture = match terrain {
        ChunkLookup::Chunk(chunk) => game.pasture_chunk(wx, wy, chunk)?.map(ChunkLookup::Chunk),
        _ => None,
    };
    let terrain = pasture.as_ref().unwrap_or(terrain);
    let projected = match terrain {
        ChunkLookup::Chunk(chunk) => game
            .project_double_door_chunk((wx, wy), chunk, &mut states, &mut dynamic)
            .map(ChunkLookup::Chunk),
        _ => None,
    };
    let terrain = projected.as_ref().unwrap_or(terrain);
    let (blob, source) = data.chunk_blob_with_marks(
        (wx, wy),
        terrain,
        &floor,
        &states,
        &corpses,
        &dynamic,
        &square_data,
        &game.burnt_chunk_squares(wx, wy),
        &game.wall_marks(wx, wy),
        &game.chunk_paints(wx, wy),
    );
    match source {
        ChunkSource::Map => {}
        ChunkSource::MapWithGround => eprintln!(
            "m3: chunk ({},{}): the map has no square at (0,0,0) or (7,7,0); the ground tile was added",
            request.wx, request.wy
        ),
        ChunkSource::Placeholder => {
            session.placeholder_chunks += 1;
            eprintln!(
                "m3: chunk ({},{}): no map covers it; the flat placeholder was served",
                request.wx, request.wy
            );
        }
        ChunkSource::Failed => {
            eprintln!("m3: quarantining unencodable chunk ({wx},{wy})");
            return chunk_result(socket, session, request, true);
        }
    }
    let blob = if matches!(terrain, ChunkLookup::Chunk(_)) {
        let [_, _, growth, epoch] = game.erosion_time();
        // The client initially has a bootstrap calendar. A current stamp
        // protects resolved vegetation without delaying its growth epoch.
        // At later ticks it must still apply pending native spawns.
        let resolved = dynamic.iter().any(|(_, _, obj)| {
            use nec_proto::map_object::ObjectBody;
            matches!(obj, ObjectBody::ResolvedGrass)
                || (growth == 0 && matches!(obj,
                    ObjectBody::GrowingGrass { .. } | ObjectBody::SeasonalTree(_)))
        });
        let stamp = if resolved { growth } else { -1 };
        chunk::with_chunk_erosion(blob, stamp, epoch, nec_game::erosion::soil(wx, wy))
    } else {
        blob
    };
    let blob = if hour < 0 { blob } else { chunk::with_loot_respawn_hour(blob, hour) };
    let blob = chunk::with_touching_generators(blob, &game.generator_chunk_sources(wx, wy));
    let blob = chunk::with_floor_blood(blob, &game.floor_blood_splats(wx, wy));
    let blob = chunk::with_spawned_rooms(blob, &game.spawned_rooms(wx, wy)?);
    if let Some(stream) = game.chunk_cache.encode(blob, request.crc)? {
        for slice in chunk::sent_chunk_slices(request.request_number, stream) {
            send_app(socket, session, PacketType::SentChunk, &slice)?;
        }
    } else {
        chunk_result(socket, session, request, false)?;
    }
    if let Some(view) = &mut session.server_map_view {
        view.corrupt.remove(&(wx, wy));
    }
    session.chunks_served += 1;
    // A chunk's zombies come into being the first time it is served.
    if let ChunkLookup::Chunk(chunk) = terrain {
        session
            .ready_server_cells
            .insert((wx.div_euclid(8), wy.div_euclid(8)));
        if session.joined {
            if let Some(body) = game.streamed_region(session.online_id, wx, wy, chunk) {
                send_app(socket, session, PacketType::IsoRegionServerPacket, &body)?;
            }
        }
        game.animal_chunk(session.online_id, wx, wy);
        game.feeding_trough_chunk(session.online_id, wx, wy, chunk);
        if game.chunk_needs_zombies(wx, wy) {
            game.spawn_chunk_zombies(&game.live_population.clone(), wx, wy, chunk);
        }
        game.note_population_chunk(wx, wy);
    }
    Ok(())
}

fn send_login_bootstrap(
    socket: &UdpSocket,
    session: &mut Session,
    data: &GameData,
    game: &mut game::Game,
) -> io::Result<()> {
    // The client drops a region sent with index 0, so the list is 1-based.
    for (index, region) in data.spawn_regions.iter().enumerate() {
        let packet = SpawnRegion {
            region: index as i32 + 1,
            name: region.name.clone(),
            file: region.file.clone(),
            points: region.points.clone(),
        };
        send_app(socket, session, PacketType::SpawnRegion, &packet.encode())?;
    }
    let sandbox = game.sandbox();
    let (zombie_count, population_multiplier) = game.public_population_options();
    let attachment_chance = sandbox.chance_of_attached_weapon.to_string();
    let clothing_degradation = sandbox.clothing_degradation.to_string();
    let blood_level = sandbox.blood_level.to_string();
    let blood_splat_lifespan_days = sandbox.blood_splat_lifespan_days.to_string();
    let env = sandbox.loot_environment;
    let density = env.density.to_string();
    let maximum_looted = env.maximum.to_string();
    let days_looted = env.days.to_string();
    let rural_looted = env.rural.to_string();
    let rolls_multiplier = sandbox.rolls_multiplier.to_string();
    let loot_rates: Vec<_> = sandbox.loot_rates.wire_options().collect();
    let generator_spawning = sandbox.generator_spawning.to_string();
    let remove_story_loot = sandbox.remove_story_loot.to_string();
    let respawn_hours = sandbox.loot_respawn.interval.to_string();
    let respawn_seen = sandbox.loot_respawn.seen_hours.to_string();
    let removal_hours = sandbox.hours_for_world_item_removal.to_string();
    let respawn_max = sandbox.loot_respawn.max_items.to_string();
    let respawn_build = sandbox.loot_respawn.construction_prevents.to_string();
    let day_length = sandbox.day_length.to_string();
    let minutes_per_page = sandbox.minutes_per_page.to_string();
    let literature_cooldown = sandbox.literature_cooldown.to_string();
    let temperature = sandbox.temperature.to_string();
    let rain = sandbox.rain.to_string();
    let maximum_fire_fuel_hours = sandbox.maximum_fire_fuel_hours.to_string();
    let erosion_speed = sandbox.erosion_speed.to_string();
    let erosion_days = sandbox.erosion_days.to_string();
    let construction_bonus_points = sandbox.construction_bonus_points.to_string();
    let time_since_apocalypse = sandbox.time_since_apocalypse.to_string();
    let water_shut = sandbox.water_shut.to_string();
    let electricity_shut = sandbox.pump.electricity_shut.to_string();
    let generator_range = sandbox.generator.radius.to_string();
    let generator_vertical = sandbox.generator.vertical_range.to_string();
    let generator_exterior = sandbox.generator.allow_exterior.to_string();
    let generator_fuel = sandbox.generator.fuel_consumption.to_string();
    let gas_infinite = sandbox.pump.infinite.to_string();
    let gas_minimum = sandbox.pump.minimum.to_string();
    let gas_maximum = sandbox.pump.maximum.to_string();
    let gas_empty = sandbox.pump.empty_chance.to_string();
    let animal_pregnancy = sandbox.animal_pregnancy_time.to_string();
    let animal_ranch = sandbox.animal_ranch_chance.to_string();
    let animal_egg_hatch = sandbox.animal_egg_hatch.to_string();
    let animal_wool_inc = sandbox.animal_wool_inc.to_string();
    let animal_grass_regrow_time = sandbox.animal_grass_regrow_time.to_string();
    let animal_milk_inc = sandbox.animal_milk_inc.to_string();
    let zombie_speed = sandbox.speed.to_string();
    let sprinter_percentage = sandbox.sprinter_percentage.to_string();
    let active_only = sandbox.active_only.to_string();
    let sight = sandbox.zombie_sight.to_string();
    let hearing = sandbox.zombie_hearing.to_string();
    let transmission = sandbox.transmission.to_string();
    let mortality = sandbox.mortality.to_string();
    let reanimate = sandbox.reanimate.to_string();
    let player_spawn_removal = sandbox.player_spawn_removal.to_string();
    let injury_severity = sandbox.injury_severity.to_string();
    let wound_infection_factor = sandbox.wound_infection_factor.to_string();
    let corpse_health_impact = sandbox.decaying_corpse_health_impact.to_string();
    let zone_story = sandbox.zone_story_chance.to_string();
    let survivor_house = sandbox.survivor_house_chance.to_string();
    let annotated_map = sandbox.annotated_map_chance.to_string();
    let looted = sandbox.maximum_looted.to_string();
    let looted_days = sandbox.days_until_maximum_looted.to_string();
    let looted_rooms = sandbox.maximum_looted_building_rooms.to_string();
    let rat_index = sandbox.maximum_rat_index.to_string();
    let disable_fake_dead = sandbox.disable_fake_dead.to_string();
    let rat_days = sandbox.days_until_maximum_rat_index.to_string();
    let corpse_lifetime = sandbox.hours_for_corpse_removal.to_string();
    let zombie_health_impact = sandbox.zombie_health_impact.to_string();
    let bone_fracture = sandbox.bone_fracture.to_string();
    let easy_climbing = sandbox.easy_climbing.to_string();
    let rot_speed = sandbox.food_rot_speed.to_string();
    let compost_time = sandbox.compost_time.to_string();
    let dismantle_xp_cutoff = sandbox.dismantle_xp_cutoff.to_string();
    let nutrition = sandbox.nutrition.to_string();
    let fridge_factor = sandbox.fridge_factor.to_string();
    let rotten_removal = sandbox.rotten_food_removal_days.to_string();
    let impact_damage = sandbox.car_damage_on_impact.to_string();
    let pedestrian_damage = sandbox.pedestrian_damage.to_string();
    let crash_injuries = sandbox.player_damage_from_crash.to_string();
    let firearm_damage_chance = sandbox.firearm_damage_chance.to_string();
    let firearm_moodle_multiplier = sandbox.firearm_moodle_multiplier.to_string();
    let firearm_weather_multiplier = sandbox.firearm_weather_multiplier.to_string();
    let firearm_headgear_effect = sandbox.firearm_headgear_effect.to_string();
    let house_alarm_frequency = sandbox.house_alarm_frequency.to_string();
    let house_alarm_decay = sandbox.house_alarm_decay.to_string();
    let locked_houses = sandbox.locked_houses.to_string();
    session.map_object_cursor = game.map_object_cursor();
    let role = game.effective_role(session.online_id);
    let default_sandbox = [
        ("Zombies", zombie_count.as_str()),
        (
            "ZombieConfig.PopulationMultiplier",
            population_multiplier.as_str(),
        ),
        (
            "ZombieLore.ChanceOfAttachedWeapon",
            attachment_chance.as_str(),
        ),
        ("ClothingDegradation", clothing_degradation.as_str()),
        ("BloodLevel", blood_level.as_str()),
        ("BloodSplatLifespanDays", blood_splat_lifespan_days.as_str()),
        ("ZombiePopLootEffect", density.as_str()),
        ("MaximumDiminishedLoot", maximum_looted.as_str()),
        ("DaysUntilMaximumDiminishedLoot", days_looted.as_str()),
        ("RuralLooted", rural_looted.as_str()),
        ("RollsMultiplier", rolls_multiplier.as_str()),
        ("GeneratorSpawning", generator_spawning.as_str()),
        ("RemoveStoryLoot", remove_story_loot.as_str()),
        ("HoursForLootRespawn", respawn_hours.as_str()),
        ("SeenHoursPreventLootRespawn", respawn_seen.as_str()),
        ("MaxItemsForLootRespawn", respawn_max.as_str()),
        ("ConstructionPreventsLootRespawn", respawn_build.as_str()),
        ("WorldItemRemovalList", sandbox.world_item_removal_list.as_str()),
        ("HoursForWorldItemRemoval", removal_hours.as_str()),
        ("ItemRemovalListBlacklistToggle", if sandbox.item_removal_list_blacklist_toggle { "true" } else { "false" }),
        ("LootItemRemovalList", sandbox.loot_item_removal_list.as_str()),
        ("DayLength", day_length.as_str()),
        ("MinutesPerPage", minutes_per_page.as_str()),
        ("LiteratureCooldown", literature_cooldown.as_str()),
        ("Temperature", temperature.as_str()),
        ("Rain", rain.as_str()),
        ("MaximumFireFuelHours", maximum_fire_fuel_hours.as_str()),
        ("ZoneStoryChance", zone_story.as_str()),
        ("SurvivorHouseChance", survivor_house.as_str()),
        ("AnnotatedMapChance", annotated_map.as_str()),
        ("MaximumLooted", looted.as_str()),
        ("DaysUntilMaximumLooted", looted_days.as_str()),
        ("MaximumLootedBuildingRooms", looted_rooms.as_str()),
        ("MaximumRatIndex", rat_index.as_str()),
        ("DaysUntilMaximumRatIndex", rat_days.as_str()),
        ("ErosionSpeed", erosion_speed.as_str()),
        ("ErosionDays", erosion_days.as_str()),
        ("ConstructionBonusPoints", construction_bonus_points.as_str()),
        ("TimeSinceApo", time_since_apocalypse.as_str()),
        ("WaterShutModifier", water_shut.as_str()),
        ("ElecShutModifier", electricity_shut.as_str()),
        ("Alarm", house_alarm_frequency.as_str()),
        ("AlarmDecay", house_alarm_decay.as_str()),
        ("LockedHouses", locked_houses.as_str()),
        ("GeneratorTileRange", generator_range.as_str()),
        ("GeneratorVerticalPowerRange", generator_vertical.as_str()),
        ("AllowExteriorGenerator", generator_exterior.as_str()),
        ("GeneratorFuelConsumption", generator_fuel.as_str()),
        ("FuelStationGasInfinite", gas_infinite.as_str()),
        ("FuelStationGasMin", gas_minimum.as_str()),
        ("FuelStationGasMax", gas_maximum.as_str()),
        ("FuelStationGasEmptyChance", gas_empty.as_str()),
        ("AnimalPregnancyTime", animal_pregnancy.as_str()),
        ("AnimalRanchChance", animal_ranch.as_str()),
        ("AnimalEggHatch", animal_egg_hatch.as_str()),
        ("AnimalWoolIncModifier", animal_wool_inc.as_str()),
        ("AnimalGrassRegrowTime", animal_grass_regrow_time.as_str()),
        ("AnimalMilkIncModifier", animal_milk_inc.as_str()),
        ("ZombieLore.Speed", zombie_speed.as_str()),
        ("ZombieLore.SprinterPercentage", sprinter_percentage.as_str()),
        ("ZombieLore.ActiveOnly", active_only.as_str()),
        ("ZombieLore.Sight", sight.as_str()),
        ("ZombieLore.Hearing", hearing.as_str()),
        ("ZombieLore.Transmission", transmission.as_str()),
        ("ZombieLore.Mortality", mortality.as_str()),
        ("ZombieLore.Reanimate", reanimate.as_str()),
        ("ZombieLore.DisableFakeDead", disable_fake_dead.as_str()),
        ("ZombieLore.PlayerSpawnZombieRemoval", player_spawn_removal.as_str()),
        ("InjurySeverity", injury_severity.as_str()),
        ("WoundInfectionFactor", wound_infection_factor.as_str()),
        ("DecayingCorpseHealthImpact", corpse_health_impact.as_str()),
        ("HoursForCorpseRemoval", corpse_lifetime.as_str()),
        ("ZombieHealthImpact", zombie_health_impact.as_str()),
        ("BoneFracture", bone_fracture.as_str()),
        ("EasyClimbing", easy_climbing.as_str()),
        ("FoodRotSpeed", rot_speed.as_str()),
        ("CompostTime", compost_time.as_str()),
        ("LevelForDismantleXPCutoff", dismantle_xp_cutoff.as_str()),
        ("Nutrition", nutrition.as_str()),
        ("FridgeFactor", fridge_factor.as_str()),
        ("DaysForRottenFoodRemoval", rotten_removal.as_str()),
        ("CarDamageOnImpact", impact_damage.as_str()),
        ("PlayerDamageFromCrash", crash_injuries.as_str()),
        ("DamageToPlayerFromHitByACar", pedestrian_damage.as_str()),
        ("FirearmUseDamageChance", firearm_damage_chance.as_str()),
        ("FirearmMoodleMultiplier", firearm_moodle_multiplier.as_str()),
        ("FirearmWeatherMultiplier", firearm_weather_multiplier.as_str()),
        ("FirearmHeadGearEffect", firearm_headgear_effect.as_str()),
    ];
    let population_timing = sandbox.population_timing.wire_options();
    let mut sandbox = std::collections::BTreeMap::from(default_sandbox);
    sandbox.extend(loot_rates.iter().map(|(key, value)| (*key, value.as_str())));
    let vehicles = game.vehicle_sandbox_options();
    sandbox.extend(vehicles.iter().map(|(key, value)| (*key, value.as_str())));
    // Computed values (including legacy population conversion) take precedence.
    // Forward remaining stock settings so a full admin form preserves the file.
    for (name, value) in game.sandbox_file_fields() {
        sandbox.entry(name).or_insert(value);
    }
    if let Some(saved) = game.sandbox_wire() {
        sandbox.extend(
            saved.into_iter().filter(|(name, _)| {
                !matches!(*name, "Zombies" | "ZombieConfig.PopulationMultiplier")
            }),
        );
    }
    sandbox.extend(population_timing.iter().map(|(key, value)| (*key, value.as_str())));
    let sandbox: Vec<_> = sandbox.into_iter().collect();
    let wild_food = game.inventory.catalog().wild_food();
    let details = nec_proto::connection::ConnectionDetailsBody {
        reset_id: game.reset_id(),
        max_players: game.max_players(),
        game_map: data.game_map.clone(),
        start: FALLBACK_LOCATION,
        poisonous_berry: wild_food.map_or("", |food| food.berry).to_owned(),
        poisonous_mushroom: wild_food.map_or("", |food| food.mushroom).to_owned(),
        world_dictionary: data.world_dictionary.clone(),
        role_name: role.name.clone(),
        role_description: role.description.clone(),
    }
    .encode_with_season_and_preset(
        &game.client_options(),
        &sandbox,
        role.wire(&role.ordinals()),
        &game.global_objects_initial(),
        &game.client_mods,
        game.erosion_season(),
        game.erosion_time(),
        game.network_clock(),
        game.sandbox_preset(),
    );
    send_request_data(socket, session, RequestId::ConnectionDetails, &details)?;
    game.trough_baseline_sent(session.online_id);
    session.state = SessionState::AwaitingConnectionDetails;
    Ok(())
}

fn world_data_body(id: RequestId, owner: i16, game: &mut game::Game) -> Option<Vec<u8>> {
    match id {
        RequestId::ZombieOutfitDescriptors => {
            Some(world_data::persistent_outfits_from(&game.outfit_seeds.0))
        }
        RequestId::PlayerZombieDescriptors => Some(game.player_zombie_descriptors()),
        RequestId::RadioData => Some(game.radio.index()),
        RequestId::PlayerVisited => game.player_visited(owner).unwrap_or_else(|error| {
            eprintln!("world map: cannot load exploration for connection {owner}: {error}");
            None
        }),
        RequestId::WorldMap => Some(game.map_symbol_snapshot()),
        // `ConnectionDetails` is never requested by the client.
        _ => None,
    }
}

/// Send `body` as a `FullData` packet, or as `PartData` chunks when it is
/// longer than [`RequestData::PART_SIZE`].
fn send_request_data(
    socket: &UdpSocket,
    session: &mut Session,
    id: RequestId,
    body: &[u8],
) -> io::Result<()> {
    for payload in RequestData::encode_all(id, body, RequestData::PART_SIZE) {
        send_app(socket, session, PacketType::RequestData, &payload)?;
    }
    Ok(())
}

fn send_app(
    socket: &UdpSocket,
    session: &mut Session,
    kind: PacketType,
    payload: &[u8],
) -> io::Result<()> {
    let message = AppPacket::message(kind, payload);
    diagnostics::packet(kind, true, session.online_id, message.len());
    session.stats.sent(message.len());
    use nec_proto::Reliability;
    let (priority, reliability, channel) = match kind {
        // SGlobalObjectNetwork.sendPacket uses endPacketImmediate instead of the catalog.
        PacketType::GlobalObjects => (0, Reliability::ReliableOrdered, 0),
        // Apply the helmet animation before the revised worn list.
        PacketType::ZombieHelmetFalling => (kind.send_priority(), Reliability::ReliableOrdered, 0),
        // PlayerEffects reads the intoxication installed by PlayerStats.
        PacketType::PlayerEffects => (
            kind.send_priority(), kind.reliability(), PacketType::PlayerStats.ordering_channel(),
        ),
        _ => (kind.send_priority(), kind.reliability(), kind.ordering_channel()),
    };
    let connection = &mut session.connection;
    match reliability {
        Reliability::Unreliable => connection.send_unreliable_with_priority(socket, &message, priority),
        Reliability::ReliableOrdered => connection.send_ordered_with_priority(socket, channel, &message, priority),
        Reliability::UnreliableSequenced => connection.send_sequenced_with_priority(socket, channel, &message, priority),
        Reliability::Reliable => connection.send_reliable_with_priority(socket, &message, priority),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::default_survivor_desc;

    #[test]
    fn dense_crop_registration_packs_messages_and_preserves_every_position() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut sessions = HashMap::new();
        let mut clients = Vec::new();
        for id in 0..9 {
            let client = UdpSocket::bind("127.0.0.1:0").unwrap();
            client.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let addr = client.local_addr().unwrap();
            let mut session = Session::new(Connection::new(addr, 0, 1492), id);
            session.joined = id != 8;
            sessions.insert(addr, session);
            clients.push(client);
        }
        let mut expected = Vec::new();
        for n in 0..142 {
            let payload = nec_proto::table::object_message(3, "farming", (7054, 8000+n, 0), &Vec::new());
            expected.push(AppPacket::message(PacketType::GlobalObjects, &payload));
            game.outbox.push(game::Outgoing {
                target: game::Target::Near,
                kind: PacketType::GlobalObjects,
                payload,
                ordered_with_profile: false,
            });
        }
        flush(&server, &mut sessions, &mut game, None).unwrap();
        for (i, client) in clients.iter().enumerate() {
            let conn = &sessions[&client.local_addr().unwrap()].connection;
            let sent = conn.stats().datagrams_sent;
            assert_eq!(conn.queued(), 0);
            if i == 8 {
                assert_eq!(sent, 0);
                continue;
            }
            assert!((2..=6).contains(&sent), "{sent}");
            let mut packets = Vec::new();
            for _ in 0..sent {
                let mut buf = [0; 1500];
                let size = client.recv(&mut buf).unwrap();
                assert!(size + 48 <= 1492);
                for frame in nec_raknet::decode_connected_packets(&buf[..size]).unwrap() {
                    assert!(frame.reliable);
                    assert_eq!(frame.ordering_channel, Some(0));
                    assert_eq!(frame.ordering_index, Some(packets.len() as u32));
                    packets.push(frame.payload);
                }
            }
            assert_eq!(packets, expected);
        }
    }

    #[test]
    fn dense_reliable_moves_reach_every_recipient_in_one_pass() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut sessions = HashMap::new();
        let mut clients = Vec::new();
        for id in 0..8 {
            let client = UdpSocket::bind("127.0.0.1:0").unwrap();
            client.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let addr = client.local_addr().unwrap();
            let mut session = Session::new(Connection::new(addr, 0, 1492), id);
            session.joined = true;
            sessions.insert(addr, session);
            clients.push(client);
        }
        for n in 0..4 {
            for id in 0..8 {
                game.outbox.push(game::Outgoing {
                    target: game::Target::Player(id),
                    kind: PacketType::PlayerUpdateReliable,
                    payload: vec![n, id as u8],
                    ordered_with_profile: false,
                });
            }
        }
        flush(&server, &mut sessions, &mut game, None).unwrap();
        for (id, client) in clients.iter().enumerate() {
            let mut buf = [0; 1500];
            let size = client.recv(&mut buf).unwrap();
            let frames = nec_raknet::decode_connected_packets(&buf[..size]).unwrap();
            assert_eq!(frames.len(), 4);
            for (n, frame) in frames.iter().enumerate() {
                assert_eq!(frame.payload, AppPacket::message(PacketType::PlayerUpdateReliable, &[n as u8, id as u8]));
                assert_eq!(frame.ordering_channel, Some(5));
            }
        }
    }

    #[test]
    fn indexed_player_routes_keep_duplicate_and_closing_semantics() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut sessions = HashMap::new();
        let mut clients = Vec::new();
        for (id, joined) in [(0, true), (4, true), (4, true), (8, false), (12, true)] {
            let client = UdpSocket::bind("127.0.0.1:0").unwrap();
            let addr = client.local_addr().unwrap();
            let mut session = Session::new(Connection::new(addr, 0, 1492), id);
            session.joined = joined;
            sessions.insert(addr, session);
            clients.push(addr);
        }
        let index = player_routes(&sessions);
        assert_eq!(index[&0], Some(clients[0]));
        assert_eq!(index[&4], None);
        assert!(!index.contains_key(&8));
        for id in [0, 4, 8, 12, 12, 16, 0, 4] {
            game.outbox.push(game::Outgoing {
                target: game::Target::Player(id),
                kind: if id == 12 { PacketType::Kicked } else { PacketType::PlayerUpdateReliable },
                payload: vec![0; 34],
                ordered_with_profile: false,
            });
        }
        flush(&server, &mut sessions, &mut game, None).unwrap();
        let counts: Vec<_> = clients.iter().map(|addr| sessions[addr].connection.in_flight()).collect();
        assert_eq!(counts, [2, 2, 2, 0, 1]);
        assert!(!sessions[&clients[4]].joined);
    }

    #[test]
    fn control_batches_keep_the_original_deadline() {
        let base = Instant::now();
        assert_eq!(control_wait(None, base), None);
        for interval in [TICK, CHUNK_POLL] {
            let at = base + interval;
            for step in 0..10 {
                let elapsed = interval / 10 * step;
                assert_eq!(control_wait(Some(at), base + elapsed), Some(interval - elapsed));
            }
            assert_eq!(control_wait(Some(at), at), None);
            assert_eq!(control_wait(Some(at), at + TICK), None);
        }
    }

    #[test]
    fn stock_mod_ids_strip_ini_separators_and_keep_order() {
        let options = "Mods=old\nMods=\\First; ; \\Second;Third";
        assert_eq!(client_mod_ids(options), ["First", "Second", "Third"]);
    }

    #[test]
    fn shutdown_drains_reliable_quit_until_acknowledged() {
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        drop(ingress::Ingress::start(&socket).unwrap());
        // The kernel can round SO_RCVTIMEO to its timer granularity.
        // Measure how this socket represents TICK before clearing it.
        socket.set_read_timeout(Some(TICK)).unwrap();
        let expected_timeout = socket.read_timeout().unwrap().unwrap();
        // Model the Windows socket left behind after the reader exits.
        socket.set_read_timeout(None).unwrap();
        assert_eq!(socket.read_timeout().unwrap(), None);
        let peer = client.local_addr().unwrap();
        let mut session = Session::new(Connection::new(peer, 1, 1492), 4);
        send_app(&socket, &mut session, PacketType::ServerQuit, &[]).unwrap();
        let mut sessions = HashMap::from([(peer, session)]);
        let mut buf = [0; 1500];
        let (n, server) = client.recv_from(&mut buf).unwrap();
        let frame = &nec_raknet::decode_connected_packets(&buf[..n]).unwrap()[0];
        assert!(frame.reliable);
        assert_eq!(frame.payload, [0x86, 0, 108]);
        let sequence = u32::from_le_bytes([buf[1], buf[2], buf[3], 0]);
        client.send_to(&build_acknowledge(sequence), server).unwrap();
        drain_shutdown(&socket, &mut sessions, &mut buf).unwrap();
        assert_eq!(socket.read_timeout().unwrap(), Some(expected_timeout));
        assert!(sessions.is_empty());
    }

    #[test]
    fn packet_exception_policy_distinguishes_stock_ids_and_parse_errors() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = receiver.local_addr().unwrap();
        let data = empty_game_data();
        for rejected in [
            vec![nec_proto::MARKER, 1, 50], // 306 is the first unknown 42.23 ID
            vec![255],
            AppPacket::message(PacketType::TimeSync, &[0; 15]),
            AppPacket::message(PacketType::ChangeSafety, &[0; 11]),
            AppPacket::message(PacketType::RequestZipList, &[0, 0, 0, 1]),
            AppPacket::message(PacketType::RequestMedicalCheck, &[0; 3]),
            AppPacket::message(PacketType::VehicleRequest, &[0, 1, 0, 0]),
            AppPacket::message(PacketType::VehiclePassengerPosition, &[0, 0, 0, 0, 0, 0, 0, 1]),
            AppPacket::message(PacketType::ChunkObjectStateRequest, &[0, 0, 0, 3, 0, 0, 0, 0]),
        ] {
            let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
            game.setup_m7_options("AntiCheatPacketException=2", None, None).unwrap();
            let mut session = Session::new(Connection::new(peer, 1, 1492), 4);
            let login = login_payload("porter");
            session.username = game.login_account(4, peer.ip(), &Login::decode(&login).unwrap()).unwrap();
            session.bootstrap_sent = true;
            session.state = SessionState::Connected;
            let mut feed = |game: &mut game::Game, bytes| {
                handle_connected(&socket, peer, &mut session, &data, game, bytes).unwrap();
            };
            feed(&mut game, rejected.clone());
            assert!(game.has_login(4));
            game.mark_services_joined(4);
            for accepted in [
                vec![nec_proto::MARKER, 1, 38], // RadioServerData
                vec![nec_proto::MARKER, 1, 46], // SyncEntityResource
                vec![nec_proto::MARKER, 1, 47], // ExtraInfo
                vec![nec_proto::MARKER, 1, 48], // PlayerRole
                vec![nec_proto::MARKER, 1], // no complete ID
                vec![46],
                AppPacket::message(PacketType::TimeSync, &[0; 16]),
            ] {
                feed(&mut game, accepted);
                assert!(game.has_login(4));
            }
            feed(&mut game, rejected);
            assert!(!game.has_login(4));
            let mut kicks = game.outbox.iter().filter(|msg| msg.kind == PacketType::Kicked);
            let kick = kicks.next().unwrap();
            assert_eq!(kick.target, game::Target::Player(4));
            let mut body = nec_proto::Reader::new(&kick.payload);
            assert_eq!(body.utf().unwrap(), "UI_Policy_Kick");
            assert_eq!(body.utf().unwrap(), "UI_ValidationFailed");
            assert!(kicks.next().is_none());
        }
    }

    #[test]
    fn packet_permission_precedes_dispatch_for_known_and_unimplemented_ids() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = receiver.local_addr().unwrap();
        let data = empty_game_data();
        for message in [
            AppPacket::message(PacketType::Statistics, &[]),
            AppPacket::message(PacketType::RequestRoles, &[]),
            vec![nec_proto::MARKER, 0, 224], // InventoryRequestItem
        ] {
            let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
            let mut session = Session::new(Connection::new(peer, 1, 1492), 4);
            let login = login_payload("porter");
            session.username = game.login_account(4, peer.ip(), &Login::decode(&login).unwrap()).unwrap();
            session.bootstrap_sent = true;
            session.state = SessionState::Connected;
            handle_connected(&socket, peer, &mut session, &data, &mut game, message.clone()).unwrap();
            assert!(game.has_login(4));
            session.joined = true;
            game.mark_services_joined(4);
            // These server-only packets cannot create remote corpses or
            // trigger the former EditItem permission check for SyncItemDelete.
            let before = game.outbox.len();
            let corpse = [0, 2, 0, 0, 1, 0, 0, 0, 10, 0, 0, 0, 20, 0, 9, 9, 9];
            for ignored in [
                AppPacket::message(PacketType::AddCorpseToMap, &corpse),
                vec![nec_proto::MARKER, 0, 128],
            ] {
                handle_connected(&socket, peer, &mut session, &data, &mut game, ignored).unwrap();
                assert!(game.has_login(4));
                assert_eq!(game.outbox.len(), before);
            }
            handle_connected(&socket, peer, &mut session, &data, &mut game, message).unwrap();
            assert!(!game.has_login(4));
            assert!(!session.stats.enabled);
            assert_eq!(game.outbox.iter().filter(|msg| msg.kind == PacketType::Kicked
                && msg.target == game::Target::Player(4)).count(), 1);
            assert!(!game.outbox.iter().any(|msg| msg.kind == PacketType::RolesEdit));
        }
    }

    #[test]
    fn statistics_require_current_permission_and_an_empty_toggle() {
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = client.local_addr().unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut session = Session::new(Connection::new(peer, 1, 1492), 4);
        let login = login_payload("porter");
        session.username = game.login_account(4, peer.ip(), &Login::decode(&login).unwrap()).unwrap();
        session.joined = true;
        session.bootstrap_sent = true;
        session.state = SessionState::Connected;
        game.mark_services_joined(4);
        let toggle = |session: &mut Session, game: &mut game::Game, body: &[u8]| {
            handle_connected(&socket, peer, session, &data, game,
                AppPacket::message(PacketType::Statistics, body)).unwrap();
        };
        // Log-only mode lets the same session exercise a later role grant.
        game.setup_m7_options("AntiCheatPermission=3", None, None).unwrap();
        toggle(&mut session, &mut game, &[]);
        assert!(game.has_login(4));
        assert!(!session.stats.enabled);
        game.console_command("setrole porter admin");
        toggle(&mut session, &mut game, &[1]);
        assert!(!session.stats.enabled);
        toggle(&mut session, &mut game, &[]);
        assert!(session.stats.enabled);
        let mut sessions = HashMap::from([(peer, session)]);
        let start = Instant::now();
        let mut publisher = statistics::Publisher::default();
        let mut tick = |sessions: &mut HashMap<_, Session>, game: &mut game::Game, ms| {
            let time = start + Duration::from_millis(ms);
            publisher.update(&socket, sessions, game, time, time).unwrap();
            sessions[&peer].connection.stats().unreliable_sent
        };
        assert_eq!(tick(&mut sessions, &mut game, 0), 1);
        let mut buffer = [0; 1500];
        let n = client.recv(&mut buffer).unwrap();
        assert!(n < 1200);
        let frames = nec_raknet::decode_connected_packets(&buffer[..n]).unwrap();
        let packet = AppPacket::decode(&frames[0].payload).unwrap();
        assert_eq!(packet.kind, PacketType::Statistics);
        let mut reader = nec_proto::Reader::new(packet.payload);
        for key in ["received-packets", "fps", "players"] {
            let mut found = false;
            for _ in 0..reader.i32().unwrap() {
                assert_eq!(reader.u8().unwrap(), 0);
                let name = reader.utf().unwrap();
                assert_eq!(reader.u8().unwrap(), 1);
                let value = reader.f64().unwrap();
                if name == key {
                    found = true;
                    if key == "players" { assert_eq!(value, 1.0); }
                }
            }
            assert!(found, "missing {key}");
        }
        reader.finish().unwrap();
        assert_eq!(game.console_command("stats game players"), "1.0");
        assert!(game.console_command("stats game all").contains("\nplayers: 1.0"));
        assert_eq!(game.console_command("stats game missing"), "");
        assert!(game.console_command("stats missing list").starts_with("Get server statistics"));
        game.player_jumps = 2;
        assert_eq!(tick(&mut sessions, &mut game, 999), 1);
        assert_eq!(game.console_command("stats game players-teleports"), "0.0");
        assert_eq!(tick(&mut sessions, &mut game, 1000), 2);
        assert_eq!(game.console_command("stats game players-teleports"), "2.0");
        game.console_command("setrole porter user");
        assert!(!game.can_get_statistics(4));
        assert_eq!(tick(&mut sessions, &mut game, 2000), 2);
        assert_eq!(game.console_command("stats game players-teleports"), "0.0");
        game.console_command("setrole porter admin");
        toggle(sessions.get_mut(&peer).unwrap(), &mut game, &[]);
        assert!(!sessions[&peer].stats.enabled);
        assert_eq!(tick(&mut sessions, &mut game, 3000), 2);
    }

    #[test]
    fn earlier_client_gets_version_denial_before_bootstrap() {
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = client.local_addr().unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut session = Session::new(Connection::new(peer, 1, 1492), 4);
        session.state = SessionState::AwaitingLogin;
        let mut payload = Vec::new();
        for field in ["joiner", game::FIXTURE_VERIFIER, " 42.22.2\t"] {
            nec_proto::services::put_utf(&mut payload, field);
        }
        payload.extend(1_i32.to_be_bytes());
        handle_connected(
            &socket, peer, &mut session, &data, &mut game,
            AppPacket::message(PacketType::Login, &payload),
        ).unwrap();
        assert!(!game.has_login(4));
        assert!(!session.bootstrap_sent);
        assert_eq!(session.state, SessionState::Closing);
        let mut buffer = [0; 1500];
        let size = client.recv(&mut buffer).unwrap();
        let packets = nec_raknet::decode_connected_packets(&buffer[..size]).unwrap();
        assert_eq!(packets.len(), 1);
        let denial = AppPacket::decode(&packets[0].payload).unwrap();
        assert_eq!(denial.kind, PacketType::AccessDenied);
        let mut reader = nec_proto::Reader::new(denial.payload);
        assert_eq!(reader.utf().unwrap(), "ClientVersionMismatch##42.22.2##42.23.0");
        reader.finish().unwrap();
    }

    #[test]
    fn overloaded_login_delivers_stock_denial_before_bootstrap() {
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = client.local_addr().unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        game.queue_physics(1, PacketType::VehiclePhysicsUnreliable, &[]);
        game.drain_physics(|| Duration::from_millis(71));
        let mut session = Session::new(Connection::new(peer, 1, 1492), 4);
        session.state = SessionState::AwaitingLogin;
        handle_connected(&socket, peer, &mut session, &data, &mut game,
            AppPacket::message(PacketType::Login, &login_payload("joiner"))).unwrap();
        assert!(!game.has_login(4));
        assert!(!session.bootstrap_sent);
        assert_eq!(session.state, SessionState::Closing);
        let mut buffer = [0; 1500];
        let n = client.recv(&mut buffer).unwrap();
        let packets = nec_raknet::decode_connected_packets(&buffer[..n]).unwrap();
        let denial = AppPacket::decode(&packets[0].payload).unwrap();
        assert_eq!(denial.kind, PacketType::AccessDenied);
        assert_eq!(nec_proto::Reader::new(denial.payload).utf().unwrap(), "Server is too busy.");
    }

    #[test]
    fn ping_limit_delivers_stock_disconnect_packets_for_login_and_joined_players() {
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = client.local_addr().unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        game.setup_m7_options("PingLimit=100", None, None).unwrap();
        let mut buffer = [0; 1500];
        let payload = login_payload("slow-player");
        for joined in [false, true] {
            let mut session = Session::new(Connection::new(peer, 1, 1492), 4);
            let start = Instant::now() - Duration::from_secs(76);
            session.ping.start(start);
            let request = session.ping.probe(start, 123).unwrap();
            session.ping.pong(start + Duration::from_millis(150), &connected_pong(&request, 0).unwrap());
            if joined {
                session.username = game.login_account(4, peer.ip(), &Login::decode(&payload).unwrap()).unwrap();
                session.joined = true;
                session.state = SessionState::Connected;
                session.ping.joined(start);
                game.mark_services_joined(4);
                for sec in 1..=75 {
                    let now = start + Duration::from_secs(sec);
                    if let Some(request) = session.ping.probe(now, sec as i64) {
                        session.ping.pong(now + Duration::from_millis(150), &connected_pong(&request, 0).unwrap());
                    }
                    assert!(!session.ping.violation(now, 100));
                }
                let mut sessions = HashMap::from([(peer, session)]);
                run_timers(&socket, &mut sessions, &mut game, start + Duration::from_secs(76));
                flush(&socket, &mut sessions, &mut game, None).unwrap();
                session = sessions.remove(&peer).unwrap();
            } else {
                session.state = SessionState::AwaitingLogin;
                handle_connected(&socket, peer, &mut session, &data, &mut game,
                    AppPacket::message(PacketType::Login, &payload)).unwrap();
            }
            assert!(!game.has_login(4));
            assert_eq!(session.state, SessionState::Closing);
            let n = client.recv(&mut buffer).unwrap();
            let packets = nec_raknet::decode_connected_packets(&buffer[..n]).unwrap();
            let denial = AppPacket::decode(&packets[0].payload).unwrap();
            let mut reason = nec_proto::Reader::new(denial.payload);
            if joined {
                assert_eq!(denial.kind, PacketType::Kicked);
                assert_eq!(reason.utf().unwrap(), "UI_Policy_Kick");
                assert_eq!(reason.utf().unwrap(), "UI_OnConnectFailed_Ping");
            } else {
                assert_eq!(denial.kind, PacketType::AccessDenied);
                assert_eq!(reason.utf().unwrap(), "Ping");
            }
        }
    }

    #[test]
    fn stock_map_and_inventory_streams_do_not_share_order_indices() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut session = Session::new(Connection::new(receiver.local_addr().unwrap(), 0, 1492), 1);
        let mut buffer = [0; 1500];
        for (kind, order) in [
            (PacketType::ServerMap, Some((4, 0))),
            (PacketType::ItemTransaction, Some((1, 0))),
            (PacketType::HumanVisual, None),
            (PacketType::GameCharacterAttachedItem, None),
            (PacketType::GameEntity, Some((0, 0))),
            (PacketType::AddItemToMap, Some((1, 1))),
            (PacketType::ObjectModData, Some((1, 2))),
            (PacketType::ServerMap, Some((4, 1))),
            (PacketType::RemoveItemFromSquare, Some((1, 3))),
            (PacketType::AddObjectToMap, Some((1, 4))),
            (PacketType::NetTimedAction, Some((1, 5))),
            (PacketType::ZombieHelmetFalling, Some((0, 1))),
            (PacketType::SyncClothing, Some((0, 2))),
            (PacketType::GlobalObjects, Some((0, 3))),
        ] {
            send_app(&sender, &mut session, kind, &[0]).unwrap();
            let size = receiver.recv(&mut buffer).unwrap();
            let packets = nec_raknet::decode_connected_packets(&buffer[..size]).unwrap();
            let [packet] = packets.as_slice() else { panic!("expected a single frame") };
            assert_eq!(AppPacket::decode(&packet.payload).unwrap().kind, kind);
            assert!(packet.reliable);
            assert_eq!(packet.ordering_channel.zip(packet.ordering_index), order, "{kind:?}");
        }
    }

    #[test]
    fn player_effects_are_ordered_after_the_stats_they_depend_on() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut session = Session::new(Connection::new(receiver.local_addr().unwrap(), 0, 1492), 1);
        let kinds = [PacketType::PlayerStats, PacketType::PlayerEffects];
        for kind in kinds {
            send_app(&sender, &mut session, kind, &[0, 1]).unwrap();
        }

        let mut buffer = [0; 1500];
        for (index, kind) in kinds.into_iter().enumerate() {
            let size = receiver.recv(&mut buffer).unwrap();
            let packets = nec_raknet::decode_connected_packets(&buffer[..size]).unwrap();
            let [packet] = packets.as_slice() else {
                panic!("one frame expected per datagram");
            };
            assert_eq!(AppPacket::decode(&packet.payload).unwrap().kind, kind);
            assert_eq!(packet.ordering_channel, Some(12));
            assert_eq!(packet.ordering_index, Some(index as u32));
        }
    }

    #[test]
    fn movement_egress_keeps_the_profile_and_reliable_pose_ahead_of_unreliable_motion() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let observer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mover = UdpSocket::bind("127.0.0.1:0").unwrap();
        observer
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut sessions = HashMap::new();
        let motion = |x: f32| {
            let mut payload = vec![0u8; 34];
            payload[3..7].copy_from_slice(&x.to_be_bytes());
            payload
        };
        for (id, (name, socket)) in [(1, ("observer", &observer)), (2, ("mover", &mover))] {
            let peer = socket.local_addr().unwrap();
            let mut session = Session::new(Connection::new(peer, 0, 1492), id);
            session.joined = true;
            sessions.insert(peer, session);
            game.prepare_character(id, name, 0, &[], &[], &[]).unwrap();
            game.on_player_update(id, &motion(f32::from(id)));
        }

        let mut egress = MovementEgress::new(7_500_000.0, Instant::now());
        game.on_player_motion(PacketType::PlayerUpdateUnreliable, 2, &motion(3.0));
        flush(&server, &mut sessions, &mut game, Some(&mut egress)).unwrap();
        game.on_player_motion(PacketType::PlayerUpdateUnreliable, 2, &motion(4.0));
        game.on_player_motion(PacketType::PlayerUpdateReliable, 2, &motion(5.0));
        game.on_player_motion(PacketType::PlayerUpdateUnreliable, 2, &motion(6.0));
        flush(&server, &mut sessions, &mut game, Some(&mut egress)).unwrap();
        assert!(egress.is_empty());

        let mut buffer = [0; 1_500];
        for (kind, channel, x) in [
            (PacketType::ConnectedPlayer, 0, None),
            (PacketType::PlayerRole, 0, None),
            (PacketType::PlayerUpdateReliable, 0, Some(3.0)),
            (PacketType::PlayerUpdateReliable, PLAYER_MOVEMENT_CHANNEL, Some(5.0)),
            (PacketType::PlayerUpdateUnreliable, PLAYER_MOVEMENT_CHANNEL, Some(6.0)),
        ] {
            let size = observer.recv(&mut buffer).unwrap();
            let packets = nec_raknet::decode_connected_packets(&buffer[..size]).unwrap();
            let [packet] = packets.as_slice() else {
                panic!("one frame expected per datagram");
            };
            let app = AppPacket::decode(&packet.payload).unwrap();
            assert_eq!((app.kind, packet.ordering_channel), (kind, Some(channel)));
            if let Some(x) = x {
                let pose = nec_proto::zombie::PlayerPosition::decode(app.payload).unwrap();
                assert_eq!((pose.player, pose.x), (2, x));
            }
            if kind == PacketType::PlayerUpdateUnreliable {
                assert_eq!(size - app.payload.len(), 17); // Application and RakNet headers.
            }
        }
    }

    #[test]
    fn movement_pacing_budget_only_limits_unreliable_updates_after_opt_in() {
        let now = Instant::now();
        let peer = "127.0.0.1:1".parse().unwrap();
        let mut session = Session::new(Connection::new(peer, 0, 1492), 0);
        session.joined = true;
        let snapshot = |kind, group, sequence: Option<u32>| ConnectedPacket {
            reliable: sequence.is_none(),
            reliable_index: 0,
            sequencing_index: sequence,
            ordering_index: Some(group),
            ordering_channel: Some(PLAYER_MOVEMENT_CHANNEL),
            split: None,
            payload: AppPacket::message(kind, &[]),
        };
        let unreliable = PacketType::PlayerUpdateUnreliable;
        for sequence in 0..10 {
            assert!(session.accepts_player_update(&snapshot(unreliable, 0, Some(sequence)), now));
        }
        session.movement_pacing = Some(movement_pacing::SnapshotBudget::new(
            movement_pacing::Interval::LEGACY,
            now,
        ));
        for sequence in 10..13 {
            assert!(session.accepts_player_update(&snapshot(unreliable, 0, Some(sequence)), now));
        }
        assert!(!session.accepts_player_update(&snapshot(unreliable, 1, Some(0)), now));
        // The dropped snapshot from the next group leaves the current transition eligible.
        let transition = snapshot(PacketType::PlayerUpdateReliable, 0, None);
        assert!(session.accepts_player_update(&transition, now));
    }

    #[test]
    fn legacy_population_switch_to_none_survives_restart_and_late_join() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let peer = client.local_addr().unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        game.login_account(
            1,
            peer.ip(),
            &Login::decode(&login_payload("sandbox-admin")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            game.console_command("setrole sandbox-admin admin"),
            "Account updated."
        );
        game.mark_services_joined(1);
        let chunk = nec_world::Chunk {
            wilderness: false,
            squares: vec![nec_world::ChunkSquare {
                x: 0,
                y: 0,
                z: 0,
                sprites: vec![1],
                floor_overlays: None,
                removed_object_indices: Vec::new(),
                stock_nature: false,
                object_attachments: Vec::new(), wall_vine: None, forest_replacement: false,
                moved_plant: None,
                panel_slots: Vec::new(),
                stock_plant: None, generated_nature: 0,
                room: None,
            }],
            unresolved: 0,
            intensity: 2,
        };
        let existing = game.spawn_chunk_zombies(&data.population, 1, 0, &chunk);
        assert!(existing > 0);

        let mut options = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut options,
            &[
                ("Zombies", "6"),
                ("ZombieConfig.PopulationMultiplier", "0.0"),
            ],
            "Extinction",
        );
        // A custom selector edit retains the last selected preset label.
        assert_eq!(game.sandbox_preset(), "Apocalypse");
        assert!(game.on_sandbox_options(1, &options).is_some());
        assert_eq!(game.sandbox_preset(), "Extinction");
        let joining = read_login_sandbox(&socket, &client, &data, &mut game);
        assert_eq!(joining["Zombies"], "6");
        assert_eq!(game.spawn_chunk_zombies(&data.population, 2, 0, &chunk), 0);
        assert_eq!(
            game.zombies.len(),
            existing,
            "an option change leaves living zombies in place"
        );

        // A later edit of another option must not undo None on the next boot.
        let mut unrelated = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut unrelated,
            &[
                ("DayLength", "8"),
                ("FoodRotSpeed", "4"),
                ("LevelForDismantleXPCutoff", "7"),
                ("FridgeFactor", "5"),
                ("DaysForRottenFoodRemoval", "7"),
                ("HoursForLootRespawn", "12"),
                ("SeenHoursPreventLootRespawn", "4"),
                ("WorldItemRemovalList", "Base.Item7, Base.Item8"),
                ("HoursForWorldItemRemoval", "2.5"),
                ("ItemRemovalListBlacklistToggle", "true"),
                ("MaxItemsForLootRespawn", "8"),
                ("ConstructionPreventsLootRespawn", "false"),
            ],
            "Apocalypse",
        );
        assert!(game.on_sandbox_options(1, &unrelated).is_some());
        let saved = game.inventory.store().meta("m7:sandbox:v1").unwrap();
        let mut store = MemoryStore::new();
        store.set_meta("m7:sandbox:v1", &saved).unwrap();
        let mut restarted = game::Game::new(data.inventory(Box::new(store), 1));
        restarted.load_services().unwrap();
        assert_eq!(
            restarted.spawn_chunk_zombies(&data.population, 3, 0, &chunk),
            0
        );
        assert_eq!(restarted.sandbox().day_length, 8);
        assert_eq!(restarted.sandbox().food_rot_speed, 4);
        assert_eq!(restarted.sandbox().dismantle_xp_cutoff, 7);
        assert_eq!(restarted.sandbox().fridge_factor, 5);
        assert_eq!(restarted.sandbox().rotten_food_removal_days, 7);

        let sandbox = read_login_sandbox(&socket, &client, &data, &mut restarted);
        assert_eq!(sandbox["Zombies"], "6");
        assert_eq!(sandbox["ZombieConfig.PopulationMultiplier"], "0.0");
        assert_eq!(sandbox["DayLength"], "8");
        assert_eq!(sandbox["FoodRotSpeed"], "4");
        assert_eq!(sandbox["LevelForDismantleXPCutoff"], "7");
        assert_eq!(sandbox["FridgeFactor"], "5");
        assert_eq!(sandbox["DaysForRottenFoodRemoval"], "7");
        assert_eq!(sandbox["HoursForLootRespawn"], "12");
        assert_eq!(sandbox["SeenHoursPreventLootRespawn"], "4");
        assert_eq!(sandbox["WorldItemRemovalList"], "Base.Item7, Base.Item8");
        assert_eq!(sandbox["HoursForWorldItemRemoval"], "2.5");
        assert_eq!(sandbox["ItemRemovalListBlacklistToggle"], "true");
        assert_eq!(sandbox["MaxItemsForLootRespawn"], "8");
        assert_eq!(sandbox["ConstructionPreventsLootRespawn"], "false");
    }

    fn read_login_sandbox(
        socket: &UdpSocket,
        client: &UdpSocket,
        data: &GameData,
        game: &mut game::Game,
    ) -> std::collections::BTreeMap<String, String> {
        let mut session = Session::new(Connection::new(client.local_addr().unwrap(), 77, 1492), 2);
        send_login_bootstrap(socket, &mut session, data, game).unwrap();
        let mut buffer = [0; 1500];
        let mut transport = Connection::new(socket.local_addr().unwrap(), 0, 1492);
        let body = loop {
            let length = client.recv(&mut buffer).unwrap();
            let datagram = nec_raknet::decode_connected_packets(&buffer[..length]).unwrap();
            if let Some(message) = assemble(&mut transport, datagram).into_iter().next() {
                break message.payload;
            }
        };
        let packet = AppPacket::decode(&body).unwrap();
        assert_eq!(packet.kind, PacketType::RequestData);
        let details = RequestData::decode(packet.payload).unwrap();
        assert_eq!(details.id, RequestId::ConnectionDetails);
        let offset = details
            .body
            .windows(4)
            .position(|bytes| bytes == b"SAND")
            .unwrap();
        let mut read = nec_proto::services::Reader::new(&details.body[offset + 4..]);
        assert_eq!((read.i32().unwrap(), read.i32().unwrap()), (253, 6));
        let count = read.i32().unwrap();
        let mut sandbox = std::collections::BTreeMap::new();
        for _ in 0..count {
            sandbox.insert(read.utf().unwrap(), read.utf().unwrap());
        }
        assert_eq!(read.utf().unwrap(), game.sandbox_preset());
        sandbox
    }

    #[test]
    fn construction_bonus_reaches_joining_clients() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let data = empty_game_data();
        for (setting, expected) in [("", "3"), ("ConstructionBonusPoints = 4,", "4")] {
            let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
            game.set_sandbox(data.population.sandbox.clone().overridden_by(setting));
            assert_eq!(read_login_sandbox(&socket, &client, &data, &mut game)["ConstructionBonusPoints"], expected);
        }
    }

    #[test]
    fn zombie_perception_settings_reach_joining_clients() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let data = empty_game_data();
        for sight in 1..=5 {
            let hearing = 6 - sight;
            let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
            let settings = format!("ZombieLore = {{ Sight = {sight}, Hearing = {hearing}, }},");
            game.set_sandbox(data.population.sandbox.clone().overridden_by(&settings));
            let options = read_login_sandbox(&socket, &client, &data, &mut game);
            assert_eq!(options["ZombieLore.Sight"], sight.to_string());
            assert_eq!(options["ZombieLore.Hearing"], hearing.to_string());
        }
    }

    #[test]
    fn zombie_speed_settings_reach_joining_clients() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let data = empty_game_data();
        for (speed, percent, active) in [(1, 0, 1), (2, 33, 2), (3, 100, 3), (4, 17, 1)] {
            let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
            game.set_sandbox(data.population.sandbox.clone().overridden_by(&format!(
                "ZombieLore = {{ Speed = {speed}, SprinterPercentage = {percent}, ActiveOnly = {active}, }},"
            )));
            let options = read_login_sandbox(&socket, &client, &data, &mut game);
            assert_eq!(options["ZombieLore.Speed"], speed.to_string());
            assert_eq!(options["ZombieLore.SprinterPercentage"], percent.to_string());
            assert_eq!(options["ZombieLore.ActiveOnly"], active.to_string());
        }
    }

    #[test]
    fn outdoor_chances_reach_joining_clients() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        game.set_sandbox(data.population.sandbox.clone().overridden_by(
            "AnimalRanchChance = 7, ZoneStoryChance = 6,"
        ));
        let options = read_login_sandbox(&socket, &client, &data, &mut game);
        assert_eq!(options["AnimalRanchChance"], "7");
        assert_eq!(options["ZoneStoryChance"], "6");
    }

    #[test]
    fn rolls_multiplier_reaches_joining_clients() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        game.set_sandbox(data.population.sandbox.clone().overridden_by(
            "RollsMultiplier = 1.75, LiteratureLootNew = 4, ToolLootNew = 0, RareLootFactor = 0.75,
             MaximumDiminishedLoot = 0, DaysUntilMaximumDiminishedLoot = 90, ZombiePopLootEffect = 12, RuralLooted = 1.25,"
        ));
        let options = read_login_sandbox(&socket, &client, &data, &mut game);
        assert_eq!(options["RollsMultiplier"], "1.75");
        assert_eq!(options["LiteratureLootNew"], "4");
        assert_eq!(options["ToolLootNew"], "0");
        assert_eq!(options["RareLootFactor"], "0.75");
        assert_eq!(options["MaximumDiminishedLoot"], "0");
        assert_eq!(options["DaysUntilMaximumDiminishedLoot"], "90");
        assert_eq!(options["ZombiePopLootEffect"], "12");
        assert_eq!(options["RuralLooted"], "1.25");
        for (key, value) in game.sandbox().loot_rates.wire_options() {
            assert_eq!(options[key], value, "{key}");
        }
    }

    #[test]
    fn maximum_fire_fuel_hours_reaches_clients_at_startup_and_after_live_changes() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let data = empty_game_data();
        let configured = data
            .population
            .sandbox
            .clone()
            .overridden_by("MaximumFireFuelHours = 12, -- server override");
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        game.set_sandbox(configured.clone());
        assert_eq!(game.sandbox().maximum_fire_fuel_hours, 12);
        assert_eq!(
            read_login_sandbox(&socket, &client, &data, &mut game)["MaximumFireFuelHours"],
            "12"
        );

        game.login_account(
            1,
            client.local_addr().unwrap().ip(),
            &Login::decode(&login_payload("fuel-limit-admin")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            game.console_command("setrole fuel-limit-admin admin"),
            "Account updated."
        );
        game.mark_services_joined(1);
        let update = |value| {
            let mut payload = Vec::new();
            nec_proto::connection::write_sandbox_options(
                &mut payload,
                &[("MaximumFireFuelHours", value)],
                "",
            );
            payload
        };
        assert!(game.on_sandbox_options(1, &update("169")).is_none());
        assert_eq!(game.sandbox().maximum_fire_fuel_hours, 12);
        assert!(game.on_sandbox_options(1, &update("6")).is_some());
        assert_eq!(game.sandbox().maximum_fire_fuel_hours, 6);
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::SandboxOptions && message.payload == update("6")
        }));

        let saved = game.inventory.store().meta("m7:sandbox:v1").unwrap();
        assert_eq!(saved, update("6"));
        let mut store = MemoryStore::new();
        store.set_meta("m7:sandbox:v1", &saved).unwrap();
        let mut restarted = game::Game::new(data.inventory(Box::new(store), 1));
        restarted.set_sandbox(configured);
        restarted.load_services().unwrap();
        assert_eq!(restarted.sandbox().maximum_fire_fuel_hours, 6);
        assert_eq!(
            read_login_sandbox(&socket, &client, &data, &mut restarted)["MaximumFireFuelHours"],
            "6"
        );
    }

    #[test]
    fn receive_first_keeps_the_next_datagram_after_idle_ticks() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut buffer = [0; 1500];
        for timeout in [TICK, CHUNK_POLL] {
            receiver.set_read_timeout(Some(timeout)).unwrap();
            assert!(receive_first(&receiver, &mut buffer, timeout).unwrap().is_none());
            sender.send_to(b"ready", receiver.local_addr().unwrap()).unwrap();
            let (n, from) = receive_first(&receiver, &mut buffer, timeout).unwrap().unwrap();
            assert_eq!(from, sender.local_addr().unwrap());
            assert_eq!(&buffer[..n], b"ready");
        }
    }

    #[test]
    fn world_pass_preserves_short_batches_and_cannot_slide_under_load() {
        let start = Instant::now();
        let mut deadline = start;
        assert!(world_pass_due(&mut deadline, start, true));
        for n in 1..100 {
            assert!(!world_pass_due(&mut deadline, start + TICK * n / 100, true));
        }
        assert_eq!(deadline, start + TICK);
        assert!(world_pass_due(&mut deadline, start + TICK, true));
        assert!(world_pass_due(&mut deadline, start + TICK + Duration::from_millis(1), false));
        assert!(world_pass_due(&mut deadline, start + TICK * 5, true));
        assert_eq!(deadline, start + TICK * 6);
    }

    #[test]
    fn input_clock_samples_once_even_when_the_sample_itself_overruns_a_tick() {
        let mut due = true;
        assert!(!take_input_sample(&mut due, true));
        assert!(take_input_sample(&mut due, false));
        // A ready batch is already bounded. Neither elapsed wall time
        // nor completing another pending write inside it rearms this sample.
        for n in 0..4 * RECEIVE_BATCH {
            assert!(!take_input_sample(&mut due, n % 7 == 0));
        }
        let mut early = false;
        assert!(!take_input_sample(&mut early, false));
        let mut next = true;
        assert!(take_input_sample(&mut next, false));
    }

    #[test]
    fn receive_batch_drains_ready_datagrams_without_losing_the_bounded_remainder() {
        let receiver=UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let sender=UdpSocket::bind("127.0.0.1:0").unwrap();
        for n in 0..(RECEIVE_BATCH+5) {sender.send_to(&[n as u8],receiver.local_addr().unwrap()).unwrap();}
        let mut buffer=[0;1500];
        let first=Some(receiver.recv_from(&mut buffer).unwrap());
        let batch=receive_batch(&receiver,&mut buffer,first).unwrap();
        assert_eq!(batch.len(),RECEIVE_BATCH);
        assert_eq!(batch.iter().map(|(_,bytes,_)|bytes[0]).collect::<Vec<_>>(),(0..RECEIVE_BATCH as u8).collect::<Vec<_>>());
        let first=Some(receiver.recv_from(&mut buffer).unwrap());
        let batch=receive_batch(&receiver,&mut buffer,first).unwrap();
        assert_eq!(batch.iter().map(|(_,bytes,_)|bytes[0]).collect::<Vec<_>>(),(RECEIVE_BATCH as u8..(RECEIVE_BATCH+5) as u8).collect::<Vec<_>>());
    }

    #[test]
    fn queued_ack_is_counted_once_and_cannot_disconnect_a_replacement_session() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.connect(socket.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let peer = client.local_addr().unwrap();
        let config = ServerConfig::default();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut session = Session::new(Connection::new(peer, 1, config.mtu_size), 1);
        session.state = SessionState::Connected;
        session.joined = true;
        let mut sessions = HashMap::from([(peer, session)]);
        let mut reader = ingress::Ingress::start(&socket).unwrap();
        reader.refresh(&sessions);
        for sequence in 0..2 {
            let payload: &[u8] = if sequence == 0 { &[0x13] } else { &[0x15] };
            client.send(&nec_raknet::build_unreliable(sequence, payload)).unwrap();
            let mut buf = [0; 128];
            let n = client.recv(&mut buf).unwrap();
            assert_eq!(buf[..n], build_acknowledge(sequence));
            let d = reader.next(Duration::from_secs(2)).unwrap().pop().unwrap();
            assert!(d.receipt.is_some());
            if sequence == 1 {
                sessions.insert(peer, Session::new(Connection::new(peer, 2, config.mtu_size), 2));
            }
            handle_datagram(&socket, &config, &mut sessions, &data, &mut game, peer,
                &d.datagram, d.arrival, d.receipt, None).unwrap();
            assert_eq!(sessions[&peer].stats.ack_bytes, if sequence == 0 { n as u64 } else { 0 });
        }
        assert_eq!(sessions[&peer].connection.guid, 2);
        drop(reader);
        client.set_nonblocking(true).unwrap();
        assert_eq!(client.recv(&mut [0;128]).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn prelogin_ping_counts_loading_connections_without_admitting_the_sender() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let peer = client.local_addr().unwrap();
        let config = ServerConfig::default();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut sessions = HashMap::new();
        for (i, state) in [
            SessionState::AwaitingLogin, SessionState::Loading, SessionState::Connected,
            SessionState::Handshaking, SessionState::Closing,
        ].into_iter().enumerate() {
            let addr = if i == 0 { peer } else { SocketAddr::new(peer.ip(), i as u16) };
            let mut session = Session::new(Connection::new(addr, i as u64 + 1, config.mtu_size), i as i16);
            session.state = state;
            sessions.insert(addr, session);
        }
        let query = AppPacket::message(PacketType::Ping, b"\0\x09127.0.0.1");
        handle_datagram(
            &socket, &config, &mut sessions, &data, &mut game, peer,
            &nec_raknet::build_unreliable(0, &query), Instant::now(), None, None,
        ).unwrap();
        let mut buf = [0; 1500];
        let n = client.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], build_acknowledge(0).as_slice());
        let n = client.recv(&mut buf).unwrap();
        let frames = nec_raknet::decode_connected_packets(&buf[..n]).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(!frames[0].reliable);
        assert_eq!(frames[0].payload, AppPacket::message(
            PacketType::Ping, b"\0\x09127.0.0.1\0\0\0\x03\0\0\0\x20",
        ));
        assert_eq!(sessions[&peer].state, SessionState::AwaitingLogin);
        assert!(!game.has_login(0));
    }

    #[test]
    fn mtu_negotiation_honors_the_probe_and_preserves_an_existing_session() {
        let public: SocketAddr = "192.0.2.1:12345".parse().unwrap();
        assert_eq!(negotiated_mtu(public, 1492, 1492), 1400);
        assert_eq!(negotiated_mtu(public, 1492, 1200), 1200);
        assert_eq!(negotiated_mtu(public, 1100, 1492), 1100);
        assert_eq!(negotiated_mtu(public, 1492, 0), 576);
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let peer = client.local_addr().unwrap();
        let config = ServerConfig::default();
        assert_eq!(negotiated_mtu(peer, config.mtu_size, 1492), 1492);
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut sessions = HashMap::new();
        let probe = OfflineMessage::OpenConnectionRequest1 { padding: vec![0; 1200 - 28 - 18] };
        handle_offline(&socket, &config, &mut sessions, &mut game, peer, probe).unwrap();
        let mut reply = [0; 128];
        let n = client.recv(&mut reply).unwrap();
        assert_eq!(&reply[n - 2..n], &1200u16.to_be_bytes());
        for mtu_size in [1200, 1492] {
            let request = OfflineMessage::OpenConnectionRequest2 {
                server_address: socket.local_addr().unwrap(), mtu_size, client_guid: 5,
            };
            handle_offline(&socket, &config, &mut sessions, &mut game, peer, request).unwrap();
            let n = client.recv(&mut reply).unwrap();
            assert_eq!(&reply[n - 3..n - 1], &1200u16.to_be_bytes());
            assert_eq!(sessions[&peer].connection.mtu_size, 1200);
        }
    }

    #[test]
    fn an_acked_loading_session_releases_its_account_at_the_inactivity_deadline() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = client.local_addr().unwrap();
        let config = ServerConfig::default();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let login = Login::decode(&login_payload("loading-player")).unwrap();
        let mut session = Session::new(Connection::new(peer, 12, config.mtu_size), 1);
        session.username = game.login_account(1, peer.ip(), &login).unwrap();
        session.bootstrap_sent = true;
        session.state = SessionState::AwaitingCharacter;
        session
            .connection
            .send_reliable(&socket, b"bootstrap")
            .unwrap();
        assert_eq!(session.connection.in_flight(), 1);
        let mut sessions = HashMap::from([(peer, session)]);

        handle_datagram(
            &socket,
            &config,
            &mut sessions,
            &data,
            &mut game,
            peer,
            &build_acknowledge(0),
            Instant::now(),
            None, None,
        )
        .unwrap();
        assert_eq!(sessions[&peer].connection.in_flight(), 0);
        let last_received = sessions[&peer].connection.last_received();

        // Both a retransmitted offline request and a new GUID on the same UDP
        // endpoint must preserve the old session until normal cleanup.
        for client_guid in [12, 13] {
            handle_offline(
                &socket,
                &config,
                &mut sessions,
                &mut game,
                peer,
                OfflineMessage::OpenConnectionRequest2 {
                    server_address: socket.local_addr().unwrap(),
                    mtu_size: config.mtu_size,
                    client_guid,
                },
            )
            .unwrap();
            assert_eq!(sessions[&peer].online_id, 1);
        }
        for invalid in [
            vec![0x84],
            vec![0x84, 1, 0, 0],
            vec![0xc0, 0, 1],
            nec_raknet::build_nak(&[(11, 10)]),
        ] {
            handle_datagram(
                &socket,
                &config,
                &mut sessions,
                &data,
                &mut game,
                peer,
                &invalid,
                Instant::now(),
                None, None,
            )
            .unwrap();
        }
        assert_eq!(sessions[&peer].connection.last_received(), last_received);

        let deadline = last_received + CONNECTION_IDLE_TIMEOUT;
        run_timers(
            &socket,
            &mut sessions,
            &mut game,
            deadline - Duration::from_millis(1),
        );
        assert_eq!(
            game.login_account(2, peer.ip(), &login).unwrap_err(),
            "AlreadyConnected"
        );
        run_timers(&socket, &mut sessions, &mut game, deadline);
        assert!(sessions.is_empty());
        assert!(!game.has_login(1));
        assert_eq!(
            game.login_account(2, peer.ip(), &login).unwrap(),
            "loading-player"
        );
    }

    #[test]
    fn scoreboard_replies_before_character_join_only_after_login() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let peer = client.local_addr().unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut session = Session::new(Connection::new(peer, 1, ServerConfig::default().mtu_size), 4);
        session.state = SessionState::AwaitingLogin;
        let kind = PacketType::ScoreboardUpdate;
        let request = |session: &mut Session, game: &mut game::Game, payload: &[u8]| {
            handle_connected(&socket, peer, session, &data, game, AppPacket::message(kind, payload)).unwrap();
        };
        request(&mut session, &mut game, &[]);
        assert!(game.outbox.is_empty());
        let login = login_payload("loading-player");
        session.username = game.login_account(4, peer.ip(), &Login::decode(&login).unwrap()).unwrap();
        session.bootstrap_sent = true;
        session.state = SessionState::Loading;
        request(&mut session, &mut game, &[1]);
        assert!(game.outbox.is_empty());
        request(&mut session, &mut game, &[]);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, game::Target::Connection(4));
        let mut sessions = HashMap::from([(peer, session)]);
        flush(&socket, &mut sessions, &mut game, None).unwrap();
        let mut buffer = [0_u8; 1500];
        let length = client.recv(&mut buffer).unwrap();
        let messages = nec_raknet::decode_connected_packets(&buffer[..length]).unwrap();
        let reply = AppPacket::decode(&messages[0].payload).unwrap();
        assert_eq!(reply.kind, kind);
        assert_eq!(reply.payload, [0; 4]);
    }

    #[test]
    fn fishing_snapshot_reaches_only_the_authenticated_loading_peer() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let peer = client.local_addr().unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut session = Session::new(
            Connection::new(peer, 1, ServerConfig::default().mtu_size),
            4,
        );
        session.state = SessionState::AwaitingLogin;
        let stock_cast = [
            7, 1, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let send = |session: &mut Session, game: &mut game::Game, kind, payload: &[u8]| {
            handle_connected(
                &socket,
                peer,
                session,
                &data,
                game,
                AppPacket::message(kind, payload),
            )
            .unwrap();
        };
        send(&mut session, &mut game, PacketType::FishingData, &[]);
        send(
            &mut session,
            &mut game,
            PacketType::FishingAction,
            &stock_cast,
        );
        assert!(game.outbox.is_empty());

        session.username = game
            .login_account(
                4,
                peer.ip(),
                &Login::decode(&login_payload("loading-angler")).unwrap(),
            )
            .unwrap();
        session.bootstrap_sent = true;
        session.state = SessionState::Loading;
        send(&mut session, &mut game, PacketType::FishingData, &[0]);
        assert!(game.outbox.is_empty());
        send(&mut session, &mut game, PacketType::FishingData, &[]);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, game::Target::Peer(peer));
        let mut sessions = HashMap::from([(peer, session)]);
        flush(&socket, &mut sessions, &mut game, None).unwrap();

        let mut buffer = [0_u8; 1500];
        let length = client.recv(&mut buffer).unwrap();
        let messages = nec_raknet::decode_connected_packets(&buffer[..length]).unwrap();
        let response = AppPacket::decode(&messages[0].payload).unwrap();
        assert_eq!(response.kind, PacketType::FishingData);
        let mut stock = nec_proto::Reader::new(response.payload);
        assert_eq!(stock.i32().unwrap(), 0x8f89);
        assert_eq!(stock.i32().unwrap(), 0x9f85);
        assert_eq!(stock.i32().unwrap(), 0); // disabled count
        assert_eq!(stock.i32().unwrap(), 0); // chum count
        stock.finish().unwrap();

        // A provisional character can be present while the socket is still loading.
        let session = sessions.get_mut(&peer).unwrap();
        assert!(!session.joined);
        game.prepare_character(4, &session.username, 0, &[], &[], &[])
            .unwrap();
        game.player_ready(4, (0.0, 0.0, 0.0));
        game.outbox.clear();
        send(session, &mut game, PacketType::FishingAction, &stock_cast);
        assert!(game.outbox.is_empty());
        session.joined = true;
        session.state = SessionState::Connected;
        send(session, &mut game, PacketType::FishingAction, &stock_cast);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].kind, PacketType::FishingAction);
    }

    #[test]
    fn stock_connected_ping_keeps_loading_and_joined_sessions_live() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        for udp in [&socket, &client] {
            udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        }
        let peer = client.local_addr().unwrap();
        let config = ServerConfig::default();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut session = Session::new(Connection::new(peer, 1, config.mtu_size), 4);
        session.username = game
            .login_account(
                4,
                peer.ip(),
                &Login::decode(&login_payload("active-player")).unwrap(),
            )
            .unwrap();
        session.bootstrap_sent = true;
        let mut sessions = HashMap::from([(peer, session)]);
        let mut client_transport =
            Connection::new(socket.local_addr().unwrap(), 1, config.mtu_size);
        let mut buffer = [0_u8; 1500];

        for state in [SessionState::Loading, SessionState::Connected] {
            let session = sessions.get_mut(&peer).unwrap();
            session.state = state;
            session.joined = state == SessionState::Connected;
            if session.joined {
                game.mark_services_joined(session.online_id);
            }
            let before = Instant::now();
            let mut ping = vec![0x00];
            ping.extend(8_170_u64.to_be_bytes());
            client_transport.send_unreliable(&client, &ping).unwrap();
            let (length, _) = socket.recv_from(&mut buffer).unwrap();
            if state == SessionState::Connected {
                // Stock uses this connected header while sending a continuous burst.
                buffer[0] = 0x88;
            }
            handle_datagram(
                &socket,
                &config,
                &mut sessions,
                &data,
                &mut game,
                peer,
                &buffer[..length],
                Instant::now(),
                None, None,
            )
            .unwrap();

            let length = client.recv(&mut buffer).unwrap();
            assert_eq!(buffer[0], 0xc0);
            assert!(length > 0);
            let length = client.recv(&mut buffer).unwrap();
            let response = nec_raknet::decode_connected_packets(&buffer[..length]).unwrap();
            assert_eq!(response[0].payload.len(), 17);
            assert_eq!(response[0].payload[0], 0x03);
            assert_eq!(response[0].payload[1..9], ping[1..]);

            let session = &sessions[&peer];
            assert_eq!(session.connection.in_flight(), 0);
            let stamp = session.connection.last_received();
            assert!(stamp >= before);
            run_timers(
                &socket,
                &mut sessions,
                &mut game,
                stamp + CONNECTION_IDLE_TIMEOUT - Duration::from_millis(1),
            );
            assert!(game.has_login(4));
        }
        let deadline = sessions[&peer].connection.last_received() + CONNECTION_IDLE_TIMEOUT;
        run_timers(&socket, &mut sessions, &mut game, deadline);
        assert!(sessions.is_empty());
        assert!(!game.has_login(4));
    }

    #[test]
    fn sends_bootstrap_after_login() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let data = GameData {
            game_map: DEFAULT_GAME_MAP.to_owned(),
            spawn_regions: vec![nec_game::SpawnRegionData {
                name: "Muldraugh, KY".to_owned(),
                file: "media/maps/Muldraugh, KY/spawnpoints.lua".to_owned(),
                points: vec![("unemployed".to_owned(), vec![(10_745.0, 9_412.0, 0.0)])],
            }],
            world: std::sync::Arc::new(nec_game::WorldMap::empty()),
            tile_overlays: Default::default(),
            items: Default::default(),
            loot: Default::default(),
            world_dictionary: nec_proto::world_dictionary::frame_blob(&[]),
            population: Default::default(),
            condition: Default::default(),
            vehicles: Default::default(),
            outfit_items: Default::default(),
            key_names: Default::default(),
            summary: String::new(),
        };
        std::thread::spawn(move || serve(server, ServerConfig::default(), data));
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut buffer = [0u8; 1_500];
        client
            .send_to(
                &hex("0700ffff00fefefefefdfdfdfd123456780480fffffe3f8505d407c0000529e566d5"),
                address,
            )
            .unwrap();
        let _ = client.recv_from(&mut buffer).unwrap();
        let request = hex("840000004000900000000907c0000529e566d5000000000153208200");
        client.send_to(&request, address).unwrap();
        let (_length, _) = client.recv_from(&mut buffer).unwrap();
        let login_payload = login_payload("fixture-player");
        let login_message = AppPacket::message(PacketType::Login, &login_payload);
        // The 0x40 connection request was reliable but unordered. Login
        // is the first ordered message on this channel.
        let datagram = nec_raknet::build_reliable_ordered(1, 1, 0, &login_message);
        client.send_to(&datagram, address).unwrap();
        let mut saw_spawn_region = false;
        let mut saw_details = false;
        // The option list can span RakNet fragments. Inspect the complete message.
        let mut transport = Connection::new(address, 0, 1492);
        for _ in 0..16 {
            let (length, _) = client.recv_from(&mut buffer).unwrap();
            let Some(packets) = nec_raknet::decode_connected_packets(&buffer[..length]) else {
                continue;
            };
            for packet in assemble(&mut transport, packets) {
                if let Ok(app) = AppPacket::decode(&packet.payload) {
                    if app.kind == PacketType::SpawnRegion {
                        saw_spawn_region = true;
                    }
                    if app.kind == PacketType::RequestData {
                        let details = RequestData::decode(app.payload).unwrap();
                        assert_eq!(details.id, RequestId::ConnectionDetails);
                        for option in [
                            b"\0\x0aMaxPlayers\0\x0232".as_slice(),
                            b"\0\x15AllowNonAsciiUsername\0\x05false",
                            b"\0\x03PVP\0\x04true".as_slice(),
                            b"\0\x0cSafetySystem\0\x04true",
                        ] {
                            assert!(details
                                .body
                                .windows(option.len())
                                .any(|window| window == option));
                        }
                        saw_details = true;
                    }
                }
            }
            if saw_spawn_region && saw_details {
                break;
            }
        }
        assert!(saw_spawn_region && saw_details);
    }

    #[test]
    fn create_player_reply_carries_a_character_body() {
        let character = PlayerCharacter::new(
            (
                FALLBACK_LOCATION.0 as f32,
                FALLBACK_LOCATION.1 as f32,
                FALLBACK_LOCATION.2 as f32,
            ),
            "Ada",
            default_survivor_desc("Angelica", "Green"),
        );
        let reply = CreatePlayer::encode(0, &character);
        assert_eq!(reply[0], 0);
        assert!(reply.len() > 100, "character body is missing");
    }

    #[test]
    fn initial_and_replacement_characters_spawn_in_their_advertised_regions() {
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut data = empty_game_data();
        let places = [("Northern Town", (100, 200)), ("Harbor Town", (440, 510))];
        for (name, (x, y)) in places {
            data.spawn_regions.push(nec_game::SpawnRegionData {
                name: name.to_owned(),
                file: format!("media/maps/{name}/spawnpoints.lua"),
                points: vec![(
                    "unemployed".to_owned(),
                    vec![(f64::from(x), f64::from(y), 0.0)],
                )],
            });
        }

        let put_utf = |body: &mut Vec<u8>, text: &str| {
            body.extend_from_slice(&(text.len() as i16).to_be_bytes());
            body.extend_from_slice(text.as_bytes());
        };
        let create_request = |name: &str| {
            let mut request = vec![0];
            put_utf(&mut request, name);
            request.extend_from_slice(&default_survivor_desc("Alex", "Green"));
            request.extend_from_slice(&0i16.to_be_bytes()); // worn items
            request.extend_from_slice(&nec_proto::player::default_human_visual());
            request.extend_from_slice(&0i16.to_be_bytes()); // traits
            request
        };
        for (name, (x, y)) in places {
            let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
            receiver
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let peer = receiver.local_addr().unwrap();
            let mut client_transport = Connection::new(sender.local_addr().unwrap(), 0, 1492);
            let mut receive = || loop {
                let mut buffer = [0; 2_048];
                let length = receiver.recv(&mut buffer).unwrap();
                for packet in nec_raknet::decode_connected_packets(&buffer[..length]).unwrap() {
                    let message = match packet.split {
                        Some((id, count, index)) => {
                            client_transport.accept_fragment(id, count, index, &packet.payload)
                        }
                        None => Some(packet.payload),
                    };
                    if let Some(message) = message {
                        let app = AppPacket::decode(&message).unwrap();
                        return (app.kind, app.payload.to_vec());
                    }
                }
            };

            let mut session = Session {
                checksum: checksum::Comparison::default(),
                voice_open: false,
                stats: statistics::Subscription::default(),
                ping: ping::Monitor::default(),
                connection: Connection::new(peer, 0, 1492),
                state: SessionState::AwaitingLogin,
                username: String::new(),
                bootstrap_sent: false,
                chunk_grid_width: DEFAULT_CHUNK_GRID_WIDTH,
                requests_seen: 0,
                chunks: ChunkQueue::new(),
                chunks_served: 0,
                placeholder_chunks: 0,
                ready_server_cells: HashSet::new(),
                map_object_cursor: 0,
                server_map_view: None,
                online_id: 0,
                joined: false,
                respawn: None,
                spawn: FALLBACK_LOCATION,
                previous_spawn: None,
                restored_position: None,
                latest_player_update: None,
                movement_pacing: None,
                vehicle_pacing: None,
            };
            let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
            let handle = |session: &mut Session, game: &mut game::Game, kind, payload: &[u8]| {
                let message = AppPacket::message(kind, payload);
                handle_connected(&sender, peer, session, &data, game, message).unwrap();
            };

            let login = login_payload("new-player");
            handle(&mut session, &mut game, PacketType::Login, &login);
            for (index, region) in data.spawn_regions.iter().enumerate() {
                let (kind, payload) = receive();
                assert_eq!(kind, PacketType::SpawnRegion);
                assert_eq!(
                    payload,
                    SpawnRegion {
                        region: index as i32 + 1,
                        name: region.name.clone(),
                        file: region.file.clone(),
                        points: region.points.clone(),
                    }
                    .encode()
                );
            }
            assert_eq!(receive().0, PacketType::RequestData);

            handle(
                &mut session,
                &mut game,
                PacketType::CreatePlayer,
                &create_request(name),
            );
            let (kind, character) = receive();
            assert_eq!(kind, PacketType::CreatePlayer);
            assert_eq!(&character[11..23], position_bytes((x, y)));
            assert_eq!(receive().0, PacketType::PlayerConnect);

            session.checksum = checksum::Comparison::matched();
            let grid_width = 15;
            handle(
                &mut session,
                &mut game,
                PacketType::PlayerConnect,
                &PlayerConnect::encode(0, grid_width),
            );
            check_join(&mut receive, (x, y), grid_width);

            if name != places[0].0 {
                continue;
            }
            let (replacement_name, replacement) = places[1];
            let replacement_request = create_request(replacement_name);
            handle(
                &mut session,
                &mut game,
                PacketType::CreatePlayer,
                &replacement_request,
            );
            assert!(
                session.respawn.is_none(),
                "a living slot cannot be replaced"
            );

            let online_id = session.online_id;
            let mut update = online_id.to_be_bytes().to_vec();
            update.push(0);
            update.extend(position_bytes((x, y)));
            update.extend([0; 19]); // Remaining prediction, flags, variables and vehicle ID.
            handle(
                &mut session,
                &mut game,
                PacketType::PlayerUpdateReliable,
                &update,
            );
            game.kill_player(online_id, 10, 0.0);
            handle(
                &mut session,
                &mut game,
                PacketType::CreatePlayer,
                &replacement_request,
            );
            let (kind, character) = receive();
            assert_eq!(kind, PacketType::CreatePlayer);
            assert_eq!(&character[11..23], position_bytes(replacement));
            assert!(game.is_dead(online_id));
            handle(
                &mut session,
                &mut game,
                PacketType::CreatePlayer,
                &create_request(name),
            );
            assert_eq!(session.spawn, (replacement.0, replacement.1, 0));

            let mut reserve = vec![1, 0];
            put_utf(&mut reserve, "different-player");
            reserve.extend_from_slice(&position_bytes(replacement)[..8]);
            handle(&mut session, &mut game, PacketType::ConnectCoop, &reserve);
            let (kind, denial) = receive();
            assert_eq!(kind, PacketType::ConnectedCoop);
            assert_eq!(denial[..2], [0, 0]);

            let enter = [2, 0, 0, 19]; // ConnectCoop stage two repeats the local slot
            handle(&mut session, &mut game, PacketType::ConnectCoop, &enter);
            assert!(
                game.is_dead(online_id),
                "enter requires an accepted reservation"
            );

            let mut reserve = vec![1, 0];
            put_utf(&mut reserve, "new-player");
            reserve.extend_from_slice(&position_bytes(replacement)[..8]);
            handle(&mut session, &mut game, PacketType::ConnectCoop, &reserve);
            assert_eq!(receive(), (PacketType::ConnectedCoop, vec![1, 0]));
            assert!(
                game.is_dead(online_id),
                "a reservation leaves the slot inactive"
            );
            handle(
                &mut session,
                &mut game,
                PacketType::PlayerConnect,
                &[0, 12],
            );
            handle(
                &mut session,
                &mut game,
                PacketType::ConnectCoop,
                &[2, 0, 1, 19],
            );
            assert!(
                game.is_dead(online_id),
                "enter must repeat the reserved slot"
            );

            handle(&mut session, &mut game, PacketType::ConnectCoop, &enter);
            check_join(&mut receive, replacement, grid_width);
            assert!(!game.is_dead(online_id));
            assert_eq!(session.online_id, online_id);
            assert!(session.respawn.is_none());
            assert_eq!(
                game.inventory.corpses_on(x, y, 0),
                1,
                "the previous corpse remains separate"
            );
        }
    }

    fn position_bytes((x, y): (i32, i32)) -> Vec<u8> {
        [x as f32 + 0.5, y as f32 + 0.5, 0.0]
            .into_iter()
            .flat_map(f32::to_be_bytes)
            .collect()
    }

    fn check_join(
        receive: &mut impl FnMut() -> (PacketType, Vec<u8>),
        square: (i32, i32),
        grid_width: u8,
    ) {
        loop {
            let (kind, payload) = receive();
            if kind == PacketType::ConnectedPlayer {
                assert_eq!(&payload[..5], &[0xff, 0xff, 0, 0, 0]);
                assert_eq!(&payload[54..66], position_bytes(square));
                break;
            }
        }
        let (kind, role) = receive();
        assert_eq!(kind, PacketType::PlayerRole);
        assert_eq!(&role[..2], &0i16.to_be_bytes());
        assert_eq!(
            receive(),
            (
                PacketType::ServerMap,
                join::encode_server_map(0, square, grid_width, false)
            )
        );
        for kind in [
            PacketType::SyncClock,
            PacketType::ClimateManagerPacket,
            PacketType::MetaData,
            PacketType::Weather,
            PacketType::SyncPuddles,
        ] {
            assert_eq!(receive().0, kind);
        }
    }

    /// Everything a chunk response puts on the wire for one request, taken apart the
    /// way the client does: slices carry the request number, are numbered, and
    /// join into one zlib stream that holds the chunk blob.
    #[test]
    fn a_chunk_request_is_answered_with_numbered_slices_of_one_stream() {
        use nec_persist::CorpseSquare;
        use nec_proto::lifecycle::{default_visual, DeadBody, DEAD_BODY_TYPE};

        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut session = Session {
            checksum: checksum::Comparison::default(),
            voice_open: false,
            stats: statistics::Subscription::default(),
            ping: ping::Monitor::default(),
            connection: Connection::new(receiver.local_addr().unwrap(), 0, 1492),
            state: SessionState::Loading,
            username: String::new(),
            bootstrap_sent: true,
            chunk_grid_width: DEFAULT_CHUNK_GRID_WIDTH,
            requests_seen: 0,
            chunks: ChunkQueue::new(),
            chunks_served: 0,
            placeholder_chunks: 0,
            ready_server_cells: HashSet::new(),
            map_object_cursor: 0,
            server_map_view: None,
            online_id: 0,
            joined: false,
            respawn: None,
            spawn: FALLBACK_LOCATION,
            previous_spawn: None,
            restored_position: None,
            latest_player_update: None,
            movement_pacing: None,
            vehicle_pacing: None,
        };
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        game.login_account(
            0,
            "127.0.0.1".parse().unwrap(),
            &Login::decode(&login_payload("chunk-reader")).unwrap(),
        )
        .unwrap();
        let request = chunk::ChunkRequest {
            request_number: 7,
            wx: 1343,
            wy: 1170,
            crc: 0,
        };
        let square = CorpseSquare {
            x: request.wx * 8,
            y: request.wy * 8,
            z: 0,
            index: 0,
        };
        let body = DeadBody {
            position: [square.x as f32 + 0.5, square.y as f32 + 0.5, 0.0],
            female: false,
            descriptor: None,
            was_zombie: true,
            persistent_outfit_id: 0,
            visual: &default_visual(),
            object_id: (1, DEAD_BODY_TYPE),
            container_id: 17,
            inventory: &nec_proto::item::ItemContainerData::new("inventorymale", 50),
            worn: &[],
            attached: &[],
            fall_on_front: false,
            angle: 1.0,
            death_time: 2.0,
            reanimate_time: -1.0,
        };
        session.joined = true;
        session.spawn = (100, 100, 0);
        let mut payload = [1, request.request_number, request.wx, request.wy]
            .into_iter()
            .flat_map(i32::to_be_bytes)
            .collect::<Vec<_>>();
        payload.extend(request.crc.to_be_bytes());
        handle_connected(
            &sender,
            receiver.local_addr().unwrap(),
            &mut session,
            &data,
            &mut game,
            AppPacket::message(PacketType::RequestZipList, &payload),
        )
        .unwrap();
        assert_eq!(session.chunks_served, 0);

        let peer = receiver.local_addr().unwrap();
        let mut sessions = HashMap::from([(peer, session)]);
        let mut workers = ChunkWorkers::new(data.world.clone()).unwrap();
        assert!(workers
            .progress(&sender, &mut sessions, &data, &mut game)
            .unwrap());
        // Saved state can change after a request has gone to the workers.
        game.inventory.add_corpse(square, &body, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while workers
            .progress(&sender, &mut sessions, &data, &mut game)
            .unwrap()
        {
            assert!(Instant::now() < deadline, "the chunk was not sent");
            std::thread::sleep(CHUNK_POLL);
        }
        let session = &sessions[&peer];
        assert_eq!(session.chunks_served, 1);

        let mut slices = Vec::new();
        let mut buffer = [0u8; 2_048];
        while let Ok(length) = receiver.recv(&mut buffer) {
            for packet in nec_raknet::decode_connected_packets(&buffer[..length]).unwrap() {
                let app = AppPacket::decode(&packet.payload).unwrap();
                assert_eq!(app.kind, PacketType::SentChunk);
                slices.push(app.payload.to_vec());
            }
        }
        let int = |slice: &[u8], field: usize| {
            i32::from_be_bytes(slice[field * 4..field * 4 + 4].try_into().unwrap())
        };
        let mut stream = Vec::new();
        for (index, slice) in slices.iter().enumerate() {
            assert_eq!(int(slice, 0), 7, "requestNumber is echoed");
            assert_eq!(int(slice, 1) as usize, slices.len(), "numChunks");
            assert_eq!(int(slice, 2) as usize, index, "chunkIndex");
            assert_eq!(int(slice, 4) as usize, stream.len(), "bytesSent");
            assert_eq!(int(slice, 5) as usize, slice.len() - 24, "bytesToSend");
            stream.extend_from_slice(&slice[24..]);
            assert_eq!(int(slice, 3), int(&slices[0], 3), "fileSize repeats");
        }
        assert_eq!(int(&slices[0], 3) as usize, stream.len(), "fileSize");

        let mut blob = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::ZlibDecoder::new(stream.as_slice()),
            &mut blob,
        ).unwrap();
        assert!(stream.len() < blob.len());
        // The first square has one ground object, followed by the secondary
        // header and short static-moving-object count, then the corpse.
        let body_bytes = DeadBody {
            inventory: &nec_proto::item::ItemContainerData::new("inventorymale", 12),
            ..body
        }
        .encode();
        assert_eq!(blob[45], 0x51);
        assert_eq!(&blob[54..57], &[1, 0, 1]);
        assert_eq!(&blob[57..57 + body_bytes.len()], body_bytes);
        assert_eq!(blob[57 + body_bytes.len()], 0, "square visibility");
        assert_eq!(
            blob.windows(body_bytes.len())
                .filter(|bytes| *bytes == body_bytes)
                .count(),
            1
        );
        assert_eq!(session.placeholder_chunks, 1, "no map is loaded");
    }

    #[test]
    fn the_zombie_list_and_the_unreliable_relay_go_out_with_reliability_zero() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut session = Session {
            checksum: checksum::Comparison::default(),
            voice_open: false,
            stats: statistics::Subscription::default(),
            ping: ping::Monitor::default(),
            connection: Connection::new(receiver.local_addr().unwrap(), 0, 1492),
            state: SessionState::Connected,
            username: "Ada".to_owned(),
            bootstrap_sent: true,
            chunk_grid_width: DEFAULT_CHUNK_GRID_WIDTH,
            requests_seen: 0,
            chunks: ChunkQueue::new(),
            chunks_served: 0,
            placeholder_chunks: 0,
            ready_server_cells: HashSet::new(),
            map_object_cursor: 0,
            server_map_view: None,
            online_id: 3,
            joined: true,
            respawn: None,
            spawn: FALLBACK_LOCATION,
            previous_spawn: None,
            restored_position: None,
            latest_player_update: None,
            movement_pacing: None,
            vehicle_pacing: None,
        };
        let kinds = [
            PacketType::ZombieList,
            PacketType::ZombieSynchronizationUnreliable,
            PacketType::ZombieSynchronizationReliable,
            PacketType::ItemTransaction,
        ];
        for kind in kinds {
            send_app(&sender, &mut session, kind, &[0, 0]).unwrap();
        }
        let mut buffer = [0u8; 2_048];
        let mut seen = Vec::new();
        for _ in kinds {
            let length = receiver.recv(&mut buffer).unwrap();
            // The frame flags byte follows the 4-byte datagram header.
            let reliability = buffer[4] >> 5;
            let packet = &nec_raknet::decode_connected_packets(&buffer[..length]).unwrap()[0];
            let app = AppPacket::decode(&packet.payload).unwrap();
            seen.push((
                app.kind,
                reliability,
                packet.reliable,
                packet.ordering_index.is_some(),
            ));
        }
        assert_eq!(
            seen,
            [
                (PacketType::ZombieList, 0, false, false),
                (PacketType::ZombieSynchronizationUnreliable, 0, false, false),
                (PacketType::ZombieSynchronizationReliable, 2, true, false),
                (PacketType::ItemTransaction, 3, true, true),
            ]
        );
        // Only the two unreliable frames are absent from the resend bookkeeping.
        assert_eq!(session.connection.in_flight(), 2);
        assert_eq!(session.connection.stats().unreliable_sent, 2);
    }

    #[test]
    fn discovery_orders_a_captured_running_update_after_the_profile() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = receiver.local_addr().unwrap();
        let mut sessions = HashMap::from([(
            peer,
            Session {
                checksum: checksum::Comparison::default(),
                voice_open: false,
                stats: statistics::Subscription::default(),
                ping: ping::Monitor::default(),
                connection: Connection::new(peer, 0, 1492),
                state: SessionState::Connected,
                username: "observer".to_owned(),
                bootstrap_sent: true,
                chunk_grid_width: DEFAULT_CHUNK_GRID_WIDTH,
                requests_seen: 0,
                chunks: ChunkQueue::new(),
                chunks_served: 0,
                placeholder_chunks: 0,
                ready_server_cells: HashSet::new(),
                map_object_cursor: 0,
                server_map_view: None,
                online_id: 1,
                joined: true,
                respawn: None,
                spawn: FALLBACK_LOCATION,
                previous_spawn: None,
                restored_position: None,
                latest_player_update: None,
                movement_pacing: None,
                vehicle_pacing: None,
            },
        )]);
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        game.prepare_character(1, "observer", 0, &[], &[], &[])
            .unwrap();
        game.prepare_character(2, "runner", 0, &[], &[], &[])
            .unwrap();
        // Frame 14829 from the stock fixture run. The packet includes the
        // running and deferred-movement bits and two animation variables.
        let capture = "000000462881db46209b1600000000c0490fdb40490fd940a64263004108020100000000023f80000000ffff";
        let running: Vec<_> = (0..capture.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&capture[index..index + 2], 16).unwrap())
            .collect();
        game.on_player_update(1, &running);
        game.on_player_motion(PacketType::PlayerUpdateReliable, 2, &running);
        flush(&sender, &mut sessions, &mut game, None).unwrap();
        game.on_player_motion(PacketType::PlayerUpdateReliable, 2, &running);
        flush(&sender, &mut sessions, &mut game, None).unwrap();

        let mut buffer = [0u8; 2_048];
        let mut receive = || {
            let length = receiver.recv(&mut buffer).unwrap();
            let packets = nec_raknet::decode_connected_packets(&buffer[..length]).unwrap();
            let [packet] = packets.as_slice() else {
                panic!("one RakNet frame per datagram");
            };
            let app = AppPacket::decode(&packet.payload).unwrap();
            (
                app.kind,
                packet.ordering_channel,
                packet.ordering_index,
                app.payload.to_vec(),
            )
        };
        let (kind, channel, ordering, profile) = receive();
        assert_eq!(
            (kind, channel, ordering),
            (PacketType::ConnectedPlayer, Some(0), Some(0))
        );
        assert_eq!(&profile[..2], &2i16.to_be_bytes());
        let (kind, channel, ordering, role) = receive();
        assert_eq!((kind, channel, ordering), (PacketType::PlayerRole, Some(0), Some(1)));
        assert_eq!(&role[..2], &2i16.to_be_bytes());
        for (expected_channel, expected_ordering) in [(0, 2), (PLAYER_MOVEMENT_CHANNEL, 0)] {
            let (kind, channel, ordering, relay) = receive();
            assert_eq!(kind, PacketType::PlayerUpdateReliable);
            assert_eq!(
                (channel, ordering),
                (Some(expected_channel), Some(expected_ordering))
            );
            assert_eq!(&relay[..2], &2i16.to_be_bytes());
            assert_eq!(relay[2..], running[2..]);
        }
    }

    #[test]
    fn checksum_gate_requires_current_totals_before_player_connect() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = receiver.local_addr().unwrap();
        let data = empty_game_data();
        for case in ["missing", "different", "coop", "disabled", "staff", "valid"] {
            let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
            let login = nec_proto::Login::decode(&login_payload("reader")).unwrap();
            let mut session = Session::new(Connection::new(peer, 0, 1492), 3);
            session.state = SessionState::Connected;
            session.username = game.login_account(3, peer.ip(), &login).unwrap();
            session.bootstrap_sent = true;
            game.prepare_character(3, "reader", 0, &[], &[], &[]).unwrap();
            match case {
                "disabled" => game.setup_m7_options("DoLuaChecksum=false", None, None).unwrap(),
                "staff" => { game.console_command("setaccesslevel reader admin"); }
                "valid" => session.checksum = checksum::Comparison::matched(),
                "different" => {
                    session.checksum = checksum::Comparison::matched();
                    let mut totals = vec![0, 1];
                    for _ in 0..3 {
                        nec_proto::services::put_utf(&mut totals, "different");
                    }
                    session.checksum.reply(checksum::index(), &totals, false, Instant::now()).unwrap();
                }
                _ => {}
            }
            if case == "coop" {
                session.joined = true;
                handle_connect_coop(&sender, &mut session, &mut game,
                    ConnectCoop::Enter(PlayerConnect::decode(&[1, 19]).unwrap())).unwrap();
            } else {
                let connect = AppPacket::message(PacketType::PlayerConnect, &[0, 19]);
                handle_connected(&sender, peer, &mut session, &data, &mut game, connect).unwrap();
            }
            if matches!(case, "valid" | "disabled" | "staff") {
                assert!(session.joined, "{case}");
                continue;
            }
            assert_eq!(session.state, SessionState::Closing, "{case}");
            assert!(!session.joined && !game.has_login(3));
            let profile = nec_game::inventory::Inventory::player_profile_key("reader", 0);
            assert!(game.inventory.store().get(&profile).is_none());
            let mut buffer = [0u8; 2048];
            let size = receiver.recv(&mut buffer).unwrap();
            let packets = nec_raknet::decode_connected_packets(&buffer[..size]).unwrap();
            let denial = AppPacket::decode(&packets[0].payload).unwrap();
            assert_eq!(denial.kind, PacketType::Kicked);
            let mut reason = nec_proto::Reader::new(denial.payload);
            assert_eq!(reason.utf().unwrap(), "AccessDenied");
            assert_eq!(reason.utf().unwrap(), "invalid-checksum");
            reason.finish().unwrap();
        }
    }

    #[test]
    fn failed_player_connect_closes_only_its_session_and_allows_reconnect() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = receiver.local_addr().unwrap();
        let data = empty_game_data();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = game::Game::new(data.inventory(store, 1));
        let login = nec_proto::Login::decode(&login_payload("retry")).unwrap();
        let make_session = |game: &mut game::Game, id| {
            let mut session = Session::new(Connection::new(peer, 0, 1492), id);
            session.state = SessionState::Connected;
            session.username = game.login_account(id, peer.ip(), &login).unwrap();
            session.bootstrap_sent = true;
            game.prepare_character(id, &session.username, 0, &[], &[], &[]).unwrap();
            session.checksum = checksum::Comparison::matched();
            session
        };
        let mut failed = make_session(&mut game, 3);
        let profile = nec_game::inventory::Inventory::player_profile_key("retry", 0);
        let connect = AppPacket::message(PacketType::PlayerConnect, &[0, 19]);
        fail_next();
        handle_connected(&sender, peer, &mut failed, &data, &mut game, connect.clone()).unwrap();
        assert_eq!(failed.state, SessionState::Closing);
        assert!(!failed.joined);
        assert!(!game.has_login(3));
        assert!(game.inventory.store().get(&profile).is_none());
        let mut buffer = [0u8; 2048];
        let size = receiver.recv(&mut buffer).unwrap();
        let packets = nec_raknet::decode_connected_packets(&buffer[..size]).unwrap();
        let denial = AppPacket::decode(&packets[0].payload).unwrap();
        assert_eq!(denial.kind, PacketType::Kicked);
        let mut reason = nec_proto::Reader::new(denial.payload);
        assert_eq!(reason.utf().unwrap(), "UI_Policy_Kick");
        assert_eq!(
            reason.utf().unwrap(),
            "Could not save your character. Reconnect to retry."
        );
        let mut reconnect = make_session(&mut game, 4);
        handle_connected(&sender, peer, &mut reconnect, &data, &mut game, connect).unwrap();
        assert!(reconnect.joined);
        assert!(game.inventory.store().get(&profile).is_some());
    }

    /// Feed `handle_connected` the three packets that open the join handshake
    /// and read back what the server sends, in order.
    #[test]
    fn restored_profiles_can_relay_voice_only_after_player_connect() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let config = ServerConfig::default();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut sessions = HashMap::new();
        let mut clients = Vec::new();
        for (id, name) in [(0, "peer"), (4, "porter")] {
            let client = UdpSocket::bind("127.0.0.1:0").unwrap();
            client.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
            let peer = client.local_addr().unwrap();
            let login = Login::decode(&login_payload(name)).unwrap();
            game.login_account(id, peer.ip(), &login).unwrap();
            game.prepare_character(id, name, 0, &[], &[], &[]).unwrap();
            let at = (10640.5, 9463.5, 0.0);
            assert!(game.player_ready(id, at));
            game.session_gone(id);

            let mut session = Session::new(Connection::new(peer, 1, 1492), id);
            session.username = game.login_account(id, peer.ip(), &login).unwrap();
            session.bootstrap_sent = true;
            session.state = SessionState::Loading;
            session.checksum = checksum::Comparison::matched();
            handle_connected(&socket, peer, &mut session, &data, &mut game, vec![44, 0, 0, 0, 0]).unwrap();
            let load = AppPacket::message(PacketType::LoadPlayerProfile, &[0]);
            handle_connected(&socket, peer, &mut session, &data, &mut game, load).unwrap();
            assert_eq!(session.restored_position, Some((0, at)));
            assert!(session.voice_open && !session.joined);
            sessions.insert(peer, session);
            clients.push(client);
        }
        let peer = clients[0].local_addr().unwrap();
        let mut transport = Connection::new(socket.local_addr().unwrap(), 1, 1492);
        let frame = [47, 1, 0, 0, 0, 0, 0, 42];
        let mut send = |sessions: &mut HashMap<SocketAddr, Session>, game: &mut game::Game| {
            transport.send_unreliable(&clients[0], &frame).unwrap();
            let mut buf = [0; 1500];
            let (len, _) = socket.recv_from(&mut buf).unwrap();
            handle_datagram(&socket, &config, sessions, &data, game, peer,
                &buf[..len], Instant::now(), None, None).unwrap();
            while let Ok(len) = clients[1].recv(&mut buf) {
                if nec_raknet::decode_connected_packets(&buf[..len]).unwrap_or_default()
                    .iter().any(|p| p.payload == frame) {
                    return true;
                }
            }
            false
        };
        assert!(!send(&mut sessions, &mut game));
        for (&addr, session) in &mut sessions {
            let join = AppPacket::message(PacketType::PlayerConnect, &[0, 13]);
            handle_connected(&socket, addr, session, &data, &mut game, join).unwrap();
            assert!(session.joined);
        }
        assert!(send(&mut sessions, &mut game));
    }

    #[test]
    fn coop_profile_scan_before_connect_preserves_primary_and_saved_slot() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = receiver.local_addr().unwrap();
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let login = nec_proto::Login::decode(&login_payload("keeper")).unwrap();
        game.login_account(0, peer.ip(), &login).unwrap();
        game.prepare_character(0, "keeper", 0, &[], &[], &[]).unwrap();
        let first = (10640.5, 9463.5, 0.0);
        let second = (10645.5, 9462.5, 0.0);
        assert!(game.player_ready(0, first));
        game.prepare_character(1, "keeper", 1, &[], &[], &[]).unwrap();
        game.stage_local(0, 1, 1, second);
        game.reserve_local(0, 1, "localtwo".into(), (second.0, second.1), 13).unwrap();
        game.enter_local(0, 1, 13).unwrap();
        game.session_gone(0);

        game.login_account(4, peer.ip(), &login).unwrap();
        let mut session = Session::new(Connection::new(peer, 0, 1492), 4);
        session.username = "keeper".into();
        session.state = SessionState::Connected;
        session.bootstrap_sent = true;
        for slot in 0..=2 {
            let msg = AppPacket::message(PacketType::LoadPlayerProfile, &[slot]);
            handle_connected(&sender, peer, &mut session, &data, &mut game, msg).unwrap();
            assert_eq!(session.restored_position, Some((0, first)));
        }
        assert_eq!(game.local_player(4, 1), None);
        assert_eq!(game.connection_owner(5), 4);
        assert_eq!(game.saved_local_alias(5, 1), "localtwo");
        assert_eq!(game.saved_local_alias(6, 2), "Player3");
        let unallocated = game.available_local(4, 2, "keeper", false);
        assert_eq!(unallocated, Some(6));
        game.reserve_local(4, 1, "localtwo".into(), (second.0, second.1), 13).unwrap();
        assert_eq!(game.enter_local(4, 1, 13).unwrap(), (5, second, "localtwo".into()));
    }

    #[test]
    fn the_join_handshake_is_answered_in_order() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = receiver.local_addr().unwrap();
        let mut session = Session {
            checksum: checksum::Comparison::default(),
            voice_open: false,
            stats: statistics::Subscription::default(),
            ping: ping::Monitor::default(),
            connection: Connection::new(peer, 0, 1492),
            state: SessionState::Connected,
            username: "Ada".to_owned(),
            bootstrap_sent: true,
            chunk_grid_width: DEFAULT_CHUNK_GRID_WIDTH,
            requests_seen: 0,
            chunks: ChunkQueue::new(),
            chunks_served: 0,
            placeholder_chunks: 0,
            ready_server_cells: HashSet::new(),
            map_object_cursor: 0,
            server_map_view: None,
            online_id: 3,
            joined: false,
            respawn: None,
            spawn: FALLBACK_LOCATION,
            previous_spawn: None,
            restored_position: None,
            latest_player_update: None,
            movement_pacing: None,
            vehicle_pacing: None,
        };
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        game.login_account(
            3,
            peer.ip(),
            &nec_proto::Login::decode(&login_payload("Ada")).unwrap(),
        )
        .unwrap();
        game.prepare_character(3, "Ada", 0, &[], &[], &[]).unwrap();
        session.checksum = checksum::Comparison::matched();
        let mut handle = |kind: PacketType, payload: &[u8]| {
            let message = AppPacket::message(kind, payload);
            handle_connected(&sender, peer, &mut session, &data, &mut game, message).unwrap();
        };
        handle(PacketType::LoginQueueDone, &7_458_i64.to_be_bytes());
        let mut time_sync = Vec::new();
        time_sync.extend_from_slice(&0x143f_d0dd_4e50_i64.to_be_bytes());
        time_sync.extend_from_slice(&0_i64.to_be_bytes());
        handle(PacketType::TimeSync, &time_sync);
        handle(PacketType::PlayerConnect, &[0, 25]);
        // A second PlayerConnect must not repeat the join.
        handle(PacketType::PlayerConnect, &[0, 25]);
        assert_eq!(session.chunk_grid_width, 20, "range is clamped to 12..=20");

        let mut received = Vec::new();
        let mut buffer = [0u8; 2_048];
        while let Ok(length) = receiver.recv(&mut buffer) {
            for packet in nec_raknet::decode_connected_packets(&buffer[..length]).unwrap() {
                let app = AppPacket::decode(&packet.payload).unwrap();
                received.push((app.kind, app.payload.to_vec()));
            }
        }
        let kinds: Vec<PacketType> = received.iter().map(|(kind, _)| *kind).collect();
        use PacketType::*;
        assert_eq!(
            kinds,
            [
                LoginQueueDone,
                TimeSync,
                InitPlayerChat,
                PlayerJoinChat,
                AddChatTab,
                PlayerJoinChat,
                AddChatTab,
                PlayerJoinChat,
                AddChatTab,
                PlayerJoinChat,
                AddChatTab,
                PlayerJoinChat,
                AddChatTab,
                PlayerConnectedToChat,
                ConnectedPlayer,
                PlayerRole,
                ServerMap,
                SyncClock,
                ClimateManagerPacket,
                MetaData,
                Weather,
                SyncPuddles,
            ]
        );
        assert_eq!(received[0].1, [0; 8], "LoginQueueDone carries i64 0");
        let echoed = join::TimeSync::decode(&received[1].1).unwrap();
        assert_eq!(echoed.client_time, 0x143f_d0dd_4e50, "clientTime is echoed");
        assert!(echoed.server_time > 0, "serverTime is the server's clock");
        assert_eq!(
            received[16].1[9], 25,
            "ServerMap keeps the stock client grid width"
        );
        assert_eq!(&received[15].1[..2], &3i16.to_be_bytes());
        let connected = &received[14].1;
        assert_eq!(connected[..2], [0xff, 0xff], "the -1 form");
        assert_eq!(connected[2..5], [0, 0, 3], "playerIndex 0, onlineId 3");
        assert_eq!(
            received[16].1.len(),
            10 + 16 + 4,
            "grid width 25 -> 4 x 4 cells plus corrupt chunk count"
        );
    }

    #[test]
    fn teleport_sends_its_destination_map_before_population_updates() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let peer = client.local_addr().unwrap();
        let mut session = Session::new(Connection::new(peer, 0, 1492), 1);
        session.joined = true;
        session.server_map_view = Some(ServerMapView {
            slot: 0,
            width: 13,
            corrupt: Default::default(),
            last: None,
        });
        let mut sessions = HashMap::from([(peer, session)]);
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let destination = (10686.5, 10265.5);
        let expected = [
            (
                PacketType::Teleport,
                nec_proto::command::encode_teleport(1, destination.0, destination.1, 0.0),
            ),
            (
                PacketType::ServerMap,
                join::encode_server_map(0, (10686, 10265), 13, false),
            ),
            (
                PacketType::ZombieDeleteOnClient,
                nec_proto::zombie::IdList(vec![7, 8]).encode(),
            ),
        ];
        for (kind, payload) in [&expected[0], &expected[2]] {
            game.outbox.push(game::Outgoing {
                target: game::Target::Player(1),
                kind: *kind,
                payload: payload.clone(),
                ordered_with_profile: false,
            });
        }
        flush(&server, &mut sessions, &mut game, None).unwrap();
        let mut buffer = [0; 1500];
        for (kind, payload) in expected {
            let size = client.recv(&mut buffer).unwrap();
            let frames = nec_raknet::decode_connected_packets(&buffer[..size]).unwrap();
            let packet = AppPacket::decode(&frames[0].payload).unwrap();
            assert_eq!(packet.kind, kind);
            assert_eq!(packet.payload, payload);
        }
    }

    #[test]
    fn failed_chunk_reports_corruption_without_sending_flat_terrain_and_recovers() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut session = Session::new(Connection::new(receiver.local_addr().unwrap(), 0, 1492), 1);
        session.server_map_view = Some(ServerMapView {
            slot: 0, width: 9, corrupt: Default::default(), last: None,
        });
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let req = chunk::ChunkRequest { request_number: 19, wx: 1344, wy: 1178, crc: 0 };
        let center = (10_757, 9_427);
        let mut buffer = [0; 2048];
        let mut next = || {
            let n = receiver.recv(&mut buffer).unwrap();
            let frames = nec_raknet::decode_connected_packets(&buffer[..n]).unwrap();
            let p = AppPacket::decode(&frames[0].payload).unwrap();
            (p.kind, p.payload.to_vec())
        };
        let failed = ChunkLookup::Failed("test read error".into());
        send_loaded_chunk(&sender, &mut session, &data, &mut game, req, &failed).unwrap();
        assert_eq!(next(), (PacketType::NotRequiredInZip, vec![0,0,0,1,0,0,0,19,2]));
        assert_eq!((session.chunks_served, session.placeholder_chunks), (0, 0));
        assert!(session.ready_server_cells.is_empty());
        send_session_server_map(&sender, &mut session, center).unwrap();
        let (kind, body) = next();
        assert_eq!(kind, PacketType::ServerMap);
        assert_eq!(&body[14..], &[0,0,0,1,0x05,0x40,0x04,0x9a]);
        send_session_server_map(&sender, &mut session, (11_024, 9_427)).unwrap();
        assert_eq!(&next().1[14..], &[0; 4]);
        let repaired = ChunkLookup::Chunk(nec_world::Chunk {
            wilderness: false, squares: Vec::new(), unresolved: 0, intensity: 0,
        });
        send_loaded_chunk(&sender, &mut session, &data, &mut game, req, &repaired).unwrap();
        assert_eq!(next().0, PacketType::SentChunk);
        assert!(session.server_map_view.as_ref().unwrap().corrupt.is_empty());
        assert_eq!((session.chunks_served, session.placeholder_chunks), (1, 0));
    }

    #[test]
    fn server_map_repeats_only_for_changed_cells_or_a_changed_origin() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = receiver.local_addr().unwrap();
        let mut session = Session::new(Connection::new(peer, 0, 1492), 1);
        session.server_map_view = Some(ServerMapView {
            slot: 0,
            width: 9,
            corrupt: Default::default(),
            last: None,
        });
        let data = empty_game_data();
        let mut game = game::Game::new(data.inventory(Box::new(MemoryStore::new()), 1));
        let mut buffer = [0u8; 2_048];
        let mut next_map = || loop {
            let length = receiver.recv(&mut buffer).unwrap();
            for frame in nec_raknet::decode_connected_packets(&buffer[..length]).unwrap() {
                if let Ok(packet) = AppPacket::decode(&frame.payload) {
                    if packet.kind == PacketType::ServerMap {
                        return packet.payload.to_vec();
                    }
                }
            }
        };
        let center = (10_757, 9_427);
        send_session_server_map(&sender, &mut session, center).unwrap();
        let before = next_map();
        assert_eq!(before, join::encode_server_map(0, center, 9, false));
        let nearby = chunk::ChunkRequest {
            request_number: 1,
            wx: 1340,
            wy: 1178,
            crc: 0,
        };
        send_loaded_chunk(
            &sender,
            &mut session,
            &data,
            &mut game,
            nearby,
            &ChunkLookup::NoMap,
        )
        .unwrap();
        send_session_server_map(&sender, &mut session, (center.0 + 1, center.1)).unwrap();
        assert!(session.ready_server_cells.is_empty());
        let car = chunk::ChunkRequest {
            request_number: 2,
            wx: 1344,
            ..nearby
        };
        let real = ChunkLookup::Chunk(nec_world::Chunk {
            wilderness: false,
            squares: Vec::new(),
            unresolved: 0,
            intensity: 0,
        });
        send_loaded_chunk(&sender, &mut session, &data, &mut game, car, &real).unwrap();
        send_session_server_map(&sender, &mut session, center).unwrap();
        let loaded = next_map();
        assert_eq!(&loaded[..10], &before[..10]);
        assert_eq!(&loaded[10..14], &[0, 0, 0, 1]);
        assert_eq!(&loaded[14..], &[0; 4]);

        let after_teleport = (11_024, 9_427);
        send_session_server_map(&sender, &mut session, after_teleport).unwrap();
        assert_eq!(
            next_map(),
            join::encode_server_map(0, after_teleport, 9, false)
        );
    }

    fn empty_game_data() -> GameData {
        GameData {
            game_map: DEFAULT_GAME_MAP.to_owned(),
            spawn_regions: Vec::new(),
            world: std::sync::Arc::new(nec_game::WorldMap::empty()),
            tile_overlays: Default::default(),
            items: Default::default(),
            loot: Default::default(),
            population: Default::default(),
            condition: Default::default(),
            vehicles: Default::default(),
            outfit_items: Default::default(),
            key_names: Default::default(),
            world_dictionary: Vec::new(),
            summary: String::new(),
        }
    }

    fn login_payload(username: &str) -> Vec<u8> {
        let mut payload = Vec::new();
        for field in [username, game::FIXTURE_VERIFIER, "42.23.0"] {
            nec_proto::services::put_utf(&mut payload, field);
        }
        payload.extend(1_i32.to_be_bytes());
        payload
    }

    fn hex(value: &str) -> Vec<u8> {
        (0..value.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
            .collect()
    }
}
