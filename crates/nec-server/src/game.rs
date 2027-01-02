//! The M4 packets: inventory transactions, container contents and object state.
//!
//! Handlers here do not send anything themselves. They decide what should be
//! said and to whom and queue it in [`Game::outbox`]; the server loop delivers
//! the queue once it holds the session table. That keeps a handler that was given
//! one session able to tell another.

use std::net::SocketAddr;
use std::time::Instant;

mod action_classes;
mod animal_fixtures;
mod animals;
mod attachments;
pub use animals::AnimalRules;
mod building_keys;
mod special_buildings;
pub(crate) mod story_clutter;
mod outdoor;
mod debug_story;
mod zone_stories;
mod stashes;
mod climate;
mod drying;
mod farming;
mod shared_data;
mod container_labels;
mod fall_history;
mod fire;
mod firearms;
mod fishing;
mod floor_blood;

#[derive(Clone, Copy, PartialEq)]
enum StoryBodyKind<'a> {
    CrashVictim(Option<i32>, Option<i32>, Option<&'a outdoor::CrashKeyStyle>),
    Burnt,
    Skeleton,
    Devoured,
    Marked(u8),
    RoadVictim { marks: u8, crawler_chance: u8 },
    Bathroom(u8),
    Dressed(u8, i32),
    Worn(u8, Option<i32>),
    Human,
    Personal,
    Shop,
    Safehouse,
    Room,
}
mod wall_blood;
mod compost;
mod painting;
mod foraging;
mod replenishment;
mod room_discovery;
mod erosion_cells;
mod generators;
mod chargers;
mod health;
mod item_stats;
mod item_placement;
mod heavy_item;
mod landing;
mod projectiles;
mod effect_delivery;
mod swing_preview;
pub use farming::FarmRules;
mod services;
mod variables;
mod safety;
#[cfg(test)]
pub(crate) const FIXTURE_VERIFIER: &str = services::FIXTURE_VERIFIER;
mod medical;
mod plumbing;
mod reanimation;
mod corpse_drag;
mod corpse_expiry;
#[allow(dead_code)]
mod ordinary_zombies;
mod temporal_population;
mod region;
mod helicopter;
mod sounds;
mod stoves;
mod room_lights;
mod lamps;
mod placement;
mod laundry;
mod televisions;
mod topology;
mod vehicles;
pub use vehicles::VehicleRules;

use nec_game::inventory::{prepare_human_corpse_inventory, Audience, Change, Inventory, Reject};
use nec_game::object_state;

use nec_game::transaction::Transactions;
use nec_persist::CorpseSquare;
use nec_proto::inventory::{
    self, ContainerId, ItemTransaction, RequestItemsForContainer, TransactionState,
};
use nec_proto::lifecycle::{HitTarget, PlayerHit, PlayerHitEntry, SafetyState};
use nec_proto::map_object::WindowSync;
use nec_proto::player_state::{ClimbEdge, Seating, VerticalClimb, WindowAction, WindowClimb};
use nec_proto::timed_action::{duration_ms, NetTimedAction, ObjectRef};
use nec_proto::PacketType;
use nec_world::ObjectClass;

/// A timed action the server has accepted and will finish with `Done`.
#[derive(Debug, Clone, PartialEq)]
struct PendingAction {
    due_ms: u64,
    online_id: i16,
    id: i8,
    timing_scale: f64,
    /// What the server does at the deadline before it says `Done`.
    effect: Effect,
}

#[derive(Clone, Copy)]
struct PendingPlayerDeath {
    killer: (i16, u8),
    angle: f32,
    fall_on_front: bool,
    retry_at_ms: u64,
}

enum PlayerSeating {
    Ground,
    Furniture(Vec<u8>),
}

struct ActiveClimb {
    kind: ActiveClimbKind,
    enter: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveClimbKind {
    Edge { edge: ClimbEdge, wall: bool },
    Vertical(VerticalClimb),
    Window,
    RopeEdge(ClimbEdge),
}

impl PlayerSeating {
    fn kind(&self) -> Seating {
        match self {
            Self::Ground => Seating::Ground,
            Self::Furniture(_) => Seating::Furniture,
        }
    }
}

struct PendingZombieDeath {
    knife: Option<i32>,
    zombie: i16,
    position: (f32, f32, i8),
    killer: i16,
    angle: f32,
    retry_at_ms: u64,
    extra: Vec<nec_persist::StoreWrite>,
}

#[derive(Debug, Clone, PartialEq)]
enum Effect {
    CorpseDrag(corpse_drag::Job),
    /// A door: the toggle is in `complete()`, which runs on the server (6f).
    ToggleDoor(ObjectRef),
    ToggleCurtain(ObjectRef),
    Sheet(topology::Sheet),
    Window(topology::WindowJob),
    WindowRope(topology::WindowRope),
    DoorLock(ObjectRef, bool),
    /// `ISEquipWeaponAction.complete()` (6c6): set the hand and tell the others.
    /// `ISUnequipAction.complete()` (6c8).
    Unequip {
        item: i32,
        placement_follows: bool,
    },
    Equip {
        item: i32,
        primary: bool,
        two_hands: bool,
    },
    /// `ISWearClothing.complete()`: put an owned item in its script's worn slot.
    Wear {
        item: i32,
    },
    Makeup(medical::makeup::Job),
    Grooming(medical::grooming::Job),
    ClothingExtra(medical::clothing_extra::Job),
    AttachHotbar(attachments::AttachHotbar),
    Health(medical::Job),
    Fitness(health::fitness::Job),
    Rest { animated: bool, deadline: u64 },
    WakeOther(i16),
    Laundry(medical::laundry::Job),
    Consolidate(medical::consolidate::Job),
    Extinguish(medical::extinguish::Job),
    StopAlarm(sounds::StopAlarm),
    TakeWater(medical::take_water::Job),
    TakeFuel(vehicles::PumpFill),
    ReadMap(ContainerId, i32),
    PlaceTrap(projectiles::placement::Placement),
    TakeTrap((i32,i32)),
    FluidTransfer(medical::fluid_transfer::Job),
    FluidEmpty(medical::fluid_transfer::EmptyJob),
    DressingCraft(medical::dressing_craft::Job),
    Craft(medical::crafting::Job),
    AddIngredient(medical::evolved::Job),
    DryingSlot(drying::SlotJob),
    ToggleStove((i32, i32, i32, i16)),
    ToggleLight(ObjectRef, i32),
    LaundryAppliance(laundry::Job),
    Pillar(topology::pillar::Job),
    ReadCraftBook(medical::crafting::ReadJob),
    Vehicle(vehicles::Job),
    Farm(farming::Job),
    Fishing(fishing::Job),
    Paint(painting::Job),
    Compost(compost::Job),
    Forage(foraging::Pickup),
    LandTrap(topology::land_traps::Job),
    RemoveVine(topology::grass::Vines),
    ClearAshes(topology::ashes::Job),
    Gather(topology::gather::Job),
    Soil(topology::soil::Job),
    Grave(topology::graves::Action),
    Dump(medical::dump::Job),
    CarriedRepair(vehicles::CarriedRepair),
    Tailor(health::armor::tailoring::Job),
    FieldTool(animals::field_tools::Job),
    RemoveGrass(topology::grass::Job),
    ChopTree(topology::trees::Job),
    Plug(topology::cold::Plug),
    Animal(animals::Job),
    Fire(fire::Job),
    Firearm(firearms::Job),
    Device(televisions::Job),
    Generator(generators::Job),
    PlaceItem(item_placement::Job),
    EquipHeavy(heavy_item::Job),
    Charger(chargers::Job),
    Lamp(lamps::Job),
    BuildEdit(topology::EditJob),
    Plumb(plumbing::Job),
    EmptyCollector(plumbing::EmptyCollector),
    AmphoraLid(plumbing::AmphoraLid),
    DispenserSwap(topology::DispenserSwap),
    PlacePipedFixture(topology::FixturePlacement),
    PickUpPipedFixture(topology::FixturePickup),
    RotateFurniture(topology::FixturePickup, String),
    /// A window: the client toggles in `perform()` and reports with `SyncIsoObject`;
    /// the server has nothing to do but say `Done`.
    None,
}

/// Who a queued packet is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A specific connection even before in-world join.
    Connection(i16),
    /// The connection a packet arrived on.
    Peer(SocketAddr),
    /// The connection whose player has this online id.
    Player(i16),
    /// Every joined connection except this one (a relay of what it just sent).
    Others(SocketAddr),
    /// Every joined connection except the one whose player has this online id.
    OthersOfPlayer(i16),
    /// Every joined connection. There is no spatial index yet, so "everyone near
    /// a square" is everyone.
    Near,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    pub target: Target,
    pub kind: PacketType,
    pub payload: Vec<u8>,
    /// Deliver this part of a player baseline after its ConnectedPlayer on the same stream.
    pub ordered_with_profile: bool,
}

fn worn_indices(
    items: &[nec_proto::item::ItemRecord],
    worn: &[nec_proto::equip::WornGarment],
) -> Vec<(String, i16)> {
    garment_indices(items, worn.iter())
}

fn saved_worn_indices(
    items: &[nec_proto::item::ItemRecord],
    worn: &[nec_proto::equip::WornGarment],
) -> Vec<(String, i16)> {
    // IsoPlayer.save uses object identity. A replacement with the same ID
    // has no link to the old worn instance until it is explicitly worn.
    garment_indices(items, worn.iter().filter(|garment| !garment.detached))
}

fn garment_indices<'a>(
    items: &[nec_proto::item::ItemRecord],
    worn: impl Iterator<Item = &'a nec_proto::equip::WornGarment>,
) -> Vec<(String, i16)> {
    let saved = nec_proto::item::saved_order(items);
    worn
        .filter_map(|garment| {
            let index = saved.iter().position(|item| item.id() == garment.item_id)?;
            Some((garment.location.clone(), i16::try_from(index).ok()?))
        })
        .collect()
}

fn worn_garment(
    item: &nec_proto::item::ItemRecord,
    item_type: &str,
    location: &str,
) -> nec_proto::equip::WornGarment {
    let visual = item.visual();
    let tint = visual
        .as_ref()
        .and_then(|value| value.tint)
        .map_or([1.0; 4], |[r, g, b]| {
            [
                f32::from(r) / 255.0,
                f32::from(g) / 255.0,
                f32::from(b) / 255.0,
                1.0,
            ]
        });
    nec_proto::equip::WornGarment {
        item_id: item.id(),
        detached: false,
        item_type: item_type.to_owned(),
        location: location.to_owned(),
        // ItemVisual and SyncClothingPacket.ItemDescription use -1
        // for an unset index. Zero selects the first texture.
        texture_choice: visual
            .as_ref()
            .and_then(|value| value.texture_choice)
            .map_or(-1, i32::from),
        base_texture: visual
            .as_ref()
            .and_then(|value| value.base_texture)
            .map_or(-1, i32::from),
        tint,
    }
}

/// A joining player's id, the box it keeps free of new zombies, and when that ends.
type SpawnGuard = (i16, SpawnArea, Option<u64>);

#[derive(Clone, Copy)]
struct SpawnArea {
    bounds: (i32, i32, i32, i32),
    building: Option<nec_world::BuildingId>,
    room: Option<((i32, i32), usize)>,
}

impl SpawnArea {
    fn contains(self, map: Option<&nec_world::WorldMap>, x: i32, y: i32, z: i32) -> bool {
        let (x0, y0, x1, y1) = self.bounds;
        x >= x0 && x <= x1 && y >= y0 && y <= y1
            && self.building.is_none_or(|building| {
                map.and_then(|map| map.building_id_at(x, y, z)) == Some(building)
            })
            && self.room.is_none_or(|room| map.and_then(|map| map.room_id_at(x, y, z)) == Some(room))
    }
}

/// How long a joining player's building stays free of new zombies (`counter + 10000`, 6b).
pub const SPAWN_GRACE_MS: u64 = 10_000;
/// The margin around the building's bounding box for `PlayerSpawnZombieRemoval = 1` (6b).
pub const SPAWN_MARGIN: i32 = 15;

/// `Bite.flags` bit 4, `biteDefended` (6c2): the bite did not land.
const BITE_DEFENDED: i16 = 4;

/// The stock hit path reduces melee damage to 15%.
const MELEE_DAMAGE_MULTIPLIER: f32 = 0.15;
/// Back off between corpse writes if the save is temporarily unavailable.
const CORPSE_SAVE_RETRY_MS: u64 = 1_000;
/// The `CharacterID` type bytes seen in captures: a player is 1, a zombie 2.
const CHARACTER_PLAYER: u8 = 1;
const CHARACTER_ZOMBIE: u8 = 2;

enum PlayerSafety {
    Forced(bool),
    Restored(bool),
    Toggle { was_enabled: bool, due_ms: u64 },
}

struct PendingPublication {
    result: nec_persist::CommitResult,
    publish: Box<dyn FnOnce(&mut Game, std::io::Result<()>)>,
    corpse_fill: bool,
}

pub struct Game {
    pub checksum_index: Option<crate::checksum::Index>,
    pub client_mods: Vec<String>,
    effect_delivery: effect_delivery::Delivery,
    swing_previews: std::collections::HashMap<i16, swing_preview::Receiver>,
    zombie_impact_session: Option<u64>,
    projectile_flights: Option<nec_game::thrown::FlightLedger>,
    next_projectile_ms: u64,
    next_projectile_sensor_ms: u64,
    projectile_trap_clocks: std::collections::HashMap<i32, f64>,
    last_projectile_throw: std::collections::HashMap<i16, u64>,
    services: services::Services,
    vehicles: vehicles::Vehicles,
    climate: climate::Climate,
    erosion_clock: Option<climate::ErosionClock>,
    topology: topology::Topology,
    craft_catalog: nec_game::craft_content::Catalog,
    craft_bench_claims: std::collections::BTreeMap<i64, medical::crafting::BenchClaim>,
    plumbing_sources: std::collections::HashMap<
        ObjectRef,
        (plumbing::FixtureIdentity, plumbing::CollectorSource),
    >,
    farming: farming::Farming,
    fishing: fishing::Fishing,
    foraging: Option<foraging::Foraging>,
    discovery: room_discovery::Discovery,
    replenishment: replenishment::Schedule,
    container_labels: std::collections::HashMap<String, nec_proto::table::Table>,
    pub(crate) storage_overlays: nec_game::tile_overlays::ContainerOverlays,
    animals: animals::Animals,
    loaded_server_cells: std::collections::HashSet<(i32, i32)>,
    floor_checked_chunks: std::collections::HashSet<(i32, i32)>,
    erosion_cells: erosion_cells::Cells,
    animal_fixtures: animal_fixtures::Fixtures,
    fires: fire::Fires,
    helicopter: helicopter::Helicopter,
    ambient_rng: nec_game::loot::Rng,
    sounds: sounds::Sounds,
    pub(crate) shutdown_requested: bool,
    pub chunk_cache: crate::chunk_cache::ChunkCache,
    pub inventory: Inventory,
    pub transactions: Transactions,
    pub outbox: Vec<Outgoing>,
    timed: Vec<PendingAction>,
    generator_drops: Vec<generators::PendingDrop>,
    /// Where each player last said it was (`PlayerUpdate*`).
    positions: std::collections::HashMap<i16, (f32, f32, f32)>,
    sneaking_players: std::collections::HashSet<i16>,
    /// The (observer, player) pairs that have received a remote character.
    remote_players: std::collections::HashSet<(i16, i16)>,
    latest_player_motion: std::collections::HashMap<i16, Vec<u8>>,
    /// Players whose character is dead: not a candidate for zombie ownership, and their
    /// `PlayerUpdate`s (a late one may still arrive) are ignored until the account
    /// creates a new character.
    dead: std::collections::HashSet<i16>,
    // Same-connection replacement only. A dead character has no live position.
    death_squares: std::collections::HashMap<i16, (i32, i32, i32)>,
    /// The account name of each connected player (a command may name one).
    speak_colours: std::collections::HashMap<i16, [f32; 3]>,
    synced_variables: std::collections::HashMap<i16, std::collections::BTreeMap<String, String>>,
    names: std::collections::HashMap<i16, String>,
    /// The outfits' items and names, for what a zombie's corpse holds (6c7).
    outfits: Option<(
        std::sync::Arc<nec_game::outfit_items::OutfitItems>,
        nec_game::outfit_table::OutfitTable,
    )>,
    zombie_appearances:
        std::collections::HashMap<i16, (i32, nec_game::outfit_items::OutfitAppearance)>,
    appearance_rng: nec_game::loot::Rng,
    key_rng: nec_game::loot::Rng,
    pub key_names: nec_game::building_keys::KeyNames,
    map: Option<std::sync::Arc<nec_world::WorldMap>>,
    pending_stashes: Option<std::collections::BTreeSet<String>>,
    visited_rooms: std::collections::HashSet<((i32, i32), usize)>,
    zombie_keys: std::collections::HashMap<i16, nec_proto::item::ItemRecord>,
    // RandomizedWorldBase owns one carrier flag per registered road story.
    road_key_issued: std::collections::HashSet<nec_game::vehicle_content::RoadKind>,
    story_keys: std::collections::HashMap<i16, Vec<nec_proto::item::ItemRecord>>,
    /// Last ten-minute world clock interval processed for equipped lights.
    light_interval: Option<i64>,
    /// DrainableComboItem.lastUpdateMinutes is transient and per item.
    light_clocks: std::collections::HashMap<i16, std::collections::HashMap<i32, attachments::LightClock>>,
    light_updates: std::collections::HashSet<i16>,
    /// What each character holds: `(primary, secondary)` item ids, `-1` for an empty hand.
    hands: std::collections::HashMap<i16, (i32, i32)>,
    /// The garments each character wears, for `SyncClothing`.
    worn_garments: std::collections::HashMap<i16, Vec<nec_proto::equip::WornGarment>>,
    attachment_locations: Vec<String>,
    player_attachments: std::collections::HashMap<i16, Vec<(String, i32)>>,
    suppressed_hotbar_models: std::collections::HashSet<(i16, i32)>,
    completed_hotbar_attach: std::collections::HashMap<i16, (i8, i32)>,
    player_fall_on_front: std::collections::HashMap<i16, bool>,
    /// The player index (slot) each connection's character was created in: what the client's
    /// `ConnectionPlayer` fields name (a slot on the connection, 0 for a first character).
    locals: std::collections::HashMap<i16, services::coop::LocalPlayer>,
    transport_ids: std::collections::HashSet<i16>,
    next_online_id: i16,
    slots: std::collections::HashMap<i16, i16>,
    /// Per-player Safety after a toggle or an options reload. New players use the stock default.
    safety_toggles: std::collections::HashMap<i16, PlayerSafety>,
    safety_cooldowns: std::collections::HashMap<i16, u64>,
    delayed_exits: std::collections::HashMap<i16, safety::DelayedExit>,
    safety_zone_since: std::collections::HashMap<i16, u64>,
    /// What the last `ZombieList` (size) and relay (neighbour flag, any zombies) to each
    /// player looked like, so the log shows changes and not every refresh.
    logged_lists: std::collections::HashMap<i16, usize>,
    pub(crate) zombie_phase_us: [u64; 2],
    logged_syncs: std::collections::HashMap<i16, (bool, bool)>,
    /// Living players' body health, skin traits (thick, thin), descriptors and worn lists.
    bodies: std::collections::HashMap<i16, nec_game::body_damage::BodyHealth>,
    weight_progress: std::collections::HashMap<i16, nec_game::condition::WeightProgress>,
    health_sync: std::collections::HashMap<i16, [u64; 3]>,
    observed_skills: std::collections::HashMap<i16, medical::crafting::SkillLevels>,
    pending_exertion: Option<health::PendingExertion>,
    pending_contact: Option<health::Contact>,
    pending_appliances: Option<(u64, nec_game::inventory::PendingApplianceRefresh)>,
    pending_animal: Option<Box<animals::PendingAnimal>>,
    pending_publication: Option<PendingPublication>,
    zombie_sight: std::collections::HashMap<i16, health::ZombieSight>,
    corpse_sickness_rates: std::collections::HashMap<i16, f32>,
    corpse_expiry: corpse_expiry::Expiry,
    respirator_charge_sync: std::collections::HashMap<(i16, i32), u64>,
    reported_carry: std::collections::HashMap<i16, (i32, u8)>,
    reported_movement: std::collections::HashMap<i16, (f32, [f32; 5])>,
    player_seating: std::collections::HashMap<i16, PlayerSeating>,
    player_aiming_since: std::collections::HashMap<i16, (i32, u64, Option<nec_game::firearm_aim::AimRecovery>)>,
    player_aim_movement: std::collections::HashMap<i16, f32>,
    active_climbs: std::collections::HashMap<i16, ActiveClimb>,
    active_window_actions: std::collections::HashMap<i16, (WindowAction, Vec<u8>)>,
    // State and NetTimedAction can arrive in either order in the same datagram.
    pending_fitness_enter: std::collections::HashMap<i16, (u64, Vec<u8>)>,
    exercise_clock: health::fitness::ExerciseClock,
    fall_history: std::collections::HashMap<i16, fall_history::History>,
    firearm_spent: std::collections::HashMap<(i16, i32), nec_proto::firearm::SpentRounds>,
    pending_load_injuries: std::collections::HashMap<i16, Vec<nec_game::condition::LoadInjury>>,
    load_rng: nec_game::loot::Rng,
    chat_rng: nec_game::loot::Rng,
    medical: medical::MedicalViews,
    smoking_relaunch: std::collections::HashMap<i16, medical::consumption::SmokingRelaunch>,
    reanimations: reanimation::Reanimations,
    corpse_drags: corpse_drag::Drags,
    health_rules: nec_game::condition::Rules,
    experience: nec_game::experience::Rules,
    start: health::WorldStart,
    world_age: f64,
    lamp_minute: Option<i64>,
    draining_lamps: std::collections::BTreeSet<String>,
    /// Stock simulation seconds (24 per unpaused real second, sleep-scaled) since this process started.
    drying_clock: f64,
    drying_tick_clock: f64,
    drying_epoch: u64,
    last_condition_ms: u64,
    clock_fast_forward: bool,
    time_speed: f64,
    next_world_save_ms: u64,
    thermal_players: std::collections::HashMap<i16, health::thermal::Track>,
    garments: std::collections::HashMap<i16, Vec<nec_game::body_damage::Garment>>,
    visuals: std::collections::HashMap<i16, Vec<u8>>,
    bite_rng: nec_game::loot::Rng,
    melee_impact_rng: nec_game::loot::Rng,
    firearm_hit_rng: nec_game::loot::Rng,
    craft_wear_rng: nec_game::loot::Rng,
    stoves: stoves::Stoves,
    laundry_appliances: laundry::Machines,
    last_towel_update_ms: Option<u64>,
    active_wet_items: std::collections::HashSet<i32>,
    laundry_next_check: u64,
    pub(crate) tile_overlays: nec_game::tile_overlays::TileOverlays,
    story_zones: zone_stories::Index,
    pub(crate) clutter: story_clutter::Clutter,
    pub(crate) town_plants: nec_game::town_plants::TownPlants,
    pub(crate) radio: nec_game::radio::Radio,
    radios: televisions::RadioClock,
    toxic_buildings: std::collections::HashSet<nec_world::BuildingId>,
    generator_load_changes: std::collections::HashSet<(i32, i32, i32)>,
    sandbox: nec_game::population::Sandbox,
    // ItemPickerJava.InitSandboxLootSettings snapshots category rates at
    // world load. Live RemoveStoryLoot and removal-list edits are separate.
    canned_food_modifier: f32,
    pub(crate) live_population: std::sync::Arc<nec_game::population::Population>,
    descriptors: std::collections::HashMap<i16, Vec<u8>>,
    /// Each connection's `relevantRange` byte: its chunk grid width `/ 2 + 2`.
    relevant_ranges: std::collections::HashMap<i16, u8>,
    /// Which zombies exist and who simulates them (M5).
    pub zombies: nec_game::zombies::ZombieWorld,
    pending_zombie_deaths: Vec<PendingZombieDeath>,
    pending_player_deaths: std::collections::HashMap<i16, PendingPlayerDeath>,
    /// Chunks already populated (a chunk is populated once per run), the world seed the
    /// spawner draws from, and where the zombie id search resumes.
    spawned_chunks: std::collections::HashSet<(i32, i32)>,
    population_history: temporal_population::History,
    zombie_seed: u64,
    trashed_story_weight: Option<u32>,
    zombie_trim_relays: std::collections::BTreeMap<i16, std::collections::BTreeSet<i16>>,
    pub(crate) zombie_cull_selections: u64,
    pub(crate) statistics: crate::statistics::Snapshot,
    pub(crate) player_jumps: u64,
    pub(crate) zombie_updates: u64,
    next_zombie_trim_ms: u64,
    next_zombie_id: i16,
    spawn_counter: u64,
    pending_spawn_removals: std::collections::HashSet<(i16,u64)>,
    next_spawn_removal_retry_ms: u64,
    dirty_blood: floor_blood::DirtyBlood,
    next_ordinary_checkpoint_ms: u64,
    ordinary_checkpoint: ordinary_zombies::Checkpoint,
    /// Where a player just spawned, and until when no zombie is made there
    /// (`PlayerSpawns`, `M5-ZOMBIES.md` 6b): the box in squares and the clock time it ends.
    /// The player it is for; the clock time it ends, once the player has started playing
    /// (its first `PlayerUpdate`): the world is still loading before that.
    spawn_guards: Vec<SpawnGuard>,
    /// The save's outfit variant seeds (`z_outfits.bin`), sent as `ZombieOutfitDescriptors`.
    pub outfit_seeds: nec_game::outfit_table::OutfitSeeds,
    started: Instant,
    /// Keep a scripted series of ticks independent of host scheduling.
    #[cfg(test)]
    frozen_elapsed_ms: Option<u64>,
    /// Added to the clock; lets a test skip a transaction's duration.
    skew_ms: u64,
}

impl Game {
    pub fn new(inventory: Inventory) -> Self {
        let projectile_flights = match nec_game::thrown::FlightLedger::load(inventory.store()) {
            Ok(ledger) => Some(ledger),
            Err(error) => {
                eprintln!("projectile recovery failed: {error}");
                None
            }
        };
        let projectile_recovery_failed = projectile_flights.is_none();
        let world_age = health::load_world_age(&inventory);
        let reanimations = reanimation::Reanimations::load(&inventory);
        let entropy = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos() as u64);
        let mut game = Self {
            effect_delivery: effect_delivery::Delivery::default(),
            swing_previews: std::collections::HashMap::new(),
            zombie_impact_session: None,
            projectile_flights,
            next_projectile_ms: 100,
            next_projectile_sensor_ms: 1000,
            projectile_trap_clocks: std::collections::HashMap::new(),
            last_projectile_throw: std::collections::HashMap::new(),
            services: services::Services::default(),
            vehicles: vehicles::Vehicles::default(),
            climate: climate::Climate::seed(1, world_age),
            erosion_clock: None,
            topology: topology::Topology::default(),
            craft_catalog: nec_game::craft_content::Catalog::default(),
            craft_bench_claims: std::collections::BTreeMap::new(),
            plumbing_sources: std::collections::HashMap::new(),
            farming: farming::Farming::default(),
            fishing: fishing::Fishing::default(),
            foraging: None,
            discovery: Default::default(),
            replenishment: replenishment::Schedule::default(),
            container_labels: Default::default(),
            storage_overlays: Default::default(),
            animals: animals::Animals::default(),
            loaded_server_cells: std::collections::HashSet::new(),
            floor_checked_chunks: std::collections::HashSet::new(),
            erosion_cells: Default::default(),
            animal_fixtures: animal_fixtures::Fixtures::default(),
            fires: fire::Fires::default(),
            helicopter: helicopter::Helicopter::new(entropy),
            ambient_rng: nec_game::loot::Rng::new(entropy ^ 0xe516_4df2_1002_7619),
            sounds: sounds::Sounds::default(),
            shutdown_requested: projectile_recovery_failed,
            chunk_cache: Default::default(),
            inventory,
            transactions: Transactions::new(),
            checksum_index: None,
            client_mods: Vec::new(),
            outbox: Vec::new(),
            timed: Vec::new(),
            generator_drops: Vec::new(),
            positions: std::collections::HashMap::new(),
            sneaking_players: std::collections::HashSet::new(),
            remote_players: std::collections::HashSet::new(),
            latest_player_motion: std::collections::HashMap::new(),
            dead: std::collections::HashSet::new(),
            death_squares: std::collections::HashMap::new(),
            speak_colours: Default::default(),
            synced_variables: Default::default(),
            names: std::collections::HashMap::new(),
            outfits: None,
            zombie_appearances: std::collections::HashMap::new(),
            appearance_rng: nec_game::loot::Rng::new(1),
            key_rng: nec_game::loot::Rng::new(2),
            key_names: nec_game::building_keys::KeyNames::default(),
            map: None,
            pending_stashes: None,
            visited_rooms: std::collections::HashSet::new(),
            zombie_keys: std::collections::HashMap::new(),
            road_key_issued: std::collections::HashSet::new(),
            story_keys: std::collections::HashMap::new(),
            light_interval: None,
            light_clocks: Default::default(),
            light_updates: Default::default(),
            hands: std::collections::HashMap::new(),
            worn_garments: std::collections::HashMap::new(),
            attachment_locations: Vec::new(),
            player_attachments: std::collections::HashMap::new(),
            suppressed_hotbar_models: std::collections::HashSet::new(),
            completed_hotbar_attach: std::collections::HashMap::new(),
            player_fall_on_front: std::collections::HashMap::new(),
            locals: std::collections::HashMap::new(),
            transport_ids: Default::default(),
            next_online_id: 0,
            slots: std::collections::HashMap::new(),
            safety_toggles: std::collections::HashMap::new(),
            safety_cooldowns: Default::default(),
            delayed_exits: Default::default(),
            safety_zone_since: std::collections::HashMap::new(),
            logged_lists: std::collections::HashMap::new(),
            zombie_phase_us: [0; 2],
            logged_syncs: std::collections::HashMap::new(),
            bodies: std::collections::HashMap::new(),
            weight_progress: std::collections::HashMap::new(),
            health_sync: std::collections::HashMap::new(),
            observed_skills: std::collections::HashMap::new(),
            pending_exertion: None,
            pending_contact: None,
            pending_appliances: None,
            pending_animal: None,
            pending_publication: None,
            zombie_sight: std::collections::HashMap::new(),
            corpse_sickness_rates: std::collections::HashMap::new(),
            corpse_expiry: corpse_expiry::Expiry::default(),
            respirator_charge_sync: std::collections::HashMap::new(),
            reported_carry: std::collections::HashMap::new(),
            reported_movement: std::collections::HashMap::new(),
            player_seating: std::collections::HashMap::new(),
            player_aiming_since: std::collections::HashMap::new(),
            player_aim_movement: std::collections::HashMap::new(),
            active_climbs: std::collections::HashMap::new(),
            active_window_actions: std::collections::HashMap::new(),
            pending_fitness_enter: std::collections::HashMap::new(),
            exercise_clock: Default::default(),
            fall_history: std::collections::HashMap::new(),
            firearm_spent: std::collections::HashMap::new(),
            pending_load_injuries: std::collections::HashMap::new(),
            load_rng: nec_game::loot::Rng::new(entropy ^ 0x37c5_609a_8cd1_e44b),
            chat_rng: nec_game::loot::Rng::new(entropy ^ 0x925c_6f81_01ce_ce00),
            medical: medical::MedicalViews::default(),
            smoking_relaunch: std::collections::HashMap::new(),
            reanimations,
            corpse_drags: corpse_drag::Drags::default(),
            health_rules: nec_game::condition::Rules::default(),
            experience: nec_game::experience::Rules::default(),
            start: health::WorldStart::DEFAULT,
            world_age,
            lamp_minute: None,
            draining_lamps: Default::default(),
            drying_clock: 0.0,
            drying_tick_clock: 0.0,
            drying_epoch: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |d| d.as_nanos() as u64),
            last_condition_ms: 0,
            clock_fast_forward: false,
            time_speed: 1.0,
            next_world_save_ms: 2_000,
            thermal_players: std::collections::HashMap::new(),
            garments: std::collections::HashMap::new(),
            visuals: std::collections::HashMap::new(),
            bite_rng: nec_game::loot::Rng::new(entropy),
            melee_impact_rng: nec_game::loot::Rng::new(entropy ^ 0x4ab3_2880_526e_b19d),
            firearm_hit_rng: nec_game::loot::Rng::new(entropy ^ 0x2813_d5c4_27b9_e136),
            craft_wear_rng: nec_game::loot::Rng::new(entropy ^ 0x7ac9_123d_b4e0_6f51),
            stoves: Default::default(),
            laundry_appliances: Default::default(),
            last_towel_update_ms: None,
            active_wet_items: Default::default(),
            laundry_next_check: 0,
            tile_overlays: Default::default(),
            story_zones: Default::default(),
            clutter: Default::default(),
            town_plants: Default::default(),
            radio: Default::default(),
            radios: Default::default(),
            toxic_buildings: std::collections::HashSet::new(),
            generator_load_changes: std::collections::HashSet::new(),
            sandbox: nec_game::population::Sandbox::default(),
            canned_food_modifier: nec_game::population::Sandbox::default().loot_rates.canned_food(),
            live_population: Default::default(),
            descriptors: std::collections::HashMap::new(),
            relevant_ranges: std::collections::HashMap::new(),
            zombies: nec_game::zombies::ZombieWorld::new(),
            pending_zombie_deaths: Vec::new(),
            pending_player_deaths: std::collections::HashMap::new(),
            spawned_chunks: std::collections::HashSet::new(),
            population_history: Default::default(),
            zombie_seed: 0,
            trashed_story_weight: None,
            zombie_trim_relays: Default::default(),
            zombie_cull_selections: 0,
            statistics: Default::default(),
            player_jumps: 0,
            zombie_updates: 0,
            next_zombie_trim_ms: 0,
            next_zombie_id: 0,
            spawn_counter: 0,
            pending_spawn_removals: std::collections::HashSet::new(),
            next_spawn_removal_retry_ms: 0,
            dirty_blood: floor_blood::DirtyBlood::default(),
            next_ordinary_checkpoint_ms: 1000,
            ordinary_checkpoint: ordinary_zombies::Checkpoint::default(),
            spawn_guards: Vec::new(),
            outfit_seeds: nec_game::outfit_table::OutfitSeeds::generate(0),
            started: Instant::now(),
            #[cfg(test)]
            frozen_elapsed_ms: None,
            skew_ms: 0,
        };
        game.sample_carried_food_clock();
        game.restore_raised_zombies();
        game.restore_detached_corpses();
        game
    }

    fn now_ms(&self) -> u64 {
        let elapsed = self.started.elapsed().as_millis() as u64;
        #[cfg(test)]
        let elapsed = self.frozen_elapsed_ms.unwrap_or(elapsed);
        elapsed + self.skew_ms
    }

    pub(crate) fn advance_received_clock(&mut self) {
        if !self.write_pending() {
            self.advance_condition(self.now_ms());
        }
    }

    pub(crate) fn write_pending(&mut self) -> bool {
        self.resolve_world_writes(false) || self.exertion_pending()
    }

    fn after_commit(
        &mut self,
        result: nec_persist::CommitResult,
        publish: impl FnOnce(&mut Game, std::io::Result<()>) + 'static,
    ) {
        assert!(self.pending_publication.is_none());
        self.pending_publication = Some(PendingPublication {
            result, publish: Box::new(publish), corpse_fill: false,
        });
    }

    fn resolve_world_writes(&mut self, wait: bool) -> bool {
        if self.resolve_appliances(wait) {
            return true;
        }
        // Resuming one phase of the tick can enqueue the next phase.
        loop {
            let Some(write) = self.pending_publication.take() else {
                if self.pending_contact.is_none() {
                    break;
                }
                // A blocking fence (disconnect, save or dependent packet)
                // must still drain all admitted work without a network pump.
                if !wait && self.contact_needs_flush() {
                    return true;
                }
                self.finish_contact();
                continue;
            };
            let result = if wait {
                write.result.recv().ok()
            } else {
                match write.result.try_recv() {
                    Ok(result) => Some(result),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        self.pending_publication = Some(write);
                        return true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
                }
            };
            (write.publish)(self, result.unwrap_or_else(|| Err(std::io::Error::other("world writer stopped"))));
        }
        self.resolve_animals(wait)
    }

    // Resume exactly where the food transaction interrupted this tick.
    // Keep later simulation and transfers behind the durability boundary.
    fn resolve_appliances(&mut self, wait: bool) -> bool {
        let Some((now, refresh)) = self.pending_appliances.take() else { return false };
        match refresh.finish(&mut self.inventory, wait) {
            Ok(Some(refresh)) => {
                self.pending_appliances = Some((now, refresh));
                return true;
            }
            Ok(None) => {}
            Err(error) => eprintln!("m6: appliance process pass failed: {error:?}"),
        }
        self.tick_composters();
        self.finish_world_tick(now);
        false
    }

    fn push(&mut self, target: Target, kind: PacketType, payload: Vec<u8>) {
        self.outbox.push(Outgoing {
            target,
            kind,
            payload,
            ordered_with_profile: false,
        });
    }

    /// Prepare inventory and worn items for `CreatePlayer`. A dead slot stays
    /// inactive until its replacement finishes the in-game join.
    pub fn prepare_character(
        &mut self,
        online_id: i16,
        username: &str,
        slot: u8,
        worn: &[nec_proto::lifecycle::WornItemDesc],
        descriptor: &[u8],
        traits: &[String],
    ) -> Result<nec_game::inventory::CharacterStart, Reject> {
        self.prepare_character_at(online_id, username, slot, worn, descriptor, traits, None)
    }

    pub fn prepare_character_at(
        &mut self,
        online_id: i16,
        username: &str,
        slot: u8,
        worn: &[nec_proto::lifecycle::WornItemDesc],
        descriptor: &[u8],
        traits: &[String],
        spawn: Option<(i32, i32, i32)>,
    ) -> Result<nec_game::inventory::CharacterStart, Reject> {
        self.sample_carried_food_clock();
        self.inventory.player_joined(online_id, username, slot);
        let profession = nec_proto::survivor_desc_profession(descriptor);
        let spawn_items = self.spawn_items().to_owned();
        let name = nec_proto::survivor_desc_full_name(descriptor);
        let grants = spawn.zip(name.as_deref()).map(|((x, y, z), name)| {
            nec_game::inventory::CharacterGrants {
                name,
                profession: profession.as_deref().unwrap_or_default(),
                traits,
                starter_kit: self.sandbox_setting("StarterKit") == Some("true"),
                building: self.map.as_ref().and_then(|map| map.building_id_at(x, y, z)),
                world_seed: self.zombie_seed,
            }
        });
        let start = self.inventory.start_character_with_grants(online_id, worn, &spawn_items, grants)?;
        self.forget_medical_life(online_id);
        self.forget_player_fire_clock(online_id);
        self.forget_remote_player(online_id);
        self.reanimations.leave(online_id);
        self.effect_delivery.forget(online_id);
        // IsoPlayer starts each life with independent 120..254 RGB components.
        let colour = std::array::from_fn(|_| (120 + self.chat_rng.below(135)) as f32 / 255.0);
        self.speak_colours.insert(online_id, colour);
        self.synced_variables.remove(&online_id);
        self.names.insert(online_id, username.to_owned());
        self.hands.insert(online_id, (-1, -1));
        self.slots.insert(online_id, i16::from(slot));
        self.safety_cooldowns.remove(&online_id);
        self.safety_toggles.remove(&online_id);
        self.safety_zone_since.remove(&online_id);
        self.positions.remove(&online_id);
        self.last_projectile_throw.remove(&online_id);
        self.sneaking_players.remove(&online_id);
        let mut body = nec_game::body_damage::BodyHealth::default();
        body.condition.traits = traits.to_vec();
        // Stock applies the authored weight after installing the creation traits.
        // Later entries take precedence if a profile supplies conflicting traits.
        for (trait_name, weight) in [
            ("emaciated", 50.0),
            ("very underweight", 60.0),
            ("underweight", 70.0),
            ("overweight", 95.0),
            ("obese", 105.0),
        ] {
            if nec_game::condition::has_trait(&body.condition, trait_name) {
                body.condition.nutrition[4] = weight;
            }
        }
        let levels = self.experience.starting_levels(profession.as_deref(), traits);
        for (skill, level) in &levels {
            body.condition.set_skill_level(skill, *level as u8);
        }
        self.weight_progress.remove(&online_id);
        self.bodies.insert(online_id, body);
        let garments = self.inventory.garments(online_id, &start.worn);
        self.garments.insert(online_id, garments);
        let descriptor = nec_proto::player::survivor_desc_with_skill_boosts(descriptor, &levels)
            .unwrap_or_else(|| descriptor.to_vec());
        self.descriptors.insert(online_id, descriptor);
        let order = nec_proto::item::saved_order(&start.inventory.items);
        let garments = start
            .worn
            .iter()
            .filter_map(|(location, index)| {
                let item = order.get(usize::try_from(*index).ok()?)?;
                let info = self.inventory.catalog().info(item.registry_id())?;
                Some(worn_garment(item, &info.full_type, location))
            })
            .collect();
        self.worn_garments.insert(online_id, garments);
        self.restore_attachment_links(online_id, &start.inventory.items);
        self.player_fall_on_front.remove(&online_id);
        Ok(start)
    }

    pub fn can_respawn(&self, online_id: i16, slot: u8) -> bool {
        self.dead.contains(&online_id) && self.slots.get(&online_id) == Some(&i16::from(slot))
    }

    pub fn finish_respawn(&mut self, online_id: i16) {
        self.death_squares.remove(&online_id);
        self.dead.remove(&online_id);
        self.clear_population_view_reservation(online_id);
    }

    pub(crate) fn clear_population_view_reservation(&mut self, online_id: i16) {
        self.population_history.connect_areas.remove(&online_id);
    }

    fn safety_state(&self, online_id: i16) -> SafetyState {
        let cooldown = self.remaining_safety_cooldown(online_id) as f32 / 1000.0;
        let (was_enabled, due_ms) = match self.safety_toggles.get(&online_id) {
            None => return SafetyState { cooldown, ..SafetyState::default() },
            Some(&PlayerSafety::Restored(enabled)) => return SafetyState { enabled, cooldown, ..SafetyState::default() },
            Some(&PlayerSafety::Forced(enabled)) => {
                return SafetyState { enabled, last: false, cooldown, toggle: 0.0 };
            }
            Some(&PlayerSafety::Toggle { was_enabled, due_ms }) => (was_enabled, due_ms),
        };
        let clock = self.safety_zone_since.get(&online_id).copied().unwrap_or_else(|| self.now_ms());
        let remaining_ms = due_ms.saturating_sub(clock);
        SafetyState {
            enabled: remaining_ms == 0 && !was_enabled,
            last: was_enabled,
            toggle: remaining_ms as f32 / 1_000.0,
            cooldown,
        }
    }

    // SafetySystemManager.updateOptions leaves individual choices alone
    // when both options are enabled. Otherwise it cancels pending changes.
    fn reload_player_safety(&mut self) {
        if self.health_rules.pvp && self.health_rules.safety {
            return;
        }
        self.safety_toggles.clear();
        self.safety_cooldowns.clear();
        self.clear_saved_safety();
        for id in self.slots.keys().copied().collect::<Vec<_>>() {
            self.safety_toggles.insert(id, PlayerSafety::Forced(!self.health_rules.pvp));
            self.push(
                Target::Near,
                PacketType::ChangeSafety,
                self.safety_state(id).encode_update(id),
            );
        }
    }

    pub fn on_change_safety(&mut self, online_id: i16, payload: &[u8]) {
        // ChangeOption updates the server before ReloadOptions refreshes
        // the wheel. Stock Safety.isToggleAllowed still accepts a request
        // from the old menu when SafetySystem has just been disabled.
        if !self.health_rules.pvp || self.player_in_safety_zone(online_id) {
            return;
        }
        let slot = match SafetyState::decode_request(payload) {
            Ok(slot) => slot,
            Err(error) => {
                eprintln!("m6: invalid ChangeSafety from player {online_id}: {error}");
                return;
            }
        };
        if self.slots.get(&online_id) != Some(&slot) || self.dead.contains(&online_id) {
            return;
        }
        let current = self.safety_state(online_id);
        self.log_safety(online_id, "set");
        if self.health_rules.safety && (current.toggle != 0.0 || current.cooldown > 0.0) {
            return;
        }
        self.safety_toggles.insert(
            online_id,
            PlayerSafety::Toggle {
                was_enabled: current.enabled,
                due_ms: self.now_ms() + self.services.safety_toggle_ms(),
            },
        );
        eprintln!(
            "m6: player {online_id} toggled PvP safety to {}",
            !current.enabled
        );
        self.push(
            Target::Near,
            PacketType::ChangeSafety,
            self.safety_state(online_id).encode_update(online_id),
        );
    }

    /// `PlayerHit` (152): a swing (`M5-ZOMBIES.md` 6c4). Forward the accepted attack entries so
    /// nearby clients can play the attack and its reactions. For every `PlayerHitZombie` each
    /// `Hit`'s `hitDamage` (the client's number, authoritative, `0..=200`) is taken from the
    /// zombie's health; at zero or less the server's `die()` runs: the zombie leaves the
    /// registry and every client is sent `ZombieDeath` (53). A damage outside `0..=200` is
    /// discarded (6c4 says the server then rolls its own, which the spec does not describe: not
    /// done). Stagger and fall are relayed separately, without changing health.
    pub fn on_player_hit(&mut self, online_id: i16, payload: &[u8]) {
        self.process_player_hit(online_id, payload, false);
    }

    fn process_player_hit(&mut self, online_id: i16, payload: &[u8], contact: bool) {
        let start = self.outbox.len();
        let swing = match PlayerHit::decode(payload) {
            Ok(swing) => swing,
            Err(error) => {
                eprintln!(
                    "m5: PlayerHit from player {online_id} did not decode: {error}; {} bytes",
                    payload.len()
                );
                return;
            }
        };
        if !self.wire_player_is(online_id, swing.player) || self.dead.contains(&online_id) {
            eprintln!(
                "m5: PlayerHit from player {online_id} names player {}: ignored",
                swing.player
            );
            return;
        }
        let held = self.combat_weapon_record(online_id, swing.weapon);
        let item = held.as_ref().and_then(|(_, registry)| self.inventory.catalog()
            .info(*registry).map(|info| info.script.weapon.clone()));
        let record = held.as_ref().and_then(|(record, _)| record.as_ref());
        let valid_header = matches!(swing.weapon, -1 | 0) || item.is_some();
        if !valid_header {
            return;
        }
        let harmless_firearm = item.as_ref().is_some_and(|weapon| {
            weapon.ranged && weapon.aimed_firearm && weapon.max_damage == Some(0.0)
        });
        let owner = self.connection_owner(online_id);
        let connected = self.has_login(owner);
        let accepted_entries: Vec<_> = swing
            .entries
            .iter()
            .filter(|entry| {
                if harmless_firearm
                    && !entry.standing_shove
                    && !entry.stomp
                    && !matches!(entry.target, HitTarget::Square(_))
                {
                    return false;
                }
                let accepted = self.accepts_hit(online_id, swing.weapon, entry, item.as_ref(), record);
                if let HitTarget::Player { id, .. } = entry.target {
                    eprintln!(
                        "m6: player {online_id} attacked player {id}, accepted: {accepted} (safety: attacker {}, target {})",
                        self.safety_state(online_id).enabled,
                        self.safety_state(id).enabled
                    );
                }
                accepted
            })
            .collect();
        // A moderation action may have removed the entire connection.
        if connected && !self.has_login(owner) {
            return;
        }
        let fired = accepted_entries.iter().any(|entry| !entry.standing_shove && !entry.stomp);
        if !accepted_entries.is_empty() {
            if fired && self.charge_firearm_shot(online_id, swing.weapon).is_err() {
                return;
            }
            self.sample_attack_heat(online_id);
            self.record_sound_context(online_id);
        }
        use std::borrow::Cow;
        let mut landed = 0.0;
        let mut missed = 0.0;
        let mut ignored = 0.0;
        let mut hit_index = 0;
        let resolved: Vec<_> = accepted_entries.into_iter().map(|entry| {
            let first_hit = hit_index;
            if matches!(entry.target, HitTarget::Player { .. } | HitTarget::Zombie { .. } | HitTarget::Animal(_)) {
                hit_index += entry.hits.len();
            }
            let chance = match entry.target {
                _ if entry.standing_shove || entry.stomp => None,
                HitTarget::Player { id, .. } => self.firearm_pvp_hit_chance(online_id, id, entry.weapon),
                HitTarget::Animal(id) if item.as_ref().is_some_and(|w| w.ranged) => {
                    self.animal_combat_pose(id).and_then(|([x, y, z], _)| {
                        self.firearm_target_chance(online_id, None, (x, y, z), entry.weapon)
                    })
                }
                _ => None,
            };
            if chance.is_none() && !matches!(entry.target, HitTarget::Animal(_)) {
                return Cow::Borrowed(entry);
            }
            let mut result = entry.clone();
            result.hits.retain_mut(|hit| {
                let Some(chance) = chance else {
                    hit.is_miss = false;
                    return true;
                };
                if self.firearm_hit_rng.below(100) <= u32::from(chance) {
                    landed += 1.0;
                    hit.is_miss = false;
                    hit.ignore_damage = false;
                    return true;
                }
                missed += 1.0;
                hit.is_miss = true;
                hit.ignore_damage = true;
                if self.sandbox.firearm_damage_chance == 3 {
                    ignored += 1.0;
                    return true;
                }
                false
            });
            hit_index -= entry.hits.len() - result.hits.len();
            if let HitTarget::Animal(id) = entry.target {
                if let Some((impact, _)) = self.roll_character_contact(online_id, id, &result, first_hit) {
                    return Cow::Owned(impact);
                }
                // Failed resolution must never promote a client damage sample.
                result.hits.clear();
            }
            // Stock still relays the attack and its tracers when every shot misses.
            Cow::Owned(result)
        }).collect();
        if fired {
            self.record_firearm_recoil(online_id, swing.weapon);
        }
        let accepted_entries: Vec<_> = resolved.iter().map(|entry| entry.as_ref()).collect();
        // PlayerHitPacket.processServer sends the wrapper even when no
        // player entries survive or another player killed the target first.
        // Never turn a visibility omission into
        // a new empty event for an individual recipient.
        let relay_empty = !harmless_firearm
            && accepted_entries.is_empty()
            && swing.entries.iter().all(|entry| {
                entry.attacker == online_id
                    && entry.weapon == swing.weapon
                    && match entry.target {
                        HitTarget::Player { .. } => true,
                        HitTarget::Zombie { id, .. } => self.zombie_death_pending(id)
                            || (!self.zombies.contains(id) && self.corpse_expiry.has_zombie_body(id)),
                        _ => false,
                    }
            });
        // Resolve visibility while all actors still exist. Stock processes each
        // entry (including any death) before publishing the wrapper and stats.
        let relays = self.prepare_player_hit(online_id, payload, &accepted_entries, relay_empty);
        let mut melee_endurance = 0.0;
        let mut zombie_kills = 0;
        let mut next_character_hit = 0;
        for &entry in &accepted_entries {
            let first_hit = next_character_hit;
            if matches!(
                entry.target,
                HitTarget::Player { .. } | HitTarget::Zombie { .. } | HitTarget::Animal(_)
            ) {
                next_character_hit += entry.hits.len();
            }
            if let HitTarget::Player {
                id,
                character_flags,
                ..
            } = entry.target
            {
                self.record_safety_contact(online_id, id, entry.hits.len());
                if entry.hits.is_empty() {
                    continue;
                }
                self.player_fall_on_front.insert(
                    id,
                    nec_proto::lifecycle::combat_fall_on_front(character_flags),
                );
                let (endurance, locations) =
                    self.player_melee_contact(online_id, id, entry, first_hit);
                melee_endurance += endurance;
                self.hit_player(online_id, id, entry, &locations);
                self.record_pvp(online_id, id);
                continue;
            }
            if let HitTarget::Object { position, index } = entry.target {
                if let Some(at) = topology::position_square(position) {
                    if self.hit_built_structure(online_id, entry.weapon, at, index, entry.hits.len()) {
                        continue;
                    }
                    let damage = entry
                        .hits
                        .iter()
                        .filter(|hit| !hit.ignore_damage)
                        .map(|hit| hit.damage)
                        .sum::<f32>();
                    self.damage_topology(
                        at,
                        index,
                        (damage * 3.0).round().clamp(1.0, 100.0) as i32,
                    );
                }
                continue;
            }
            if let HitTarget::Vehicle(id) = entry.target {
                self.hit_vehicle_by_player(online_id, id, entry);
                continue;
            }
            if let HitTarget::Animal(id) = entry.target {
                if let Some(health) = self.animal_health(id) {
                    melee_endurance += self.melee_contact_endurance(online_id, entry, health, 0);
                }
                let damage: f32 = entry
                    .hits
                    .iter()
                    .filter(|hit| !hit.ignore_damage && !hit.is_miss)
                    .map(|hit| hit.damage)
                    .sum();
                if damage > 0.0 && !entry.standing_shove {
                    self.player_animal_hit(id, online_id, damage);
                }
                continue;
            }
            let HitTarget::Zombie {
                id: zombie,
                character_flags,
                ref reaction,
                ..
            } = entry.target
            else {
                continue;
            };
            if self.zombie_death_pending(zombie) {
                continue;
            }
            let Some(target_health) = self.zombies.health(zombie) else {
                continue;
            };
            if entry.standing_shove {
                let cost = self.melee_contact_endurance(
                    online_id, entry, target_health, character_flags,
                );
                let points = entry.hits.len() as f32 * 2.0;
                // Stock appends a square entry even when one zombie was hit.
                let single = accepted_entries.iter()
                    .filter(|other| !matches!(other.target, HitTarget::Square(_)))
                    .nth(1).is_none();
                if single && points > 0.0 && (cost > 0.0 || self.pending_exertion.is_some()) {
                    self.commit_zombie_shove(online_id, points, cost);
                } else {
                    melee_endurance += cost;
                    self.award_strength(online_id, points);
                }
                continue;
            }
            let damage: f32 = entry
                .hits
                .iter()
                .filter(|hit| !hit.ignore_damage)
                .map(|hit| hit.damage)
                .sum();
            if damage == 0.0 {
                melee_endurance += self.melee_contact_endurance(
                    online_id, entry, target_health, character_flags,
                );
                continue;
            }
            let inventory = ContainerId::PlayerInventory { player: online_id };
            let weapon_registry = self.inventory.items_in(&inventory).ok().and_then(|items| {
                items
                    .iter()
                    .find(|item| item.id() == entry.weapon)
                    .map(|item| item.registry_id())
            });
            let weapon = weapon_registry.and_then(|id| self.inventory.catalog().info(id));
            let melee = weapon.is_none_or(|item| item.script.weapon.melee);
            let armed_weapon = weapon.filter(|item| item.full_type != "Base.BareHands");
            let blunt = armed_weapon.map(|item| item.script.weapon.blunt);
            let award_strength =
                weapon.is_some_and(|item| item.script.weapon.knock_back_on_no_death) && melee;
            let multiplier = if melee { MELEE_DAMAGE_MULTIPLIER } else { 1.0 };
            let loss = damage * multiplier;
            let Some((x, y, z, dead)) = self.take_saved_zombie_health(zombie, loss) else {
                continue;
            };
            melee_endurance += self.melee_contact_endurance(
                online_id, entry, target_health, character_flags,
            );
            if let Some(outfit) = self
                .zombies
                .packet(zombie)
                .map(|snapshot| snapshot.outfit_id)
            {
                self.ensure_zombie_appearance(zombie, outfit);
                let degradation = self.sandbox.clothing_degradation;
                let catalog = self.inventory.catalog();
                if let Some((_, appearance)) = self.zombie_appearances.get_mut(&zombie) {
                    for hit in entry
                        .hits
                        .iter()
                        .filter(|hit| !hit.ignore_damage && hit.damage > 0.0)
                    {
                        appearance.apply_hit(
                            (hit, reaction),
                            blunt,
                            degradation,
                            catalog,
                            &mut self.appearance_rng,
                        );
                    }
                }
            }
            let flags = entry
                .hits
                .first()
                .map(|hit| (hit.ignore_damage, hit.hit_head, hit.hit_legs));
            eprintln!(
                "m5: player {online_id} hit zombie {} for {damage:.3} (health -{loss:.3}), (ignore, head, legs) {flags:?}{}",
                zombie,
                if dead { ": dead" } else { "" }
            );
            self.emit_zombie_vocal(
                zombie,
                (x.floor() as i32, y.floor() as i32, i32::from(z)),
                dead,
                melee,
            );
            if award_strength && !dead {
                self.award_strength(online_id, 2.0);
            }
            if dead {
                zombie_kills += 1;
                let angle = entry
                    .hits
                    .first()
                    .map_or(0.0, |hit| hit.direction.1.atan2(hit.direction.0));
                let knife = (entry.knife_death && entry.hits.iter().any(|hit| hit.remove_knife))
                    .then_some(entry.weapon);
                self.finish_zombie_hit(zombie, (x, y, z), online_id, angle, Vec::new(), knife,
                    contact && accepted_entries.len() == 1);
            }
        }
        let weapon = swing.weapon;
        let finish = move |game: &mut Game, entries: &[&PlayerHitEntry]| {
            for (peer, message) in relays {
                game.push(Target::Player(peer), PacketType::PlayerHit, message);
            }
            if landed + missed > 0.0 {
                // Stock counts a retained, damage-ignored miss in both counters.
                let statistics = [landed + ignored, missed, ignored];
                game.push(
                    Target::Player(online_id),
                    PacketType::HitStatistic,
                    statistics.into_iter().flat_map(f32::to_be_bytes).collect(),
                );
            }
            game.apply_combat_stats(online_id, melee_endurance, zombie_kills);
            game.award_ranged_hit_xp(online_id, weapon, entries);
        };
        let pending = if contact { self.pending_publication.take() } else { None };
        if let Some(write) = pending {
            // Keep vocal effects, death, wrapper and stats in the same
            // order as the synchronous path. Only one hit can be queued.
            let effects = self.outbox.split_off(start);
            let entry = accepted_entries[0].clone();
            self.after_commit(write.result, move |game, saved| {
                game.outbox.extend(effects);
                (write.publish)(game, saved);
                finish(game, &[&entry]);
            });
        } else {
            finish(self, &accepted_entries);
        }
    }

    fn accepts_hit(
        &mut self, online_id: i16, weapon: i32, entry: &PlayerHitEntry,
        item: Option<&nec_game::scripts::WeaponScript>, record: Option<&nec_proto::item::ItemRecord>,
    ) -> bool {
        // CombatManager multiplies KnifeDeath range damage by 1000.
        // Keep ordinary bounds for every other event, including player hits.
        let close_kill = entry.knife_death && matches!(entry.target, HitTarget::Zombie { .. });
        if close_kill {
            let HitTarget::Zombie { id, .. } = entry.target else { return false };
            let Some(script) = item else { return false };
            let Some(&(x, y, z)) = self.positions.get(&online_id) else { return false };
            let Some(target) = self.zombies.packet(id) else { return false };
            if !script.jaw_stab || !script.melee || !entry.critical
                || entry.standing_shove || entry.stomp || entry.hits.len() != 1
                || entry.hits[0].ignore_damage || entry.hits[0].is_miss
                || self.hands.get(&online_id).map(|h| h.0) != Some(weapon)
                || record.is_none_or(|r| r.condition() == Some(0))
                || z.floor() != f32::from(target.z.unwrap_or(0))
                || (x - target.x).hypot(y - target.y) > script.min_range.unwrap_or(0.0) + 0.5
            {
                return false;
            }
        }
        let max_damage = if close_kill { 200.0 * 1000.0 } else { 200.0 };
        if entry.attacker != online_id
            || entry.weapon != weapon
            || entry.hits.iter().any(|hit| {
                ![hit.force, hit.direction.0, hit.direction.1]
                    .into_iter()
                    .all(f32::is_finite)
                    || !(0.0..=max_damage).contains(&hit.damage)
            })
        {
            return false;
        }
        let valid_fall = |(x, y, z, angle)| [x, y, z, angle].into_iter().all(f32::is_finite);
        match entry.target {
            HitTarget::Player { id, fall, .. } if id == online_id || !valid_fall(fall)
                || self.dead.contains(&id) || self.pending_player_deaths.contains_key(&id) => return false,
            HitTarget::Zombie { id, fall, .. } if !valid_fall(fall) || self.zombie_death_pending(id) => return false,
            HitTarget::Object { position, index } => {
                let Some(at) = topology::position_square(position) else { return false };
                if index < 0 || self.map.is_some() && !self.contact_site_exists(at, Some(index)) {
                    return false;
                }
            }
            HitTarget::Square(pos) => {
                let Some(at) = topology::position_square(pos) else { return false };
                if self.map.is_some() && !self.contact_site_exists(at, None) {
                    return false;
                }
            }
            _ => {}
        }
        if !self.event_policy_allows(online_id, entry, item, record) {
            return false;
        }
        match entry.target {
            HitTarget::Square(_) => true,
            HitTarget::Zombie { id, .. } => self.zombies.contains(id),
            HitTarget::Player { id, .. } => self.positions.contains_key(&id)
                && (entry.standing_shove || item.is_some())
                && self.player_event_allowed(
                    online_id, id,
                    !entry.standing_shove && item.is_some_and(|weapon| weapon.ranged),
                    "PlayerHitPlayerPacket",
                ),
            HitTarget::Object { position, index } => topology::position_square(position)
                .is_some_and(|at| {
                    self.near_site(online_id, at, 2.75)
                        && self.house_interaction_allowed(online_id, at.0, at.1)
                        && (self.dynamic_object(at, index).is_some()
                            || i16::try_from(index).ok().is_some_and(|index| {
                                match self.inventory.object_class_at(at.0, at.1, at.2, index) {
                                    Some(ObjectClass::Window(_) | ObjectClass::Door(_)) => true,
                                    _ => false,
                                }
                            }))
                        && item.is_some()
                }),
            HitTarget::Vehicle(id) => {
                let Some(script) = item else { return false };
                let range = if script.ranged && script.aimed_firearm
                    && !entry.standing_shove && !entry.stomp
                {
                    record.and_then(|r| r.weapon()).map(|w| w.max_range).or(script.max_range)
                } else {
                    None
                };
                self.can_hit_vehicle(online_id, id, range)
            }
            HitTarget::Animal(id) => {
                self.can_hit_animal(online_id, id)
                    && item.is_some()
            }
            HitTarget::Other => false,
        }
    }

    fn zombie_death_pending(&self, zombie: i16) -> bool {
        self.pending_zombie_deaths
            .iter()
            .any(|death| death.zombie == zombie)
    }

    fn prepare_player_hit(
        &mut self,
        online_id: i16,
        payload: &[u8],
        entries: &[&PlayerHitEntry],
        relay_empty: bool,
    ) -> Vec<(i16, Vec<u8>)> {
        let mut relays = Vec::new();
        let Some(&(x, y, _)) = self.positions.get(&online_id) else {
            return relays;
        };
        // 42.23 PlayerHitPacket includes the source connection. Local players
        // already have their own profile and share one connection in split screen.
        let sender = self.connection_owner(online_id);
        let mut recipients = std::collections::BTreeSet::new();
        for observer in self.zombie_connections() {
            if observer.relevant_to(x, y, f32::from(observer.relevant_range) * 8.0) {
                recipients.insert(self.connection_owner(observer.id));
            }
        }
        recipients.remove(&sender);
        for peer in recipients.into_iter().chain(std::iter::once(sender)) {
            if peer != sender && !self.ensure_remote_player(peer, online_id) {
                continue;
            }
            let mut message = payload[..7].to_vec();
            message[..2].copy_from_slice(&online_id.to_be_bytes());
            message[6] = 0;
            for entry in entries {
                if let HitTarget::Player { id, .. } = entry.target {
                    if self.connection_owner(id) != peer && !self.ensure_remote_player(peer, id) {
                        continue;
                    }
                    let Some(&position) = self.positions.get(&id) else {
                        continue;
                    };
                    entry.append_player_relay(&mut message, payload, position);
                } else if matches!(entry.target, HitTarget::Animal(_)) {
                    entry.append_animal_relay(&mut message, payload);
                } else {
                    message.extend_from_slice(&payload[entry.wire_range.clone()]);
                }
                message[6] += 1;
            }
            if message[6] > 0 || relay_empty {
                relays.push((peer, message));
            }
        }
        relays
    }

    pub(crate) fn on_eat_body(&mut self, payload: &[u8]) {
        let Ok(id) = nec_proto::zombie::eat_body_zombie(payload) else { return };
        let Some(zombie) = self.zombies.zombie(id) else { return };
        let (x, y) = (zombie.x, zombie.y);
        // GameServer.receiveEatBody includes the reporting connection.
        let mut sent = std::collections::HashSet::new();
        for observer in self.zombie_connections() {
            let owner = self.connection_owner(observer.id);
            if observer.relevant_to(x, y, f32::from(observer.relevant_range) * 8.0)
                && sent.insert(owner)
            {
                self.push(Target::Player(owner), PacketType::EatBody, payload.to_vec());
            }
        }
    }

    /// Thump and stagger concern live zombies. Fall updates an already committed corpse.
    pub fn on_zombie_reaction(&mut self, kind: PacketType, from: i16, payload: &[u8]) {
        let mut sent = std::collections::HashSet::new();
        let (x, y) = match kind {
            PacketType::Thump => {
                let Ok(id) = nec_proto::zombie::thump_zombie(payload) else { return };
                let Some(zombie) = self.zombies.zombie(id) else { return };
                // ThumpPacket.processServer includes the reporting connection.
                // This only replicates the animation target. Damage uses ZombieHitThumpable.
                (zombie.x, zombie.y)
            }
            PacketType::ZombieStagger => {
                let Ok((id, fall)) = nec_proto::zombie::decode_stagger(payload) else { return };
                let Some(owner) = self.zombies.owner_of(id) else { return };
                let sender = self.connection_owner(from);
                if self.connection_owner(owner) != sender || !self.zombies.apply_stagger(id, fall) {
                    return;
                }
                sent.insert(sender);
                let Some(snapshot) = self.zombies.zombie(id) else { return };
                (snapshot.x, snapshot.y)
            }
            PacketType::ZombieFall => {
                let Ok((id, front)) = nec_proto::zombie::decode_fall(payload) else { return };
                let Some([x, y, _]) = self.apply_zombie_fall(id, front) else { return };
                (x, y)
            }
            _ => return,
        };
        for observer in self.zombie_connections() {
            let peer = self.connection_owner(observer.id);
            if observer.relevant_to(x, y, f32::from(observer.relevant_range) * 8.0)
                && sent.insert(peer)
            {
                self.push(Target::Player(peer), kind, payload.to_vec());
            }
        }
    }

    /// Materialize the outfit and apply state changes to the existing garment visuals.
    fn ensure_zombie_appearance(&mut self, zombie: i16, outfit: i32) {
        // The fallen-hat flag mutates the existing outfit. Do not regenerate the wear.
        const FALLEN_HAT: i32 = 0x8000;
        let outfit_identity = outfit & !FALLEN_HAT;
        if self
            .zombie_appearances
            .get(&zombie)
            .is_none_or(|(id, _)| *id != outfit_identity)
        {
            let (female, index, variant) = nec_game::outfit_table::unpack(outfit_identity);
            let age_days = self.sandbox.world_age_days(0) + (self.world_age / 24.0) as f32;
            let appearance = self
                .outfits
                .as_ref()
                .and_then(|(items, table)| {
                    let name = table.name_at(index as usize)?;
                    let seed = self.outfit_seeds.get(variant)?;
                    Some(items.live_appearance(
                        (name, female, seed),
                        &self.inventory,
                        &self.sandbox,
                        age_days,
                        &mut self.appearance_rng,
                    ))
                })
                .unwrap_or_default();
            self.zombie_appearances
                .insert(zombie, (outfit_identity, appearance));
        }
        if outfit & FALLEN_HAT != 0 {
            let catalog = self.inventory.catalog();
            self.zombie_appearances
                .get_mut(&zombie)
                .expect("appearance was initialized")
                .1
                .garments
                .retain(|garment| {
                    catalog
                        .by_clothing_item(&garment.stem)
                        .is_none_or(|item| item.script.chance_to_fall <= 0)
                });
        }
    }

    /// Commit the same inventory before sending it to the stock clients.
    fn zombie_died(&mut self, zombie: i16, at: (f32, f32, i8), killer: i16, angle: f32) {
        self.zombie_died_with_records(zombie, at, killer, angle, Vec::new());
    }

    fn zombie_died_with_records(&mut self, zombie: i16, at: (f32, f32, i8), killer: i16, angle: f32, extra: Vec<nec_persist::StoreWrite>) {
        self.finish_zombie_hit(zombie, at, killer, angle, extra, None, false);
    }

    fn finish_zombie_hit(
        &mut self, zombie: i16, at: (f32, f32, i8), killer: i16, angle: f32,
        mut extra: Vec<nec_persist::StoreWrite>, knife: Option<i32>, queue: bool,
    ) {
        if self.finish_dragged_zombie_death(zombie) {
            return;
        }
        use nec_proto::lifecycle::{visual_with_rot, CorpseInventory, DeadBody, PlayerDeath};
        let Some(snapshot) = self.zombies.packet(zombie) else {
            return;
        };
        let outfit = snapshot.outfit_id;
        let skin_index = i8::try_from(snapshot.skin_texture_index).unwrap_or(-1);
        // NetworkZombieVariables.Flag.IsOnFire
        let burning = snapshot.boolean_variables.is_some_and(|flags| flags & (1 << 6) != 0);
        let fall_on_front = snapshot
            .boolean_variables
            .is_some_and(|flags| flags & (1 << 12) != 0);
        let position = [at.0, at.1, f32::from(at.2)];
        let Some((square, object_id)) = self.next_corpse(position) else {
            return;
        };
        if let Some(identity)=self.zombies.ordinary_identity(zombie) {
            ordinary_zombies::SavedOrdinary::retire(identity, &mut extra);
        }
        let impact_writes = match self.projectile_zombie_death_writes(zombie) {
            Ok(writes) => writes,
            Err(error) => {
                eprintln!("m5: could not retire zombie {zombie} projectile hits: {error}");
                self.pending_zombie_deaths.push(PendingZombieDeath {
                    zombie, position: at, killer, angle, knife,
                    retry_at_ms: self.now_ms() + CORPSE_SAVE_RETRY_MS, extra,
                });
                return;
            }
        };
        for write in impact_writes {
            if !extra.iter().any(|existing| existing.key == write.key) { extra.push(write); }
        }
        let (female, _, _) = nec_game::outfit_table::unpack(outfit);
        let mut next_reanimations = self.reanimations.remove_raised(zombie);
        let (mut items, worn, mut attached, visual, garment_count) =
            if let Some((items, [worn, attached], visual)) =
                self.reanimations.death_item_set(zombie)
            {
                let count = worn.len();
                (items, worn, attached, visual, count)
            } else {
                self.ensure_zombie_appearance(zombie, outfit);
                let appearance = &self.zombie_appearances[&zombie].1;
                let day = (self.world_age / 24.) as u32
                    + 30 * u32::from(self.sandbox.time_since_apocalypse.saturating_sub(1));
                let roll = nec_game::loot::Rng::new(self.inventory.world_seed()
                    ^ ((outfit as u32 as u64) << 16) ^ zombie as u16 as u64).below(100);
                let visual = visual_with_rot(skin_index, &appearance.hair, &appearance.marks,
                    corpse_expiry::initial_stage(day, roll));
                let CorpseInventory {
                    container: mut items,
                    worn,
                    attached,
                } = self
                    .inventory
                    .dress_outfit(appearance.garments.clone(), appearance.attachments.clone());
                if let Some(key) = self.zombie_keys.get(&zombie) {
                    items.items.push(key.clone());
                }
                if let Some(keys) = self.story_keys.get(&zombie) {
                    items.items.extend_from_slice(keys);
                }
                (items, worn, attached, visual, appearance.garments.len())
            };
        let mut edits = Vec::new();
        if let Some(id) = knife {
            let container = ContainerId::PlayerInventory { player: killer };
            if let Some(item) = self.own_inventory_item(killer, &container, id) {
                attached.retain(|(slot, _)| slot != "JawStab");
                attached.push(("JawStab".into(), items.items.len() as i16));
                items.items.push(item);
                edits.push(nec_game::inventory::ItemEdit { container, remove: Some(id), insert: None });
            }
        }
        prepare_human_corpse_inventory(&mut items, female);
        let death = PlayerDeath {
            position,
            object_id: Some(object_id),
            character: (zombie, CHARACTER_ZOMBIE),
            killer: (killer, CHARACTER_PLAYER),
            angle,
            fall_on_front,
            reanimate_time: -1.0,
            index: square.index,
        };
        let container_id = self.inventory.allocate_container_id();
        let body = DeadBody {
            position,
            female,
            descriptor: None,
            was_zombie: true,
            persistent_outfit_id: outfit,
            visual: &visual,
            object_id,
            container_id,
            inventory: &items,
            worn: &worn,
            attached: &attached,
            fall_on_front,
            angle,
            death_time: self.world_age as f32,
            reanimate_time: death.reanimate_time,
        };
        let writes = next_reanimations
            .as_ref()
            .map_or_else(Vec::new, |state| self.reanimation_write(state));
        extra.extend(writes);
        let mut writes = extra.clone();
        let hands = self.hands_after_edits(killer, &edits);
        // Keep credit, any knife transfer and the new corpse in one action.
        // Recompute on retry from the latest profile rather than carrying a
        // stale copy of the killer's other state in pending_zombie_deaths.
        let credit = self.bodies.get(&killer).and_then(|body| {
            let mut next = body.clone();
            next.condition.zombie_kills = next.condition.zombie_kills.saturating_add(1);
            let profile = self.profile_write_with_hands(killer, &next, hands)?;
            writes.push(profile);
            Some(next.condition.zombie_kills)
        });
        let queued = if queue && edits.is_empty() && knife.is_none() && next_reanimations.is_none() {
            self.inventory.queue_zombie_corpse(square, &body, writes.clone())
        } else {
            Ok(None)
        };
        let packet = death.encode_with_inventory(body.inventory, body.worn, body.attached);
        let edited = !edits.is_empty();
        let worn_count = worn.len();
        let publish = move |game: &mut Game, result: Result<(), nec_game::inventory::Reject>| {
            if let Err(error) = result {
                eprintln!("m5: could not save zombie {zombie}'s body: {error:?}");
                game.pending_zombie_deaths.push(PendingZombieDeath {
                    zombie,
                    knife,
                    position: at,
                    killer,
                    angle,
                    retry_at_ms: game.now_ms() + CORPSE_SAVE_RETRY_MS,
                    extra,
                });
                return;
            }
            if let (Some(kills), Some(body)) = (credit, game.bodies.get_mut(&killer)) {
                body.condition.zombie_kills = kills;
            }
            if edited {
                game.publish_edited_hands(killer, hands);
                game.items_left_attachments(killer, &[knife.expect("removed knife")]);
                game.sync_carry_change(killer);
            }
            game.corpse_expiry.remember_zombie(object_id.0, zombie, square);
            if let Some(next) = next_reanimations.take() {
                game.reanimations = next;
            }
            game.zombies.kill(zombie);
            game.record_queue_zombie_death(burning);
            game.zombie_appearances.remove(&zombie);
            game.zombie_keys.remove(&zombie);
            game.story_keys.remove(&zombie);
            let CorpseSquare { x, y, z, index } = square;
            eprintln!(
                "m5: zombie {zombie} (outfit {outfit:#010x}) leaves a body at ({x}, {y}, {z}) #{index}: {} items worn ({garment_count} selected)",
                worn_count,
            );
            game.push(
                Target::Near,
                PacketType::ZombieDeath,
                packet,
            );
        };
        match queued {
            Ok(Some(receipt)) => self.after_commit(receipt, move |game, result| {
                if result.is_ok() {
                    game.inventory.install_committed_corpse(items);
                }
                publish(game, result.map_err(|e| nec_game::inventory::Reject::Storage(e.to_string())));
            }),
            Ok(None) => {
                let result = self.inventory.add_corpse_with_edits(square, &body, None, writes, &edits);
                publish(self, result);
            }
            Err(error) => publish(self, Err(error)),
        }
    }

    fn next_corpse(&self, position: [f32; 3]) -> Option<(CorpseSquare, (i16, u8))> {
        let [x, y, z] = position.map(|coordinate| coordinate.floor() as i32);
        let count = self.inventory.corpses_on(x, y, z);
        let object_id = self.inventory.next_corpse_id();
        if !position.iter().all(|value| value.is_finite())
            || !(-32..=31).contains(&z)
            || count >= i16::MAX as usize
            || object_id.is_none()
        {
            eprintln!("m5: no available corpse slot or ID at {position:?}");
            return None;
        }
        Some((
            CorpseSquare {
                x,
                y,
                z,
                index: count as i16,
            },
            (object_id?, nec_proto::lifecycle::DEAD_BODY_TYPE),
        ))
    }

    /// The item with this `id` in the character's inventory: its saved bytes.
    fn held_item(&mut self, online_id: i16, id: i32) -> Option<Vec<u8>> {
        let container = self.inventory.player_inventory(online_id)?;
        container
            .items
            .iter()
            .find(|item| item.id() == id)
            .map(|item| item.as_bytes().to_vec())
    }

    /// `ISEquipWeaponAction.complete()` (6g): move the owned item into the
    /// requested hand or both hands, then publish the state to all clients.
    fn complete_equip(
        &mut self,
        online_id: i16,
        item: i32,
        primary: bool,
        two_hands: bool,
    ) -> Result<(), Reject> {
        if self.dead.contains(&online_id) {
            return Ok(());
        }
        let inventory = self.inventory.player_inventory(online_id);
        let find_item = |id| {
            inventory.as_ref()?.items.iter().find(|item| item.id() == id)
        };
        if item != -1 && find_item(item).is_none() {
            eprintln!(
                "m5: player {online_id} equips item {item}, which is not in its inventory: ignored"
            );
            return Ok(());
        }
        let (mut main, mut off) = self.hands.get(&online_id).copied().unwrap_or((-1, -1));
        let weapon = |id| {
            let info = self.inventory.catalog().info(find_item(id)?.registry_id())?;
            (info.script.kind == "weapon").then_some(&info.script.weapon)
        };
        let handgun = |id| {
            weapon(id).is_some_and(|script| script.swing_animation.as_deref() == Some("Handgun"))
        };
        if two_hands {
            (main, off) = (item, item);
        } else if primary {
            if main == off || off == item || (handgun(item) && weapon(off).is_some()) {
                off = -1;
            }
            main = item;
        } else {
            if main == off || main == item || (weapon(item).is_some() && handgun(main)) {
                main = -1;
            }
            off = item;
        }
        let activated = if let Some(record) = find_item(item) {
            self.turn_on_equipped_light(online_id, record)?
        } else {
            None
        };
        self.remove_worn_item(online_id, item)?;
        self.set_hotbar_aware_hands(online_id, (main, off));
        self.save_profile(online_id);
        eprintln!("m5: player {online_id} holds main {main}, off {off} (equip)");
        self.send_equip(online_id, Target::Near);
        if let Some(record) = activated {
            self.publish_activation(online_id, &record, false);
        }
        self.refresh_attachment_models(online_id);
        self.sync_carry_change(online_id);
        Ok(())
    }

    /// `ISUnequipAction.complete()` (6c8): clear the item from the worn list and
    /// the hands, then publish the resulting state.
    fn complete_unequip(&mut self, online_id: i16, item: i32) -> Result<(), Reject> {
        if self.held_item(online_id, item).is_none() {
            return Ok(());
        }
        self.switch_off_held_light(online_id, item)?;
        self.remove_worn_item(online_id, item)?;
        if let Some(mut hands) = self.hands.get(&online_id).copied() {
            if hands.0 == item {
                hands.0 = -1;
            }
            if hands.1 == item {
                hands.1 = -1;
            }
            self.set_hotbar_aware_hands(online_id, hands);
        }
        self.save_profile(online_id);
        self.send_equip(online_id, Target::Near);
        self.refresh_attachment_models(online_id);
        self.sync_carry_change(online_id);
        Ok(())
    }

    fn complete_wear(&mut self, online_id: i16, item_id: i32) -> Result<(), Reject> {
        let inventory = self
            .inventory
            .player_inventory(online_id)
            .ok_or_else(|| Reject::Storage("unreadable inventory".into()))?;
        let item = inventory
            .items
            .iter()
            .find(|item| item.id() == item_id)
            .ok_or(Reject::NotInSource)?;
        let info = self
            .inventory
            .catalog()
            .info(item.registry_id())
            .ok_or(Reject::Unsupported("unknown wearable item"))?;
        let wearable = info.script.can_be_equipped.as_deref();
        let location = wearable
            .or(info.script.body_location.as_deref())
            .ok_or(Reject::Unsupported("item has no worn slot"))?;
        let garment = worn_garment(item, &info.full_type, location);
        let take_out_of_hands = wearable.is_some();
        let mut worn = self
            .worn_garments
            .get(&online_id)
            .cloned()
            .unwrap_or_default();
        let locations = self.inventory.catalog().body_locations();
        worn.retain(|other| {
            other.item_id != item_id && !locations.replaces(&garment.location, &other.location)
        });
        worn.push(garment);
        worn.sort_by_key(|item| locations.order(&item.location).unwrap_or(usize::MAX));

        self.save_and_sync_worn(online_id, &inventory.items, worn)?;
        eprintln!("m5: player {online_id} wears item {item_id}");
        if take_out_of_hands {
            if let Some(mut hands) = self.hands.get(&online_id).copied() {
                if hands.0 == item_id {
                    hands.0 = -1;
                }
                if hands.1 == item_id {
                    hands.1 = -1;
                }
                if self.set_hotbar_aware_hands(online_id, hands) {
                    self.send_equip(online_id, Target::Near);
                    self.refresh_attachment_models(online_id);
                    self.sync_carry_change(online_id);
                }
            }
        }
        Ok(())
    }

    fn remove_worn_item(&mut self, online_id: i16, item: i32) -> Result<(), Reject> {
        let Some(worn) = self.worn_garments.get(&online_id) else {
            return Ok(());
        };
        if !worn.iter().any(|garment| garment.item_id == item) {
            return Ok(());
        }
        let remaining: Vec<_> = worn
            .iter()
            .filter(|garment| garment.item_id != item)
            .cloned()
            .collect();
        let inventory = self
            .inventory
            .player_inventory(online_id)
            .ok_or_else(|| Reject::Storage("unreadable inventory".into()))?;
        self.save_and_sync_worn(online_id, &inventory.items, remaining)
    }

    fn save_and_sync_worn(
        &mut self,
        online_id: i16,
        items: &[nec_proto::item::ItemRecord],
        mut worn: Vec<nec_proto::equip::WornGarment>,
    ) -> Result<(), Reject> {
        worn.retain(|garment| items.iter().any(|item| item.id() == garment.item_id));
        let indices = saved_worn_indices(items, &worn);
        self.inventory.save_worn(online_id, &indices)?;
        self.publish_worn(online_id, items, worn);
        Ok(())
    }

    /// Stock `ItemUser` unwears a consumed worn garment. The inventory commit has already
    /// dropped it from the saved worn list; publish the same list from memory.
    pub(in crate::game) fn publish_consumed_worn(&mut self, online_id: i16, gone: &[i32]) {
        let Some(worn) = self.worn_garments.get(&online_id) else { return };
        if !worn.iter().any(|garment| gone.contains(&garment.item_id)) {
            return;
        }
        let remaining: Vec<_> = worn
            .iter()
            .filter(|garment| !gone.contains(&garment.item_id))
            .cloned()
            .collect();
        if let Some(inventory) = self.inventory.player_inventory(online_id) {
            self.publish_worn(online_id, &inventory.items, remaining);
        }
    }

    /// ConnectionPlayer is a local slot on input, an online ID on output.
    /// Action adds transaction ID and state before the slot.
    pub fn on_local_action_packet(
        &mut self,
        peer: SocketAddr,
        owner: i16,
        kind: PacketType,
        payload: &[u8],
    ) {
        let address = match kind {
            PacketType::Equip | PacketType::SyncClothing | PacketType::SyncItemActivated
            | PacketType::SyncVisuals | PacketType::HumanVisual => payload,
            PacketType::GeneralAction | PacketType::NetTimedAction | PacketType::BuildAction => {
                payload.get(2..).unwrap_or_default()
            }
            _ => return,
        };
        let [0, slot @ 0..=3, ..] = address else { return };
        let Some(actor) = self.local_player(owner, *slot) else { return };
        match kind {
            PacketType::Equip => self.on_equip(actor, payload),
            PacketType::SyncClothing => self.on_sync_clothing(actor, payload),
            PacketType::SyncVisuals | PacketType::HumanVisual => {
                self.on_visual_report(peer, actor, kind, payload);
            }
            PacketType::SyncItemActivated => self.on_item_activated(actor, payload),
            PacketType::BuildAction => self.on_build_action(actor, payload),
            PacketType::GeneralAction => self.on_general_action(actor, payload),
            PacketType::NetTimedAction => self.on_net_timed_action(peer, actor, payload),
            _ => unreachable!(),
        }
    }

    /// The pre-hit wardrobe echo can use the current inventory during a
    /// collision save. Verify every ID and slot and the same ordering the
    /// handler would produce. Never infer a change from client visuals.
    fn repeats_worn_items(&self, owner: i16, bytes: &[u8]) -> bool {
        let Ok((slot, requested)) = nec_proto::equip::decode_clothing_request(bytes) else {
            return false;
        };
        let Ok(slot @ 0..=3) = u8::try_from(slot) else { return false };
        let Some(actor) = self.local_player(owner, slot) else { return false };
        let current = self.worn_garments.get(&actor).map_or(&[][..], Vec::as_slice);
        let locations = self.inventory.catalog().body_locations();
        current.len() == requested.len()
            && current.is_sorted_by_key(|item| locations.order(&item.location).unwrap_or(usize::MAX))
            && current.iter().zip(requested).all(|(item, (id, location))|
                item.item_id == id && item.location == location)
    }

    /// SyncClothingPacket.processServer rebuilds the reply from the
    /// player's real worn items, including an echo to the owner.
    pub fn on_sync_clothing(&mut self, actor: i16, payload: &[u8]) {
        let Ok((player, requested)) = nec_proto::equip::decode_clothing_request(payload) else {
            return;
        };
        if !self.wire_player_is(actor, player)
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
        {
            return;
        }
        let Some(inventory) = self.inventory.player_inventory(actor) else { return };
        let catalog = self.inventory.catalog();
        let locations = catalog.body_locations();
        let previous = self.worn_garments.get(&actor).map_or(&[][..], Vec::as_slice);
        let mut worn: Vec<_> = previous.iter().filter(|item| {
            matches!(item.location.as_str(), "base:bandage" | "base:wound")
                || requested.iter().any(|(id, slot)| *id == item.item_id && *slot == item.location)
        }).cloned().collect();
        for (id, slot) in requested {
            if worn.iter().any(|item| item.item_id == id) {
                continue;
            }
            let Some(item) = inventory.items.iter().find(|item| item.id() == id) else { continue };
            let Some(info) = catalog.info(item.registry_id()) else { continue };
            let location = info.script.can_be_equipped.as_deref().or(info.script.body_location.as_deref());
            if location != Some(slot.as_str()) || matches!(slot.as_str(), "base:bandage" | "base:wound") {
                continue;
            }
            worn.retain(|other| !locations.replaces(&slot, &other.location));
            worn.push(worn_garment(item, &info.full_type, &slot));
        }
        worn.sort_by_key(|item| locations.order(&item.location).unwrap_or(usize::MAX));
        if worn == previous {
            let reply = Self::clothing_packet(actor, &inventory.items, &worn);
            self.push(Target::Near, PacketType::SyncClothing, reply);
        } else if let Err(error) = self.save_and_sync_worn(actor, &inventory.items, worn) {
            eprintln!("SyncClothing for player {actor} could not be saved: {error:?}");
        }
    }

    fn clothing_packet(
        online_id: i16,
        items: &[nec_proto::item::ItemRecord],
        worn: &[nec_proto::equip::WornGarment],
    ) -> Vec<u8> {
        nec_proto::equip::encode_sync_clothing_with_patches(online_id, worn, |id| {
            let item = items.iter().find(|item| item.id() == id)?;
            item.clothing()
                .or_else(|| Some(item.alarm_clothing()?.clothing))?
                .patches
        })
    }

    /// Make an already-saved worn list the in-memory truth and tell everyone nearby.
    fn publish_worn(
        &mut self,
        online_id: i16,
        items: &[nec_proto::item::ItemRecord],
        worn: Vec<nec_proto::equip::WornGarment>,
    ) {
        let previous_footwear = self.footwear_speed_modifier(online_id);
        let indices = worn_indices(items, &worn);
        self.garments
            .insert(online_id, self.inventory.garments(online_id, &indices));
        let payload = Self::clothing_packet(online_id, items, &worn);
        // Stock rebuilds the remote visual list from the worn set before applying its marks.
        let visuals = health::armor::worn_visual_payload(self, online_id, items, &worn);
        self.worn_garments.insert(online_id, worn);
        self.push(Target::Near, PacketType::SyncClothing, payload);
        self.push(Target::Near, PacketType::SyncVisuals, visuals);
        if self.footwear_speed_modifier(online_id) != previous_footwear {
            self.sync_injury(online_id);
        } else {
            self.sync_carry_change(online_id);
        }
    }

    /// `Equip` (19) from a client: its hands as ids. `-1` clears a hand, a secondary equal to the
    /// primary is "the same item", any other id must be in its inventory. Then it is relayed to the
    /// other clients, not echoed.
    pub fn on_equip(&mut self, online_id: i16, payload: &[u8]) {
        let request = match nec_proto::equip::EquipRequest::decode(payload) {
            Ok(request) => request,
            Err(error) => {
                eprintln!("m5: Equip from player {online_id} did not decode: {error}");
                return;
            }
        };
        if self.dead.contains(&online_id) || !self.wire_player_is(online_id, request.player) {
            return;
        }
        let mut unknown = false;
        for id in [request.primary, request.secondary] {
            unknown |= id != -1 && self.held_item(online_id, id).is_none();
        }
        if unknown {
            eprintln!(
                "m5: Equip from player {online_id} names an item it does not have ({}, {}): ignored",
                request.primary, request.secondary
            );
            return;
        }
        let secondary = request.secondary;
        let hands = (request.primary, secondary);
        let changed = self.set_hotbar_aware_hands(online_id, hands);
        if changed {
            self.save_profile(online_id);
        }
        eprintln!(
            "m5: player {online_id} reports main {}, off {secondary} (Equip)",
            request.primary
        );
        self.send_equip(online_id, Target::OthersOfPlayer(online_id));
        if changed {
            self.refresh_attachment_models(online_id);
            self.sync_carry_change(online_id);
        }
    }

    /// The server's `Equip` for `online_id`'s hands.
    fn send_equip(&mut self, online_id: i16, target: Target) {
        let (main, off) = self.hands.get(&online_id).copied().unwrap_or((-1, -1));
        let primary = (main != -1)
            .then(|| self.held_item(online_id, main))
            .flatten();
        let secondary = if off == -1 {
            None
        } else if off == main && primary.is_some() {
            Some(None)
        } else {
            Some(self.held_item(online_id, off))
        };
        let body = nec_proto::equip::encode_equip(
            online_id,
            primary.as_deref(),
            match &secondary {
                None => nec_proto::equip::Secondary::Nothing,
                Some(None) => nec_proto::equip::Secondary::SameAsPrimary,
                Some(Some(bytes)) => nec_proto::equip::Secondary::Item(bytes),
            },
        );
        self.push(target, PacketType::Equip, body);
    }

    /// `ZombieHitPlayer` (159): a zombie's owner reports a bite. Only the connection that
    /// **owns** the zombie is believed (`isConsistent`), the target must be a living player
    /// and a bite the client says was defended (`Bite.flags` bit 4) did not land. A landed bite
    /// runs the damage model of `M5-ZOMBIES.md` 6c2 (`nec_game::body_damage`): the outcome
    /// ladder, one damage roll on the part the client named, overall health from all parts,
    /// and drag-down, with clothing blocks from the worn garments. Death is the bar reaching
    /// zero or the drag-down. Not modelled, because the spec gives no source for it (see
    /// `docs/M5-STATUS.md`, round 7): the behind/side and `inactive` adjustments (steps 5 and 7),
    /// holes added to a garment by a blocked hit, a `partIndex < 0`, the equipped weapon (the
    /// character is taken as unarmed) and crawlers among the surrounding zombies.
    pub fn on_zombie_hit_player(&mut self, online_id: i16, payload: &[u8]) {
        use nec_game::body_damage::{
            resolve, zombies_needed_to_drag_down, BiteContext, Outcome, Part, Side,
        };
        let hit = match nec_proto::lifecycle::ZombieHit::decode(payload) {
            Ok(hit) => hit,
            Err(error) => {
                eprintln!("m5: ZombieHitPlayer from player {online_id} did not decode: {error}");
                return;
            }
        };
        if hit.kind != 2 || !hit.hit_direction.is_finite() || self.zombie_death_pending(hit.zombie) {
            return;
        }
        if self.zombies.owner_of(hit.zombie) != Some(online_id) {
            eprintln!(
                "m5: ZombieHitPlayer from player {online_id} for zombie {}, which it does not own: ignored",
                hit.zombie
            );
            return;
        }
        let target = hit.target;
        if self.dead.contains(&target)
            || self.pending_player_deaths.contains_key(&target)
            || !self.bodies.contains_key(&target)
        {
            return;
        }
        let Some(&(x, y, _)) = self.positions.get(&target) else {
            return;
        };
        let Some(zombie) = self.zombies.packet(hit.zombie) else { return };
        let contact = (zombie.x, zombie.y);
        let distance = (x - zombie.x).hypot(y - zombie.y);
        if self.reject_distant_contact(online_id, "ZombieHitPlayerPacket", distance) {
            return;
        }
        if self.connection_owner(target) != online_id && self.invalid_player_action(
            online_id, "Target", "ZombieHitPlayerPacket: invalid target",
        ) {
            return;
        }
        // A negative index asks the server to choose (`partIndex < 0`, 6c2); `MAX` (17) and
        // anything above is no part at all.
        let part = if hit.body_part < 0 {
            None
        } else if let Some(part) = Part::from_index(hit.body_part) {
            Some(part)
        } else {
            eprintln!(
                "m5: bite on player {target} names part {}: not a part, not applied",
                hit.body_part
            );
            return;
        };
        if hit.bite_flags & BITE_DEFENDED != 0 {
            // HitCharacter.processServer relays before Bite.process skips damage.
            self.relay_zombie_contact(online_id, target, contact, payload);
            return;
        }
        self.player_fall_on_front.insert(
            target,
            nec_proto::lifecycle::combat_fall_on_front(hit.target_character_flags),
        );
        let surrounding = self.zombies.attackers_of(target, x, y);
        // Check Stats can change either trait after login.
        let condition = &self.bodies[&target].condition;
        let zombie_position = self
            .zombies
            .packet(hit.zombie)
            .map(|p| ((p.x, p.y, p.z.unwrap_or(0)), p.dir_angle_rads));
        // Stock calls testDotSide on the victim, with the zombie as the argument.
        let facing = self
            .latest_player_motion
            .get(&target)
            .and_then(|motion| nec_proto::zombie::PlayerPosition::facing_angle(motion).ok());
        let side = facing
            .zip(zombie_position)
            .map_or(Side::Front, |(angle, ((zx, zy, _), _))| {
                nec_game::body_damage::side((x, y), (zx, zy), angle)
            });
        let context = BiteContext {
            // The equipped weapon is not tracked (`Equip` is not decoded): unarmed.
            weapon_level: -1,
            zombies_attacking: surrounding,
            thick_skinned: nec_game::condition::has_trait(condition, "thickskinned"),
            thin_skinned: nec_game::condition::has_trait(condition, "thinskinned"),
            // Stock BodyDamage excludes God Mode from the fatal group reaction.
            drag_down_at: (self.sandbox.zombies_drag_down && !self.player_god_mode(target))
                .then(|| zombies_needed_to_drag_down(self.sandbox.strength)),
            side,
            rear_vulnerability: self.sandbox.rear_vulnerability,
            // `zombie.inactive`: only `activeOnly` 1 (never) can be answered; see M5-STATUS round 9.
            inactive: false,
            // `zombie.cantBite()` reads the zombie's worn items, which the server never sees.
            cant_bite: false,
            // The `realState` ordinal that means crawling is not given.
            crawling: false,
        };
        let mut garments = self.garments.get(&target).cloned().unwrap_or_default();
        let mut body = self.bodies[&target].clone();
        let mut rng = self.bite_rng.clone();
        let result = resolve(
            &context,
            part,
            surrounding,
            &mut garments,
            &mut body,
            &mut rng,
        );
        if let Some((part, _)) = result.damage {
            health::record_zombie_wound(
                &mut body,
                part,
                result.outcome,
                self.sandbox.transmission,
                self.sandbox.mortality,
                self.sandbox.injury_severity,
                &mut rng,
            );
        }
        // Several contacts can arrive before the next God Mode health update.
        if self.player_god_mode(target) && result.damage.is_some() {
            body.condition.restore_full_health();
        }
        if result.outcome == Outcome::DragDown && self.health_sync.contains_key(&target) {
            for part in &mut body.condition.body.parts {
                part.health = 0.0;
            }
        }
        let overall = body.overall();
        let mut spike_contact = false;
        let mut changed_armor = None;
        if let Some((part, attack)) = result.contact {
            let behind = side == Side::Behind
                || self.player_fall_on_front.get(&target).copied().unwrap_or(false);
            if let Some(mut armor) = health::armor::Armor::read(self, target) {
                let catalog = self.inventory.catalog();
                if armor.spiked(catalog, part, behind) {
                    let bitten = attack == Outcome::Bite;
                    let mut appearance_rng = rng.clone();
                    if bitten && result.outcome == Outcome::Blocked {
                        armor.blocked_contact(catalog, part, false, &mut appearance_rng);
                    }
                    armor.stain_spikes(
                        catalog,
                        part,
                        self.sandbox.clothing_degradation,
                        if bitten { 20 } else { 5 },
                        &mut appearance_rng,
                    );
                    if !bitten && result.outcome == Outcome::Blocked {
                        armor.blocked_contact(catalog, part, true, &mut appearance_rng);
                    }
                    spike_contact = true;
                    if armor.changed() {
                        let hands = self.hands.get(&target).copied().unwrap_or((-1, -1));
                        let records = self
                            .profile_write_with_visual(target, &body, hands, Some(&armor.skin))
                            .into_iter()
                            .collect();
                        if let Err(error) = armor.commit(self, target, records) {
                            eprintln!("could not commit spiked clothing contact for player {target}: {error:?}");
                            return;
                        }
                        changed_armor = Some(armor);
                    }
                }
            }
        }
        if changed_armor.is_none() {
            if let Some(current) = self.garments.get_mut(&target) {
                *current = garments;
            }
        }
        self.bodies.insert(target, body);
        self.bite_rng = rng;
        self.relay_zombie_contact(online_id, target, contact, payload);
        let mut blood = Vec::new();
        if result.outcome == Outcome::Bite {
            if let Some(&(x, y, z)) = self.positions.get(&target) {
                let count = if result.damage.is_some_and(|(part, _)| part == Part::Neck) {
                    6
                } else {
                    3
                };
                blood.resize(count, [x, y, z]);
            }
        }
        if spike_contact {
            if let Some(((x, y, z), _)) = zombie_position {
                self.emit_world_audio(
                    (x.floor() as i32, y.floor() as i32, i32::from(z)),
                    "IcePickHit",
                );
                blood.push([x, y, f32::from(z)]);
            }
        }
        if spike_contact || result.outcome == Outcome::DragDown || overall <= 0.0 {
            self.save_impact_floor_blood(&blood);
        } else {
            self.add_floor_blood(&blood);
        }
        if crate::diagnostics::combat_debug() {
            eprintln!(
                "m5: bite by zombie {} on player {target} {side:?} part {:?}: {:?}{}, {surrounding} attacking, health {overall:.1}",
                hit.zombie,
                result.contact.map(|(p, _)| p).or(part),
                result.outcome,
                result
                    .damage
                    .map_or(String::new(), |(_, d)| format!(" (damage {d:.1})")),
            );
        }
        if result.outcome == Outcome::DragDown || overall <= 0.0 {
            self.kill_player(target, hit.zombie, hit.hit_direction);
        } else if result.damage.is_some() {
            if changed_armor.is_none() {
                self.save_profile(target);
            }
            self.sync_injury(target);
        }
        if let Some(armor) = changed_armor {
            if !self.dead.contains(&target) {
                armor.publish(self, target);
            }
        }
        if spike_contact && result.outcome == Outcome::Bite {
            if let Some((at, angle)) = zombie_position {
                self.zombie_died(hit.zombie, at, -1, angle);
            }
        }
    }

    // The animation belongs to the validated report. Damage, clothing and
    // death are still rolled by the server, independently of this relay.
    fn relay_zombie_contact(&mut self, owner: i16, target: i16, (x, y): (f32, f32), payload: &[u8]) {
        let mut recipients = std::collections::BTreeSet::new();
        for (&slot, &(px, py, _)) in &self.positions {
            let id = self.connection_owner(slot);
            if id == owner || self.delayed_exits.contains_key(&slot)
                || !self.health_sync.contains_key(&slot) || !self.can_see_player(id, target)
            {
                continue;
            }
            let radius = f32::from(self.player_relevant_range(slot)) * 8.0;
            if (px - x).abs() <= radius && (py - y).abs() <= radius {
                recipients.insert(id);
            }
        }
        for id in recipients {
            self.push(Target::Player(id), PacketType::ZombieHitPlayer, payload.to_vec());
        }
    }

    /// Commit the death and inventory transfer before telling the clients.
    pub(super) fn kill_player(&mut self, target: i16, killer: i16, angle: f32) {
        self.kill_player_by(target, (killer, CHARACTER_ZOMBIE), angle);
    }

    // Stock allows the impact reaction to finish before publishing the corpse.
    // Pending deaths reject further actions and are flushed on disconnect.
    fn queue_impact_death(&mut self, player: i16, killer: (i16, u8)) {
        self.fall_history.remove(&player);
        // IsoDeadBody copies the victim's animation angle, independently of
        // the hit direction. Retain the last validated facing through the delay.
        let angle = self.latest_player_motion.remove(&player)
            .and_then(|motion| nec_proto::zombie::PlayerPosition::facing_angle(&motion).ok())
            .unwrap_or(0.0);
        self.timed.retain(|action| action.online_id != player);
        self.transactions.disconnect(player as u64);
        self.release_craft_benches(player);
        self.pending_player_deaths.insert(player, PendingPlayerDeath {
            killer,
            angle,
            fall_on_front: self.player_fall_on_front.get(&player).copied().unwrap_or(false),
            retry_at_ms: self.now_ms() + 1_000,
        });
    }

    pub(super) fn kill_player_by(&mut self, target: i16, killer: (i16, u8), angle: f32) {
        let fall_on_front = self
            .player_fall_on_front
            .get(&target)
            .copied()
            .unwrap_or(false);
        self.kill_player_with_pose(target, killer, angle, fall_on_front);
    }

    fn kill_player_with_pose(
        &mut self,
        target: i16,
        killer: (i16, u8),
        angle: f32,
        fall_on_front: bool,
    ) {
        use nec_proto::lifecycle::{DeadBody, PlayerDeath};
        if self.dead.contains(&target) || self.pending_player_deaths.contains_key(&target) {
            return;
        }
        self.release_corpse_on_exit(target);
        let (x, y, z) = self
            .positions
            .get(&target)
            .copied()
            .unwrap_or((0.0, 0.0, 0.0));
        let z = self.player_death_height(x, y, z);
        let position = [x, y, z];
        let Some((square, object_id)) = self.next_corpse(position) else {
            return;
        };
        self.sample_carried_food_clock();
        let pending = PendingPlayerDeath {
            killer,
            angle,
            fall_on_front,
            retry_at_ms: self.now_ms() + CORPSE_SAVE_RETRY_MS,
        };
        let (mut inventory, mut writes) = match self.inventory.stage_carried_food_for_death(target)
        {
            Ok(staged) => staged,
            Err(error) => {
                eprintln!(
                    "m5: could not stage the inventory of player {target} for death: {error:?}"
                );
                self.pending_player_deaths.insert(target, pending);
                return;
            }
        };
        match self.projectile_death_writes(target) {
            Ok(projectile_writes) => writes.extend(projectile_writes),
            Err(error) => {
                eprintln!("m6: cannot retire projectile victims on death: {error}");
                self.pending_player_deaths.insert(target, pending);
                return;
            }
        }
        let reanimate_time = self.reanimation_deadline(target);
        let worn = self
            .worn_garments
            .get(&target)
            .map_or(&[][..], Vec::as_slice);
        let descriptor = self.descriptors.get(&target).map_or(&[][..], Vec::as_slice);
        let female = nec_proto::survivor_desc_is_female(descriptor).unwrap_or(false);
        prepare_human_corpse_inventory(&mut inventory, female);
        let worn = saved_worn_indices(&inventory.items, worn);
        let order = nec_proto::item::saved_order(&inventory.items);
        let attached: Vec<_> = self
            .attachment_links(&inventory.items)
            .into_iter()
            .filter_map(|(location, id)| {
                let index = order.iter().position(|item| item.id() == id)?;
                Some((location, i16::try_from(index).ok()?))
            })
            .collect();
        inventory.explored = true;
        let death = PlayerDeath {
            position,
            object_id: Some(object_id),
            character: (target, CHARACTER_PLAYER),
            killer,
            angle,
            fall_on_front,
            reanimate_time,
            index: square.index,
        };
        let default_visual = nec_proto::lifecycle::default_visual();
        let visual = self
            .visuals
            .get(&target)
            .map_or(default_visual.as_slice(), Vec::as_slice);
        let container_id = self.inventory.allocate_container_id();
        let body = DeadBody {
            position,
            female,
            descriptor: (!descriptor.is_empty()).then_some(descriptor),
            was_zombie: false,
            persistent_outfit_id: 0,
            visual,
            object_id,
            container_id,
            inventory: &inventory,
            worn: &worn,
            attached: &attached,
            fall_on_front,
            angle,
            death_time: self.world_age as f32,
            reanimate_time: death.reanimate_time,
        };
        let next = self.reanimation_for_death(target, &body);
        if let Some(state) = &next {
            writes.extend(self.reanimation_write(state));
        }
        if let Some(key) = self.generator_manual_key(target) {
            writes.push(nec_persist::StoreWrite::delete(key));
        }
        if let Some(key) = self.craft_knowledge_key(target) {
            writes.push(nec_persist::StoreWrite::delete(key));
        }
        let whitelist = match self.stage_whitelist_death(target, &mut writes) {
            Ok(change) => change,
            Err(error) => {
                eprintln!("could not stage whitelist change for player {target}: {error}");
                self.pending_player_deaths.insert(target, pending);
                return;
            }
        };
        if let Err(error) = self.inventory.add_corpse_with(square, &body, Some(target), writes)
        {
            eprintln!("m5: could not save player {target}'s body: {error:?}");
            self.pending_player_deaths.insert(target, pending);
            return;
        }
        eprintln!(
            "m5: player {target} died at ({x:.1}, {y:.1}, {z:.1}), killer {killer:?}; {} items to the corpse",
            inventory.items.len()
        );
        self.corpse_expiry.remember(object_id.0, target);
        let message = death.encode_with_inventory(body.inventory, body.worn, body.attached);
        if let Some(next) = next {
            self.reanimations = next;
            let mut recipients: Vec<_> = self
                .zombie_connections()
                .into_iter()
                .filter(|connection| {
                    connection.id != target
                        && connection.relevant_to(x, y, f32::from(connection.relevant_range) * 8.0)
                })
                .map(|connection| connection.id)
                .collect();
            recipients.push(target);
            for recipient in recipients {
                self.push(
                    Target::Player(recipient),
                    PacketType::PlayerDeath,
                    message.clone(),
                );
            }
        } else {
            self.push(Target::Near, PacketType::PlayerDeath, message);
        }
        if let Some(change) = whitelist {
            self.apply_whitelist_death(change);
        }
        self.cancel_trades(target);
        self.dead.insert(target);
        self.record_queue_player_death(target, killer.1);
        self.death_squares.insert(target, (square.x, square.y, square.z));
        self.announce_player_death(target, killer);
        self.forget_player_fire_clock(target);
        self.clear_body_turn(target);
        self.latest_player_motion.remove(&target);
        self.active_climbs.remove(&target);
        self.speak_colours.remove(&target);
        self.synced_variables.remove(&target);
        self.active_window_actions.remove(&target);
        self.pending_fitness_enter.remove(&target);
        self.fall_history.remove(&target);
        self.timed.retain(|action| action.online_id != target);
        self.release_craft_benches(target);
        self.transactions.disconnect(target as u64);
        self.generator_drops.retain(|drop| drop.actor != target);
        self.worn_garments.remove(&target);
        self.player_attachments.remove(&target);
        self.suppressed_hotbar_models
            .retain(|(actor, _)| *actor != target);
        self.completed_hotbar_attach.remove(&target);
        self.player_fall_on_front.remove(&target);
        self.descriptors.remove(&target);
        self.visuals.remove(&target);
        self.hands.remove(&target);
        self.bodies.remove(&target);
        self.weight_progress.remove(&target);
        self.health_sync.remove(&target);
        self.observed_skills.remove(&target);
        self.zombie_sight.remove(&target);
        self.corpse_sickness_rates.remove(&target);
        self.respirator_charge_sync.retain(|(player, _), _| *player != target);
        self.thermal_players.remove(&target);
        self.reported_carry.remove(&target);
        self.reported_movement.remove(&target);
        self.player_seating.remove(&target);
        self.player_aiming_since.remove(&target);
        self.player_aim_movement.remove(&target);
        self.firearm_spent.retain(|(owner, _), _| *owner != target);
        self.pending_load_injuries.remove(&target);
        self.forget_medical_life(target);
        self.garments.remove(&target);
        self.positions.remove(&target);
        self.sneaking_players.remove(&target);
    }

    /// The character's `HumanVisual.save` from its `CreatePlayer`, for its corpse.
    pub fn set_visual(&mut self, online_id: i16, visual: Vec<u8>) {
        self.visuals.insert(online_id, visual);
    }

    pub fn set_sandbox(&mut self, sandbox: nec_game::population::Sandbox) {
        self.canned_food_modifier = sandbox.loot_rates.canned_food();
        self.apply_sandbox(sandbox, true);
    }

    fn apply_sandbox(&mut self, sandbox: nec_game::population::Sandbox, initialize_season: bool) {
        self.rebase_brush_clock(sandbox.minutes_per_day());
        self.climate.configure(
            self.world_age,
            initialize_season.then_some(sandbox.temperature),
            sandbox.rain,
        );
        self.climate.configure_cycles(self.world_age, &sandbox);
        self.inventory.configure_loot(&sandbox, initialize_season);
        self.sandbox = sandbox;
        if let Some(map) = &self.map {
            map.set_growth_tick(self.erosion_time()[2]);
        }
        self.sample_carried_food_clock();
    }

    pub(crate) fn sandbox(&self) -> &nec_game::population::Sandbox {
        &self.sandbox
    }

    /// A number to pick a spawn point with, different for every call.
    pub fn spawn_roll(&mut self) -> u32 {
        self.spawn_counter = self.spawn_counter.wrapping_add(0x9E37_79B9_7F4A_7C15);
        // The clock is mixed in so a restarted server does not repeat its first squares.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let mut z = self.spawn_counter ^ self.zombie_seed ^ now;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) as u32
    }

    #[cfg(test)]
    pub fn is_dead(&self, online_id: i16) -> bool {
        self.dead.contains(&online_id)
    }

    /// The connection is gone: its queued transactions are dropped (nothing had
    /// been applied) and its inventory leaves memory (it is already on disk).
    pub fn session_gone(&mut self, online_id: i16) {
        self.resolve_world_writes(true);
        self.finish_exertion();
        self.release_locals(online_id);
        self.light_clocks.remove(&online_id);
        self.light_updates.remove(&online_id);
        self.delayed_exits.remove(&online_id);
        self.release_corpse_on_exit(online_id);
        self.corpse_expiry.clear_releases(online_id);
        if !self.settle_player_fire(online_id) {
            self.settle_player_fire(online_id);
        }
        self.leave_vehicles(online_id);
        self.leave_topology(online_id);
        self.leave_farming(online_id);
        self.stop_fishing(online_id);
        self.leave_foraging(online_id);
        self.leave_animals(online_id);
        self.leave_fire(online_id);
        self.leave_sounds(online_id);
        if let Some(death) = self.pending_player_deaths.remove(&online_id) {
            self.kill_player_with_pose(online_id, death.killer, death.angle, death.fall_on_front);
            self.pending_player_deaths.remove(&online_id);
        }
        // The character save needs the server-applied flags from the online record.
        self.save_profile(online_id);
        self.leave_services(online_id);
        self.safety_cooldowns.remove(&online_id);
        self.reanimations.leave(online_id);
        let now = self.now_ms();
        self.zombies.connection_gone(online_id, now);
        self.save_pending_ordinary();
        self.forget_remote_player(online_id);
        self.remote_players
            .retain(|(observer, _)| *observer != online_id);
        self.positions.remove(&online_id);
        self.sneaking_players.remove(&online_id);
        self.speak_colours.remove(&online_id);
        self.synced_variables.remove(&online_id);
        self.names.remove(&online_id);
        self.hands.remove(&online_id);
        self.worn_garments.remove(&online_id);
        self.player_attachments.remove(&online_id);
        self.completed_hotbar_attach.remove(&online_id);
        self.player_fall_on_front.remove(&online_id);
        self.slots.remove(&online_id);
        self.swing_previews.remove(&online_id);
        self.death_squares.remove(&online_id);
        self.effect_delivery.forget(online_id);
        self.safety_toggles.remove(&online_id);
        self.safety_zone_since.remove(&online_id);
        self.logged_lists.remove(&online_id);
        self.logged_syncs.remove(&online_id);
        self.dead.remove(&online_id);
        self.bodies.remove(&online_id);
        self.weight_progress.remove(&online_id);
        self.health_sync.remove(&online_id);
        self.observed_skills.remove(&online_id);
        self.zombie_sight.remove(&online_id);
        self.corpse_sickness_rates.remove(&online_id);
        self.respirator_charge_sync.retain(|(player, _), _| *player != online_id);
        self.thermal_players.remove(&online_id);
        self.reported_carry.remove(&online_id);
        self.reported_movement.remove(&online_id);
        self.pending_load_injuries.remove(&online_id);
        self.forget_medical_life(online_id);
        self.garments.remove(&online_id);
        self.visuals.remove(&online_id);
        self.descriptors.remove(&online_id);
        self.relevant_ranges.remove(&online_id);
        self.population_history.view_widths.remove(&online_id);
        self.clear_population_view_reservation(online_id);
        self.spawn_guards.retain(|(id, ..)| *id != online_id);
        self.timed.retain(|action| action.online_id != online_id);
        self.release_craft_benches(online_id);
        let dropped = self.transactions.disconnect(online_id as u64);
        self.generator_drops.retain(|drop| drop.actor != online_id);
        self.inventory.player_left(online_id);
        if dropped > 0 {
            eprintln!("m4: dropped {dropped} unfinished transactions of player {online_id}");
        }
    }

    fn forget_remote_player(&mut self, online_id: i16) {
        // Both disconnect and replacement on the same connection retire this
        // identity. Never charge the next occupant for a pending knife or kill.
        for death in &mut self.pending_zombie_deaths {
            if death.killer == online_id {
                death.killer = -1;
                death.knife = None;
            }
        }
        self.retire_loading_profile(online_id);
        self.latest_player_motion.remove(&online_id);
        self.active_climbs.remove(&online_id);
        self.active_window_actions.remove(&online_id);
        self.pending_fitness_enter.remove(&online_id);
        self.fall_history.remove(&online_id);
        self.suppressed_hotbar_models
            .retain(|(actor, _)| *actor != online_id);
        self.player_seating.remove(&online_id);
        self.player_aiming_since.remove(&online_id);
        self.player_aim_movement.remove(&online_id);
        self.firearm_spent
            .retain(|(owner, _), _| *owner != online_id);
        let observers: Vec<_> = self
            .remote_players
            .iter()
            .filter_map(|&(observer, player)| (player == online_id).then_some(observer))
            .collect();
        for observer in observers {
            self.remote_players.remove(&(observer, online_id));
            self.push(
                Target::Player(observer),
                PacketType::PlayerTimeout,
                online_id.to_be_bytes().to_vec(),
            );
        }
    }

    fn character_full_name(&self, actor: i16) -> String {
        self.descriptors
            .get(&actor)
            .and_then(|bytes| nec_proto::survivor_desc_full_name(bytes))
            .unwrap_or_else(|| "Bob Smith".to_owned())
    }

    fn item_excluded_from_recipes(&self, actor: i16, item: &nec_proto::item::ItemRecord) -> bool {
        item.mod_data().is_some_and(|data| {
            data.get_str(Self::ITEM_NO_RECIPES)
                .is_some_and(|name| name == self.character_full_name(actor))
        })
    }

    const ITEM_NO_RECIPES: &'static str = "itemNoRecipes";

    /// A client's `ConnectionPlayer` identifies its local slot. Also accept the
    /// sender's online ID. Outgoing `ConnectionPlayer` fields use online IDs.
    fn wire_player_is(&self, online_id: i16, wire: i16) -> bool {
        wire == online_id || self.slots.get(&online_id) == Some(&wire)
    }

    fn resolve_container_player(&self, online_id: i16, container: &mut ContainerId) {
        if let ContainerId::PlayerInventory { player }
        | ContainerId::InventoryContainer { player, .. } = container
        {
            if self.wire_player_is(online_id, *player) {
                *player = online_id;
            }
        }
    }

    /// Normalize the sender's request to online IDs for inventory access and replies.
    fn transaction_to_internal(
        &self,
        online_id: i16,
        mut packet: ItemTransaction,
    ) -> ItemTransaction {
        if self.wire_player_is(online_id, packet.player) {
            packet.player = online_id;
        }
        for entry in &mut packet.entries {
            self.resolve_container_player(online_id, &mut entry.source);
            self.resolve_container_player(online_id, &mut entry.destination);
        }
        packet
    }

    pub fn on_client_command(&mut self, actor: i16, payload: &[u8]) {
        let Ok(command) = nec_proto::table::Command::decode(payload) else {
            return;
        };
        let Some(&slot) = self.slots.get(&actor) else {
            return;
        };
        // GameServer.receiveClientCommand resolves -1 via getAnyPlayerFromConnection.
        // This session has one actor. Never take an identity from the argument table
        // or relax the explicit-slot requirement of negotiated extensions.
        let implicit_actor = command.slot == u8::MAX && !command.module.starts_with("Necrod");
        if (slot != i16::from(command.slot) && !implicit_actor)
            || self.dead.contains(&actor)
            || !self.positions.contains_key(&actor)
        {
            return;
        }
        if command.module == "NecrodWorldEdit" {
            self.negotiate_world_edit(actor, &command);
            return;
        }
        if command.module == "NecrodMovement" {
            self.on_swing_command(actor, &command, Instant::now());
            return;
        }
        self.log_client_command(actor, &command);
        if command.module == "map" {
            self.on_visited_command(actor, &command);
            return;
        }
        if command.module == "hutch" {
            self.editor_hutch_dirt(actor, &command);
            return;
        }
        if command.module == "event" && command.verb == "thunder" {
            self.editor_thunder(actor, &command);
            return;
        }
        if command.module == "debugScenario" && command.verb == "addEnclosure" {
            self.debug_enclosure(actor);
            return;
        }
        if command.module == "debugAction" && matches!(command.verb.as_str(),"getDoorKey" | "getBuildingKey") {
            self.editor_key(actor, &command);
            return;
        }
        if matches!(command.module.as_str(), "bbq" | "fireplace") && command.verb == "setFuel" {
            self.editor_fuel(actor, &command);
            return;
        }
        if command.module == "stove" && command.verb == "setOvenParamsAndToggle" {
            self.on_stove_panel(actor, &command);
            return;
        }
        if command.module == "fishing" {
            self.on_rod_command(actor, &command);
            return;
        }
        if command.module == "NecrodEffects" {
            self.on_effect_command(actor, &command);
        }
        if command.module == "object" {
            if matches!(command.verb.as_str(), "clearContainerExplore" | "updateOverlaySprite") {
                self.on_container_refill(actor, &command);
                return;
            }
            if matches!(command.verb.as_str(), "removeWorldItem" | "removeWorldItemsInArea") {
                self.remove_world_items(actor, &command);
                return;
            }
            if command.verb == "emptyTrash" {
                self.empty_trash(actor, &command);
                return;
            }
            self.on_fire_command(actor, &command);
            self.on_remote_trap_command(actor, &command);
        }
        if command.module == "animal" {
            self.on_animal_command(actor, &command);
        }
        if command.module == "vehicle" {
            self.on_vehicle_command(actor, &command, crate::server_nanos() / 1_000_000);
        }
        if command.module == "player" && matches!(command.verb.as_str(),
            "onHealthCheat" | "onHealthCheatCurrentPlayer")
        {
            self.on_health_cheat(actor, &command);
            return;
        }
        if command.module == "player" && command.verb == "setWeight" {
            self.on_set_weight(actor, &command);
            return;
        }
        if command.module == "player" && command.verb == "onVehicleSleep" {
            self.on_vehicle_sleep(actor, &command);
        }
        if command.module == "deadBody" {
            self.on_corpse_deposit(actor, &command);
        }
    }

    /// `ItemTransaction` (120) from a client.
    pub fn on_item_transaction(&mut self, peer: SocketAddr, online_id: i16, payload: &[u8]) {
        let packet = match ItemTransaction::decode(payload) {
            Ok(packet) => packet,
            Err(error) => {
                eprintln!("m4: could not decode ItemTransaction: {error}");
                return;
            }
        };
        let now = self.now_ms();
        match packet.state {
            TransactionState::Request => {
                if self.pending_player_deaths.contains_key(&online_id) {
                    self.push(Target::Peer(peer), PacketType::ItemTransaction, reject(packet.id).encode());
                    return;
                }
                let wire = packet.clone();
                let packet = self.transaction_to_internal(online_id, packet);
                let reply = if names_only(online_id, &packet)
                    && packet.entries.iter().all(|entry| {
                        self.services
                            .house_container_allowed(online_id, &entry.source)
                            && self
                                .services
                                .house_container_allowed(online_id, &entry.destination)
                            && self.trough_container_allowed(&entry.source)
                            && self.trough_container_allowed(&entry.destination)
                            && self.laundry_container_allowed(&entry.source)
                            && self.laundry_container_allowed(&entry.destination)
                            && self
                                .topology
                                .container_allowed(&entry.source, self.map.as_deref())
                            && self
                                .topology
                                .container_allowed(&entry.destination, self.map.as_deref())
                            && self.vehicles.container_allowed(
                                online_id,
                                self.positions.get(&online_id).copied(),
                                &entry.source,
                            )
                            && self.vehicles.container_allowed(
                                online_id,
                                self.positions.get(&online_id).copied(),
                                &entry.destination,
                            )
                    }) {
                    self.request_generator_drop(online_id, now, &packet)
                        .unwrap_or_else(|| {
                            let timing = self.transfer_timing(online_id);
                            self.transactions.request_with_timing(
                                &mut self.inventory,
                                online_id as u64,
                                now,
                                packet,
                                timing,
                            )
                        })
                } else {
                    let packet = wire;
                    // A client may only move items in its own inventory.
                    eprintln!(
                        "m4: transaction {} names another player's inventory (the packet's player {}, the session's {online_id}; {:?})",
                        packet.id,
                        packet.player,
                        packet
                            .entries
                            .iter()
                            .map(|entry| (&entry.source, &entry.destination))
                            .collect::<Vec<_>>()
                    );
                    reject(packet.id)
                };
                self.push(
                    Target::Peer(peer),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
            // The client cancelling its own transaction.
            TransactionState::Reject => {
                self.transactions.cancel(online_id as u64, packet.id);
                self.generator_drops
                    .retain(|drop| (drop.actor, drop.reply.id) != (online_id, packet.id));
            }
            // Only the server sends these.
            TransactionState::Accept | TransactionState::Done => {
                eprintln!("m4: ignoring a client-sent {:?} transaction", packet.state);
            }
        }
    }

    /// `RequestItemsForContainer` (134): the contents, filling the container
    /// first on its first opening.
    pub fn on_request_items(&mut self, peer: SocketAddr, online_id: i16, payload: &[u8]) {
        let mut request = match RequestItemsForContainer::decode(payload) {
            Ok(request) => request,
            Err(error) => {
                eprintln!("m4: could not decode RequestItemsForContainer: {error}");
                return;
            }
        };
        self.resolve_container_player(online_id, &mut request.container);
        if !self.wire_player_is(online_id, request.player)
            || !container_is_visible_to(&request.container, online_id)
            || !self
                .services
                .house_container_allowed(online_id, &request.container)
            || !self.trough_container_allowed(&request.container)
            || !self
                .topology
                .container_allowed(&request.container, self.map.as_deref())
            || !self.vehicles.container_allowed(
                online_id,
                self.positions.get(&online_id).copied(),
                &request.container,
            )
        {
            eprintln!("m4: player {online_id} asked for another player's container");
            return;
        }
        let first_time = matches!(request.container, ContainerId::ObjectContainer { .. } | ContainerId::DeadBody { .. })
            && matches!(self.inventory.is_explored(&request.container), Ok(false));
        self.sample_carried_food_clock();
        use nec_game::inventory::ContainerOpen;
        let container = request.container.clone();
        let send = move |game: &mut Game, items: Vec<nec_proto::item::ItemRecord>| {
            let body = inventory::encode_add_items(&container, &items);
            // A fresh fill concerns everyone who has the container open.
            if first_time && !game.services.protected_container(&container) {
                game.push(Target::Near, PacketType::AddInventoryItemToContainer, body);
                return;
            }
            if first_time {
                let observers: Vec<_> = game
                    .positions
                    .keys()
                    .copied()
                    .filter(|&id| {
                        id != online_id
                            && game
                                .services
                                .house_container_allowed(id, &container)
                    })
                    .collect();
                for observer in observers {
                    game.push(
                        Target::Player(observer),
                        PacketType::AddInventoryItemToContainer,
                        body.clone(),
                    );
                }
            }
            game.push(
                Target::Peer(peer),
                PacketType::AddInventoryItemToContainer,
                body,
            );
        };
        match self.with_loot_cars(|inv, pick, outfits| {
            inv.begin_open_with_cars(&request.container, outfits, true, pick)
        }) {
            Ok(ContainerOpen::Ready(items)) => send(self, items),
            Ok(ContainerOpen::Pending(result, loot)) => {
                self.after_commit(result, move |game, saved| {
                    match saved {
                        Ok(()) => {
                            let items = loot.publish(&mut game.inventory);
                            send(game, items);
                        }
                        Err(error) => eprintln!("m4: first loot save failed: {error}"),
                    }
                });
                self.pending_publication.as_mut().unwrap().corpse_fill =
                    matches!(request.container, ContainerId::DeadBody { .. });
            }
            Err(reason) => eprintln!("m4: RequestItemsForContainer refused: {reason:?}"),
        }
    }

    /// Validate the object and class before applying a client SyncIsoObject.
    /// A locked door can report the same state every frame during a thump.
    pub fn on_sync_iso_object(&mut self, peer: SocketAddr, online_id: Option<i16>, payload: &[u8]) {
        use nec_proto::map_object as class;
        let mut sync = match inventory::SyncIsoObject::decode(payload) {
            Ok(sync) => sync,
            Err(error) => {
                eprintln!("m4: could not decode SyncIsoObject: {error}");
                return;
            }
        };
        if sync.exist != 1 || sync.index < 0 {
            return;
        }
        let object = i16::from(sync.index);
        let square = (sync.x, sync.y, sync.z);
        let door_report = (sync.class_id == class::CLASS_DOOR)
            .then(|| inventory::DoorSync::parse(&sync.body)).flatten();
        // Compare only fields this report can persist. An unrecorded door
        // still needs its first write even when it matches the map defaults.
        let previous = door_report.as_ref().and_then(|door| self.repeated_saving_door(&sync, door));
        let repeated = previous.is_some() || door_report.as_ref().is_some_and(|door| {
            !door.has_parts && object_state::door_of(self.inventory.store(), square, object)
                .is_some_and(|(open, locked, by_key, _)| {
                    (open, locked, by_key) == (door.open, door.locked, door.locked_by_key)
                })
        });
        if !repeated && self.exertion_pending() {
            self.finish_exertion();
            self.advance_received_clock();
        }
        if let Some(actor) = online_id.filter(|&id| !self.house_interaction_allowed(id, sync.x, sync.y)) {
            if sync.class_id != class::CLASS_DOOR {
                return;
            }
            let at = ObjectRef { x: sync.x, y: sync.y, z: sync.z as i8, index: object };
            if i32::from(at.z) != sync.z {
                return;
            }
            if let Some(door) = door_report {
                if let Some((tile, open)) = self.visitor_door(actor, at) {
                    if door.open != open && !door.locked && !door.locked_by_key {
                        let _ = self.apply_door_toggle(actor, at, &tile);
                    }
                }
            }
            return;
        }
        if let Some((id, tile)) = self.built_glass(square, object) {
            let Some(actor) = online_id else { return };
            if sync.class_id != class::CLASS_WINDOW || !self.near_site(actor, square, 2.75) { return; }
            let Some(window) = WindowSync::parse(&sync.body) else { return };
            let old = self.built_glass_state(id);
            if old.destroyed || window != (WindowSync { open: window.open, ..old })
                || (window.open && self.aperture_is_barricaded(square, tile.north)) { return; }
            let write = self.glass_write(square, object, &window);
            if self.inventory.store_mut().commit(&[write]).is_ok() {
                self.push(Target::Others(peer), PacketType::SyncIsoObject, sync.encode());
            }
            return;
        }
        if let Some((_, row)) = self.dynamic_object(square, i32::from(object)) {
            let expected = match &row.form {
                topology::Form::Generator(_) => class::CLASS_GENERATOR,
                topology::Form::Charger(_) => class::CLASS_CAR_BATTERY_CHARGER,
                topology::Form::Thumpable { .. } => class::CLASS_THUMPABLE,
                _ => return,
            };
            if sync.class_id != expected {
                return;
            }
            let divergent_door = matches!(row.form,
                topology::Form::Thumpable { door: true, open, .. }
                    if sync.body.len() == 25 && sync.body[9] == u8::from(!open));
            // The context key uses IsoThumpable.ToggleDoor and sends SyncIsoObject.
            // A mouse click instead queues ISOpenCloseDoor. Admit only the same edit.
            if divergent_door && online_id.is_some_and(|actor|
                self.apply_built_door_sync(actor, square, object, payload))
            {
                return;
            }
            if self.reconcile_generator_sync(online_id, square, &sync)
                || self.reconcile_charger_sync(online_id, square, sync.index)
            {
                return;
            }
            if online_id.is_some_and(|actor| self.near_site(actor, square, 2.5)) {
                self.tell_thumpable_state(square, object, -1);
            } else if let Some(actor) = online_id.filter(|&actor| divergent_door && self.near_site(actor, square, 88.0)) {
                // An observer can locally toggle a streamed door outside interaction
                // range. Correct only its divergent open bit, never apply the report.
                if let Some(out) = self.thumpable_state_payload(square, object, -1) {
                    self.push(Target::Player(actor), PacketType::SyncIsoObject, out);
                }
            }
            return;
        }
        if sync.class_id == class::CLASS_STOVE && self.on_stove_sync(peer, online_id, &sync) {
            return;
        }
        if sync.class_id == class::CLASS_LIGHT_SWITCH && self.on_room_light_sync(peer, online_id, &sync) {
            return;
        }
        let recorded = match self
            .inventory
            .object_class_at(sync.x, sync.y, sync.z, object)
        {
            Some(ObjectClass::Door(tile)) => {
                if sync.class_id != class::CLASS_DOOR {
                    return;
                }
                let Some(mut door) = door_report else {
                    eprintln!("m4: SyncIsoObject door body is not a door body, ignored");
                    return;
                };
                let (open, locked, by_key, key) =
                    previous.unwrap_or_else(|| self.door_state(square, object, &tile));
                if tile.kind == nec_world::DoorKind::Double && door.open != open {
                    if let Some(actor) = online_id.filter(|&actor| self.near_site(actor, square, 2.5)) {
                        let at = ObjectRef { x: sync.x, y: sync.y, z: sync.z as i8, index: object };
                        let _ = self.apply_door_toggle(actor, at, &tile);
                    }
                    return;
                }
                if tile.kind == nec_world::DoorKind::Garage && door.open != open {
                    if let Some(actor) = online_id {
                        let at = ObjectRef { x: sync.x, y: sync.y, z: sync.z as i8, index: object };
                        if self.near_site(actor, square, 2.5) {
                            let _ = self.toggle_garage_door(actor, at, &tile, door.open, key);
                        }
                    }
                    return;
                }
                if door.open && !open && self.aperture_is_barricaded(square, tile.north) {
                    return;
                }
                let changes_lock = locked != door.locked || by_key != door.locked_by_key;
                // Tools > Door Lock sends 197 even for a forced lock. Accept
                // only the two lock flags and keep all other fields authoritative.
                if changes_lock && tile.kind == nec_world::DoorKind::Plain
                    && door.open == open && door.locked_by_key == (door.locked && key != -1)
                    && !door.has_parts && !door.was_trying_toggle_locked && !door.was_trying_toggle_barricaded
                    && online_id.is_some_and(|id| !self.dead.contains(&id)
                        && self.has_capability(id, "UseDebugContextMenu") && self.near_site(id, square, 24.))
                {
                    let store = self.inventory.store();
                    door.health = object_state::door_health_of(store, square, object).unwrap_or(tile.health);
                    door.last_player = online_id.unwrap_or(-1);
                    let write = object_state::door_with_sheet(square, object,
                        (open, door.locked, door.locked_by_key, key), Some(door.health),
                        object_state::door_flags(store, square, object));
                    if self.inventory.store_mut().commit(&[write]).is_ok() {
                        sync.body = door.encode();
                        self.push(Target::Others(peer), PacketType::SyncIsoObject, sync.encode());
                    }
                    return;
                }
                if object_state::custom_locked(self.inventory.store(), square, object)
                    && (changes_lock || (!open && door.open))
                    && !(door.open && !open && !door.locked && !door.locked_by_key && key != -1
                        && online_id.is_some_and(|id| self.near_site(id, square, 2.5)
                            && self.inventory.has_building_key(id, key)))
                {
                    return;
                }
                let opens_locked = !open && (locked || by_key) && door.open;
                if key != -1
                    && (changes_lock || opens_locked)
                    && !online_id.is_some_and(|player| {
                        self.can_use_lock(
                            player,
                            ObjectRef {
                                x: sync.x,
                                y: sync.y,
                                z: sync.z as i8,
                                index: object,
                            },
                            key,
                        )
                    })
                {
                    return;
                }
                // Stock forwards the server's state without replaying the
                // sender's failed toggle on the other clients.
                if !door.has_parts && (door.was_trying_toggle_locked || door.was_trying_toggle_barricaded) {
                    door.was_trying_toggle_locked = false;
                    door.was_trying_toggle_barricaded = false;
                    sync.body = door.encode();
                }
                if repeated {
                    Ok(())
                } else {
                    object_state::apply_door_sync(self.inventory.store_mut(), square, object, &door)
                }
            }
            Some(ObjectClass::Window(tile)) => {
                if sync.class_id != class::CLASS_WINDOW {
                    return;
                }
                let Some(window) = WindowSync::parse(&sync.body) else {
                    eprintln!("m4: SyncIsoObject window body is not a window body, ignored");
                    return;
                };
                if window.open && self.aperture_is_barricaded(square, tile.north) {
                    return;
                }
                object_state::set_window_sync(self.inventory.store_mut(), square, object, &window)
            }
            Some(ObjectClass::Curtain { .. }) => return, // Authoritative timed action only.
            None | Some(ObjectClass::Tree(_) | ObjectClass::WindowFrame { .. }) => {
                eprintln!(
                    "m4: SyncIsoObject for object {object} at ({}, {}, {}): neither a door nor a window, ignored",
                    sync.x, sync.y, sync.z
                );
                return;
            }
        };
        if let Err(error) = recorded {
            eprintln!("m4: could not record a door or window: {error}");
            return;
        }
        self.push(
            Target::Others(peer),
            PacketType::SyncIsoObject,
            sync.encode(),
        );
    }

    /// The install's outfits: what zombies wear, and so what their corpses hold.
    pub fn set_outfits(
        &mut self,
        items: std::sync::Arc<nec_game::outfit_items::OutfitItems>,
        table: nec_game::outfit_table::OutfitTable,
    ) {
        self.outfits = Some((items, table));
    }

    pub fn set_zombie_seed(&mut self, seed: u64) {
        self.zombie_seed = seed;
        self.appearance_rng = nec_game::loot::Rng::new(seed ^ 0x517c_c1b7_2722_0a95);
        self.key_rng = nec_game::loot::Rng::new(seed ^ 0x85f6_2e6e_8310_4915);
    }

    pub(crate) fn prepare_floor_items(&mut self, wx: i32, wy: i32) -> std::io::Result<()> {
        if !self.floor_checked_chunks.contains(&(wx, wy)) {
            self.inventory.expire_world_items(wx, wy, &self.sandbox)
                .map_err(|e| std::io::Error::other(format!("floor load ({wx},{wy}): {e:?}")))?;
            self.floor_checked_chunks.insert((wx, wy));
        }
        Ok(())
    }

    /// Whether chunk `(wx, wy)` has not been populated yet.
    pub fn chunk_needs_zombies(&self, wx: i32, wy: i32) -> bool {
        !self.spawned_chunks.contains(&(wx, wy))
    }

    /// `PlayerSpawns.playerSpawnedAt`: a character appeared in the building whose bounding
    /// box (world squares, inclusive) is `building`, if any. For [`SPAWN_GRACE_MS`] no
    /// zombie is made there (the box widened by 15 squares for `ZombieLore.
    /// PlayerSpawnZombieRemoval = 1`, as is; 4 turns it off) and the zombies already
    /// there are removed. Returns how many were removed.
    pub fn player_spawned_at(
        &mut self,
        online_id: i16,
        removal: u8,
        building: Option<(i32, i32, i32, i32)>,
        spawn: Option<(i32, i32, i32)>,
    ) -> usize {
        self.spawn_guards.retain(|(id, ..)| *id != online_id);
        let Some((x0, y0, x1, y1)) = building else {
            return 0;
        };
        let room = spawn.and_then(|(x, y, z)| self.map.as_ref()?.room_id_at(x, y, z));
        let building_id = spawn.and_then(|(x, y, z)| self.map.as_ref()?.building_id_at(x, y, z));
        let margin = match removal {
            1 => SPAWN_MARGIN,
            2 if spawn.is_none() || building_id.is_some() => 0,
            3 if room.is_some() => 0,
            _ => return 0,
        };
        let zone = (x0 - margin, y0 - margin, x1 + margin, y1 + margin);
        let area = SpawnArea {
            bounds: zone,
            building: building_id.filter(|_| removal == 2),
            room: room.filter(|_| removal == 3),
        };
        let now = self.now_ms();
        self.spawn_guards
            .retain(|(_, _, until)| until.is_none_or(|u| u > now));
        self.spawn_guards.push((online_id, area, None));
        self.remove_zombies_in_spawn_area(online_id, area, false)
    }

    fn clear_registered_spawn_building(&mut self, online_id: i16, (x, y, z): (f32, f32, f32)) {
        let Some(map) = self.map.as_ref() else { return };
        let (x, y, z) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let Some(building) = map.building_id_at(x, y, z) else { return };
        if self.is_registered_spawn_building(building) {
            if let Some(bounds) = map.building_bounds_at(x, y, z) {
                self.remove_zombies_in_spawn_area(online_id, SpawnArea {
                    bounds,
                    building: Some(building),
                    room: None,
                }, true);
            }
        }
    }

    fn remove_zombies_in_spawn_area(&mut self, online_id: i16, area: SpawnArea, materialized_only: bool) -> usize {
        let zone = area.bounds;
        let mut ids = self.zombies.ids_inside((
            zone.0 as f32,
            zone.1 as f32,
            zone.2 as f32 + 1.0,
            zone.3 as f32 + 1.0,
        ));
        ids.retain(|id| {
            // Stock scans the live cell list. Necrod assigns a simulation owner
            // when a zombie becomes active around a connected player.
            (!materialized_only || self.zombies.owner_of(*id).is_some())
                && !self.zombie_death_pending(*id)
                && self.zombies.packet(*id).is_some_and(|packet| {
                area.contains(self.map.as_deref(), packet.x.floor() as i32, packet.y.floor() as i32,
                    i32::from(packet.z.unwrap_or(0)))
            })
        });
        if let Err(error)=self.retire_removed_ordinary_zombies(&ids) {
            eprintln!("spawn-area zombie removal pending: {error}");
            self.pending_spawn_removals.extend(ids.iter().filter_map(|&id| self.zombies.incarnation(id).map(|generation| (id,generation))));
            self.next_spawn_removal_retry_ms=self.now_ms().saturating_add(1000);
            return 0;
        }
        let connections = self.zombie_connections();
        let mut events = self.zombies.remove_many(&ids, &connections);
        for id in &ids {
            self.zombie_appearances.remove(id);
            self.zombie_keys.remove(id);
            self.story_keys.remove(id);
        }
        // The spawning connection forgets them too: a character that has just died is no
        // longer among the connections the arbiter works from, yet its client still draws
        // what it was simulating.
        if !ids.is_empty()
            && !events.iter().any(
                |e| matches!(e, nec_game::zombies::Event::Delete { to, .. } if *to == online_id),
            )
        {
            events.push(nec_game::zombies::Event::Delete {
                to: online_id,
                ids: ids.clone(),
            });
        }
        self.push_zombie_events(events);
        if !ids.is_empty() {
            eprintln!("m5: removed {} zombies near the player spawn", ids.len());
        }
        ids.len()
    }

    /// Whether `PlayerSpawns.allowZombie` refuses square `(x, y)` now.
    fn spawn_refused(&self, x: i32, y: i32, z: i32) -> bool {
        let now = self.now_ms();
        self.spawn_guards
            .iter()
            .any(|(_, area, until)| {
                until.is_none_or(|u| u > now) && area.contains(self.map.as_deref(), x, y, z)
            })
    }

    fn zombie_spawn_square(&self, (wx, wy): (i32, i32), square: &nec_world::ChunkSquare) -> bool {
        let x = wx * 8 + i32::from(square.x);
        let y = wy * 8 + i32::from(square.y);
        let at = (x, y, square.z);
        !self.spawn_refused(x, y, square.z) && self.map.as_ref().is_none_or(|map| {
            let tiles = map.tiles();
            square.sprites.iter().enumerate().any(|(index, &sprite)| {
                tiles.supports_standing(&[self.fires.burnt_sprite(at, index).unwrap_or(sprite)])
            }) || self.object_rows(at).iter().any(|object| tiles.supports_standing(&[object.sprite]))
        })
    }

    /// Populate chunk `(wx, wy)` from its intensity (`M5-ZOMBIES.md` 6b). Each zombie gets
    /// an id nobody else has, up to [`MAX_LIVE_ZOMBIES`]; the next tick gives it an owner.
    /// Returns how many were made.
    pub fn spawn_chunk_zombies(
        &mut self,
        population: &nec_game::population::Population,
        wx: i32,
        wy: i32,
        chunk: &nec_world::Chunk,
    ) -> usize {
        if !self.spawned_chunks.insert((wx, wy)) {
            return 0;
        }
        let mut taken: std::collections::HashSet<i16> = std::collections::HashSet::new();
        let mut cursor = self.next_zombie_id;
        let mut next_id = || self.allocate_population_id(&mut cursor, &mut taken);
        let refuse = |x: i32, y: i32| self.spawn_refused(x, y, 0);
        let refused = chunk
            .squares
            .iter()
            .filter(|q| q.z == 0 && refuse(wx * 8 + i32::from(q.x), wy * 8 + i32::from(q.y)))
            .count();
        if refused > 0 {
            eprintln!(
                "m5: chunk ({wx}, {wy}): {refused} squares near a player spawn take no zombie"
            );
        }
        let sandbox = if self.services.active_sandbox() {
            &self.sandbox
        } else {
            &population.sandbox
        };
        let config = if self.services.active_sandbox() { self.population_config() } else { sandbox };
        let (count, quota) = self.initial_chunk_population(config, (wx, wy), chunk.intensity);
        let planned = if matches!(sandbox.zombies, nec_game::population::ZombiePopulation::Stock { .. }) {
            self.initial_chunk_tiles((wx, wy), quota.as_ref())
        } else {
            None
        };
        let made = if count == 0 {
            Vec::new()
        } else if let Some(tiles) = planned {
            let mut floor = [None; 64];
            for square in chunk.squares.iter().filter(|square| square.z == 0) {
                if self.zombie_spawn_square((wx, wy), square) {
                    floor[usize::from(square.x) + usize::from(square.y) * 8] = Some(square);
                }
            }
            let seed = self.zombie_seed ^ (u64::from(wx as u32) << 32) ^ u64::from(wy as u32);
            let mut rng = nec_game::loot::Rng::new(seed);
            let mut made = Vec::new();
            for square in tiles.iter().filter_map(|&tile| floor[usize::from(tile)]) {
                let Some(id) = next_id() else { break };
                let at = (wx * 8 + i32::from(square.x), wy * 8 + i32::from(square.y));
                made.push(population.zombie_at(sandbox, id, at, square.room.as_deref(), &mut rng));
            }
            made
        } else {
            population.place_zombies(
                sandbox,
                self.zombie_seed,
                (wx, wy),
                chunk,
                count,
                &mut next_id,
                &|square| self.zombie_spawn_square((wx, wy), square),
            )
        };
        for zombie in &made {
            self.ensure_zombie_appearance(zombie.id, zombie.outfit_id);
            self.assign_zombie_key(zombie);
        }
        match self.commit_ordinary_spawn_batch(made,(wx,wy),quota) {
            Ok(count)=> { self.next_zombie_id=cursor; count },
            Err(error)=> {
                self.spawned_chunks.remove(&(wx,wy));
                eprintln!("chunk zombie persistence pending: {error}");
                0
            }
        }
    }

    fn allocate_population_id(
        &self,
        cursor: &mut i16,
        reserved: &mut std::collections::HashSet<i16>,
    ) -> Option<i16> {
        if self.zombies.len() + reserved.len() >= nec_game::zombies::MAX_LIVE_ZOMBIES {
            return None;
        }
        for _ in 0..=i16::MAX {
            *cursor = if *cursor == i16::MAX { 0 } else { *cursor + 1 };
            if !self.zombies.contains(*cursor) && reserved.insert(*cursor) {
                return Some(*cursor);
            }
        }
        None
    }

    /// The client's `PlayerConnect` range (its chunk grid width) becomes the
    /// connection's `relevantRange` byte, `range / 2 + 2` (`M3-JOIN-HANDSHAKE.md`).
    pub fn set_relevant_range(&mut self, online_id: i16, grid_width: u8) {
        self.relevant_ranges.insert(online_id, grid_width / 2 + 2);
        self.population_history.view_widths.insert(online_id, grid_width.clamp(1, 128));
    }

    fn player_relevant_range(&self, online_id: i16) -> u8 {
        // Until a `PlayerConnect` range is known, use the default grid width.
        self.relevant_ranges
            .get(&online_id)
            .copied()
            .unwrap_or(21 / 2 + 2)
    }

    /// Living positions drive relevance and ordinary ownership. A connected dead
    /// player stays eligible as a fallback for their own reanimated zombie.
    fn zombie_connections(&self) -> Vec<nec_game::zombie_owner::Connection> {
        let mut ids: Vec<i16> = self
            .positions
            .keys()
            .copied()
            .chain(self.reanimations.dead_ids())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter()
            .filter(|id| !self.delayed_exits.contains_key(id))
            .filter_map(|id| {
                let dead = self.reanimations.dead_position(id);
                let (x, y, _) = dead
                    .map(|([x, y, z], _)| (x, y, z))
                    .or_else(|| self.positions.get(&id).copied())?;
                let mut conn = nec_game::zombie_owner::Connection::at(
                    id,
                    self.player_relevant_range(id),
                    x,
                    y,
                );
                if let Some((_, zombie)) = dead {
                    conn.players[0].dead = true;
                    conn.players[0].reanimated_corpse = zombie;
                }
                Some(conn)
            })
            .collect()
    }

    /// Turn the registry's events into packets for the connections they name.
    fn push_zombie_events(&mut self, events: Vec<nec_game::zombies::Event>) {
        use nec_game::zombies::Event;
        use nec_proto::zombie::{IdList, ZombieSynchronization};
        for event in events {
            match event {
                Event::List { to, ids } => {
                    if crate::diagnostics::zombie_debug() && self.logged_lists.insert(to, ids.len()) != Some(ids.len()) {
                        eprintln!("m5: ZombieList to player {to}: {} ids", ids.len());
                    }
                    self.push(
                        Target::Player(to),
                        PacketType::ZombieList,
                        IdList(ids).encode(),
                    );
                }
                Event::Delete { to, ids } => {
                    if crate::diagnostics::zombie_debug() {
                        eprintln!("m5: ZombieDeleteOnClient to player {to}: {} ids", ids.len());
                    }
                    self.push(
                        Target::Player(to),
                        PacketType::ZombieDeleteOnClient,
                        IdList(ids).encode(),
                    );
                }
                Event::Synchronize {
                    to,
                    has_neighbor_player,
                    zombies,
                    reliable,
                } => {
                    let state = (has_neighbor_player, !zombies.is_empty());
                    if crate::diagnostics::zombie_debug() && self.logged_syncs.insert(to, state) != Some(state) {
                        eprintln!(
                            "m5: ZombieSynchronization to player {to}: hasNeighborPlayer {}, {} zombies",
                            u8::from(has_neighbor_player),
                            zombies.len()
                        );
                    }
                    self.push(
                        Target::Player(to),
                        if reliable {
                            PacketType::ZombieSynchronizationReliable
                        } else {
                            PacketType::ZombieSynchronizationUnreliable
                        },
                        ZombieSynchronization {
                            has_neighbor_player,
                            zombies,
                        }
                        .encode(),
                    );
                }
            }
        }
    }

    /// `ReceiveCommand` (113) from a player: the line typed with a leading `/`.
    pub fn on_receive_command(&mut self, online_id: i16, payload: &[u8]) {
        let line = match nec_proto::command::decode_command(payload) {
            Ok(line) => line,
            Err(error) => {
                eprintln!("m5: ReceiveCommand from player {online_id} did not decode: {error}");
                return;
            }
        };
        let Some(username) = self.names.get(&online_id).cloned() else {
            return;
        };
        if self.handle_chat_game(online_id, &username, &line) {
            return;
        }
        if self.moderation_command(Some(online_id), &line).is_some() {
            return;
        }
        if let Some(reply) = self.service_command(Some(online_id), &line) {
            self.service_chat_notice(online_id, &reply);
            return;
        }
        let reply = self.run_command(
            nec_game::commands::Caller::Player(&username),
            Some(online_id),
            &line,
        );
        if reply != "Unknown command." {
            self.service_chat_notice(online_id, &reply);
        }
    }

    fn service_command(&mut self, caller: Option<i16>, line: &str) -> Option<String> {
        self.chat_command(caller, line)
            .or_else(|| caller.and_then(|id| self.client_account_command(id, line)))
            .or_else(|| self.help_command(caller, line))
            .or_else(|| self.script_command(caller, line))
            .or_else(|| self.map_symbol_command(caller, line))
            .or_else(|| self.statistics_command(caller, line))
            .or_else(|| self.voice_ban_command(caller, line))
            .or_else(|| self.log_command(caller, line))
            .or_else(|| self.debug_command(caller, line))
            .or_else(|| self.whitelist_command(caller, line))
            .or_else(|| self.access_level_command(caller, line))
            .or_else(|| self.key_command(caller, line))
            .or_else(|| self.add_vehicle_command(caller, line))
            .or_else(|| self.staff_mode_command(caller, line))
            .or_else(|| self.xp_command(caller, line))
            .or_else(|| self.item_command(caller, line))
            .or_else(|| self.remove_item_command(caller, line))
            .or_else(|| self.player_teleport_command(caller, line))
            .or_else(|| self.horde_command(caller, line))
            .or_else(|| self.safehouse_command(caller, line))
            .or_else(|| self.worldgen_command(caller, line))
            .or_else(|| self.save_command(caller, line))
            .or_else(|| self.option_command(caller, line))
    }

    /// A line typed at the server console: every capability.
    pub fn console_command(&mut self, line: &str) -> String {
        let line = line.trim().trim_start_matches('/');
        if let Some(reply) = self.moderation_command(None, line) {
            return reply;
        }
        if let Some(reply) = self.service_command(None, line) {
            return reply;
        }
        if let Some(result) = self.account_command(line) {
            return result;
        }
        if let Some(result) = self.sound_console(line) {
            return result.to_owned();
        }
        match line.to_ascii_lowercase().as_str() {
            "" => String::new(),
            _ => self.run_command(nec_game::commands::Caller::Console, None, line),
        }
    }

    /// Console callers have every capability. Player replies go only to the caller.
    fn run_command(
        &mut self,
        caller: nec_game::commands::Caller<'_>,
        reply_to: Option<i16>,
        line: &str,
    ) -> String {
        use nec_game::commands::{parse, required, Caller, Command, Refusal};
        let command = match parse(line) {
            Ok(command) => command,
            Err(Refusal::Unknown(_)) => return "Unknown command.".into(),
            Err(Refusal::Usage) => return "Teleport to coordinates. Use /teleportto x,y,z. Example /teleportto 10000,11000,0".into(),
            Err(Refusal::InvalidRainIntensity) => return "Usage: startrain [percent]".into(),
            Err(Refusal::StopRainUsage) => return "Usage: stoprain".into(),
            Err(Refusal::WeatherUsage(usage)) => return usage.into(),
        };
        if let Caller::Player(username) = caller {
            for capability in required(&command, caller) {
                if !reply_to.is_some_and(|id| self.has_capability(id, capability)) {
                    return match capability {
                        nec_game::commands::TELEPORT_TO_COORDINATES | "MakeEventsAlarmGunshot"
                        | nec_game::commands::START_STOP_RAIN => {
                            let line = line.trim().trim_start_matches('/');
                            let line = if line.len() > 4096 { "command" } else { line };
                            format!(r#"Player "{username}" has not right to execute "{line}" command"#)
                        }
                        nec_game::commands::TELEPORT_PLAYER_TO_ANOTHER_PLAYER =>
                            "An Observer can only teleport himself".into(),
                        _ => "Permission denied.".into(),
                    };
                }
            }
        }
        if matches!(command, Command::Gunshot | Command::Chopper(_)) {
            let name = match caller {
                Caller::Player(name) => name,
                Caller::Console => "admin",
            };
            let event = if matches!(command, Command::Gunshot) { "gunshot" } else { "chopper" };
            self.append_server_log("admin.log", &format!("{name} did {event}"));
        }
        let lightning = matches!(command, Command::Lightning(_));
        let (target, x, y, z) = match command {
            Command::Teleport { target, x, y, z } => (target, x, y, z),
            Command::StartRain(intensity) => return self.command_rain(Some(intensity)).into(),
            Command::StopRain => return self.command_rain(None).into(),
            Command::StartStorm(hours) => return self.command_storm(Some(hours)).into(),
            Command::StopWeather => return self.command_storm(None).into(),
            Command::Gunshot => return self.command_gunshot().into(),
            Command::Chopper(action) => return self.command_chopper(action.as_deref()).into(),
            Command::Alarm => return self.command_alarm(reply_to).into(),
            Command::Thunder(target) | Command::Lightning(target) => {
                let target = target.as_deref().or(match caller {
                    Caller::Player(name) => Some(name),
                    Caller::Console => None,
                });
                return self.command_thunder(target, lightning);
            }
        };
        let (who, prefix) = if let Some(name) = target {
            if name.len() > 4096 { return "Error".into(); }
            let Some((&id, _)) = self.names.iter().find(|(id, known)| {
                known.to_lowercase() == name.to_lowercase() && !self.dead.contains(id)
                    && !self.delayed_exits.contains_key(id)
            }) else {
                return format!("Can't find player {name}");
            };
            (id, format!("{name} "))
        } else if let Some(id) = reply_to {
            (id, String::new())
        } else {
            return "Error".into();
        };
        if !self.teleport_service_player(who, (x, y, z)) {
            return "Unable to teleport player.".into();
        }
        let actor = match caller {
            Caller::Player(name) => name,
            Caller::Console => "admin",
        };
        let coordinates = format!("{},{},{}", x.floor() as i32, y.floor() as i32, z.floor() as i32);
        self.append_server_log("admin.log", &format!("{actor} teleported to {coordinates}"));
        format!("{prefix}teleported to {coordinates}")
    }

    fn teleport_service_player(&mut self, who: i16, (x, y, z): (f32, f32, f32)) -> bool {
        if !self.settle_player_fire(who) {
            return false;
        }
        self.recenter_animal_view(who, x, y);
        if self.dead.contains(&who) || self.pending_player_deaths.contains_key(&who) {
            return false;
        }
        self.validation_teleport(who);
        self.invalidate_vehicle_crash(who);
        self.positions.insert(who, (x, y, z));
        self.player_seating.remove(&who);
        self.player_aiming_since.remove(&who);
        self.player_aim_movement.remove(&who);
        self.active_climbs.remove(&who);
        self.synced_variables.remove(&who);
        self.active_window_actions.remove(&who);
        self.pending_fitness_enter.remove(&who);
        self.fall_history.remove(&who);
        let now = self.now_ms();
        self.fall_history.entry(who).or_default().record(now, (x, y, z));
        self.push(
            Target::Player(who),
            PacketType::Teleport,
            nec_proto::command::encode_teleport(who, x, y, z),
        );
        // GameServer.sendTeleport refreshes the moved player's injury speeds
        // immediately, independently of the periodic health schedule.
        self.send_observer_injuries(who, who);
        self.wake_player(who, Target::Near);
        self.latest_player_motion.remove(&who);
        true
    }

    pub(crate) fn occupied_squares(&self) -> impl Iterator<Item = (i32, i32)> + '_ {
        self.positions.values().map(|&(x, y, _)| (x.floor() as i32, y.floor() as i32))
    }

    pub(crate) fn player_square_xy(&self, online_id: i16) -> Option<(i32, i32)> {
        let &(x, y, _) = self.positions.get(&online_id)?;
        Some((x.floor() as i32, y.floor() as i32))
    }

    pub(crate) fn movement_relay_is_current(
        &self,
        observer: i16,
        mover: i16,
        payload: &[u8],
    ) -> bool {
        if !self.remote_players.contains(&(observer, mover))
            || !self.can_see_player(observer, mover)
            || self.latest_player_motion.get(&mover).map(Vec::as_slice) != Some(payload)
            || [observer, mover].iter().any(|player| {
                self.dead.contains(player) || self.pending_player_deaths.contains_key(player)
            })
        {
            return false;
        }
        let (Some(&(ox, oy, _)), Some(&(mx, my, _))) =
            (self.positions.get(&observer), self.positions.get(&mover))
        else {
            return false;
        };
        let Ok(pose) = nec_proto::zombie::PlayerPosition::decode(payload) else {
            return false;
        };
        let radius = f32::from(self.player_relevant_range(observer)) * 8.0;
        let in_range = |x: f32, y: f32| (ox - x).abs() <= radius && (oy - y).abs() <= radius;
        (in_range(mx, my) && in_range(pose.x, pose.y))
            || self.locals.keys().any(|&id| {
                self.connection_owner(id) == observer && !self.dead.contains(&id)
                    && self.positions.get(&id).is_some_and(|&(x,y,_)| {
                        let radius = f32::from(self.player_relevant_range(id)) * 8.0;
                        (x-mx).abs() <= radius && (y-my).abs() <= radius
                            && (x-pose.x).abs() <= radius && (y-pose.y).abs() <= radius
                    })
            })
    }

    /// `PlayerUpdateReliable` / `Unreliable` (13, 14): only where the player is.
    pub fn on_player_update(&mut self, online_id: i16, payload: &[u8]) -> bool {
        if self.dead.contains(&online_id) || self.pending_player_deaths.contains_key(&online_id) {
            return false;
        }
        // The first update of a character is the end of its loading: the ten seconds of
        // `PlayerSpawns` start here (the chunks around it are served after it is created).
        let now = self.now_ms();
        for (id, _, until) in &mut self.spawn_guards {
            if *id == online_id && until.is_none() {
                *until = Some(now + SPAWN_GRACE_MS);
            }
        }
        if let Ok(position) = nec_proto::zombie::PlayerPosition::decode(payload) {
            let authoritative = self
                .seated_position(online_id)
                .map_or((position.x, position.y, position.z), |[x, y, z]| (x, y, z));
            let previous = self.positions.get(&online_id).copied();
            let fire_square = (
                authoritative.0.floor(),
                authoritative.1.floor(),
                authoritative.2.floor(),
            );
            if previous.is_none_or(|(x, y, z)| (x.floor(), y.floor(), z.floor()) != fire_square) {
                if !self.settle_player_fire(online_id)
                    || self.dead.contains(&online_id)
                    || self.pending_player_deaths.contains_key(&online_id)
                {
                    return false;
                }
            }
            self.fall_history
                .entry(online_id)
                .or_default()
                .record(now, authoritative);
            // PlayerPacket counts jumps beyond IsoChunkMap's default 13 Ă— 8 tile grid.
            if previous.is_some_and(|(x, y, _)| (position.x - x).hypot(position.y - y) > 104.0) {
                self.player_jumps += 1;
            }
            self.received_movement(online_id, now);
            self.positions.insert(online_id, authoritative);
            let square = (position.x.floor(), position.y.floor(), position.z.floor());
            if let Err(error) = self.observe_rooms(online_id, authoritative) {
                // Leave discovery retryable. Marking this room explored would
                // suppress its pending spawn records on the next update.
                eprintln!("saving spotted rooms: {error}");
            } else if previous.is_none_or(|(x, y, z)| (x.floor(), y.floor(), z.floor()) != square) {
                self.mark_visited_room(square.0 as i32, square.1 as i32, square.2 as i32);
            }
            match previous {
                None => eprintln!(
                    "m5: player {online_id} is at ({:.1}, {:.1}, {:.1}) (first PlayerUpdate)",
                    position.x, position.y, position.z
                ),
                // A log line per 16 squares walked, to follow a player in a run.
                Some((px, py, _))
                    if (px / 16.0).floor() != (position.x / 16.0).floor()
                        || (py / 16.0).floor() != (position.y / 16.0).floor() =>
                {
                    eprintln!(
                        "m5: player {online_id} is at ({:.0}, {:.0})",
                        position.x, position.y
                    );
                }
                Some(_) => {}
            }
            return true;
        }
        false
    }

    /// GameServer.receiveSyncPerks / receiveSyncEquippedRadioFreq. These hints
    /// describe a remote avatar. They grant neither skills nor radio items.
    pub fn on_peer_metadata(&mut self, kind: PacketType, owner: i16, payload: &[u8]) {
        let Some((&slot, data)) = payload.split_first() else { return };
        let Some(id) = self.local_player(owner, slot) else { return };
        match kind {
            PacketType::SyncPerks if data.len() == 12 => {}
            PacketType::SyncEquippedRadioFreq => {
                let Some((count, frequencies)) = data.split_first_chunk::<4>() else { return };
                if frequencies.len() % 4 != 0
                    || usize::try_from(i32::from_be_bytes(*count)) != Ok(frequencies.len() / 4)
                {
                    return;
                }
            }
            _ => return,
        }
        let mut body = Vec::with_capacity(2 + data.len());
        body.extend_from_slice(&id.to_be_bytes());
        body.extend_from_slice(data);
        self.push(Target::OthersOfPlayer(owner), kind, body);
    }

    fn motion_views(&self, from: i16, x: f32, y: f32) -> Vec<(i16, bool, bool)> {
        // Same two relevance boxes as zombie_connections, without allocating
        // a player vector and sorting every distant connection per movement.
        // Discovery uses the sender's authoritative position. The reverse
        // direction uses the packet position and the observer's own range.
        let center = |id, (px, py, _)| {
            self.reanimations.dead_position(id)
                .map_or((px, py), |([cx, cy, _], _)| (cx, cy))
        };
        let (sx, sy) = center(from, self.positions[&from]);
        let source_radius = f32::from(self.player_relevant_range(from)) * 8.0;
        let mut nearby = Vec::new();
        for (&id, &at @ (px, py, _)) in &self.positions {
            if id == from || self.delayed_exits.contains_key(&id) {
                continue;
            }
            let discover = (sx - px).abs() <= source_radius && (sy - py).abs() <= source_radius;
            let (ox, oy) = center(id, at);
            let radius = f32::from(self.player_relevant_range(id)) * 8.0;
            let relay = (ox - x).abs() <= radius && (oy - y).abs() <= radius;
            if discover || relay {
                nearby.push((id, discover, relay));
            }
        }
        nearby.sort_unstable_by_key(|row| row.0);
        nearby
    }

    pub fn on_player_motion(&mut self, kind: PacketType, from: i16, payload: &[u8]) {
        use nec_proto::zombie::PlayerPosition;
        let Ok((position, flags, facing, speed)) = PlayerPosition::decode_animation(payload) else {
            return;
        };
        let from = u8::try_from(position.player).ok()
            .and_then(|slot| self.local_player(from, slot)).unwrap_or(from);
        if self.dead.contains(&from) || !self.wire_player_is(from, position.player) {
            return;
        }
        let next = (position.x, position.y, position.z);
        // decode_animation validated the full packet, including the final VehicleID.
        let hit = i16::from_be_bytes([payload[payload.len() - 2], payload[payload.len() - 1]]);
        let seated = self.seated_position(from);
        if ![next.0, next.1, next.2]
            .iter()
            .all(|value| value.is_finite())
            || self.reject_player_mode(from, flags, kind, self.now_ms())
            || self.speed_limit_exceeded(from, from, self.now_ms(), [next.0, next.1],
                seated.is_some(), (hit >= 0).then_some(hit))
            || seated.is_some_and(|[x, y, z]| {
                (x - next.0).hypot(y - next.1) > 3.0 || (z - next.2).abs() > 1.0
            })
            || (seated.is_none() && self.reject_blocked_motion(from, next, hit, kind))
            || !self.enforce_house_entry(from, next)
        {
            return;
        }
        let previous_flags = self
            .latest_player_motion
            .get(&from)
            .and_then(|motion| PlayerPosition::movement_flags(motion).ok())
            .unwrap_or(0);
        let was_running = previous_flags & PlayerPosition::RUNNING != 0;
        let running = flags & PlayerPosition::RUNNING != 0;
        if (running != was_running && !self.settle_player_fire(from))
            || !self.on_player_update(from, payload)
        {
            return;
        }
        if flags & (1 << 9) == 0 {
            self.player_fall_on_front.remove(&from);
        }
        let sneaking = flags & 1 != 0;
        let stance_changed = if sneaking {
            self.sneaking_players.insert(from)
        } else {
            self.sneaking_players.remove(&from)
        };
        if self.delayed_exits.contains_key(&from) || !self.positions.contains_key(&from) {
            return;
        }
        let mut message = payload.to_vec();
        message[..2].copy_from_slice(&from.to_be_bytes());
        if PlayerPosition::set_motion_fire(&mut message, self.player_on_fire(from)).is_err() {
            return;
        }
        let asleep = flags & (PlayerPosition::ASLEEP | PlayerPosition::DEFERRED_MOVEMENT)
            == PlayerPosition::ASLEEP
            && (self.health_rules.sleep_allowed
                || self.bodies.get(&from).is_some_and(|body| body.condition.asleep));
        if !asleep && flags & PlayerPosition::ASLEEP != 0 {
            let _ = PlayerPosition::clear_motion_asleep(&mut message);
        }
        let sleep_changed = self.bodies.get_mut(&from).is_some_and(|body| {
            std::mem::replace(&mut body.condition.asleep, asleep) != asleep
        });
        // The owner can send awake motion before WakeUpPlayer in the same
        // datagram. Publish the transition before relaying that motion, as
        // stock does, and let the existing wake guard absorb the second input.
        if sleep_changed && !asleep {
            self.push(Target::OthersOfPlayer(from), PacketType::WakeUpPlayer, from.to_be_bytes().to_vec());
        }
        // NetworkPlayerAI updates the cached ClimbState/ClimbDownState position
        // on rope and ladder predictions. A new observer may arrive several
        // levels above the original entry. Keep the event and ladder reference.
        if matches!(payload[2], 9..=12) {
            if let Some(climb) = self.active_climbs.get_mut(&from) {
                if matches!(climb.kind, ActiveClimbKind::Vertical(_)) {
                    climb.enter[..12].copy_from_slice(&payload[3..15]);
                }
            }
        }
        self.note_body_turn(from, position, flags, facing, speed);
        self.latest_player_motion.insert(from, message.clone());
        self.animals.player_motion_ms.insert(from, self.now_ms());
        if stance_changed {
            eprintln!("m5: player {from} sneaking: {sneaking}");
        }
        let reliable_input = kind == PacketType::PlayerUpdateReliable;
        let kind = if stance_changed || sleep_changed {
            PacketType::PlayerUpdateReliable
        } else {
            kind
        };
        // Each split-screen view can put a connection in range, but the
        // remote roster and the UDP stream are shared by all local slots.
        // motion_views is sorted by ID, with each owner's slots adjacent.
        let sender = self.connection_owner(from);
        let views = self.motion_views(from, position.x, position.y);
        // PlayerPacket.processServer also keeps higher roles and the default
        // admin up to date at a distance. Send just the reliable snapshot,
        // without granting proximity, replaying actions or disclosing ghosts.
        if reliable_input {
            let distant: Vec<_> = self.reliable_motion_observers(sender)
                .filter(|id| self.health_sync.contains_key(id) && !self.dead.contains(id)
                    && !self.delayed_exits.contains_key(id) && self.can_see_player(*id, from))
                .filter(|id| !views.iter().any(|&(observer, _, relay)| {
                    relay && self.connection_owner(observer) == *id
                }))
                .collect();
            for id in distant {
                self.push(Target::Player(id), kind, message.clone());
            }
        }
        let mut delivered = None;
        for (observer, discover, relay) in views {
            let recipient = self.connection_owner(observer);
            if recipient == sender { continue; }
            if discover {
                self.ensure_remote_player(from, observer);
            }
            if relay && delivered != Some(recipient) && self.can_see_player(observer, from) {
                delivered = Some(recipient);
                let view = if self.dead.contains(&recipient) { observer } else { recipient };
                if self.remote_players.contains(&(view, from)) {
                    self.push(Target::Player(view), kind, message.clone());
                } else {
                    // Discovery queues the profile and this latest snapshot together.
                    self.ensure_remote_player(view, from);
                }
            }
        }
    }

    fn clear_player_sleep(&mut self, player: i16) -> bool {
        use nec_proto::zombie::PlayerPosition;
        if let Some(motion) = self.latest_player_motion.get_mut(&player) {
            let _ = PlayerPosition::clear_motion_asleep(motion);
        }
        self.bodies.get_mut(&player).is_some_and(|body| {
            std::mem::take(&mut body.condition.asleep)
        })
    }

    fn wake_player(&mut self, player: i16, target: Target) {
        if self.clear_player_sleep(player) {
            self.push(
                target,
                PacketType::WakeUpPlayer,
                player.to_be_bytes().to_vec(),
            );
        }
    }

    pub fn on_wake_up_player(&mut self, player: i16, payload: &[u8]) {
        let Ok(slot) = <[u8; 2]>::try_from(payload).map(i16::from_be_bytes) else {
            return;
        };
        if self.slots.get(&player) != Some(&slot)
            || self.dead.contains(&player)
            || self.pending_player_deaths.contains_key(&player)
        {
            return;
        }
        self.wake_player(player, Target::OthersOfPlayer(player));
    }

    fn on_window_climb(
        &mut self,
        actor: i16,
        climb: &WindowClimb,
        position: [f32; 3],
        payload: &[u8],
    ) -> bool {
        let object = climb.window;
        let at = (object.x, object.y, i32::from(object.z));
        if !self.health_sync.contains_key(&actor)
            || self.seated_position(actor).is_some()
            || self.active_climbs.contains_key(&actor)
            || !self.near_site(actor, at, 2.75)
            || !self.house_interaction_allowed(actor, at.0, at.1)
            || (position[2] - at.2 as f32).abs() > 0.5
            || (position[0] - climb.edge.start[0] as f32 - 0.5).abs() > 2.0
            || (position[1] - climb.edge.start[1] as f32 - 0.5).abs() > 2.0
        {
            return false;
        }
        let (north, exposed_glass) = if let Some((_, row)) = self.dynamic_object(at, i32::from(object.index)) {
            match row.form {
                topology::Form::Thumpable { north, .. } if row.is_built_window_frame() => (north, false),
                _ => return false,
            }
        } else {
            match self.object_of(&object) {
                Some(ObjectClass::Window(window)) => {
                    let state = self.authored_window_state(at, object.index, window.perma_locked);
                    if !state.open && !state.destroyed {
                        return false;
                    }
                    (window.north, state.destroyed && !state.glass_removed)
                }
                Some(ObjectClass::WindowFrame { north }) => (north, false),
                _ => return false,
            }
        };
        let (Some(x), Some(y)) = (
            at.0.checked_sub(i32::from(!north)),
            at.1.checked_sub(i32::from(north)),
        ) else {
            return false;
        };
        let sides = [[at.0, at.1], [x, y]];
        let crossing = [climb.edge.start, climb.edge.end];
        if (crossing != sides && crossing != [sides[1], sides[0]])
            || self.aperture_is_barricaded(at, north)
        {
            return false;
        }
        let scratched = climb.scratched && exposed_glass && !self.player_god_mode(actor);
        if scratched && !self.apply_window_climb_wound(actor) {
            return false;
        }
        self.active_climbs.insert(actor, ActiveClimb {
            kind: if climb.sheet_rope {
                ActiveClimbKind::RopeEdge(climb.edge)
            } else {
                ActiveClimbKind::Window
            },
            enter: payload.to_vec(),
        });
        true
    }

    pub fn on_player_state(&mut self, from: i16, payload: &[u8]) {
        use nec_proto::player_state::PlayerLocomotionState;
        let Ok(state) = PlayerLocomotionState::decode(payload) else {
            return;
        };
        // CharacterID already names the online player in both directions.
        let Some(&(x, y, z)) = self.positions.get(&from) else {
            return;
        };
        let [sx, sy, sz] = state.position;
        // A 42.23 reversal sends exit and entry together, before the next
        // motion sample. At setTimeSpeed 2 the gap can reach 1.6 levels.
        // Allow that lead only along an existing rope/ladder prediction.
        let vertical_lead = state.vertical_climb.is_some()
            && (sx - x).abs() <= 1.0
            && (sy - y).abs() <= 1.0
            && (sz - z).abs() <= self.time_speed.clamp(1.0, 3.0) as f32
            && match self.latest_player_motion.get(&from).and_then(|motion| motion.get(2)) {
                Some(9 | 11) => sz > z,
                Some(10 | 12) => sz < z,
                _ => false,
            };
        if state.player != from
            || self.dead.contains(&from)
            || self.pending_player_deaths.contains_key(&from)
            || ((state.seating.is_some() || state.swiping) && !self.health_sync.contains_key(&from))
            || (sx - x).abs() > 8.0
            || (sy - y).abs() > 8.0
            || ((sz - z).abs() > 1.0 && !vertical_lead)
        {
            return;
        }
        // Action animation is independent of root locomotion and seating.
        // Inventory, position and job completion stay with the timed action.
        if state.action_animation {
            self.relay_player_state(from, payload, sx, sy, false);
            return;
        }
        if state.corpse_drag_target.is_some_and(|target| {
            !self.allow_corpse_drag_state(from, target, &state)
        }) {
            return;
        }
        if let Some(fall) = state.falling {
            if !self.health_sync.contains_key(&from) { return; }
            let now = self.now_ms();
            let mut history = self.fall_history.get(&from).cloned().unwrap_or_default();
            if state.entering {
                // FastMove pins the client above the last stationary PlayerUpdate.
                let pinned = sz > z + 0.5 && self.player_fast_move(from);
                if !history.begin(now, (sx, sy, sz), pinned) { return; }
                history.set_enter_packet(payload);
            } else if let Some(impact) = fall.landing_impact {
                if !history.land(now, (sx, sy, sz), impact, self.player_fast_move(from))
                    || !self.apply_landing(from, [sx, sy, sz], impact, fall.climbing, Some(payload)) { return; }
                if self.dead.contains(&from) || self.pending_player_deaths.contains_key(&from) { return; }
            } else {
                return;
            }
            self.fall_history.insert(from, history);
        }
        if let Some(fitness) = &state.fitness {
            // Stock consumes Execute locally. Our accepted action already owns repetitions.
            if fitness.executing {
                return;
            }
            self.pending_fitness_enter.remove(&from);
            let active = self.timed.iter_mut().find_map(|action| match &mut action.effect {
                Effect::Fitness(job) if action.online_id == from => Some(job),
                _ => None,
            });
            if let Some(job) = active {
                if !job.matches_exercise(fitness.exercise) {
                    return;
                }
                job.enter = state.entering.then(|| payload.to_vec());
            } else if state.entering {
                if !fitness.ended && self.health_sync.contains_key(&from) {
                    self.pending_fitness_enter.insert(from, (self.now_ms(), payload.to_vec()));
                }
                return;
            } else if !fitness.ended {
                return;
            }
        }
        // The remote animation participates in canClimbThrough before the pane
        // changes. Only the separate object sync actually opens or closes it.
        if let Some(action) = state.window_action {
            let object = action.window;
            let at = (object.x, object.y, i32::from(object.z));
            if state.entering {
                if !self.health_sync.contains_key(&from)
                    || self.seated_position(from).is_some()
                    || !self.near_site(from, at, 2.75)
                    || (sz - at.2 as f32).abs() > 0.5
                    || (sx - at.0 as f32 - 0.5).abs() > 2.75
                    || (sy - at.1 as f32 - 0.5).abs() > 2.75
                    || !self.house_interaction_allowed(from, at.0, at.1)
                    || !matches!(self.object_of(&object), Some(ObjectClass::Window(_)))
                {
                    return;
                }
            } else if self.active_window_actions.get(&from).map(|a| a.0) != Some(action) {
                return;
            }
        }
        if let Some(climb) = state.window_climb.as_ref() {
            if !state.entering || !self.on_window_climb(from, climb, state.position, payload) {
                return;
            }
        } else if let Some((edge, climb)) = state.climb {
            if !self.on_climb_state(from, edge, climb, state.entering, state.position, payload) {
                return;
            }
        } else if let Some(climb) = state.vertical_climb {
            let kind = ActiveClimbKind::Vertical(climb);
            let active = self.active_climbs.get(&from).map(|active| active.kind);
            if !self.health_sync.contains_key(&from) || self.seated_position(from).is_some() {
                return;
            }
            // Neither windows nor low fences emit an exit before the rope descent.
            let from_edge = matches!(active, Some(ActiveClimbKind::RopeEdge(edge))
                if climb == VerticalClimb::Down
                    && (sx - edge.end[0] as f32 - 0.5).abs() <= 1.0
                    && (sy - edge.end[1] as f32 - 0.5).abs() <= 1.0
                    && (sz - edge.z as f32).abs() <= 0.5);
            if state.entering && (active.is_none() || from_edge) {
                self.active_climbs.insert(
                    from,
                    ActiveClimb {
                        kind,
                        enter: payload.to_vec(),
                    },
                );
            } else if !state.entering && active == Some(kind) {
                self.active_climbs.remove(&from);
            } else {
                return;
            }
        } else if state.entering {
            self.active_climbs.remove(&from);
        }
        if state.entering || state.getting_up {
            self.clip_get_up_state(from, state.entering && state.getting_up);
        }
        if let Some(action) = state.window_action.filter(|_| state.entering) {
            self.active_window_actions.insert(from, (action, payload.to_vec()));
        } else if state.entering || state.window_action.is_some() {
            self.active_window_actions.remove(&from);
        }
        if state.vertical_climb.is_some() {
            let now = self.now_ms();
            self.fall_history
                .entry(from)
                .or_default()
                .record(now, (sx, sy, sz));
        }
        if state.aiming == Some(true) {
            let now = self.now_ms();
            let primary = self.hands.get(&from).map_or(-1, |&(primary, _)| primary);
            let aim = self.player_aiming_since.entry(from).or_insert((primary, now, None));
            if aim.0 != primary {
                *aim = (primary, now, None);
            }
        } else if state.aiming == Some(false) || (state.entering && !state.swiping) {
            self.player_aiming_since.remove(&from);
        }
        let state_replayed_on_discovery = state.entering
            && (state.fitness.is_some()
                || state.seating == Some(Seating::Furniture)
                || state.climb.is_some()
                || state.window_climb.is_some()
                || state.window_action.is_some()
                || state.vertical_climb.is_some()
                || state.falling.is_some());
        match (state.entering, state.seating) {
            (true, Some(seating)) => {
                let seating = match seating {
                    Seating::Ground => PlayerSeating::Ground,
                    Seating::Furniture => PlayerSeating::Furniture(payload.to_vec()),
                };
                self.player_seating.insert(from, seating);
            }
            (true, None) => {
                self.player_seating.remove(&from);
            }
            (false, Some(seating))
                if self
                    .player_seating
                    .get(&from)
                    .is_some_and(|active| active.kind() == seating) =>
            {
                self.player_seating.remove(&from);
            }
            _ => {}
        }
        self.relay_player_state(from, payload, sx, sy, state_replayed_on_discovery);
    }

    fn relay_player_state(&mut self, from: i16, payload: &[u8], sx: f32, sy: f32, state_replayed_on_discovery: bool) {
        for observer in self.zombie_connections().iter().filter(|conn| {
            conn.id != from && conn.relevant_to(sx, sy, f32::from(conn.relevant_range) * 8.0)
        }) {
            let discovered_by_enter =
                state_replayed_on_discovery && !self.remote_players.contains(&(observer.id, from));
            if self.ensure_remote_player(observer.id, from) && !discovered_by_enter {
                self.push(
                    Target::Player(observer.id),
                    PacketType::State,
                    payload.to_vec(),
                );
            }
        }
    }

    pub fn on_player_data_request(&mut self, from: i16, payload: &[u8]) {
        let Ok(bytes) = <[u8; 2]>::try_from(payload) else {
            return;
        };
        let player = i16::from_be_bytes(bytes);
        let Some(&(x, y, _)) = self.positions.get(&player) else {
            return;
        };
        if player != from && self.can_see_player(from, player)
            && (self.has_capability(from, "SeesInvisiblePlayers") || self.zombie_connections().iter().any(|conn| {
                conn.id == from && conn.relevant_to(x, y, f32::from(conn.relevant_range) * 8.0)
            }))
        {
            self.remote_players.remove(&(from, player));
            if self.ensure_remote_player(from, player) {
                self.resend_vehicle_passenger(from, player);
            }
        }
    }

    /// GameServer sends profiles on entry even outside motion relevance.
    /// Global role and cheat messages can refer to these players immediately.
    pub(crate) fn introduce_joined_player(&mut self, entrant: i16) {
        self.introduce_to_loading(entrant);
        let mut peers: Vec<_> = self.health_sync.keys().copied()
            .filter(|&id| id != entrant && !self.dead.contains(&id))
            .collect();
        peers.sort_unstable();
        let views = self.zombie_connections();
        for id in peers {
            for (viewer, subject) in [(id, entrant), (entrant, id)] {
                let Some(&(x, y, _)) = self.positions.get(&subject) else { continue };
                let nearby = views.iter().any(|view| view.id == viewer
                    && view.relevant_to(x, y, f32::from(view.relevant_range) * 8.0));
                self.send_remote_profile(viewer, subject, nearby);
            }
        }
    }

    fn ensure_remote_player(&mut self, observer: i16, online_id: i16) -> bool {
        self.send_remote_profile(observer, online_id, true)
    }

    fn send_remote_profile(&mut self, observer: i16, online_id: i16, nearby: bool) -> bool {
        let owner = self.connection_owner(observer);
        let observer = if self.dead.contains(&owner) { observer } else { owner };
        self.send_profile_to(observer, online_id, nearby, Target::Player(observer))
    }

    fn send_profile_to(&mut self, observer: i16, online_id: i16, nearby: bool, target: Target) -> bool {
        let owner = self.connection_owner(observer);
        if owner == self.connection_owner(online_id)
            || self.dead.contains(&observer) || self.dead.contains(&online_id)
            || !self.can_see_player(observer, online_id) {
            return false;
        }
        if self.remote_players.contains(&(observer, online_id)) {
            return true;
        }
        let (Some(&position), Some(username)) =
            (self.positions.get(&online_id), self.names.get(&online_id))
        else {
            return false;
        };
        let mut profile = nec_proto::join::ConnectedPlayer::new(0, online_id, position, username);
        self.effective_role(online_id).apply(&mut profile);
        self.apply_player_identity(online_id, &mut profile);
        profile.safety = self.safety_state(online_id);
        let descriptor = self
            .descriptors
            .get(&online_id)
            .filter(|data| !data.is_empty());
        let fallback_descriptor;
        let descriptor = if let Some(descriptor) = descriptor {
            descriptor.as_slice()
        } else {
            fallback_descriptor = nec_proto::default_survivor_desc(username, "");
            &fallback_descriptor
        };
        let fallback_visual;
        let visual = if let Some(visual) = self.visuals.get(&online_id) {
            visual.as_slice()
        } else {
            fallback_visual = nec_proto::player::default_human_visual();
            &fallback_visual
        };
        let worn = self
            .worn_garments
            .get(&online_id)
            .map_or(&[][..], Vec::as_slice);
        let inventory = self.inventory.player_inventory(online_id);
        let items = inventory
            .as_ref()
            .map_or(&[][..], |data| data.items.as_slice());
        let item_visuals: Vec<_> = worn
            .iter()
            .filter_map(|garment| {
                let item = items.iter().find(|item| item.id() == garment.item_id)?;
                let info = self.inventory.catalog().info(item.registry_id())?;
                health::wear_visual(item, info)
            })
            .collect();
        let attachments: Vec<_> = self
            .visible_attachment_links(online_id, items)
            .into_iter()
            .filter_map(|(location, id)| {
                let item = items.iter().find(|item| item.id() == id)?;
                let info = self.inventory.catalog().info(item.registry_id())?;
                Some((location, info.full_type.clone(), id))
            })
            .collect();
        // ConnectedPacket includes the subject's XP for both distant roster
        // entries and the profile sent when the character becomes relevant.
        let fallback_condition;
        let condition = if let Some(body) = self.bodies.get(&online_id) {
            &body.condition
        } else {
            fallback_condition = Default::default();
            &fallback_condition
        };
        let payload = profile.encode_remote_with_attachments(
            descriptor, visual, &item_visuals, &attachments, condition,
        );
        self.push(target, PacketType::ConnectedPlayer, payload);
        self.replay_variables(target, online_id);
        self.push(target, PacketType::PlayerRole, self.player_role_body(online_id));
        // A distant roster entry can be unloaded by the client. Reintroduce
        // it on first relevance before sending spatial state or injury ticks.
        if !nearby {
            return true;
        }
        self.remote_players.insert((observer, online_id));
        if let Some(flags) = self.faction_stats_for(online_id) {
            self.outbox.push(Outgoing {
                target,
                kind: PacketType::FactionStats,
                payload: flags,
                ordered_with_profile: true,
            });
        }
        if let Some(PlayerSeating::Furniture(enter)) = self
            .player_seating
            .get(&online_id)
            .filter(|_| !self.pending_player_deaths.contains_key(&online_id))
        {
            self.outbox.push(Outgoing {
                target,
                kind: PacketType::State,
                payload: enter.clone(),
                ordered_with_profile: true,
            });
        }
        if let Some(climb) = self
            .active_climbs
            .get(&online_id)
            .filter(|_| !self.pending_player_deaths.contains_key(&online_id))
        {
            self.outbox.push(Outgoing {
                target,
                kind: PacketType::State,
                payload: climb.enter.clone(),
                ordered_with_profile: true,
            });
        }
        if let Some((_, enter)) = self.active_window_actions.get(&online_id)
            .filter(|_| !self.pending_player_deaths.contains_key(&online_id))
        {
            self.outbox.push(Outgoing {
                target,
                kind: PacketType::State,
                payload: enter.clone(),
                ordered_with_profile: true,
            });
        }
        if let Some(enter) = self.fall_history.get(&online_id)
            .filter(|_| !self.pending_player_deaths.contains_key(&online_id))
            .and_then(|history| history.active_packet(self.now_ms()))
        {
            self.outbox.push(Outgoing {
                target,
                kind: PacketType::State,
                payload: enter.to_vec(),
                ordered_with_profile: true,
            });
        }
        if !self.pending_player_deaths.contains_key(&online_id) {
            if let Some(enter) = self.timed.iter().find_map(|action| match &action.effect {
                Effect::Fitness(job) if action.online_id == online_id => job.enter.as_ref(),
                _ => None,
            }) {
                self.outbox.push(Outgoing {
                    target,
                    kind: PacketType::State,
                    payload: enter.clone(),
                    ordered_with_profile: true,
                });
            }
        }
        self.send_observer_injuries(observer, online_id);
        if let Some(motion) = self.latest_player_motion.get(&online_id) {
            self.outbox.push(Outgoing {
                target,
                kind: PacketType::PlayerUpdateReliable,
                payload: motion.clone(),
                ordered_with_profile: true,
            });
        }
        if self
            .hands
            .get(&online_id)
            .is_some_and(|hands| *hands != (-1, -1))
        {
            self.send_equip(online_id, target);
        }
        true
    }

    /// Any zombie packet from a client: decoded and **logged**, then acted on if it is one
    /// a client may send (`ZombieSimulation*`, `ZombieRequest`). The rest are
    /// server-to-client packets and a client has no business sending them: they are
    /// logged and dropped.
    pub fn on_zombie_packet(&mut self, kind: PacketType, online_id: i16, payload: &[u8]) {
        use nec_proto::zombie::{IdList, ZombieControl, ZombieSimulation, ZombieSynchronization};
        let mut simulation = None;
        let summary = match kind {
            PacketType::ZombieSimulationReliable | PacketType::ZombieSimulationUnreliable => {
                ZombieSimulation::decode(payload).map(|body| {
                    // This is a high-frequency path. Only build the outfit
                    // histogram and write stderr for selected packet traces.
                    let body = simulation.insert(body);
                    if !crate::diagnostics::trace_incoming(kind) {
                        return String::new();
                    }
                    // The outfit (sex, index) the owner reports, counted: the client
                    // rewrites an outfit the server left at 0 (`M5-ZOMBIES.md` 6c).
                    let mut outfits = std::collections::BTreeMap::new();
                    for zombie in &body.0 {
                        let (female, index, _) = nec_game::outfit_table::unpack(zombie.outfit_id);
                        *outfits.entry((female, index)).or_insert(0u32) += 1;
                    }
                    format!(
                        "{} zombies {:?}; outfits (female, index): count {:?}",
                        body.0.len(),
                        body.0.iter().map(|z| z.id).take(6).collect::<Vec<_>>(),
                        outfits
                    )
                })
            }
            PacketType::ZombieRequest
            | PacketType::ZombieList
            | PacketType::ZombieDeleteOnClient => {
                IdList::decode(payload).map(|body| format!("{} ids {:?}", body.0.len(), body.0))
            }
            PacketType::ZombieSynchronizationReliable
            | PacketType::ZombieSynchronizationUnreliable => ZombieSynchronization::decode(payload)
                .map(|body| {
                    format!(
                        "neighbour {} {} zombies",
                        body.has_neighbor_player,
                        body.zombies.len()
                    )
                }),
            PacketType::ZombieControl => ZombieControl::decode(payload)
                .map(|body| format!("zombie {} player {}", body.zombie_id, body.player)),
            _ => return,
        };
        match &summary {
            Ok(summary) if !summary.is_empty() => eprintln!("m5: {kind:?} from player {online_id}: {summary}"),
            Ok(_) => {}
            Err(error) => {
                let hex = |bytes: &[u8]| {
                    bytes
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>()
                };
                let skip = usize::from(matches!(
                    kind,
                    PacketType::ZombieSynchronizationReliable
                        | PacketType::ZombieSynchronizationUnreliable
                ));
                let at = nec_proto::zombie::first_bad_zombie(&payload[skip.min(payload.len())..]);
                eprintln!(
                    "m5: {kind:?} from player {online_id}: undecodable ({error}), {} bytes; failed at {at:?}; around it {}",
                    payload.len(),
                    at.map_or(hex(&payload[..payload.len().min(48)]), |(_, offset, _)| {
                        let from = skip + offset;
                        hex(&payload[from..payload.len().min(from + 64)])
                    })
                );
            }
        }
        if summary.is_err() {
            return;
        }
        let connections = self.zombie_connections();
        let events = match kind {
            PacketType::ZombieSimulationReliable | PacketType::ZombieSimulationUnreliable => {
                let reliable = kind == PacketType::ZombieSimulationReliable;
                let mut body = simulation.expect("decoded above");
                if self.pending_contact.is_some() {
                    self.split_contact_motion(online_id, kind, &mut body);
                    if body.0.is_empty() {
                        return;
                    }
                }
                body.0
                    .retain(|packet| !self.zombie_death_pending(packet.id));
                for packet in &body.0 {
                    self.reconcile_zombie_contact(online_id, packet.id, packet.health);
                    let changed_outfit = self
                        .zombies
                        .packet(packet.id)
                        .is_some_and(|current| current.outfit_id != packet.outfit_id);
                    if changed_outfit && self.zombies.owner_of(packet.id) == Some(online_id) {
                        self.ensure_zombie_appearance(packet.id, packet.outfit_id);
                    }
                }
                let events = self.zombies.simulation(online_id, body.0, reliable, &connections);
                self.save_pending_ordinary();
                let threshold = usize::from(self.sandbox.population_timing.trim_threshold);
                if threshold > 0 && self.zombies.len() > threshold {
                    for event in &events {
                        if let nec_game::zombies::Event::Synchronize { to, zombies, .. } = event {
                            self.zombie_trim_relays.entry(*to).or_default().extend(
                                zombies.iter().map(|zombie| zombie.id),
                            );
                        }
                    }
                }
                events
            }
            PacketType::ZombieRequest => {
                let body = IdList::decode(payload).expect("decoded above");
                self.zombies.request(online_id, &body.0, &connections)
            }
            _ => {
                eprintln!("m5: {kind:?} is server-to-client only; ignored");
                return;
            }
        };
        self.push_zombie_events(events);
    }

    /// `NetTimedAction` (122): the client asks to run a timed action on the world. The
    /// client holds the action until the server says `Done`, so every request is
    /// answered: `Accept` with the action's duration and `Done` at the deadline. A door
    /// is toggled by the server in between; a window is not (the client does it); an
    /// unrecognized class is rejected before it can replace the player's current action.
    pub fn on_net_timed_action(&mut self, peer: SocketAddr, online_id: i16, payload: &[u8]) {
        let packet = match NetTimedAction::decode(payload) {
            Ok(packet) => packet,
            Err(error) => {
                self.report_action_error(online_id, error);
                return;
            }
        };
        use nec_proto::inventory::TransactionState as State;
        match packet.state {
            State::Request => {
                if self.pending_player_deaths.contains_key(&online_id) {
                    self.push(
                        Target::Peer(peer),
                        PacketType::NetTimedAction,
                        NetTimedAction::reject(packet.id, online_id).encode(),
                    );
                    return;
                }
                let request = packet.request.expect("a Request has its arguments");
                let Some(duration_rule) = action_classes::lookup(&request.kind) else {
                    self.push(
                        Target::Peer(peer),
                        PacketType::NetTimedAction,
                        NetTimedAction::reject(packet.id, online_id).encode(),
                    );
                    return;
                };
                let owns_player = self.wire_player_is(online_id, packet.player);
                let early_fitness = if owns_player && request.kind == "ISFitnessAction" {
                    self.pending_fitness_enter.remove(&online_id)
                } else {
                    None
                };
                if owns_player {
                    self.track_smoking_relaunch(online_id, packet.id, &request.kind);
                }
                let verdict = if !owns_player {
                    Err("it names another player")
                } else if request.kind == "ISRestAction" {
                    self.prepare_rest(online_id, &request)
                } else if request.kind == "ISWakeOtherPlayer" {
                    self.prepare_wake_other(online_id, &request)
                } else if matches!(request.kind.as_str(), "ISAddSheetRope" | "ISRemoveSheetRope") {
                    self.prepare_window_rope(online_id, &request).map(Effect::WindowRope)
                } else if Self::is_slot_action(&request) {
                    self.prepare_device_action(online_id, &request).map(Effect::Device)
                } else if let Some(job) = self.prepare_generator_action(online_id, &request) {
                    job.map(Effect::Generator)
                } else if let Some(job) = self.prepare_charger_action(online_id, &request) {
                    job.map(Effect::Charger)
                } else if request.kind == "ISToggleLightAction" {
                    request.object.ok_or("light switch is missing").and_then(|object| {
                        self.light_toggle_target(online_id, object)
                            .map(|(sprite, _)| Effect::ToggleLight(object, sprite))
                    })
                } else if request.kind == "ISLightActions" {
                    self.prepare_lamp_action(online_id, &request).map(Effect::Lamp)
                } else if request.kind == "ISEquipHeavyItem" {
                    self.prepare_heavy_item(online_id, &request.arguments).map(Effect::EquipHeavy)
                } else if matches!(request.kind.as_str(), "ISDropWorldItemAction" | "ISDropVehicleItemAction") {
                    self.prepare_item_placement(online_id, &request.arguments, request.kind == "ISDropVehicleItemAction")
                        .map(Effect::PlaceItem)
                } else if self.is_build_edit(&request) {
                    self.prepare_build_edit(online_id, &request)
                        .map(Effect::BuildEdit)
                } else if request.kind == "ISPlumbItem" {
                    self.prepare_plumbing(online_id, &request).map(Effect::Plumb)
                } else if request.kind == "ISReadMapItem" {
                    self.prepare_map_read(online_id, &request)
                        .map(|(container, id)| Effect::ReadMap(container, id))
                } else if request.kind == "ISPlaceTrap" {
                    self.prepare_trap_placement(online_id, &request).map(Effect::PlaceTrap)
                } else if request.kind == "ISTakeTrap" {
                    self.prepare_trap_pickup(online_id,&request).map(Effect::TakeTrap)
                } else if request.kind == "ISToggleStoveAction" {
                    self.prepare_stove_toggle(online_id, &request).map(Effect::ToggleStove)
                } else if matches!(request.kind.as_str(), "ISToggleLightSourceAction" | "ISInsertLightSourceFuelAction" | "ISRemoveLightSourceFuelAction") {
                    self.prepare_pillar(online_id, &request).map(Effect::Pillar)
                } else if laundry::Job::handles(&request.kind) {
                    self.prepare_laundry_appliance(online_id, &request).map(Effect::LaundryAppliance)
                } else if request.kind == "ISTakeFuel" {
                    self.prepare_pump_fill(online_id, &request).map(Effect::TakeFuel)
                } else if request.kind == "ISTakeWaterAction" {
                    self.prepare_take_water(online_id, &request).map(Effect::TakeWater)
                } else if request.kind == "ISConsolidateDrainable" {
                    self.prepare_consolidation(online_id, &request).map(Effect::Consolidate)
                } else if matches!(request.kind.as_str(), "ISLitCandleExtinguish" | "ISHurricaneLanternExtinguish") {
                    self.prepare_extinguish(online_id, &request).map(Effect::Extinguish)
                } else if matches!(request.kind.as_str(), "ISCutHair" | "ISTrimBeard" | "ISDyeHair") {
                    self.prepare_grooming(online_id, &request).map(Effect::Grooming)
                } else if request.kind == "ISStopAlarmClockAction" {
                    self.prepare_stop_alarm(online_id, &request).map(Effect::StopAlarm)
                } else if matches!(request.kind.as_str(), "ISFluidTransferAction" | "ISAddFluidFromItemAction") {
                    self.prepare_fluid_transfer(online_id, &request).map(Effect::FluidTransfer)
                } else if request.kind == "ISFluidEmptyAction" {
                    self.prepare_fluid_empty(online_id, &request).map(Effect::FluidEmpty)
                } else if request.kind == "ISEmptyRainBarrelAction" {
                    self.prepare_empty_collector(online_id, &request).map(Effect::EmptyCollector)
                } else if request.kind == "ISOpenCloseLid" {
                    self.prepare_amphora_lid(online_id, &request).map(Effect::AmphoraLid)
                } else if request.kind == "ISAddTakeDispenserBottle" {
                    self.prepare_dispenser_swap(online_id, &request).map(Effect::DispenserSwap)
                } else if request.kind == "ISMoveablesAction" {
                    self.prepare_fixture_move(online_id, &request).map(|job| match job {
                        topology::FixtureMove::Place(job) => Effect::PlacePipedFixture(job),
                        topology::FixtureMove::Pickup(job) => Effect::PickUpPipedFixture(job),
                        topology::FixtureMove::Rotate(job, direction) => Effect::RotateFurniture(job, direction),
                    })
                } else if fire::Job::handles(&request.kind) {
                    self.prepare_fire_action(online_id, &request)
                        .map(Effect::Fire)
                } else if firearms::Job::handles(&request.kind) {
                    self.prepare_firearm_action(online_id, &request)
                        .map(Effect::Firearm)
                } else if animals::Job::handles(&request.kind)
                    || self.is_animal_carcass_pickup(&request)
                {
                    self.prepare_animal_action(online_id, &request)
                        .map(Effect::Animal)
                } else if corpse_drag::Job::handles(&request.kind) {
                    self.prepare_corpse_drag(online_id, &request).map(Effect::CorpseDrag)
                } else if fishing::Job::handles(&request.kind) {
                    self.prepare_fishing_action(online_id, &request)
                        .map(Effect::Fishing)
                } else if matches!(request.kind.as_str(), "ISPaintAction" | "ISPaintSignAction" | "ISPlasterAction" | "ISWallpaperAction") {
                    self.prepare_paint(online_id, &request).map(Effect::Paint)
                } else if matches!(request.kind.as_str(), "ISGetCompost" | "ISAddCompost") {
                    self.prepare_compost(online_id, &request).map(Effect::Compost)
                } else if request.kind == "ISForageAction" {
                    self.prepare_forage_pickup(online_id, &request).map(Effect::Forage)
                } else if request.kind == "ISClearAshes" {
                    self.prepare_ash_removal(online_id, &request).map(Effect::ClearAshes)
                } else if matches!(request.kind.as_str(), "ISTakeBricks" | "ISPickUpGroundCoverItem") {
                    self.prepare_gather(online_id, &request).map(Effect::Gather)
                } else if matches!(request.kind.as_str(), "ISShovelGround" | "CreateChumFromGroundSandAction") {
                    self.prepare_soil(online_id, &request).map(Effect::Soil)
                } else if matches!(request.kind.as_str(), "ISBuryCorpse" | "ISFillGrave") {
                    self.prepare_grave(online_id, &request).map(Effect::Grave)
                } else if request.kind == "ISDumpContentsAction" {
                    self.prepare_dump(online_id, &request).map(Effect::Dump)
                } else if request.kind == "ISFixAction" {
                    self.prepare_carried_repair(online_id, &request).map(Effect::CarriedRepair)
                } else if matches!(request.kind.as_str(), "ISRepairClothing" | "ISRemovePatch") {
                    self.prepare_tailoring(online_id, &request).map(Effect::Tailor)
                } else if matches!(request.kind.as_str(), "ISPickupDung" | "ISScything") {
                    self.prepare_field_action(online_id, &request).map(Effect::FieldTool)
                } else if request.kind == "ISRemoveBush" {
                    self.prepare_bush_removal(online_id, &request)
                } else if request.kind == "ISPlugUnplugAction" {
                    self.prepare_plug(online_id, &request).map(Effect::Plug)
                } else if request.kind == "ISChopTreeAction" {
                    self.prepare_chop_tree(online_id, &request).map(Effect::ChopTree)
                } else if request.kind == "ISPickAxeGroundCoverItem" {
                    self.prepare_stump_removal(online_id, &request).map(Effect::RemoveGrass)
                } else if request.kind == "ISRemoveGrass" {
                    self.prepare_grass_removal(online_id, &request).map(Effect::RemoveGrass)
                } else if topology::land_traps::Job::handles(&request.kind) {
                    self.prepare_land_trap_action(online_id, &request).map(Effect::LandTrap)
                } else if farming::Job::handles(&request.kind) {
                    self.prepare_farm_action(online_id, &request)
                        .map(Effect::Farm)
                } else if vehicles::Job::handles(&request.kind)
                    || (request.kind == "ISSmashWindow"
                        && nec_proto::timed_action::arguments(&request.arguments)
                            .is_ok_and(|args| matches!(
                                nec_proto::timed_action::Argument::named(&args, "vehiclePart"),
                                Some(nec_proto::timed_action::Argument::Part(..))
                            )))
                {
                    self.prepare_vehicle_action(online_id, &request)
                        .map(Effect::Vehicle)
                } else if medical::laundry::Job::handles(&request.kind) {
                    self.prepare_laundry_action(online_id, &request)
                        .map(Effect::Laundry)
                } else if let Some(job) = self.prepare_dressing_craft(online_id, &request) {
                    job.map(Effect::DressingCraft)
                } else if request.kind == "ISHandcraftAction" {
                    self.prepare_craft(online_id, &request).map(Effect::Craft)
                } else if request.kind == "ISAddItemInRecipe" {
                    self.prepare_evolved(online_id, &request).map(Effect::AddIngredient)
                } else if let Some(job) = self.prepare_drying_slot(online_id, &request) {
                    job.map(Effect::DryingSlot)
                } else if let Some(job) = self.prepare_craft_read(online_id, &request) {
                    job.map(Effect::ReadCraftBook)
                } else if request.kind == "ISFitnessAction" {
                    if let Some(active) = self.timed.iter().find(|action| {
                        action.online_id == online_id && matches!(action.effect, Effect::Fitness(_))
                    }) {
                        if active.id == packet.id {
                            self.push(
                                Target::Peer(peer),
                                PacketType::NetTimedAction,
                                NetTimedAction::accept(
                                    packet.id,
                                    online_id,
                                    health::fitness::DURATION,
                                )
                                .encode(),
                            );
                            return;
                        }
                        Err("an exercise is already running")
                    } else {
                        self.prepare_exercise(online_id, &request).map(Effect::Fitness)
                    }
                } else if let Some(args) = request.health {
                    match self.prepare_health_action(online_id, args) {
                        Ok(job) => match self.start_tobacco_ignition(online_id, packet.id, &job) {
                            Ok(Some(duration)) => {
                                self.push(
                                    Target::Peer(peer),
                                    PacketType::NetTimedAction,
                                    NetTimedAction::accept(packet.id, online_id, duration).encode(),
                                );
                                return;
                            }
                            Ok(None) => Ok(Effect::Health(job)),
                            Err(reason) => Err(reason),
                        },
                        Err(reason) => Err(reason),
                    }
                } else if request.kind == "ISLockDoor" {
                    self.judge_door_lock(online_id, request.object, request.lock)
                } else if request.kind == "ISClothingExtraAction" {
                    self.prepare_clothing_extra(online_id, &request).map(Effect::ClothingExtra)
                } else if request.kind == "ISApplyMakeUp" {
                    self.prepare_makeup(online_id, &request).map(Effect::Makeup)
                } else if request.kind == "ISWearClothing" {
                    request
                        .wear_item
                        .map(|item| Effect::Wear { item })
                        .ok_or("it names no wearable item")
                } else if request.kind == "ISAttachItemHotbar" {
                    self.prepare_hotbar_attach(online_id, packet.id, &request)
                        .map(Effect::AttachHotbar)
                } else {
                    match request.equip {
                        Some(equip) if request.kind == "ISUnequipAction" => Ok(Effect::Unequip {
                            item: equip.item.unwrap_or(-1),
                            placement_follows: heavy_item::placement_follows(&request.arguments),
                        }),
                        Some(equip) => Ok(Effect::Equip {
                            item: equip.item.unwrap_or(-1),
                            primary: equip.primary.unwrap_or(true),
                            two_hands: equip.two_hands.unwrap_or(false),
                        }),
                        None => self.judge_action(online_id, &request.kind, request.object),
                    }
                };
                match verdict {
                    Ok(mut effect) => {
                        let instant = self.instant_actions_enabled(online_id)
                            || (request.kind == "ISMoveablesAction"
                                && self.player_movables_cheat(online_id));
                        if let Effect::AttachHotbar(current) = &effect {
                            if self.timed.iter().any(|action| {
                                (action.online_id, action.id) == (online_id, packet.id)
                                    && matches!(&action.effect, Effect::AttachHotbar(queued) if queued.item == current.item)
                            }) {
                                self.push(
                                    Target::Peer(peer),
                                    PacketType::NetTimedAction,
                                    NetTimedAction::accept(
                                        packet.id, online_id, duration_rule.duration_ms(-1, instant),
                                    ).encode(),
                                );
                                return;
                            }
                        }
                        // The action's own `getDuration() * 20` ms (6f): 20 for a window,
                        // 0 for a door, 0 for one the server has no entry for.
                        // An equip lasts `maxTimeInit * 20` ms (6c6).
                        let duration = match &effect {
                            Effect::Health(job) => job.duration(),
                            Effect::WakeOther(_) => 30 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::Fitness(_) => health::fitness::DURATION,
                            Effect::Laundry(job) => job.duration,
                            Effect::Consolidate(_) => medical::consolidate::DURATION,
                            Effect::Extinguish(_) => nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::StopAlarm(_) => 20 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::TakeWater(job) => job.duration,
                            Effect::TakeFuel(job) => job.duration,
                            Effect::ReadMap(..) => 30 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::PlaceTrap(_) | Effect::TakeTrap(_) => 50 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::FluidTransfer(job) => job.duration,
                            Effect::FluidEmpty(job) => job.duration,
                            Effect::ClothingExtra(job) => job.duration,
                            Effect::Makeup(_) => nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::Grooming(job) => job.duration,
                            Effect::DressingCraft(_) => medical::dressing_craft::DURATION,
                            Effect::Craft(job) => job.duration,
                            Effect::AddIngredient(job) => job.duration,
                            Effect::DryingSlot(_) => 30 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::Pillar(job) => job.duration(),
                            Effect::ToggleLight(..) | Effect::ToggleStove(_) | Effect::LaundryAppliance(_) => nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::ReadCraftBook(job) => job.duration,
                            Effect::Vehicle(job) => job.duration,
                            Effect::Farm(job) => job.duration,
                            Effect::Fishing(job) => job.duration,
                            Effect::Paint(_) => 100 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::Compost(job) => job.duration(),
                            Effect::Forage(_) => foraging::PICKUP_DURATION,
                            Effect::RemoveVine(_) => 100 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::ClearAshes(_) => 60 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::Gather(job) => job.duration,
                            Effect::Soil(job) => job.duration,
                            Effect::Grave(job) => job.duration(),
                            Effect::Dump(_) => 100 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::CarriedRepair(_) => 60 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::Tailor(job) => job.duration,
                            Effect::FieldTool(_) => 250 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::Plug(_) => 100 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::ChopTree(_) => -1,
                            Effect::RemoveGrass(job) => job.duration(self.bodies.get(&online_id).map_or(5, |body| {
                                nec_proto::health::perk_level(body.condition.strength_xp, true)
                            })),
                            Effect::LandTrap(job) => job.duration(),
                            Effect::Animal(job) => job.duration,
                            Effect::CorpseDrag(job) => job.duration(),
                            Effect::Fire(job) => job.duration,
                            Effect::Firearm(job) => job.duration(),
                            Effect::AttachHotbar(_) => -1,
                            Effect::Device(_) => 30 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::Generator(job) => job.duration,
                            Effect::PlaceItem(job) => job.duration,
                            Effect::EquipHeavy(_) => 100 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::Charger(job) => job.duration,
                            Effect::Lamp(job) => job.duration,
                            Effect::BuildEdit(job) => job.duration,
                            Effect::Plumb(_) => 100 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::EmptyCollector(job) => job.duration,
                            Effect::AmphoraLid(_) => 15 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::DispenserSwap(_) => 30 * nec_proto::timed_action::DURATION_UNIT_MS,
                            Effect::PlacePipedFixture(job) => job.duration,
                            Effect::PickUpPipedFixture(job) => job.duration,
                            Effect::RotateFurniture(..) => 50 * nec_proto::timed_action::DURATION_UNIT_MS,
                            _ => request
                                .equip
                                .and_then(|equip| equip.duration_ms)
                                .unwrap_or_else(|| duration_ms(&request.kind)),
                        };
                        // Only the corresponding stock action can opt into
                        // instant completion. Its ordinary validation ran above.
                        let duration = duration_rule.duration_ms(duration, instant);
                        // Reading applies adjustMaxTime in action units inside
                        // literature_duration, before conversion to milliseconds.
                        let mut timing_scale = if matches!(effect, Effect::Fitness(_) | Effect::ChopTree(_))
                            || request.kind == "ISReadABook"
                        {
                            1.0
                        } else {
                            self.thermal_timed_scale(online_id, &request.kind, duration)
                        };
                        if matches!(&effect, Effect::Laundry(job) if job.adjusts_own_duration()) {
                            timing_scale *= timing_scale;
                        }
                        let adjusted = if timing_scale == 1.0 {
                            duration
                        } else {
                            (duration as f64 * timing_scale) as i64
                        };
                        let scale_delay = |delay: u64| (delay as f64 * timing_scale) as u64;
                        let delay = match &mut effect {
                            // Action.setTimeData uses AnimEventEmulator.getDurationMax
                            // for client-driven sitting and getting up.
                            Effect::None if duration == -1 => 1_800_000,
                            Effect::ChopTree(_) => topology::trees::INTERVAL,
                            Effect::Animal(job) => {
                                job.set_gather_end(self.now_ms().saturating_add(adjusted.max(0) as u64));
                                if job.cleaning_nest().is_some() {
                                    // ISHutchCleanNest schedules its events in real milliseconds.
                                    adjusted.clamp(0, animals::NEST_STEP_MS as i64) as u64
                                } else {
                                    job.first_delay().map_or(adjusted.max(0) as u64, scale_delay)
                                }
                            }
                            Effect::Firearm(job) => scale_delay(job.first_delay()),
                            Effect::Fire(job) => {
                                // Keep the unscaled action clock for animation progress.
                                // Thermal scaling applies once to each scheduled delay.
                                job.duration = duration;
                                let end = adjusted.max(0) as u64;
                                job.interval().map_or(end, |period| scale_delay(period).min(end))
                            }
                            Effect::Fitness(job) => job.exercise().period_ms,
                            Effect::Rest { deadline, .. } => {
                                *deadline = self.now_ms().saturating_add(adjusted.max(0) as u64);
                                adjusted.clamp(0, 100) as u64
                            }
                            Effect::Laundry(job) if job.is_towel() => {
                                job.start_towel(adjusted)
                            }
                            Effect::Consolidate(job) => job.start(self.now_ms(), adjusted),
                            Effect::Fishing(job) => job.start(self.now_ms(), adjusted),
                            Effect::AttachHotbar(_) if adjusted < 0 => attachments::ATTACH_CONNECT_MS,
                            Effect::Vehicle(job) => {
                                job.duration = adjusted;
                                if job.vehicle_wash() && adjusted < 0 { 700 } else { adjusted.max(0) as u64 }
                            }
                            Effect::Health(job) => {
                                job.set_duration(adjusted);
                                adjusted.max(0) as u64
                            }
                            Effect::ReadCraftBook(job) => job.start(adjusted, instant),
                            Effect::TakeFuel(job) => {
                                job.duration = adjusted;
                                adjusted.clamp(0, 100) as u64
                            }
                            Effect::TakeWater(job) => {
                                job.duration = adjusted;
                                adjusted.max(0) as u64
                            }
                            Effect::FluidTransfer(job) => job.start(self.now_ms(), adjusted),
                            Effect::FluidEmpty(job) => {
                                job.duration = adjusted;
                                adjusted.max(0) as u64
                            }
                            Effect::EmptyCollector(job) => {
                                job.duration = adjusted;
                                adjusted.max(0) as u64
                            }
                            _ => adjusted.max(0) as u64,
                        };
                        let due_ms = self.now_ms().saturating_add(delay);
                        // NetTimedActionPacket.processServer stops the player's
                        // previous action before starting an accepted request.
                        // A new transaction ID does not make it concurrent.
                        self.stop_timed_actions(online_id, None);
                        self.timed.push(PendingAction {
                            due_ms,
                            online_id,
                            id: packet.id,
                            timing_scale,
                            effect,
                        });
                        self.push(
                            Target::Peer(peer),
                            PacketType::NetTimedAction,
                            NetTimedAction::accept(packet.id, online_id, adjusted).encode(),
                        );
                        if let Some((received, enter)) = early_fitness {
                            if self.now_ms().saturating_sub(received) <= 1_000 {
                                self.on_player_state(online_id, &enter);
                            }
                        }
                    }
                    Err(why) => {
                        if owns_player {
                            self.smoking_relaunch.remove(&online_id);
                        }
                        crate::diagnostics::action_trace(format_args!(
                            "m4: NetTimedAction {} refused: {why} (the packet's player {}, the session's {online_id})",
                            request.kind, packet.player
                        ));
                        self.push(
                            Target::Peer(peer),
                            PacketType::NetTimedAction,
                            NetTimedAction::reject(packet.id, online_id).encode(),
                        );
                    }
                }
            }
            // The client cancelling its own action.
            State::Reject => self.cancel_timed_action(online_id, packet.id),
            State::Accept | State::Done => {
                crate::diagnostics::action_trace(format_args!(
                    "m4: ignoring a client-sent {:?} NetTimedAction",
                    packet.state
                ));
            }
        }
    }

    pub fn on_general_action(&mut self, actor: i16, payload: &[u8]) {
        let mut r = nec_proto::Reader::new(payload);
        let (Ok(id), Ok(0), Ok(slot), Ok(())) = (r.u8(), r.u8(), r.i16(), r.finish()) else {
            return;
        };
        if self.wire_player_is(actor, slot) {
            self.cancel_timed_action(actor, id as i8);
            self.cancel_fishing_cast(actor, id);
        }
    }

    fn cancel_timed_action(&mut self, actor: i16, id: i8) {
        self.stop_timed_actions(actor, Some(id));
    }

    fn stop_timed_actions(&mut self, actor: i16, id: Option<i8>) {
        let cancelled: Vec<_> = self
            .timed
            .extract_if(.., |job| job.online_id == actor && id.is_none_or(|id| job.id == id))
            .collect();
        for job in cancelled {
            if let Some(started) = self.aim_rack_start(actor, &job.effect) {
                self.settle_firearm_rack(actor, started, self.now_ms());
            }
            match job.effect {
                Effect::Health(health) => self.remember_interrupted_smoking(actor, job.id, &health),
                Effect::Vehicle(action) => self.stop_vehicle_action(actor, action, job.due_ms),
                Effect::EmptyCollector(action) => {
                    let remaining = job.due_ms.saturating_sub(self.now_ms());
                    let duration = action.duration.max(1) as f32;
                    let progress = (1.0 - remaining as f32 / duration).clamp(0.0, 1.0);
                    if let Err(error) = self.empty_collector(actor, action, progress) {
                        eprintln!("m6: empty-collector cancellation could not drain water: {error:?}");
                    }
                }
                Effect::Animal(job) => self.cancel_animal_action(&job),
                Effect::Farm(job) => self.cancel_farm_action(actor, &job),
                Effect::Fishing(job) => self.cancel_fishing_pickup(actor, job),
                Effect::Equip { item, .. } => self.cancel_hotbar_draw(actor, item),
                _ => {}
            }
        }
    }

    fn aim_rack_start(&self, actor: i16, effect: &Effect) -> Option<u64> {
        let &(weapon, _, _) = self.player_aiming_since.get(&actor)?;
        match effect {
            Effect::Firearm(job) => job.rack_start(weapon),
            _ => None,
        }
    }

    fn prepare_rest(
        &self,
        actor: i16,
        request: &nec_proto::timed_action::TimedRequest,
    ) -> Result<Effect, &'static str> {
        use nec_proto::timed_action::{Argument, arguments};
        let args = arguments(&request.arguments).map_err(|_| "invalid rest arguments")?;
        if self.dead.contains(&actor)
            || !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("invalid rest actor");
        }
        let Some(Argument::Object(bed)) = Argument::named(&args, "bed") else {
            return Err("missing rest furniture");
        };
        if bed.index < 0 || !self.near_site(actor, (bed.x, bed.y, bed.z.into()), 2.0) {
            return Err("rest furniture out of reach");
        }
        let animated = Argument::named(&args, "useAnimations")
            .and_then(Argument::boolean).ok_or("missing rest mode")?;
        Ok(Effect::Rest { animated, deadline: 0 })
    }

    /// Whether a requested action can run, and what the server does when it ends.
    fn judge_action(
        &mut self,
        online_id: i16,
        kind: &str,
        object: Option<ObjectRef>,
    ) -> Result<Effect, &'static str> {
        let known = |object: Option<ObjectRef>| object.ok_or("it names no object");
        match kind {
            "ISAddSheetAction" | "ISRemoveSheetAction" => self
                .prepare_sheet(online_id, known(object)?, kind == "ISAddSheetAction")
                .map(Effect::Sheet),
            "ISOpenCloseCurtain" => {
                let at = known(object)?;
                self.check_curtain(online_id, at)?;
                Ok(Effect::ToggleCurtain(at))
            }
            "ISOpenCloseDoor" => {
                let reference = known(object)?;
                let at = self.door_action_origin(reference);
                let Some(ObjectClass::Door(door)) = self.object_of(&at) else {
                    return Err("the object is not a door");
                };
                let square = (at.x, at.y, at.z.into());
                let (open, locked, by_key, _) = self.door_state(square, at.index, &door);
                let custom = object_state::custom_locked(self.inventory.store(), square, at.index);
                if ((!open && (locked || by_key || custom)) || self.aperture_is_barricaded(square, door.north))
                    && !self.door_within_reach(online_id, reference)
                {
                    return Err("the door is out of reach");
                }
                Ok(Effect::ToggleDoor(reference))
            }
            "ISOpenCloseWindow" => {
                let at = known(object)?;
                match self.object_of(&at) {
                    Some(ObjectClass::Window(window)) if self.aperture_is_barricaded((at.x, at.y, at.z.into()), window.north) => {
                        Err("the window is barricaded")
                    }
                    Some(ObjectClass::Window(_)) => Ok(Effect::None),
                    _ => Err("the object is not a window"),
                }
            }
            "ISSmashWindow" | "ISRemoveBrokenGlass" => {
                let action = if kind == "ISSmashWindow" {
                    topology::WindowAction::Smash
                } else {
                    topology::WindowAction::RemoveGlass
                };
                self.prepare_window_action(online_id, known(object)?, action).map(Effect::Window)
            }
            // Only classes in the dedicated server's action registry reach here.
            _ => Ok(Effect::None),
        }
    }

    fn check_curtain(&self, actor: i16, at: ObjectRef) -> Result<(), &'static str> {
        if !self.near_site(actor, (at.x, at.y, at.z.into()), 2.0)
            || !self.house_interaction_allowed(actor, at.x, at.y)
            || (!matches!(self.object_of(&at), Some(ObjectClass::Curtain { .. }))
                && self.hung_sheet(at).is_none() && self.door_sheet_flags(at) == 0)
        {
            return Err("curtain unavailable");
        }
        Ok(())
    }

    fn toggle_curtain(&mut self, actor: i16, at: ObjectRef) -> Result<(), Reject> {
        self.check_curtain(actor, at).map_err(Reject::Unsupported)?;
        let square = (at.x, at.y, at.z.into());
        if self.door_sheet_flags(at) != 0 {
            return self.toggle_door_sheet(at);
        }
        let state = if let Some((slot, _)) = self.hung_sheet(at) {
            self.toggle_hung_sheet(square, slot)?
        } else {
            let state = u8::from(!object_state::curtain_of(self.inventory.store(), square, at.index));
            object_state::set_state(self.inventory.store_mut(), square, at.index, object_state::CURTAIN, &[state])
                .map_err(|error| Reject::Storage(error.to_string()))?;
            state
        };
        let packet = inventory::SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_CURTAIN,
            x: at.x, y: at.y, z: square.2, index: at.index as i8, exist: 1, state, body: Vec::new(),
        };
        self.announce_m8_square(square, PacketType::SyncIsoObject, packet.encode());
        Ok(())
    }

    fn object_of(&self, at: &ObjectRef) -> Option<ObjectClass> {
        self.inventory
            .object_class_at(at.x, at.y, at.z.into(), at.index)
            .or_else(|| self.built_glass((at.x, at.y, at.z.into()), at.index)
                .map(|(_, tile)| ObjectClass::Window(tile)))
    }

    /// A door's `(open, locked, lockedByKey, keyId)`: what was recorded, else what the
    /// tile makes a fresh door (closed unless the tile is the open sprite; locked only
    /// when `forceLocked`).
    fn door_state(
        &self,
        square: (i32, i32, i32),
        index: i16,
        door: &nec_world::DoorTile,
    ) -> (bool, bool, bool, i32) {
        object_state::door_of(self.inventory.store(), square, index).unwrap_or((
            door.open,
            door.force_locked && !door.open,
            false,
            -1,
        ))
    }

    // Stock permits visitors to toggle a nearby unlocked door. Both packet
    // paths must check the current door state without trusting client lock fields.
    fn visitor_door(&self, actor: i16, at: ObjectRef) -> Option<(nec_world::DoorTile, bool)> {
        let square = (at.x, at.y, i32::from(at.z));
        if !self.safehouse_trespass_enabled()
            || !self.near_site(actor, square, 2.5)
            || self.dynamic_object(square, i32::from(at.index)).is_some()
        {
            return None;
        }
        let ObjectClass::Door(tile) = self.object_of(&at)? else {
            return None;
        };
        let (open, locked, by_key, _) = self.door_state(square, at.index, &tile);
        (tile.kind == nec_world::DoorKind::Plain && !locked && !by_key
            && !object_state::custom_locked(self.inventory.store(), square, at.index)).then_some((tile, open))
    }

    /// The toggle of `ISOpenCloseDoor.complete()`: flip the door, record it, tell every
    /// client with a `SyncIsoObject` carrying the door body.
    fn toggle_door(&mut self, online_id: i16, action_id: i8, at: ObjectRef) -> Result<(), Reject> {
        let at = self.door_action_origin(at);
        let door = if self.house_interaction_allowed(online_id, at.x, at.y) {
            let Some(ObjectClass::Door(door)) = self.object_of(&at) else {
                return Ok(());
            };
            door
        } else {
            self.visitor_door(online_id, at)
                .ok_or(Reject::Unsupported("safehouse interaction denied"))?.0
        };
        self.apply_door_toggle(online_id, at, &door)?;
        self.complete_smoking_door_toggle(online_id, action_id, (at.x, at.y, i32::from(at.z)));
        Ok(())
    }

    fn apply_door_toggle(
        &mut self,
        online_id: i16,
        at: ObjectRef,
        door: &nec_world::DoorTile,
    ) -> Result<(), Reject> {
        let square = (at.x, at.y, i32::from(at.z));
        let (open, mut locked, mut by_key, key_id) = self.door_state(square, at.index, door);
        if self.aperture_is_barricaded(square, door.north) {
            return Err(Reject::Unsupported("the door is barricaded"));
        }
        let custom = object_state::custom_locked(self.inventory.store(), square, at.index);
        if door.kind != nec_world::DoorKind::Garage && (locked || by_key || custom) && !open {
            if !self.can_open_authored_lock(online_id, at, door, key_id) {
                return Err(Reject::Unsupported("player cannot open the locked door"));
            }
            locked = false;
            by_key = false;
        }
        if door.kind == nec_world::DoorKind::Garage {
            self.toggle_garage_door(online_id, at, door, !open, key_id)?;
        } else if door.kind == nec_world::DoorKind::Double {
            self.toggle_double_door(online_id, at, door, (!open, locked, by_key, key_id))?;
        } else {
            self.save_and_relay_door(online_id, at, door.health, key_id, (!open, locked, by_key))?;
        }
        Ok(())
    }

    /// `ChunkObjectStateRequest` (216): one response per chunk that has state.
    pub fn on_chunk_object_state_request(&mut self, peer: SocketAddr, payload: &[u8]) {
        let chunks = match inventory::decode_chunk_object_state_request(payload) {
            Ok(chunks) => chunks,
            Err(error) => {
                eprintln!("m4: could not decode ChunkObjectStateRequest: {error}");
                return;
            }
        };
        for (wx, wy) in chunks {
            if let Some(body) = self.projected_chunk_state_response(i32::from(wx), i32::from(wy)) {
                self.push(
                    Target::Peer(peer),
                    PacketType::ChunkObjectStateResponse,
                    body,
                );
            }
            self.send_campfire_temperatures(peer, i32::from(wx), i32::from(wy));
        }
    }

    /// Carry out the transactions whose time has come: the item changes first,
    /// then `Done` (or `Reject`) to the player who asked.
    pub fn tick(&mut self) {
        if self.resolve_world_writes(false) {
            return;
        }
        let now = self.now_ms();
        self.tick_login_queue(now);
        self.finish_delayed_exits(now);
        self.tick_validation(now);
        self.tick_helicopter(now);
        self.tick_ambients(now);
        self.tick_projectile_noises(now);
        self.tick_effect_deliveries(now);
        self.retry_spawn_zombie_removals(now);
        self.poll_worldgen(false);
        self.update_visited();
        self.tick_world_save(now);
        self.checkpoint_ordinary_zombies(now);
        self.checkpoint_floor_blood(now);
        self.update_houses();
        self.tick_world_map(now);
        self.tick_vehicles();
        self.sync_safety_zones(now);
        let player_deaths: Vec<_> = self
            .pending_player_deaths
            .extract_if(|_, death| death.retry_at_ms <= now)
            .collect();
        for (player, death) in player_deaths {
            self.kill_player_with_pose(player, death.killer, death.angle, death.fall_on_front);
        }
        self.advance_condition(now);
        self.tick_stoves(now);
        self.tick_laundry_appliances(now);
        self.tick_pillars();
        if self.inventory.appliance_pass_due(now) {
            let mut chunks = std::collections::HashSet::new();
            for (&player, &(x, y, _)) in &self.positions {
                let wx = (x.floor() as i32).div_euclid(8);
                let wy = (y.floor() as i32).div_euclid(8);
                let radius = i32::from(self.player_relevant_range(player));
                for cx in wx - radius..=wx + radius {
                    for cy in wy - radius..=wy + radius {
                        chunks.insert((cx, cy));
                    }
                }
            }
            let minute = (self.clock().time_of_day.fract() * 60.0) as i32;
            let heaters = self.raw_food_heaters();
            // Re-entering a populated area queues all its saved appliances.
            // Share terrain reads for this pass, including the inventory commit.
            let map = self.map.clone();
            let pass = || self.process_cooking_pass(now, chunks, minute, &heaters);
            let result = match map {
                Some(world) => world.with_square_reads(pass),
                None => pass(),
            };
            match result {
                Ok(notices) => {
                    let mut carry_changed = std::collections::BTreeSet::new();
                    for notice in notices {
                        let target = match notice.audience {
                            Audience::Player(player) => {
                                carry_changed.insert(player);
                                Target::Player(player)
                            }
                            Audience::Near { .. } => Target::Near,
                        };
                        match notice.change {
                            Change::Remove { container, ids } => {
                                self.push(
                                    target,
                                    PacketType::RemoveInventoryItemFromContainer,
                                    inventory::encode_remove_items(&container, &ids),
                                );
                                if let ContainerId::PlayerInventory { player } = container {
                                    if let Some((main, off)) = self.hands.get(&player).copied() {
                                        let keep = |id| if ids.contains(&id) { -1 } else { id };
                                        if self.set_hotbar_aware_hands(player, (keep(main), keep(off))) {
                                            self.send_equip(player, Target::Near);
                                        }
                                    }
                                    self.transferred_attachment_links(player, &ids);
                                }
                            }
                            Change::Add { container, items } => self.push(
                                target, PacketType::AddInventoryItemToContainer,
                                inventory::encode_add_items(&container, &items),
                            ),
                            Change::GroundAdd { x, y, z, index, offset, item } => self.push(
                                Target::Near, PacketType::AddItemToMap,
                                ground_add_packet(self.inventory.world_hours(), x, y, z, index, offset, item),
                            ),
                            Change::GroundRemove { x, y, z, index } => self.push(
                                Target::Near, PacketType::RemoveItemFromSquare,
                                inventory::encode_remove_item_from_square(x, y, z as i8, index),
                            ),
                        }
                    }
                    for player in carry_changed {
                        self.sync_carry_change(player);
                    }
                }
                Err(error) => eprintln!("m6: appliance process pass failed: {error:?}"),
            }
            if self.pending_appliances.is_some() {
                return;
            }
            self.tick_composters();
        }
        self.finish_world_tick(now);
    }

    fn finish_world_tick(&mut self, now: u64) {
        self.tick_generators();
        self.tick_lamps();
        self.tick_equipped_lights();
        self.tick_chargers();
        self.tick_radios();
        self.tick_playback(now);
        self.tick_broadcasts(now);
        let weather_ready = self.tick_climate(now);
        if self.pending_publication.is_none() {
            self.finish_after_weather(now, weather_ready);
        }
    }

    fn finish_after_weather(&mut self, now: u64, weather_ready: bool) {
        self.update_loaded_server_cells();
        self.tick_replenishment();
        if weather_ready {
            self.tick_drying();
            self.tick_rain_collectors();
            self.tick_towel_drying(now);
        }
        self.tick_topology(now);
        self.tick_water_sync(now);
        if weather_ready {
            self.tick_farming(now);
            if self.pending_publication.is_some() {
                return;
            }
        }
        self.finish_after_farming(now);
    }

    fn finish_after_farming(&mut self, now: u64) {
        self.tick_fishing();
        self.tick_foraging(now);
        self.tick_animals(now);
        if self.pending_animal.is_none() {
            self.finish_after_animals(now);
        }
    }

    fn finish_after_animals(&mut self, now: u64) {
        self.tick_projectiles(now);
        self.tick_fires(now);
        self.tick_vehicle_audio(now);
        self.tick_sounds(now);
        self.update_reanimations();
        self.tick_corpse_expiry(now);
        self.tick_condition_sync(now);
        self.tick_medical_views(now);
        self.tick_drink_actions(now);
        self.tick_take_water(now);
        self.tick_fluid_empty(now);
        let due_deaths: Vec<_> = self
            .pending_zombie_deaths
            .extract_if(.., |death| death.retry_at_ms <= now)
            .collect();
        for death in due_deaths {
            self.finish_zombie_hit(death.zombie, death.position, death.killer, death.angle, death.extra, death.knife, false);
        }
        let connections = self.zombie_connections();
        let measured = nec_persist::slow_save_threshold().map(|_| Instant::now());
        self.trim_zombie_population(now, &connections);
        self.tick_redistribution_groups(now);
        self.zombies.switch_each_update = self.rotate_zombie_owners();
        self.zombie_updates += self.zombies.len() as u64;
        let events = self.zombies.tick(now, &connections);
        self.save_pending_ordinary();
        self.zombie_appearances
            .retain(|id, _| self.zombies.contains(*id));
        self.zombie_keys.retain(|id, _| self.zombies.contains(*id));
        self.story_keys.retain(|id, _| self.zombies.contains(*id));
        let publish = measured.map(|start| {
            self.zombie_phase_us[0] = start.elapsed().as_micros() as u64;
            Instant::now()
        });
        self.push_zombie_events(events);
        if let Some(start) = publish {
            self.zombie_phase_us[1] = start.elapsed().as_micros() as u64;
        }
        self.advance_skill_reading(now);
        let exercise_tick = self.exercise_clock.poll(now);
        let mut index = 0;
        while index < self.timed.len() {
            if self.timed[index].due_ms > now
                || (!exercise_tick && matches!(self.timed[index].effect, Effect::Fitness(_)))
            {
                index += 1;
                continue;
            }
            let mut action = self.timed.remove(index);
            let unscaled_step = match &mut action.effect {
                // ISRestAction.serverStart checks every 100 ms. The local animation
                // marker does not cross the wire. The server sees the chair exit
                // via packet 87. Rest itself never grants a seated posture.
                Effect::Rest { animated, deadline } => {
                    let active = if *animated {
                        matches!(self.player_seating.get(&action.online_id), Some(PlayerSeating::Furniture(_)))
                    } else {
                        self.bodies.get(&action.online_id).is_some_and(|body| {
                            body.condition.stats[nec_proto::health::ENDURANCE] < 1.0
                        })
                    };
                    let left = deadline.saturating_sub(now);
                    Some(Ok((active && left > 0).then_some(left.min(100))))
                }
                Effect::Animal(job) => job.cleaning_nest().map(|(at, host, deadline)| {
                    self.advance_nest_cleaning(action.online_id, at, host, deadline.saturating_sub(now))
                }),
                Effect::FluidTransfer(job) => self.advance_item_pour(action.online_id, job, now),
                Effect::Fishing(job) => self.advance_fishing_pickup(action.online_id, job, now),
                Effect::Consolidate(job) => Some(self.advance_consolidation(action.online_id, job, now)),
                Effect::Extinguish(job) => Some(self.finish_extinguish(action.online_id, job).map(|()| None)),
                Effect::StopAlarm(job) => Some(self.finish_stop_alarm(action.online_id, job).map(|()| None)),
                Effect::Grooming(job) => Some(self.finish_grooming(action.online_id, job).map(|()| None)),
                Effect::Laundry(job) if job.is_towel() => Some(self.advance_laundry_towel(action.online_id, job)),
                Effect::Laundry(job) => Some(self.finish_laundry_action(action.online_id, job).map(|()| None)),
                _ => None,
            };
            if let Some(result) = unscaled_step {
                let reply = match result {
                    Ok(Some(interval)) => {
                        action.due_ms = now.saturating_add(interval);
                        self.timed.push(action);
                        continue;
                    }
                    Err(Reject::Storage(error)) => {
                        eprintln!("timed action {} will retry: {error}", action.id);
                        action.due_ms = now.saturating_add(100);
                        self.timed.push(action);
                        continue;
                    }
                    // The lantern callback returns an item, not Lua true. Stock
                    // sends the replacement and then a state-zero reply.
                    Ok(None) if matches!(&action.effect, Effect::Extinguish(job) if job.lantern) =>
                        NetTimedAction::reject(action.id, action.online_id),
                    Ok(None) => NetTimedAction::done(action.id, action.online_id),
                    Err(error) => {
                        eprintln!("timed action {} failed: {error:?}", action.id);
                        NetTimedAction::reject(action.id, action.online_id)
                    }
                };
                self.push(
                    Target::Player(action.online_id),
                    PacketType::NetTimedAction,
                    reply.encode(),
                );
                continue;
            }
            let ongoing = match &mut action.effect {
                Effect::TakeFuel(job) => Some(self.advance_pump_fill(action.online_id, job, now)
                    .map_err(Reject::Unsupported)),
                Effect::Vehicle(job) if job.vehicle_wash() => {
                    Some(self.advance_vehicle_wash(action.online_id, job))
                }
                Effect::Animal(job) => job.interval().map(|interval| {
                    self.advance_animal_action(action.online_id, job)
                        .map(|ongoing| ongoing.then_some(interval))
                        .map_err(Reject::Unsupported)
                }),
                Effect::ChopTree(job) => Some(self.advance_chop_tree(action.online_id, job)),
                Effect::Firearm(job) => Some(self.advance_firearm_action(action.online_id, job)),
                Effect::Fire(job) if job.interval().is_some() => Some(
                    self.advance_kindling(action.online_id, job).map_err(Reject::Unsupported),
                ),
                Effect::Fitness(job) => {
                    match self.advance_exercise(action.online_id, job) {
                        Err(Reject::Storage(error)) => {
                            eprintln!("exercise {} will retry: {error}", action.id);
                            action.due_ms = now.saturating_add(100);
                            self.timed.push(action);
                            continue;
                        }
                        result => Some(result),
                    }
                }
                _ => None,
            };
            if let Some(Ok(Some(interval))) = ongoing {
                action.due_ms = now.saturating_add((interval as f64 * action.timing_scale) as u64);
                self.timed.push(action);
                continue;
            }
            // ISHutchGrabEgg includes five extra action units after the last
            // event. Keep the queue occupied without running another pickup.
            if let (Some(Ok(None)), Effect::Animal(job)) = (&ongoing, &action.effect) {
                if let Some(end) = job.egg_deadline().filter(|&end| end > now) {
                    action.effect = Effect::None;
                    action.due_ms = end;
                    self.timed.push(action);
                    continue;
                }
            }
            if let Some(started) = self.aim_rack_start(action.online_id, &action.effect) {
                self.settle_firearm_rack(action.online_id, started, now);
            }
            let completed = if let Some(result) = ongoing {
                result.map(|_| ())
            } else {
                match action.effect {
                    Effect::ToggleDoor(at) => self.finish_door_attempt(action.online_id, action.id, at),
                    Effect::Sheet(job) => self.finish_sheet(action.online_id, job),
                    Effect::ToggleCurtain(at) => self.toggle_curtain(action.online_id, at),
                    Effect::Window(job) => self.complete_window_action(action.online_id, job),
                    Effect::WindowRope(job) => self.finish_window_rope(action.online_id, job),
                    Effect::DoorLock(at, lock) => self.change_lock(action.online_id, at, lock),
                    Effect::Equip {
                        item,
                        primary,
                        two_hands,
                    } => self.complete_equip(action.online_id, item, primary, two_hands),
                    Effect::Unequip { item, placement_follows } => {
                        self.finish_unequip_action(action.online_id, item, placement_follows)
                    }
                    Effect::ReadMap(container, item) => {
                        self.complete_map_read(action.online_id, &container, item)
                    }
                    Effect::PlaceTrap(job) => self.complete_trap_placement(action.online_id, job).map_err(Reject::Unsupported),
                    Effect::TakeTrap((item,object)) => self.complete_trap_pickup(action.online_id,item,object).map_err(Reject::Unsupported),
                    Effect::ClothingExtra(job) => self.finish_clothing_extra(action.online_id, job),
                    Effect::Makeup(job) => self.finish_makeup(action.online_id, job),
                    Effect::Wear { item } => self.complete_wear(action.online_id, item),
                    Effect::AttachHotbar(job) => {
                        self.complete_hotbar_attach(action.online_id, action.id, job)
                    }
                    Effect::Health(job) => self.finish_health_action(action.online_id, job),
                    Effect::WakeOther(target) => {
                        self.finish_wake_other(action.online_id, target);
                        // ISWakeOtherPlayer.complete sends the object change but returns
                        // nil. Stock follows it with a state-zero reply, even on success.
                        self.push(
                            Target::Player(action.online_id),
                            PacketType::NetTimedAction,
                            NetTimedAction::reject(action.id, action.online_id).encode(),
                        );
                        continue;
                    }
                    Effect::Laundry(_) | Effect::Consolidate(_) | Effect::Rest { .. }
                    | Effect::Grooming(_) | Effect::StopAlarm(_) | Effect::Extinguish(_) => unreachable!("handled above"),
                    Effect::TakeFuel(_) => unreachable!("handled by pump progress"),
                    Effect::TakeWater(job) => self
                        .advance_take_water(action.online_id, &job, 1.0)
                        .map(|_| ()),
                    Effect::FluidTransfer(job) => self.finish_fluid_transfer(action.online_id, &job),
                    Effect::FluidEmpty(job) => self.advance_fluid_empty(action.online_id, &job, now, true),
                    Effect::DressingCraft(job) => self.finish_dressing_craft(action.online_id, job),
                    Effect::Craft(job) => self.finish_craft(action.online_id, job),
                    Effect::AddIngredient(job) => self.finish_evolved(action.online_id, job),
                    Effect::DryingSlot(job) => self.finish_drying_slot(action.online_id, job),
                    Effect::ToggleLight(object, sprite) => self
                        .finish_light_toggle(action.online_id, object, sprite)
                        .map_err(Reject::Unsupported),
                    Effect::ToggleStove(key) => self
                        .finish_stove_toggle(action.online_id, key)
                        .map_err(Reject::Unsupported),
                    Effect::Pillar(job) => self.finish_pillar(action.online_id, job),
                    Effect::LaundryAppliance(job) => self.finish_laundry_appliance(action.online_id, job),
                    Effect::ReadCraftBook(job) => self.finish_craft_read(action.online_id, job),
                    Effect::Vehicle(job) => self
                        .finish_vehicle_action(action.online_id, job)
                        .map_err(Reject::Unsupported),
                    Effect::Farm(job) => self
                        .finish_farm_action(action.online_id, job)
                        .map_err(Reject::Unsupported),
                    Effect::Fishing(job) => self
                        .finish_fishing_action(action.online_id, job)
                        .map_err(Reject::Unsupported),
                    Effect::Paint(job) => self.finish_paint(action.online_id, job).map_err(Reject::Unsupported),
                    Effect::Compost(job) => self.finish_compost(action.online_id, job).map_err(Reject::Unsupported),
                    Effect::Forage(job) => self.finish_forage_pickup(action.online_id, job),
                    Effect::RemoveVine(job) => self.finish_vine_removal(action.online_id, job),
                    Effect::ClearAshes(job) => self.finish_ash_removal(action.online_id, job),
                    Effect::Gather(job) => self.finish_gather(action.online_id, job),
                    Effect::Soil(job) => self.finish_soil(action.online_id, job),
                    Effect::Grave(job) => self.finish_grave(action.online_id, job),
                    Effect::Dump(job) => self.finish_dump(action.online_id, job),
                    Effect::CarriedRepair(job) => self.finish_carried_repair(action.online_id, job),
                    Effect::Tailor(job) => self.finish_tailoring(action.online_id, job),
                    Effect::FieldTool(job) => self.finish_field_action(action.online_id, job),
                    Effect::Plug(job) => self.finish_plug(action.online_id, job),
                    Effect::RemoveGrass(job) => self.finish_grass_removal(action.online_id, job),
                    Effect::LandTrap(job) => self.finish_land_trap_action(action.online_id, job)
                        .map_err(Reject::Unsupported),
                    Effect::Animal(job) => self
                        .finish_animal_action(action.online_id, job)
                        .map_err(Reject::Unsupported),
                    Effect::CorpseDrag(job) => self.finish_corpse_drag(action.online_id, job)
                        .map_err(Reject::Unsupported),
                    Effect::Fire(job) => self
                        .finish_fire_action(action.online_id, job)
                        .map_err(Reject::Unsupported),
                    Effect::Firearm(_) => unreachable!("firearm actions run in steps"),
                    Effect::ChopTree(_) => unreachable!("tree actions run in repetitions"),
                    Effect::Fitness(_) => unreachable!("fitness actions run in repetitions"),
                    Effect::Device(job) => self.finish_device_action(action.online_id, job),
                    Effect::Generator(job) => self
                        .finish_generator_action(action.online_id, job)
                        .map_err(Reject::Unsupported),
                    Effect::PlaceItem(job) => self.finish_item_placement(action.online_id, job),
                    Effect::EquipHeavy(job) => self.finish_heavy_item(action.online_id, job),
                    Effect::Lamp(job) => self.finish_lamp_action(action.online_id, job).map_err(Reject::Unsupported),
                    Effect::Charger(job) => self
                        .finish_charger_action(action.online_id, job)
                        .map_err(Reject::Unsupported),
                    Effect::BuildEdit(job) => self
                        .finish_build_edit(action.online_id, job)
                        .map_err(Reject::Unsupported),
                    Effect::Plumb(job) => self.finish_plumbing(action.online_id, job),
                    Effect::EmptyCollector(job) => self.empty_collector(action.online_id, job, 1.0),
                    Effect::AmphoraLid(job) => self.finish_amphora_lid(action.online_id, job),
                    Effect::DispenserSwap(job) => self.finish_dispenser_swap(action.online_id, job),
                    Effect::PlacePipedFixture(job) => self.finish_fixture_placement(action.online_id, job),
                    Effect::PickUpPipedFixture(job) => self.finish_fixture_pickup(action.online_id, job),
                    Effect::RotateFurniture(job, direction) => self.finish_furniture_rotation(action.online_id, job, direction),
                    Effect::None => Ok(()),
                }
            };
            let reply = match completed {
                Ok(()) => NetTimedAction::done(action.id, action.online_id),
                Err(error) => {
                    eprintln!("m4: timed action {} failed at commit: {error:?}", action.id);
                    NetTimedAction::reject(action.id, action.online_id)
                }
            };
            self.push(
                Target::Player(action.online_id),
                PacketType::NetTimedAction,
                reply.encode(),
            );
        }
        self.sync_butcher_hook_users();
        self.tick_corpse_throws(now);
        self.tick_generator_drops(now);
        self.tick_inventory_transfers(now);
    }

    fn tick_inventory_transfers(&mut self, now: u64) {
        let wet_troughs = self.wet_troughs();
        let dry = |container: &ContainerId| {
            animal_fixtures::trough_container_ref(container)
                .is_none_or(|target| !wet_troughs.contains(&target))
        };
        while let Some(mut pending) = self.transactions.take_due(now) {
            let owner = pending.owner() as i16;
            let entries = &pending.packet().entries;
            let allowed = entries.iter().all(|entry| {
                self.services.house_container_allowed(owner, &entry.source)
                    && self
                        .services
                        .house_container_allowed(owner, &entry.destination)
                    && dry(&entry.source)
                    && dry(&entry.destination)
                    && self.laundry_container_allowed(&entry.source)
                    && self.laundry_container_allowed(&entry.destination)
                    && self
                        .topology
                        .container_allowed(&entry.source, self.map.as_deref())
                    && self
                        .topology
                        .container_allowed(&entry.destination, self.map.as_deref())
                    && self.vehicles.pickup_still_allowed(
                        owner,
                        self.positions.get(&owner).copied(),
                        &entry.source,
                    )
                    && self.vehicles.container_allowed(
                        owner,
                        self.positions.get(&owner).copied(),
                        &entry.destination,
                    )
            });
            let hands = self.hands_after_transfer(owner, entries);
            let writes = hands
                .map(|hands| self.hand_profile_write(owner, hands))
                .transpose();
            let allowed = allowed && writes.is_ok();
            let rain = self.pickup_rain(entries);
            let ordinary_drop = pending.packet().offset.is_none();
            let mut drop_rng = nec_game::loot::Rng::new(
                self.inventory.world_seed() ^ now.rotate_left(17) ^ (owner as u64) << 8
                    ^ pending.packet().id as u8 as u64,
            );
            if allowed && ordinary_drop {
                pending.prepare_floor_drops(|at| self.transfer_drop_offset(owner, at, &mut drop_rng));
            }
            let mut garment_move_update = self.garment_move_update(owner);
            let chef = self.names.get(&owner).filter(|name| !name.is_empty());
            self.inventory.set_appliance_transfer_time(now);
            let finished = self.transactions.finish_with_item_update(
                &mut self.inventory,
                pending,
                allowed,
                writes.ok().flatten().into_iter().collect(),
                now,
                |entry, item, catalog, floor| {
                    if let Some(fluid) = floor.and_then(|at| rain.get(&(at, item.id()))) {
                        *item = fluid.write_item(item)
                            .ok_or_else(|| Reject::Storage("cannot save collected rain".into()))?;
                    }
                    if let Some(chef) = chef.filter(|_| {
                        catalog.info(item.registry_id()).is_some_and(|info| info.script.kind == "food")
                    }) {
                        if let Some(mut food) = item.food().filter(|food| food.chef.as_ref() != Some(chef)) {
                            food.chef = Some(chef.clone());
                            *item = item.with_food(&food)
                                .ok_or_else(|| Reject::Storage("cannot save the food chef".into()))?;
                        }
                    }
                    if ordinary_drop && matches!(entry.source, ContainerId::PlayerInventory { .. })
                        && matches!(entry.destination, ContainerId::Floor { .. })
                    {
                        item.reset_drop_rotation(drop_rng.below(360) as f32)
                            .ok_or(Reject::Unsupported("floor drop rotation"))?;
                    }
                    garment_move_update(entry, item, catalog, floor)
                },
            );
            let mut left_main = Vec::new();
            for notice in finished.notices {
                let target = match notice.audience {
                    Audience::Player(id) => Target::Player(id),
                    Audience::Near { .. } => Target::Near,
                };
                match notice.change {
                    Change::Add { container, items } => {
                        self.update_storage_overlay(&container, items.len() as isize);
                        for item in &items {
                            self.set_combustion_vessel_grounded(item.id(), false);
                        }
                        self.push(
                            target,
                            PacketType::AddInventoryItemToContainer,
                            inventory::encode_add_items(&container, &items),
                        );
                    }
                    Change::Remove { container, ids } => {
                        self.update_storage_overlay(&container, -(ids.len() as isize));
                        if container == (ContainerId::PlayerInventory { player: owner }) {
                            left_main.extend_from_slice(&ids);
                        }
                        self.push(
                            target,
                            PacketType::RemoveInventoryItemFromContainer,
                            inventory::encode_remove_items(&container, &ids),
                        );
                    }
                    Change::GroundAdd {
                        x,
                        y,
                        z,
                        index,
                        offset,
                        item,
                    } => {
                        if !self.place_dropped_animal((x, y, z), &item) {
                            self.start_ground_rain((x, y, z), &item);
                            self.set_combustion_vessel_grounded(item.id(), true);
                            self.push(
                                target,
                                PacketType::AddItemToMap,
                                ground_add_packet(self.inventory.world_hours(), x, y, z, index, offset, item),
                            );
                        }
                    }
                    Change::GroundRemove { x, y, z, index } => self.push(
                        target,
                        PacketType::RemoveItemFromSquare,
                        inventory::encode_remove_item_from_square(x, y, z as i8, index),
                    ),
                }
            }
            if finished.reply.state == TransactionState::Done {
                if let Some(hands) = hands {
                    self.set_hotbar_aware_hands(owner, hands);
                    self.send_equip(owner, Target::Near);
                }
                if !left_main.is_empty() {
                    self.transferred_attachment_links(owner, &left_main);
                }
                self.sync_carry_change(owner);
            }
            self.push(
                Target::Player(owner),
                PacketType::ItemTransaction,
                finished.reply.encode(),
            );
        }
    }
}

/// The `AddItemToMap` body for an item put on square `(x, y, z)` at `index`: a
/// world object, so in the square's world list and not in its special list.
pub fn ground_add_packet(
    drop_time: f64,
    x: i32,
    y: i32,
    z: i32,
    index: i32,
    offset: (f32, f32, f32),
    item: nec_proto::item::ItemRecord,
) -> Vec<u8> {
    nec_proto::world_item::AddItemToMap {
        object: nec_proto::world_item::WorldItemObject {
            drop_time,
            ..nec_proto::world_item::WorldItemObject::dropped(item, offset)
        },
        x,
        y,
        z,
        object_index: index,
        is_special_object: false,
        is_world_object: true,
    }
    .encode()
}

fn reject(id: i8) -> ItemTransaction {
    ItemTransaction {
        id,
        state: TransactionState::Reject,
        player: -1,
        entries: Vec::new(),
        extra: None,
        direction: None,
        duration: None,
        offset: None,
    }
}

/// Whether `container` belongs to no player but `online_id`.
fn container_is_visible_to(container: &ContainerId, online_id: i16) -> bool {
    match container {
        ContainerId::PlayerInventory { player }
        | ContainerId::InventoryContainer { player, .. } => *player == online_id,
        _ => true,
    }
}

/// Every player-owned container in the transaction is the sender's.
fn names_only(online_id: i16, packet: &ItemTransaction) -> bool {
    packet.player == online_id
        && packet.entries.iter().all(|entry| {
            container_is_visible_to(&entry.source, online_id)
                && container_is_visible_to(&entry.destination, online_id)
        })
}

#[cfg(test)]
mod tests {
    mod components;
    mod entity_profile;
    use super::*;
    use nec_game::loot::LootTables;
    use nec_persist::MemoryStore;
    use nec_proto::inventory::TransactionEntry;

    fn peer() -> SocketAddr {
        "127.0.0.1:1".parse().unwrap()
    }

    /// A game on a hand-made map: one crate that always holds nothing (no loot).
    pub(super) fn game() -> Game {
        let inventory = Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        );
        let mut game = Game::new(inventory);
        game.prepare_character(1, "bob", 0, &[], &[], &[]).unwrap();
        game
    }

    #[test]
    fn new_character_weight_sets_calorie_cost_and_saved_weight_survives_reconnect() {
        let mut game = game();
        let descriptor = nec_proto::default_survivor_desc("weighted", "");
        for (index, (trait_name, weight)) in [
            ("emaciated", 50.0),
            ("very underweight", 60.0),
            ("underweight", 70.0),
            ("overweight", 95.0),
            ("obese", 105.0),
        ]
        .into_iter()
        .enumerate()
        {
            let id = index as i16 + 2;
            let user = format!("weighted-{id}");
            game.prepare_character(id, &user, 0, &[], &descriptor, &[format!("base:{trait_name}")])
                .unwrap();
            game.player_ready(id, (10.5, 10.5, 0.0));
            let condition = &mut game.bodies.get_mut(&id).unwrap().condition;
            assert_eq!(condition.nutrition[4], weight);
            if trait_name == "very underweight" {
                assert_eq!(nec_proto::health::perk_level(condition.fitness_xp, true), 3);
            }
            nec_game::condition::spend_nutrition(
                condition,
                100.0,
                nec_game::condition::Activity::Walk,
                1.0,
            );
            assert!((condition.nutrition[0] - (800.0 - 7.8 * weight / 80.0)).abs() < 0.0001);
            condition.nutrition[4] = weight - 1.25;
            game.session_gone(id);
            let resumed = game.resume_profile(id, &user, 0).unwrap();
            assert_eq!(resumed.condition.nutrition[4], weight - 1.25);
        }
        assert_eq!(game.bodies[&1].condition.nutrition[4], 80.0);
    }

    #[test]
    fn nutrition_weight_progression_updates_the_owner_and_uses_saved_weight_on_resume() {
        let mut game = game();
        game.sandbox.nutrition = true;
        game.player_ready(1, (10.5, 10.5, 0.0));
        game.bodies.get_mut(&1).unwrap().condition.nutrition[0] = 3000.0;
        let now = game.now_ms();
        game.last_condition_ms = now;
        for step in 1..=20 {
            game.advance_condition(now + step * 100);
        }
        let condition = &game.bodies[&1].condition;
        assert!(condition.nutrition[4] > 80.0001);
        let weight = condition.nutrition[4];
        let expected = condition.player_stats(1);
        game.send_condition(1);
        assert!(game.outbox.iter().any(|out| {
            out.kind == PacketType::PlayerStats
                && out.target == Target::Player(1)
                && out.payload == expected
        }));
        game.session_gone(1);
        assert!(!game.weight_progress.contains_key(&1));
        let resumed = game.resume_profile(1, "bob", 0).unwrap();
        assert_eq!(resumed.condition.nutrition[4], weight);
    }

    fn crate_container() -> ContainerId {
        ContainerId::ObjectContainer {
            x: 11,
            y: 10,
            z: 0,
            index: 1,
            container_index: 0,
        }
    }

    #[test]
    fn a_pickup_speaks_accept_then_the_item_changes_then_done() {
        let mut game = game();
        let item = nec_proto::item::ItemRecord::plain(7, 4_000_000);
        game.inventory
            .insert_item(&crate_container(), item)
            .unwrap();
        let request = ItemTransaction {
            id: 12,
            state: TransactionState::Request,
            player: 1,
            entries: vec![TransactionEntry {
                item_id: 4_000_000,
                source: crate_container(),
                destination: ContainerId::PlayerInventory { player: 1 },
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        game.on_item_transaction(peer(), 1, &request.encode());
        let accept = ItemTransaction::decode(&game.outbox[0].payload).unwrap();
        assert_eq!(accept.state, TransactionState::Accept);
        assert!(accept.duration.unwrap() > 0);
        // Nothing else yet: the move happens when the duration is up.
        game.tick();
        assert_eq!(game.outbox.len(), 1);
        game.skew_ms = 60_000;
        game.tick();
        let kinds: Vec<_> = game
            .outbox
            .iter()
            .map(|out| (out.kind, out.target))
            .collect();
        assert_eq!(
            kinds,
            [
                (PacketType::ItemTransaction, Target::Peer(peer())),
                (PacketType::RemoveInventoryItemFromContainer, Target::Near),
                (PacketType::AddInventoryItemToContainer, Target::Player(1)),
                (PacketType::ItemTransaction, Target::Player(1)),
            ]
        );
        let done = ItemTransaction::decode(&game.outbox[3].payload).unwrap();
        assert_eq!((done.id, done.state), (12, TransactionState::Done));
    }

    pub(super) fn door_packet(open: bool) -> Vec<u8> {
        let door = inventory::DoorSync {
            open,
            locked: false,
            locked_by_key: false,
            was_trying_toggle_locked: false,
            was_trying_toggle_barricaded: false,
            health: 500,
            last_player: 1,
            has_parts: false,
        };
        // Square (19, 10, 0): the fixture door is its object 1.
        inventory::SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_DOOR,
            x: 19,
            y: 10,
            z: 0,
            index: 1,
            exist: 1,
            state: 0,
            body: door.encode(),
        }
        .encode()
    }

    fn chunk_request() -> Vec<u8> {
        // Chunk (2, 1) holds square (19, 10).
        inventory::encode_chunk_object_state_request(&[(2, 1)])
    }

    #[test]
    fn first_door_state_precedes_key_resolution_and_preserves_sheet_and_health() {
        let mut game = game();
        let at = (19, 10, 0);
        let write = object_state::door_with_sheet(at, 1, (false, true, false, 375), Some(88), 5);
        game.inventory.store_mut().commit(&[write]).unwrap();
        let first = game.projected_chunk_state_response(2, 1).unwrap();
        assert_eq!(&first[14..17], &[0, 1, 0]);
        assert_eq!(&first[17..21], &375i32.to_be_bytes());
        let next = game.projected_chunk_state_response(2, 1).unwrap();
        assert_eq!(&next[14..17], &[0, 1, 1]);
        assert_eq!(object_state::door_health_of(game.inventory.store(), at, 1), Some(88));
        assert_eq!(object_state::door_sheet(game.inventory.store(), at, 1), 5);
        assert_eq!(game.projected_chunk_state_response(2, 1).unwrap(), next);
        for state in [(false, true, false, -1), (false, false, false, 375)] {
            object_state::set_door_status(game.inventory.store_mut(), at, 1, state, None).unwrap();
            game.projected_chunk_state_response(2, 1).unwrap();
            assert_eq!(object_state::door_of(game.inventory.store(), at, 1), Some(state));
        }
    }

    #[test]
    fn a_door_opened_by_a_packet_is_in_the_next_chunk_object_state_response() {
        let mut game = game();
        game.on_chunk_object_state_request(peer(), &chunk_request());
        assert!(game.outbox.is_empty(), "no state yet: nothing is sent");
        game.on_sync_iso_object(peer(), None, &door_packet(true));
        // The other clients are told, unchanged.
        assert_eq!(game.outbox[0].kind, PacketType::SyncIsoObject);
        assert_eq!(game.outbox[0].target, Target::Others(peer()));
        assert_eq!(game.outbox[0].payload, door_packet(true));
        game.outbox.clear();
        game.on_chunk_object_state_request(peer(), &chunk_request());
        let response = &game.outbox[0].payload;
        // wx, wy, then xyz = 3 + 2 * 8, object index 1, hash of "Door", 7 state bytes.
        assert_eq!(&response[..4], [0, 2, 0, 1]);
        assert_eq!(i16::from_be_bytes([response[4], response[5]]), 3 + 2 * 8);
        assert_eq!(i16::from_be_bytes([response[6], response[7]]), 1);
        assert_eq!(
            i32::from_be_bytes(response[8..12].try_into().unwrap()),
            inventory::java_string_hash("Door")
        );
        assert_eq!(&response[14..17], [1, 0, 0], "open, unlocked, not by key");
        // Closing it replaces the record.
        game.outbox.clear();
        game.on_sync_iso_object(peer(), None, &door_packet(false));
        game.outbox.clear();
        game.on_chunk_object_state_request(peer(), &chunk_request());
        assert_eq!(&game.outbox[0].payload[14..17], [0, 0, 0]);
    }

    #[test]
    fn a_door_opened_by_a_packet_survives_a_restart() {
        let path = std::env::temp_dir().join(format!("nec-sync-{}.db", std::process::id()));
        let cleanup = || {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
            }
        };
        cleanup();
        let make = || {
            let store = nec_persist::SqliteStore::open(&path).unwrap();
            let inventory = Inventory::new(
                Box::new(nec_game::fixtures::FakeMap),
                Box::new(store),
                nec_game::fixtures::catalog(),
                LootTables::default(),
                1,
            );
            Game::new(inventory)
        };
        {
            let mut game = make();
            game.on_sync_iso_object(peer(), None, &door_packet(true));
        }
        let mut game = make();
        game.on_chunk_object_state_request(peer(), &chunk_request());
        assert_eq!(
            game.outbox.len(),
            1,
            "the reopened world still has the open door"
        );
        assert_eq!(&game.outbox[0].payload[14..17], [1, 0, 0]);
        drop(game);
        cleanup();
    }

    #[test]
    fn sync_packets_for_anything_but_a_door_are_ignored_and_never_recorded() {
        let mut game = game();
        // A crate (not a door) and a door with a body that is not a door body.
        let crate_packet = inventory::SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_OBJECT,
            x: 11,
            y: 10,
            z: 0,
            index: 1,
            exist: 1,
            state: 0,
            body: vec![0; 12],
        }
        .encode();
        game.on_sync_iso_object(peer(), None, &crate_packet);
        let mut wrong_class = door_packet(true);
        wrong_class[15] = nec_proto::map_object::CLASS_WINDOW;
        game.on_sync_iso_object(peer(), None, &wrong_class);
        let mut absent = door_packet(true);
        absent[13] = 0;
        game.on_sync_iso_object(peer(), None, &absent);
        let mut bad = door_packet(true);
        let last = bad.len() - 1;
        bad[last - 11] = 9; // a flag that is not 0 or 1
        game.on_sync_iso_object(peer(), None, &bad);
        game.on_sync_iso_object(peer(), None, &[1, 2, 3]);
        assert!(game.outbox.is_empty(), "nothing relayed");
        game.on_chunk_object_state_request(peer(), &chunk_request());
        assert!(game.outbox.is_empty(), "nothing recorded");
    }

    // ---- timed actions (6f, "Opening and closing") --------------------------

    /// A `NetTimedAction` request from player 1 for `kind` on object `index` of square
    /// (19, 10, 0): the fixture square holds [floor, door, window].
    fn action(id: i8, kind: &str, index: i16) -> Vec<u8> {
        // type, name, then {character = player 1, object = NetObject at the square}.
        let mut out = vec![id as u8, 1, 0, 1];
        out.extend_from_slice(&(kind.len() as i16).to_be_bytes());
        out.extend_from_slice(kind.as_bytes());
        out.extend_from_slice(&[0, 0]); // name
        out.extend_from_slice(&2i32.to_be_bytes());
        out.extend_from_slice(&[1, 0, 9]);
        out.extend_from_slice(b"character");
        out.extend_from_slice(&[8, 0, 1, 0]); // an IsoPlayer: id 1, index 0
        out.extend_from_slice(&[1, 0, 6]);
        out.extend_from_slice(b"object");
        out.extend_from_slice(&[7, 1]);
        out.extend_from_slice(&index.to_be_bytes());
        out.extend_from_slice(&19i32.to_be_bytes());
        out.extend_from_slice(&10i32.to_be_bytes());
        out.push(0);
        out
    }

    fn only(game: &mut Game) -> Vec<Outgoing> {
        std::mem::take(&mut game.outbox)
    }

    #[test]
    fn a_window_action_is_accepted_with_a_duration_then_done_and_the_server_changes_nothing() {
        let mut game = game();
        game.on_net_timed_action(peer(), 1, &action(5, "ISOpenCloseWindow", 2));
        let sent = only(&mut game);
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].kind, sent[0].target),
            (PacketType::NetTimedAction, Target::Peer(peer()))
        );
        let accept = NetTimedAction::decode(&sent[0].payload).unwrap();
        assert_eq!(
            (accept.id, accept.state, accept.duration),
            // `ISOpenCloseWindow:getDuration()` is 1, times 20 ms.
            (5, TransactionState::Accept, Some(20))
        );
        game.skew_ms = 10_000;
        game.tick();
        let sent = only(&mut game);
        assert_eq!(
            sent.len(),
            1,
            "Done only: the client toggles a window itself"
        );
        assert_eq!(sent[0].target, Target::Player(1));
        let done = NetTimedAction::decode(&sent[0].payload).unwrap();
        assert_eq!((done.id, done.state), (5, TransactionState::Done));
        // The window was not touched: nothing is stored until the client reports.
        assert_eq!(
            object_state::window_sync_of(game.inventory.store(), (19, 10, 0), 2),
            None
        );
    }

    fn window_packet(open: bool) -> Vec<u8> {
        inventory::SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_WINDOW,
            x: 19,
            y: 10,
            z: 0,
            index: 2,
            exist: 1,
            state: 0,
            body: WindowSync {
                open,
                destroyed: false,
                locked: false,
                perma_locked: false,
                glass_removed: false,
                health: 50,
            }
            .encode(),
        }
        .encode()
    }

    #[test]
    fn the_clients_window_sync_is_recorded_whole_relayed_and_answered_as_locked_only() {
        let mut game = game();
        game.on_sync_iso_object(peer(), None, &window_packet(true));
        let sent = only(&mut game);
        assert_eq!(sent.len(), 1, "relayed, not ignored as `not a door`");
        assert_eq!(sent[0].target, Target::Others(peer()));
        assert_eq!(sent[0].payload, window_packet(true), "unchanged");
        // Recorded with all six fields: the open flag is what the chunk is built from.
        let stored = object_state::window_sync_of(game.inventory.store(), (19, 10, 0), 2).unwrap();
        assert!(stored.open && !stored.locked);
        // The state response carries `IsoWindow.saveState`: one byte, `locked`.
        game.on_chunk_object_state_request(peer(), &chunk_request());
        let response = &game.outbox[0].payload;
        assert_eq!(
            i32::from_be_bytes(response[8..12].try_into().unwrap()),
            inventory::java_string_hash("Window")
        );
        assert_eq!(&response[12..15], [0, 1, 0], "dataLen 1, locked = 0");
        // Closing it replaces the record.
        game.outbox.clear();
        game.on_sync_iso_object(peer(), None, &window_packet(false));
        let stored = object_state::window_sync_of(game.inventory.store(), (19, 10, 0), 2).unwrap();
        assert!(!stored.open);
    }

    #[test]
    fn window_timed_actions_commit_smash_then_glass_removal_at_completion() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.prepare_character(1, "window-tester", 0, &[], &[], &[]).unwrap();
        let at = (10634, 10264, 0);
        let index = game.site(at).unwrap().sprites.iter().position(|&sprite| {
            matches!(data.world.tiles().class_of(sprite), Some(ObjectClass::Window(_)))
        }).unwrap() as i16;
        let request = |id, kind| {
            let mut packet = action(id, kind, index);
            let coords = packet.len() - 9;
            packet[coords..coords + 4].copy_from_slice(&at.0.to_be_bytes());
            packet[coords + 4..coords + 8].copy_from_slice(&at.1.to_be_bytes());
            packet
        };
        let standing = (10634.5, 10264.5, 0.0);
        game.positions.insert(1, standing);
        game.on_net_timed_action(peer(), 1, &request(7, "ISRemoveBrokenGlass"));
        assert_eq!(NetTimedAction::decode(&game.outbox[0].payload).unwrap().state,
            nec_proto::inventory::TransactionState::Reject);
        game.outbox.clear();
        game.on_net_timed_action(peer(), 1, &request(8, "ISSmashWindow"));
        assert!(object_state::window_sync_of(game.inventory.store(), at, index).is_none());
        game.skew_ms += 1_000;
        game.tick();
        assert!(object_state::window_sync_of(game.inventory.store(), at, index).unwrap().destroyed);
        let body = &game.bodies[&1].condition.body;
        let injured: Vec<_> = body.parts.iter().enumerate()
            .filter(|(_, part)| part.health < 100.0)
            .collect();
        assert_eq!(injured.len(), 1);
        let (part, wound) = injured[0];
        assert!(part < 4);
        assert_eq!(wound.health, 90.0);
        assert!(wound.bleeding_time > 0.0);
        assert!(wound.scratched || wound.deep_wounded && wound.glass);
        let debris = (at.0, at.1 - 1, at.2);
        assert!(game.object_rows(debris).iter().any(|row| row.name == "IsoBrokenGlass"));
        game.on_net_timed_action(peer(), 1, &request(9, "ISRemoveBrokenGlass"));
        game.positions.insert(1, (10644.5, 10264.5, 0.0));
        game.skew_ms += 3_000;
        game.tick();
        assert!(!object_state::window_sync_of(game.inventory.store(), at, index).unwrap().glass_removed);
        game.positions.insert(1, standing);
        game.on_net_timed_action(peer(), 1, &request(10, "ISRemoveBrokenGlass"));
        game.skew_ms += 3_000;
        game.tick();
        assert!(object_state::window_sync_of(game.inventory.store(), at, index).unwrap().glass_removed);

        let glass_index = game.site(debris).unwrap().sprites.len() as i16;
        game.bodies.get_mut(&1).unwrap().condition.body.parts[0..4]
            .fill(nec_proto::health::BodyPart::default());
        game.bite_rng = (0..1000).find_map(|seed| {
            let mut rng = nec_game::loot::Rng::new(seed);
            if rng.below(3) != 0 || rng.below(2) != 0 {
                return None;
            }
            nec_game::condition::random_unit(&mut rng);
            (rng.below(5) == 0).then(|| nec_game::loot::Rng::new(seed))
        }).unwrap();
        let mut pickup = action(11, "ISPickupBrokenGlass", glass_index);
        let coords = pickup.len() - 9;
        pickup[coords..coords + 4].copy_from_slice(&debris.0.to_be_bytes());
        pickup[coords + 4..coords + 8].copy_from_slice(&debris.1.to_be_bytes());
        game.on_net_timed_action(peer(), 1, &pickup);
        game.skew_ms += 3_000;
        game.tick();
        assert!(game.object_rows(debris).iter().all(|row| row.name != "IsoBrokenGlass"));
        let registry = game.inventory.catalog().lookup("Base.BrokenGlass").unwrap();
        let items = game.inventory.player_inventory(1).unwrap().items;
        assert!(items.iter().any(|item| item.registry_id() == registry));
        let hand = &game.bodies[&1].condition.body.parts[0];
        assert!(hand.scratched && hand.glass);
        assert!((7.0..15.0).contains(&hand.scratch_time));
        assert_eq!(hand.health, 100.0);
    }

    #[test]
    fn native_window_actions_check_reach_and_persist_smash_before_glass_removal() {
        let mut game = game();
        let at = (19, 10, 0);
        let smash = [1, 0, 2, 0, 0, 0, 19, 0, 0, 0, 10, 0, 0];
        let mut remove_glass = smash;
        remove_glass[12] = 1;
        let mut door = smash;
        door[2] = 1;
        game.positions.insert(1, (26.5, 10.5, 0.0));
        game.on_smash_window(1, &smash);
        game.positions.insert(1, (19.5, 10.5, 0.0));
        game.on_smash_window(1, &door);
        game.on_smash_window(1, &remove_glass);
        assert!(game.outbox.is_empty());
        assert!(object_state::window_sync_of(game.inventory.store(), at, 2).is_none());

        game.on_smash_window(1, &smash);
        assert_eq!(game.outbox[0].kind, PacketType::SmashWindow);
        assert_eq!(game.outbox[0].payload, smash);
        let state = object_state::window_sync_of(game.inventory.store(), at, 2).unwrap();
        assert!(state.destroyed && !state.glass_removed);
        assert_eq!(state.health, 0);
        game.outbox.clear();
        game.on_smash_window(1, &smash);
        assert!(game.outbox.is_empty());
        game.on_smash_window(1, &remove_glass);
        assert_eq!(game.outbox[0].payload, remove_glass);
        assert!(object_state::window_sync_of(game.inventory.store(), at, 2).unwrap().glass_removed);
    }

    #[test]
    fn a_window_body_that_is_not_a_window_body_is_not_recorded() {
        let mut game = game();
        let mut bad = window_packet(true);
        let at = bad.len() - 9; // the open flag
        bad[at] = 7;
        game.on_sync_iso_object(peer(), None, &bad);
        let short = &window_packet(true)[..window_packet(true).len() - 1];
        game.on_sync_iso_object(peer(), None, short);
        assert!(game.outbox.is_empty());
        assert_eq!(
            object_state::window_sync_of(game.inventory.store(), (19, 10, 0), 2),
            None
        );
    }

    #[test]
    fn a_door_action_is_performed_by_the_server_and_told_to_everyone_before_done() {
        let mut game = game();
        game.on_net_timed_action(peer(), 1, &action(3, "ISOpenCloseDoor", 1));
        assert_eq!(only(&mut game).len(), 1, "Accept");
        game.skew_ms = 10_000;
        game.tick();
        let sent = only(&mut game);
        let kinds: Vec<(PacketType, Target)> = sent.iter().map(|o| (o.kind, o.target)).collect();
        assert_eq!(
            kinds,
            [
                (PacketType::SyncIsoObject, Target::Near),
                (PacketType::NetTimedAction, Target::Player(1)),
            ],
            "the new door state first, then Done"
        );
        let sync = inventory::SyncIsoObject::decode(&sent[0].payload).unwrap();
        assert_eq!((sync.x, sync.y, sync.z, sync.index), (19, 10, 0, 1));
        let door = inventory::DoorSync::parse(&sync.body).unwrap();
        assert!(door.open && !door.locked);
        assert_eq!(door.last_player, 1);
        assert_eq!(
            object_state::door_of(game.inventory.store(), (19, 10, 0), 1),
            Some((true, false, false, -1))
        );
        // The same action again closes it.
        game.on_net_timed_action(peer(), 1, &action(4, "ISOpenCloseDoor", 1));
        game.outbox.clear();
        game.skew_ms = 20_000;
        game.tick();
        let sync = inventory::SyncIsoObject::decode(&game.outbox[0].payload).unwrap();
        assert!(!inventory::DoorSync::parse(&sync.body).unwrap().open);
    }

    #[test]
    fn adjacent_locked_door_attempt_relays_feedback_without_opening_before_done() {
        let mut game = game();
        game.positions.insert(1, (19.5, 10.5, 0.0));
        let at = (19, 10, 0);
        let write = object_state::door_with_sheet(at, 1, (false, true, false, 375), Some(88), 5);
        game.inventory.store_mut().commit(&[write]).unwrap();
        game.on_net_timed_action(peer(), 1, &action(3, "ISOpenCloseDoor", 1));
        let reply = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
        assert_eq!(reply.state, TransactionState::Accept);
        game.tick();
        let sent = only(&mut game);
        let sync = inventory::SyncIsoObject::decode(&sent[0].payload).unwrap();
        let door = inventory::DoorSync::parse(&sync.body).unwrap();
        assert!(!door.open && door.locked && door.locked_by_key);
        assert!(door.was_trying_toggle_locked && !door.was_trying_toggle_barricaded);
        assert_eq!((door.last_player, door.health), (1, 88));
        assert_eq!(object_state::door_sheet(game.inventory.store(), at, 1), 5);
        assert_eq!(object_state::door_of(game.inventory.store(), at, 1), Some((false, true, true, 375)));
        assert_eq!(NetTimedAction::decode(&sent[1].payload).unwrap().state, TransactionState::Done);
    }

    #[test]
    fn a_locked_closed_door_without_an_actor_position_refuses_to_open() {
        let mut game = game();
        object_state::set_door(game.inventory.store_mut(), (19, 10, 0), 1, false, true).unwrap();
        game.on_net_timed_action(peer(), 1, &action(3, "ISOpenCloseDoor", 1));
        let sent = only(&mut game);
        let reply = NetTimedAction::decode(&sent[0].payload).unwrap();
        assert_eq!((reply.id, reply.state), (3, TransactionState::Reject));
        game.skew_ms = 10_000;
        game.tick();
        assert!(game.outbox.is_empty(), "nothing was scheduled");
        assert_eq!(
            object_state::door_of(game.inventory.store(), (19, 10, 0), 1),
            Some((false, true, false, -1)),
            "still closed and locked"
        );
    }

    #[test]
    fn authored_door_checks_live_role_and_reach_when_opening() {
        let mut game = game();
        let login = nec_proto::Login {
            username: "bob".into(),
            password: services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        let at = ObjectRef { x: 19, y: 10, z: 0, index: 1 };
        let square = (19, 10, 0);
        let lock = (false, true, true, 502);
        object_state::set_door_status(game.inventory.store_mut(), square, 1, lock, None).unwrap();
        game.positions.insert(1, (19.5, 10.5, 0.0));
        assert!(game.toggle_door(1, 1, at).is_err());
        game.console_command("setrole bob observer");
        assert!(game.has_capability(1, "CanOpenLockedDoors"));
        game.positions.insert(1, (25.5, 10.5, 0.0));
        assert!(game.toggle_door(1, 2, at).is_err());
        game.positions.insert(1, (19.5, 10.5, 0.0));
        game.toggle_door(1, 3, at).unwrap();
        assert_eq!(object_state::door_of(game.inventory.store(), square, 1), Some((true, false, false, 502)));
        game.console_command("setrole bob user");
        assert!(!game.has_capability(1, "CanOpenLockedDoors"));
        object_state::set_door_status(game.inventory.store_mut(), square, 1, lock, None).unwrap();
        assert!(game.toggle_door(1, 4, at).is_err());
    }

    #[test]
    fn a_door_is_accepted_with_duration_zero_and_finished_on_the_next_tick() {
        let mut game = game();
        game.on_net_timed_action(peer(), 1, &action(2, "ISOpenCloseDoor", 1));
        let accept = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
        assert_eq!(accept.duration, Some(0), "getDuration() is 0");
        // No waiting at all: the very next tick toggles the door and says Done.
        game.tick();
        let kinds: Vec<PacketType> = only(&mut game).iter().map(|o| o.kind).collect();
        assert_eq!(
            kinds,
            [PacketType::SyncIsoObject, PacketType::NetTimedAction]
        );
    }

    #[test]
    fn a_door_whose_state_cannot_be_saved_is_rejected_at_completion() {
        let world = nec_game::fixtures::World::new();
        world.fail_next_store_commit();
        let mut game = Game::new(world.inventory);
        game.on_net_timed_action(peer(), 1, &action(2, "ISOpenCloseDoor", 1));
        let accept = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
        assert_eq!(accept.state, TransactionState::Accept);

        game.tick();
        let sent = only(&mut game);
        assert_eq!(sent.len(), 1, "no door update was sent");
        assert_eq!(sent[0].kind, PacketType::NetTimedAction);
        let reply = NetTimedAction::decode(&sent[0].payload).unwrap();
        assert_eq!((reply.id, reply.state), (2, TransactionState::Reject));
        assert_eq!(
            object_state::door_of(game.inventory.store(), (19, 10, 0), 1),
            None
        );
    }

    #[test]
    fn invalid_action_classes_cannot_displace_a_pending_door() {
        let mut game = game();
        game.on_net_timed_action(peer(), 1, &action(1, "ISOpenCloseDoor", 1));
        let accept = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
        assert_eq!(accept.state, TransactionState::Accept);
        let mut malformed = action(2, "ISSitOnGround", 0);
        let count = malformed.windows(9).position(|w| w == b"character").unwrap() - 7;
        malformed[count..count + 4].copy_from_slice(&127i32.to_be_bytes());
        game.on_net_timed_action(peer(), 1, &malformed);
        assert!(game.outbox.is_empty());
        assert_eq!(game.timed[0].id, 1);
        for kind in ["ISCraftSomething", "ISBaseObject", "ISPathFindAction", "ISOpenCloseDoor.new", ""] {
            game.on_net_timed_action(peer(), 1, &action(2, kind, 1));
            let reply = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
            assert_eq!((reply.id, reply.state), (2, TransactionState::Reject), "{kind:?}");
            assert_eq!(game.timed.len(), 1);
            assert_eq!(game.timed[0].id, 1);
        }
        game.tick();
        assert_eq!(object_state::door_of(game.inventory.store(), (19, 10, 0), 1).map(|d| d.0), Some(true));
    }

    #[test]
    fn getting_up_waits_for_the_client_and_can_be_replaced() {
        let mut game = game();
        game.on_net_timed_action(peer(), 1, &action(4, "ISWaitWhileGettingUp", 1));
        let reply = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
        assert_eq!((reply.state, reply.duration), (TransactionState::Accept, Some(-1)));
        game.skew_ms = 5_000;
        game.tick();
        assert!(game.outbox.is_empty());
        game.on_net_timed_action(peer(), 1, &action(5, "ISOpenCloseDoor", 1));
        assert_eq!(game.timed.len(), 1);
        assert_eq!(game.timed[0].id, 5);
    }

    #[test]
    fn sitting_uses_the_stock_animation_deadline_and_trims_the_class() {
        let mut game = game();
        game.on_net_timed_action(peer(), 1, &action(4, " ISSitOnGround ", 0));
        let accept = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
        assert_eq!((accept.state, accept.duration), (TransactionState::Accept, Some(-1)));
        game.skew_ms = 1_790_000;
        game.tick();
        assert!(game.outbox.is_empty());
        game.skew_ms = 1_801_000;
        game.tick();
        let done = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
        assert_eq!((done.id, done.state), (4, TransactionState::Done));
    }

    #[test]
    fn an_action_that_names_the_wrong_object_or_another_player_is_rejected() {
        let mut game = game();
        // A door action on the window, a window action on the door, and on a crate.
        for (kind, index) in [
            ("ISOpenCloseDoor", 2),
            ("ISOpenCloseWindow", 1),
            ("ISOpenCloseDoor", 0),
        ] {
            game.on_net_timed_action(peer(), 1, &action(9, kind, index));
            let sent = only(&mut game);
            let reply = NetTimedAction::decode(&sent[0].payload).unwrap();
            assert_eq!(reply.state, TransactionState::Reject, "{kind} {index}");
        }
        game.on_net_timed_action(peer(), 2, &action(9, "ISOpenCloseWindow", 2));
        let reply = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
        assert_eq!(reply.state, TransactionState::Reject);
        game.skew_ms = 10_000;
        game.tick();
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn accepted_action_stops_the_previous_id_for_only_that_player() {
        let mut game = game();
        game.prepare_character(2, "alice", 0, &[], &[], &[]).unwrap();
        game.positions.insert(2, (19.5, 10.5, 0.));
        let mut other = action(6, "ISOpenCloseWindow", 2);
        other[3] = 2;
        let character = other.windows(9).position(|w| w == b"character").unwrap() + 9;
        other[character + 2] = 2;
        game.on_net_timed_action(peer(), 2, &other);
        game.on_net_timed_action(peer(), 1, &action(6, "ISOpenCloseDoor", 1));
        assert_eq!(game.timed.len(), 2);
        // A request naming a different player cannot replace either action.
        game.on_net_timed_action(peer(), 1, &other);
        assert_eq!(game.timed.len(), 2);
        game.on_net_timed_action(peer(), 1, &action(7, "ISOpenCloseWindow", 2));
        game.outbox.clear();
        game.skew_ms = 10_000;
        game.tick();
        assert_eq!(object_state::door_of(game.inventory.store(), (19, 10, 0), 1), None);
        let mut done: Vec<_> = of_kind(&game.outbox, PacketType::NetTimedAction)
            .iter()
            .map(|m| {
                let action = NetTimedAction::decode(&m.payload).unwrap();
                assert_eq!(action.state, TransactionState::Done);
                (action.player, action.id)
            })
            .collect();
        done.sort_unstable();
        assert_eq!(done, [(1, 7), (2, 6)]);
    }

    #[test]
    fn a_cancelled_or_abandoned_action_never_finishes() {
        let mut game = game();
        game.on_net_timed_action(peer(), 1, &action(6, "ISOpenCloseDoor", 1));
        game.outbox.clear();
        // The client cancels (Reject, id 6).
        game.on_net_timed_action(peer(), 1, &[6, 0, 0, 1]);
        game.skew_ms = 10_000;
        game.tick();
        assert!(game.outbox.is_empty());
        assert_eq!(
            object_state::door_of(game.inventory.store(), (19, 10, 0), 1),
            None
        );
        // A disconnect drops what was pending.
        game.on_net_timed_action(peer(), 1, &action(7, "ISOpenCloseDoor", 1));
        game.outbox.clear();
        game.session_gone(1);
        game.skew_ms = 20_000;
        game.tick();
        assert!(game.outbox.is_empty());
    }

    // ---- zombies (M5 round 1) ------------------------------------------------

    use nec_proto::zombie::{
        IdList, PlayerPosition, ZombiePacket, ZombieSimulation, ZombieSynchronization,
    };

    /// A `PlayerUpdate*` body that says where a player is: `ConnectionPlayer`,
    /// `Prediction.type`, then `x`, `y`, `z`.
    pub(super) fn player_update(id: i16, x: f32, y: f32) -> Vec<u8> {
        let mut out = id.to_be_bytes().to_vec();
        out.push(0);
        for value in [x, y, 0.0] {
            out.extend_from_slice(&value.to_be_bytes());
        }
        out
    }

    /// Two players with known positions, 60 squares apart.
    fn two_players() -> Game {
        let mut game = game();
        game.prepare_character(2, "alice", 0, &[], &[], &[])
            .unwrap();
        game.set_relevant_range(1, 19);
        game.set_relevant_range(2, 19);
        game.on_player_update(1, &player_update(1, 0.0, 0.0));
        game.on_player_update(2, &player_update(2, 60.0, 0.0));
        game
    }

    fn of_kind(outbox: &[Outgoing], kind: PacketType) -> Vec<&Outgoing> {
        outbox.iter().filter(|out| out.kind == kind).collect()
    }

    #[test]
    fn delayed_movement_is_revalidated_against_the_latest_pose_and_player_lifecycle() {
        let mut game = two_players();
        let motion = |x| {
            let mut payload = player_update(0, x, 0.0);
            payload.extend([0; 19]);
            payload
        };
        game.on_player_motion(PacketType::PlayerUpdateUnreliable, 2, &motion(55.0));
        let previous = game.latest_player_motion[&2].clone();
        assert!(game.movement_relay_is_current(1, 2, &previous));

        game.on_player_motion(PacketType::PlayerUpdateUnreliable, 2, &motion(54.0));
        let current = game.latest_player_motion[&2].clone();
        assert!(!game.movement_relay_is_current(1, 2, &previous));
        assert!(game.movement_relay_is_current(1, 2, &current));

        game.on_player_update(1, &player_update(1, 200.0, 0.0));
        assert!(!game.movement_relay_is_current(1, 2, &current));
        game.on_player_update(1, &player_update(1, 0.0, 0.0));
        assert!(game.movement_relay_is_current(1, 2, &current));

        game.teleport_service_player(2, (53.0, 0.0, 0.0));
        assert!(!game.movement_relay_is_current(1, 2, &current));
        game.on_player_motion(PacketType::PlayerUpdateUnreliable, 2, &motion(53.0));
        let current = game.latest_player_motion[&2].clone();
        assert!(game.movement_relay_is_current(1, 2, &current));

        game.kill_player(1, 2, 0.0);
        assert!(!game.movement_relay_is_current(1, 2, &current));
        game.session_gone(2);
        assert!(!game.movement_relay_is_current(1, 2, &current));
    }

    #[test]
    fn remote_profiles_send_the_subjects_xp_on_join_and_rediscovery() {
        let mut game = two_players();
        assert!(game.player_ready(1, (100.0, 100.0, 0.0)));
        assert!(game.player_ready(2, (900.0, 900.0, 0.0)));
        game.bodies.get_mut(&1).unwrap().condition.add_skill_xp("Tailoring", 75.0);
        game.bodies.get_mut(&2).unwrap().condition.add_skill_xp("Cooking", 120.0);
        game.outbox.clear();
        game.introduce_joined_player(2);
        for nearby in [false, true] {
            if nearby {
                game.outbox.clear();
                game.bodies.get_mut(&1).unwrap().condition.add_skill_xp("Tailoring", 300.0);
                assert!(game.ensure_remote_player(2, 1));
                assert!(game.ensure_remote_player(1, 2));
            }
            let profiles = of_kind(&game.outbox, PacketType::ConnectedPlayer);
            assert_eq!(profiles.len(), 2);
            for (viewer, subject) in [(1, 2), (2, 1)] {
                let profile = profiles.iter().find(|p| p.target == Target::Player(viewer)).unwrap();
                let xp = game.bodies[&subject].condition.player_xp(subject);
                assert!(profile.payload.windows(xp.len() - 2).any(|block| block == &xp[2..]),
                    "missing XP for {subject} on viewer {viewer}, nearby={nearby}");
            }
        }
    }

    #[test]
    fn distant_join_exchanges_profiles_before_staff_updates_without_motion() {
        let mut game = two_players();
        assert!(game.player_ready(1, (100.0, 100.0, 0.0)));
        assert!(game.player_ready(2, (900.0, 900.0, 0.0)));
        game.outbox.clear();
        game.introduce_joined_player(2);
        assert!(game.remote_players.is_empty());
        assert!(of_kind(&game.outbox, PacketType::PlayerInjuries).is_empty());
        for kind in [PacketType::ConnectedPlayer, PacketType::PlayerRole] {
            let messages = of_kind(&game.outbox, kind);
            assert_eq!(messages.len(), 2);
            for (to, from) in [(1, 2_i16), (2, 1)] {
                assert!(messages.iter().any(|m| m.target == Target::Player(to)
                    && m.payload.starts_with(&from.to_be_bytes())));
            }
        }
        assert!(of_kind(&game.outbox, PacketType::PlayerUpdateReliable).is_empty());
        assert!(of_kind(&game.outbox, PacketType::PlayerUpdateUnreliable).is_empty());
    }

    #[test]
    fn motion_views_match_existing_directional_boxes_for_dispersed_players() {
        let mut game = two_players();
        game.positions.clear();
        for i in 0..1_000i16 {
            let id = i * 4;
            game.positions.insert(id, (f32::from(i - 500) * 8.0, 0.0, 0.0));
            game.relevant_ranges.insert(id, 8 + (i % 7) as u8);
        }
        let old = game.zombie_connections();
        let from = 2_000;
        let src = old.iter().find(|c| c.id == from).unwrap();
        for x in [-12.0, 0.0, 11.0] {
            let expected: Vec<_> = old.iter().filter(|c| c.id != from).filter_map(|c| {
                let (px, py, _) = game.positions[&c.id];
                let discover = src.relevant_to(px, py, f32::from(src.relevant_range) * 8.0);
                let relay = c.relevant_to(x, 0.0, f32::from(c.relevant_range) * 8.0);
                (discover || relay).then_some((c.id, discover, relay))
            }).collect();
            assert_eq!(game.motion_views(from, x, 0.0), expected);
        }
    }

    #[test]
    fn nearby_players_discover_each_other_and_receive_motion_by_online_id() {
        let mut game = two_players();
        let mut movement = player_update(0, 1.0, 2.0);
        movement.extend([0; 19]); // Remaining prediction, flags, variables and vehicle ID.
        game.on_player_motion(PacketType::PlayerUpdateUnreliable, 2, &movement);

        let profiles = of_kind(&game.outbox, PacketType::ConnectedPlayer);
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].target, Target::Player(2));
        assert_eq!(&profiles[0].payload[..2], &1i16.to_be_bytes());
        assert_eq!(profiles[1].target, Target::Player(1));
        assert_eq!(&profiles[1].payload[..2], &2i16.to_be_bytes());
        let relayed = of_kind(&game.outbox, PacketType::PlayerUpdateReliable);
        assert_eq!(relayed.len(), 1);
        assert_eq!(relayed[0].target, Target::Player(1));
        assert!(relayed[0].ordered_with_profile);
        assert_eq!(&relayed[0].payload[..2], &2i16.to_be_bytes());
        assert_eq!(relayed[0].payload[2..], movement[2..]);

        for (sneaking, outgoing_kind) in [
            (1i16, PacketType::PlayerUpdateReliable),
            (1, PacketType::PlayerUpdateUnreliable),
            (0, PacketType::PlayerUpdateReliable),
        ] {
            game.outbox.clear();
            movement[28..30].copy_from_slice(&sneaking.to_be_bytes()); // isSneaking.
            game.on_player_motion(PacketType::PlayerUpdateUnreliable, 2, &movement);
            let relayed = only(&mut game);
            assert_eq!(relayed.len(), 1);
            let relayed = &relayed[0];
            assert_eq!(relayed.kind, outgoing_kind);
            assert_eq!(relayed.target, Target::Player(1));
            assert!(!relayed.ordered_with_profile);
            assert_eq!(relayed.payload[2..], movement[2..]);
        }

        game.outbox.clear();
        game.on_player_data_request(1, &2i16.to_be_bytes());
        assert_eq!(game.outbox.len(), 3);
        assert_eq!(game.outbox[0].kind, PacketType::ConnectedPlayer);
        assert_eq!(game.outbox[1].kind, PacketType::PlayerRole);
        assert_eq!(game.outbox[2].kind, PacketType::PlayerUpdateReliable);
        assert!(game.outbox[2].ordered_with_profile);
        assert_eq!(game.outbox[2].payload[2..], movement[2..]);
        game.session_gone(2);
        let timeout = of_kind(&game.outbox, PacketType::PlayerTimeout);
        assert_eq!(timeout.len(), 1);
        assert_eq!(timeout[0].target, Target::Player(1));
        assert_eq!(timeout[0].payload, 2i16.to_be_bytes());
    }

    #[test]
    fn surviving_players_relay_motion_while_a_dead_client_remains_for_reanimation() {
        let mut game = two_players();
        game.player_ready(2, (60.0, 0.0, 0.0));
        assert!(game.ensure_remote_player(2, 1));
        assert!(game.ensure_remote_player(1, 2));
        game.kill_player(2, 7, 0.0);
        assert!(game.is_dead(2));
        assert!(!game.positions.contains_key(&2));
        let dead = game
            .zombie_connections()
            .into_iter()
            .find(|connection| connection.id == 2)
            .unwrap();
        assert!(dead.players[0].dead);
        assert!(!game.ensure_remote_player(2, 1));
        assert!(!game.ensure_remote_player(1, 2));

        game.prepare_character(3, "charlie", 0, &[], &[], &[])
            .unwrap();
        game.on_player_update(3, &player_update(3, 0.0, 0.0));
        game.outbox.clear();
        let mut movement = player_update(0, 1.0, 2.0);
        movement.extend([0; 19]);
        game.on_player_motion(PacketType::PlayerUpdateUnreliable, 1, &movement);

        assert!(game
            .outbox
            .iter()
            .all(|out| out.target != Target::Player(2)));
        let relayed = of_kind(&game.outbox, PacketType::PlayerUpdateReliable);
        assert_eq!(relayed.len(), 1);
        assert_eq!(relayed[0].target, Target::Player(3));
        assert_eq!(&relayed[0].payload[..2], &1i16.to_be_bytes());
    }

    #[test]
    fn a_reanimated_zombie_avoids_living_and_recent_dead_player_ids() {
        for disconnected in [false, true] {
            let mut game = two_players();
            game.world_age = 2.0;
            game.sandbox.transmission = 3;
            game.sandbox.reanimate = 1;
            game.player_ready(1, (0.0, 0.0, 0.0));
            game.kill_player(1, 7, 0.0);
            if disconnected {
                game.session_gone(1);
            }
            game.update_reanimations();

            assert!(!game.zombies.contains(1));
            assert!(!game.zombies.contains(2));
            assert!(game.zombies.packet(3).unwrap().reanimated_body.is_some());
        }
    }

    #[test]
    fn teleport_seeds_new_fall_history() {
        let mut game = two_players();
        game.teleport_service_player(1, (10.0, 10.0, 2.0));
        let now = game.now_ms();
        let history = game.fall_history.get_mut(&1).unwrap();
        assert!(history.begin(now, (10.0, 10.0, 1.648), false));
        assert!(history.land(now + 1000, (10.0, 10.0, 0.0), 4.47, false));
    }

    #[test]
    fn captured_vehicle_repair_animation_relays_without_changing_locomotion() {
        let mut game = two_players();
        let mut start = unhex(concat!(
            "46261c004613d4560000000000000100237a6f6d6269652e61692e7374617465732e506c6179657241",
            "6374696f6e73537461746500000000050100097661726961626c657326000000010010506572666f72",
            "6d696e67416374696f6e001056656869636c65576f726b4f6e4d696401000b7369746f6e67726f756e",
            "640500010005737461676525000000000100086f76657272696465050001000c72656c6f61645f7370",
            "6565641c3f8000000000000000000000",
        ));
        let mut stop = unhex(concat!(
            "46261bfd4613d4560000000000000100237a6f6d6269652e61692e7374617465732e506c6179657241",
            "6374696f6e73537461746501000000050100097661726961626c657326000000010010506572666f72",
            "6d696e67416374696f6e000001000b7369746f6e67726f756e64050001000573746167652500000002",
            "0100086f76657272696465050001000c72656c6f61645f73706565641c3f8000000000000000000002",
        ));
        game.positions.insert(1, (10631.0, 9461.0, 0.0));
        game.positions.insert(2, (10629.0, 9466.0, 0.0));
        game.remote_players.insert((2, 1));
        game.player_seating.insert(1, PlayerSeating::Ground);
        game.outbox.clear();
        let mut pump = unhex(concat!(
            "46267e00462616000000000000000100237a6f6d6269652e61692e7374617465732e506c6179657241",
            "6374696f6e73537461746501000000050100057374616765250000000001000b7369746f6e67726f75",
            "6e6405000100086f76657272696465050101000c72656c6f61645f73706565641c3f80000001000976",
            "61726961626c657326000000010010506572666f726d696e67416374696f6e000f54616b6547617346",
            "726f6d50756d700000000000000000",
        ));
        // Move the Gas2Go sample to the repair fixture for the range check.
        pump[..12].copy_from_slice(&start[..12]);
        for packet in [&mut start, &mut pump, &mut stop] {
            packet[12..14].copy_from_slice(&1_i16.to_be_bytes());
            for sub in [0, 1] {
                packet[52] = sub;
                game.on_player_state(2, packet);
                assert!(game.outbox.is_empty());
                game.on_player_state(1, packet);
                assert_eq!(game.outbox.len(), 1);
                let message = game.outbox.pop().unwrap();
                assert_eq!(message.target, Target::Player(2));
                assert_eq!(message.kind, PacketType::State);
                assert_eq!(message.payload, *packet);
                assert!(game.player_seating.contains_key(&1));
            }
        }
        let pos = start.windows(16).position(|w| w == b"PerformingAction").unwrap();
        start[pos] = b'X';
        game.on_player_state(1, &start);
        stop.pop();
        game.on_player_state(1, &stop);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn captured_equip_and_idle_gestures_relay_only_for_the_actor_and_keep_the_root() {
        let mut game = two_players();
        game.remote_players.insert((2, 1));
        game.player_seating.insert(1, PlayerSeating::Ground);
        // 42.23 hammer equip, idle fidget 3 and both matching exit packets.
        let equip = unhex(concat!(
            "4627f20046130e000000000000000100237a6f6d6269652e61692e7374617465732e506c61796572",
            "416374696f6e73537461746501000000050100097661726961626c65732600000001001050657266",
            "6f726d696e67416374696f6e000945717569704974656d0100057374616765250000000001000b73",
            "69746f6e67726f756e64050001000c72656c6f61645f73706565641c3f8000000100086f76657272",
            "696465050000000001000f4576656e744174746163684974656d000000000000",
        ));
        let gesture = unhex(concat!(
            "4627edf446130e0400000000000401001f7a6f6d6269652e61692e7374617465732e506c61796572",
            "457874537461746501000000020100036578740100013301000b6578745f706c6179696e67050100",
            "000001000a4576656e74446f457874000000000000",
        ));
        let exit = unhex(concat!(
            "4627edf446130e0400000000000401001f7a6f6d6269652e61692e7374617465732e506c61796572",
            "457874537461746501000000020100036578740100013301000b6578745f706c6179696e67050000",
            "00000000000002",
        ));
        let mut root_exit = exit.clone();
        root_exit[48] = 0;
        for mut packet in [equip, gesture, exit, root_exit] {
            packet[..12].fill(0);
            packet[12..14].copy_from_slice(&1_i16.to_be_bytes());
            game.outbox.clear();
            game.on_player_state(2, &packet);
            assert!(game.outbox.is_empty());
            game.on_player_state(1, &packet);
            let states = of_kind(&game.outbox, PacketType::State);
            assert_eq!(states.len(), 1);
            assert_eq!(states[0].target, Target::Player(2));
            assert_eq!(states[0].payload, packet);
            assert!(matches!(game.player_seating.get(&1), Some(PlayerSeating::Ground)));
            game.outbox.clear();
            *packet.last_mut().unwrap() ^= 2;
            game.on_player_state(1, &packet);
            assert!(game.outbox.is_empty());
            *packet.last_mut().unwrap() ^= 2;
            for name in [b"EventAttachItem".as_slice(), b"EventDoExt", b"EquipItem", b"3"] {
                if let Some(i) = packet.windows(name.len()).position(|w| w == name) {
                    let mut unknown = packet.clone();
                    unknown[i] = b'?';
                    game.on_player_state(1, &unknown);
                    assert!(game.outbox.is_empty());
                }
            }
        }
    }

    #[test]
    fn captured_aim_exit_and_idle_relay_during_loot_but_other_states_wait() {
        let mut game = two_players();
        let mut exit = unhex(concat!(
            "4627f1ff46130e0000000000000401001f7a6f6d6269652e61692e7374617465732e506c",
            "6179657241696d5374617465000000000301000361696d050001001261696d5f666c6f6f",
            "725f64697374616e63651c0000000001000961696d5f666c6f6f7205000000000000000002",
        ));
        exit[12..14].copy_from_slice(&1_i16.to_be_bytes());
        let [x, y, z] = nec_proto::player_state::PlayerLocomotionState::decode(&exit).unwrap().position;
        let idle = nec_proto::player_state::idle_entry(1, [x, y, z]);
        game.positions.insert(1, (x, y, z));
        game.positions.insert(2, (x + 1.0, y, z));
        game.remote_players.insert((2, 1));
        game.player_aiming_since.insert(1, (100, game.now_ms(), None));
        game.outbox.clear();
        // A ready receipt makes an unintended wait observable without a timeout.
        let (tx, rx) = std::sync::mpsc::channel();
        game.after_commit(rx, |_, result| result.unwrap());
        tx.send(Ok(())).unwrap();
        for packet in [&exit, &idle] {
            game.before_game_packet(1, PacketType::State, packet);
            assert!(game.pending_publication.is_some());
            game.on_player_state(2, packet);
            assert!(game.outbox.is_empty());
            game.on_player_state(1, packet);
            assert_eq!(game.outbox.len(), 1);
            let relay = game.outbox.pop().unwrap();
            assert_eq!(relay.kind, PacketType::State);
            assert!(relay.target == Target::Player(2));
            assert_eq!(relay.payload, *packet);
        }
        assert!(!game.player_aiming_since.contains_key(&1));
        let sit = seating_state(1, [x, y, z], Some(Seating::Ground), true);
        game.before_game_packet(1, PacketType::State, &sit);
        assert!(game.pending_publication.is_none());
    }

    #[test]
    fn captured_swipe_relays_without_extra_dedicated_calorie_cost() {
        let mut game = two_players();
        let mut swipe = unhex(concat!(
            "46286a0046135a000000000000000100217a6f6d6269652e61692e7374617465732e53776970",
            "655374617465506c61796572000000000701000861747461636b6564050001001169735f6772",
            "6170706c655f77696e646f770500010013646f5f636f6e74696e75655f67726170706c650500",
            "01000f6c6f7765725f636f6e646974696f6e050001000e67726170706c696e675f7479706501",
            "000001000a646f5f67726170706c65050001000b69735f7468726f77696e6705000000000000",
            "000000",
        ));
        swipe[12..14].copy_from_slice(&1_i16.to_be_bytes());
        let decoded = nec_proto::player_state::PlayerLocomotionState::decode(&swipe).unwrap();
        let [x, y, z] = decoded.position;
        game.positions.insert(1, (x, y, z));
        game.positions.insert(2, (x + 1.0, y, z));
        game.remote_players.insert((2, 1));
        game.health_sync.insert(1, [0; 3]);
        game.sandbox.nutrition = true;
        game.bodies.get_mut(&1).unwrap().condition.nutrition[4] = 80.0;
        game.outbox.clear();
        game.player_aiming_since.insert(1, (100, game.now_ms(), None));
        game.frozen_elapsed_ms = Some(700);
        game.next_ordinary_checkpoint_ms = game.now_ms() + 300;
        game.on_player_state(2, &swipe);
        assert_eq!(game.next_ordinary_checkpoint_ms, game.now_ms() + 300);
        assert!(game.outbox.is_empty());
        game.on_player_state(1, &swipe);
        assert_eq!(game.next_ordinary_checkpoint_ms, game.now_ms() + 300);
        // A swing must not advance the checkpoint or delay an item pass.
        game.checkpoint_ordinary_zombies(game.now_ms());
        assert_eq!(game.next_ordinary_checkpoint_ms, game.now_ms() + 300);
        game.frozen_elapsed_ms = Some(1000);
        game.checkpoint_ordinary_zombies(game.now_ms());
        assert_eq!(game.next_ordinary_checkpoint_ms, game.now_ms() + 1_000);
        assert!(game.player_aiming_since.contains_key(&1));
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::State
                && message.target == Target::Player(2)
                && message.payload == swipe
        }));

        let calories = |game: &Game| game.bodies[&1].condition.nutrition[0];
        let before = calories(&game);
        let start = game.last_condition_ms;
        game.advance_condition(start + 500);
        let swipe_cost = before - calories(&game);
        game.on_player_state(1, &seating_state(1, [x, y, z], None, true));
        let before = calories(&game);
        game.advance_condition(start + 1000);
        let rest_cost = before - calories(&game);
        assert!(rest_cost > 0.0 && (swipe_cost - rest_cost).abs() < 0.001);

        // The 42.23 hammer capture sets the substate byte after the class name.
        // A substate must not clear a seated root or replace its replay data.
        swipe[50] = 1;
        game.player_seating.insert(1, PlayerSeating::Ground);
        game.outbox.clear();
        game.frozen_elapsed_ms = Some(1699);
        game.on_player_state(1, &swipe);
        assert_eq!(game.next_ordinary_checkpoint_ms, game.now_ms() + 301);
        game.frozen_elapsed_ms = Some(1700);
        let mut exit = swipe.clone();
        *exit.last_mut().unwrap() = 2;
        game.on_player_state(1, &exit);
        assert_eq!(game.next_ordinary_checkpoint_ms, game.now_ms() + 300);
        game.outbox.clear();
        game.on_player_state(1, &swipe);
        assert_eq!(game.next_ordinary_checkpoint_ms, game.now_ms() + 300);
        assert!(matches!(game.player_seating.get(&1), Some(PlayerSeating::Ground)));
        let relays = of_kind(&game.outbox, PacketType::State);
        assert_eq!(relays.len(), 1);
        assert_eq!(relays[0].target, Target::Player(2));
        assert_eq!(relays[0].payload, swipe);
        game.outbox.clear();
        swipe[50] = 2;
        game.on_player_state(1, &swipe);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn captured_window_actions_relay_only_for_the_actor_and_matching_pane() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        // Shared window frames 65/141 and 316/401, with the pane index
        // corrected to stock 2 (grime is attached to the window frame).
        let open = unhex(concat!(
            "462800aa461316000000000000000100207a6f6d6269652e61692e7374617465732e4f70656e",
            "57696e646f775374617465000000000101000677696e646f770701000300002a00000024c500",
            "00000001000f4576656e744f70656e57696e646f77000000000000",
        ));
        let opened = unhex(concat!(
            "462800aa461316000000000000000100207a6f6d6269652e61692e7374617465732e4f70656e",
            "57696e646f775374617465000000000101000677696e646f770701000300002a00000024c500",
            "0000000000000002",
        ));
        let close = unhex(concat!(
            "462800aa461316000000000000000100217a6f6d6269652e61692e7374617465732e436c6f73",
            "6557696e646f775374617465000000000101000a69736f5f77696e646f770701000300002a00",
            "000024c5000000000100104576656e74436c6f736557696e646f77000000000000",
        ));
        let closed = unhex(concat!(
            "462800aa461316000000000000000100217a6f6d6269652e61692e7374617465732e436c6f73",
            "6557696e646f775374617465000000000101000a69736f5f77696e646f770701000300002a00",
            "000024c5000000000000000002",
        ));
        let [open, opened, close, closed] = [open, opened, close, closed].map(|mut bytes| {
            let index = bytes.windows(4).position(|b| b == [7, 1, 0, 3]).unwrap() + 3;
            bytes[index] = 2;
            bytes
        });
        let state = nec_proto::player_state::PlayerLocomotionState::decode(&open).unwrap();
        let actor = state.player;
        let window = state.window_action.unwrap().window;
        let [x, y, z] = state.position;
        let at = (window.x, window.y, i32::from(window.z));
        assert_eq!(at, (10752, 9413, 0));
        game.prepare_character(actor, "opener", 0, &[], &[], &[]).unwrap();
        game.prepare_character(2, "observer", 0, &[], &[], &[]).unwrap();
        game.positions.insert(2, (x - 1.0, y, z));
        game.health_sync.insert(actor, [0; 3]);
        game.positions.insert(actor, (x + 5.0, y, z));
        game.on_player_state(actor, &open);
        game.positions.insert(actor, (x, y, z));
        game.on_player_state(2, &open);
        let mut invalid = open.clone();
        let index = invalid.windows(4).position(|b| b == [7, 1, 0, 2]).unwrap() + 3;
        invalid[index] = 100;
        game.on_player_state(actor, &invalid);
        assert!(game.active_window_actions.is_empty());
        let states = |game: &Game| game.outbox.iter()
            .filter(|m| m.kind == PacketType::State && m.target == Target::Player(2))
            .map(|m| m.payload.clone()).collect::<Vec<_>>();
        assert!(states(&game).is_empty());
        let before = game.authored_window_state(at, window.index, false).open;
        game.on_player_state(actor, &open);
        game.on_player_state(actor, &closed);
        assert_eq!(states(&game), [open.clone()]);
        assert_eq!(game.authored_window_state(at, window.index, false).open, before);
        game.remote_players.remove(&(2, actor));
        game.outbox.clear();
        assert!(game.ensure_remote_player(2, actor));
        assert!(game.outbox.iter().any(|m| m.payload == open && m.ordered_with_profile));
        game.on_player_state(actor, &opened);
        game.on_player_state(actor, &opened);
        game.on_player_state(actor, &close);
        game.on_player_state(actor, &closed);
        assert_eq!(states(&game), [open, opened, close.clone(), closed]);
        assert!(game.active_window_actions.is_empty());
        game.on_player_state(actor, &close);
        game.on_player_state(actor, &seating_state(actor, state.position, None, true));
        assert!(game.active_window_actions.is_empty());
    }

    #[test]
    fn captured_window_climb_relays_only_through_an_open_aperture() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        // Stock dedicated capture, frame 1946.
        let mut entry = unhex(concat!(
            "4627fe00461316000000000000000100287a6f6d6269652e61692e7374617465732e436c696d",
            "625468726f75676857696e646f775374617465000000000501000f7a6f6d6269655f6f6e5f66",
            "6c6f6f72050001000a707265765f737461746521001a7a6f6d6269652e61692e737461746573",
            "2e49646c65537461746501000973637261746368656405000100076f7574636f6d650100077375",
            "6363657373010006706172616d7322000029ff000024c500002a00000024c50000002a000000",
            "24c50600000101000200002a00000024c500090000000100104576656e74436c696d6257696e64",
            "6f77000000000000",
        ));
        let captured = nec_proto::player_state::PlayerLocomotionState::decode(&entry).unwrap();
        let position = captured.position;
        let mut object = captured.window_climb.unwrap().window;
        entry[12..14].copy_from_slice(&1_i16.to_be_bytes());
        let actor_ref = entry.windows(6).position(|bytes| bytes == [6, 0, 0, 1, 1, 0]).unwrap() + 1;
        entry[actor_ref..actor_ref + 2].copy_from_slice(&1_i16.to_be_bytes());
        let at = (object.x, object.y, i32::from(object.z));
        object.index = game.site(at).unwrap().sprites.iter().position(|&sprite| {
            matches!(data.world.tiles().class_of(sprite), Some(ObjectClass::Window(_)))
        }).expect("the captured window square has an authored window") as i16;
        entry[actor_ref + 4..actor_ref + 6].copy_from_slice(&object.index.to_be_bytes());
        game.prepare_character(1, "window", 0, &[], &[], &[]).unwrap();
        game.prepare_character(2, "observer", 0, &[], &[], &[]).unwrap();
        game.positions.insert(1, (position[0], position[1], position[2]));
        game.positions.insert(2, (position[0] + 1.0, position[1], position[2]));
        game.remote_players.insert((2, 1));
        game.health_sync.insert(1, [0; 3]);
        game.on_player_state(1, &entry);
        assert!(!game.active_climbs.contains_key(&1));

        let mut state = game.authored_window_state(at, object.index, false);
        state.open = true;
        object_state::set_window_sync(game.inventory.store_mut(), at, object.index, &state).unwrap();
        game.on_player_state(1, &entry);
        assert!(matches!(game.active_climbs[&1].kind, ActiveClimbKind::Window));
        assert_eq!(game.active_climbs[&1].enter, entry);
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::State
                && message.target == Target::Player(2)
                && message.payload == entry
        }));
        game.sandbox.nutrition = true;
        game.bodies.get_mut(&1).unwrap().condition.nutrition[4] = 80.0;
        let calories = |game: &Game| game.bodies[&1].condition.nutrition[0];
        let before = calories(&game);
        let start = game.last_condition_ms;
        game.advance_condition(start + 500);
        let climb_cost = before - calories(&game);
        game.on_player_state(1, &seating_state(1, position, None, true));
        assert!(!game.active_climbs.contains_key(&1));
        let before = calories(&game);
        game.advance_condition(start + 1000);
        let rest_cost = before - calories(&game);
        assert!(rest_cost > 0.0 && (climb_cost - rest_cost).abs() < 0.001);

        let scratch_key = b"scratched";
        let scratch_flag = entry.windows(scratch_key.len())
            .position(|bytes| bytes == scratch_key).unwrap() + scratch_key.len() + 1;
        entry[scratch_flag] = 1;
        assert!(nec_proto::player_state::PlayerLocomotionState::decode(&entry).is_err());
        entry[actor_ref + 15] |= 2;
        // The live broken-glass climb also included the native turn event.
        let event_key = b"EventClimbWindow";
        let event_count = entry.windows(event_key.len()).position(|bytes| bytes == event_key).unwrap() - 6;
        entry[event_count..event_count + 4].copy_from_slice(&2_i32.to_be_bytes());
        let turn_event = b"\x00\x0eTurn180Started\x00\x00";
        let stage = entry.len() - 4;
        entry.splice(stage..stage, turn_event.iter().copied());
        let part_health = |game: &Game| game.bodies[&1].condition.body.parts.each_ref().map(|part| part.health);
        let initial_health = part_health(&game);
        state.destroyed = true;
        state.glass_removed = true;
        object_state::set_window_sync(game.inventory.store_mut(), at, object.index, &state).unwrap();
        game.on_player_state(1, &entry);
        assert!(game.active_climbs.contains_key(&1));
        assert_eq!(part_health(&game), initial_health);
        game.on_player_state(1, &seating_state(1, position, None, true));

        state.glass_removed = false;
        object_state::set_window_sync(game.inventory.store_mut(), at, object.index, &state).unwrap();
        game.on_player_state(1, &entry);
        assert!(game.active_climbs.contains_key(&1));
        let injured = &game.bodies[&1].condition.body.parts;
        assert_eq!(injured.iter().zip(initial_health).filter(|(part, before)| part.health < *before).count(), 1);
        assert!(injured[..4].iter().any(|part| part.health == 90.0 && part.bleeding));
        let health_after = part_health(&game);
        game.on_player_state(1, &entry);
        assert_eq!(part_health(&game), health_after);
    }

    #[test]
    fn counter_window_climb_relays_the_landing_beyond_the_aperture_and_uses_motion_costs() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        // windowcounter frames 77 and 174. The window is at Y 9417, the
        // shelving at 9416, and the unobstructed landing at 9415. Use stock
        // pane index 2 now that the frame owns the grime overlay.
        let entry = unhex(concat!(
            "4627ee00461326000000000000000100287a6f6d6269652e61692e7374617465732e436c696d62",
            "5468726f75676857696e646f77537461746500000000050100076f7574636f6d650100086f6273",
            "7461636c65010006706172616d7322000029fb000024c9000029fb000024c700000029fb000024",
            "c800000001010002000029fb000024c9000d01000a707265765f737461746521001a7a6f6d6269",
            "652e61692e7374617465732e49646c65537461746501000f7a6f6d6269655f6f6e5f666c6f6f72",
            "050001000973637261746368656405000000000100104576656e74436c696d6257696e646f7700",
            "0000000000",
        ));
        let idle = unhex(concat!(
            "4627ee0046131ecb00000000000001001a7a6f6d6269652e61692e7374617465732e49646c6553",
            "7461746500000000000000000000000000",
        ));
        game.prepare_character(0, "climber", 0, &[], &[], &[]).unwrap();
        game.prepare_character(1, "observer", 0, &[], &[], &[]).unwrap();
        game.positions.insert(0, (10747.5, 9417.5, 0.0));
        game.positions.insert(1, (10748.5, 9417.5, 0.0));
        game.remote_players.insert((1, 0));
        game.health_sync.insert(0, [0; 3]);
        let at = (10747, 9417, 0);
        let mut state = game.authored_window_state(at, 2, false);
        state.open = true;
        object_state::set_window_sync(game.inventory.store_mut(), at, 2, &state).unwrap();
        game.on_player_state(0, &entry);
        assert!(matches!(game.active_climbs[&0].kind, ActiveClimbKind::Window));
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::State
                && message.target == Target::Player(1)
                && message.payload == entry
        }));

        // Frames 79 and 113 bound movement within the longer obstacle animation.
        game.sandbox.nutrition = true;
        game.bodies.get_mut(&0).unwrap().condition.nutrition[4] = 80.0;
        let calories = |game: &Game| game.bodies[&0].condition.nutrition[0];
        let start = game.last_condition_ms;
        let seconds = 1440.0 / game.sandbox.minutes_per_day() as f32;
        let before = calories(&game);
        game.latest_player_motion.insert(0, unhex(
            "0000004627ee004613260000000000bfc90fdb00000000400b9f8f00410001003c23d70a00ffff",
        ));
        game.advance_condition(start + 1656);
        let moving = calories(&game);
        assert!((before - moving - 1.656 * seconds * 0.13 * 0.6).abs() < 0.001);
        game.latest_player_motion.insert(0, unhex(
            "0000004627ee004613202900000000bfc90fdb00000000400b9f8f00400001003c23d70a00ffff",
        ));
        game.advance_condition(start + 2406);
        assert!((moving - calories(&game) - 0.750 * seconds * 0.016).abs() < 0.001);
        game.on_player_state(0, &idle);
        assert!(!game.active_climbs.contains_key(&0));
    }

    #[test]
    fn window_rope_transitions_replace_the_active_state_in_both_directions() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.prepare_character(0, "climber", 0, &[], &[], &[]).unwrap();
        game.prepare_character(1, "observer", 0, &[], &[], &[]).unwrap();
        game.positions.insert(0, (10749.5, 9409.17, 1.0));
        game.positions.insert(1, (10749.5, 9410.5, 1.0));
        game.remote_players.insert((1, 0));
        game.health_sync.insert(0, [0; 3]);
        let at = (10749, 9409, 1);
        let mut state = game.authored_window_state(at, 2, false);
        state.open = true;
        object_state::set_window_sync(game.inventory.store_mut(), at, 2, &state).unwrap();

        // windowreturn, frames 98, 138, 190, 293, 340 and 341.
        let out = unhex(concat!(
            "4627f600461304ab3f80000000000100287a6f6d6269652e61692e7374617465732e436c696d62",
            "5468726f75676857696e646f77537461746500000000050100076f7574636f6d65010004726f70",
            "65010006706172616d7322000029fd000024c1000029fd000024c001000029fd000024c0000000",
            "01010002000029fd000024c1011101000a707265765f737461746521001a7a6f6d6269652e6169",
            "2e7374617465732e49646c65537461746501000f7a6f6d6269655f6f6e5f666c6f6f7205000100",
            "0973637261746368656405000000000100104576656e74436c696d6257696e646f770000000000",
            "00",
        ));
        let down = unhex(concat!(
            "4627f59e461303023f800000000001001f7a6f6d6269652e61692e7374617465732e436c696d62",
            "446f776e5374617465000000000301000573706565641c3da3d70a010005636c696d6205010100",
            "09646972656374696f6e270000000100000001000e5475726e3138305374617274656400000000",
            "0000",
        ));
        let stop = unhex(concat!(
            "4627f47a4613024f00000000000001001f7a6f6d6269652e61692e7374617465732e436c696d62",
            "446f776e5374617465000000000301000573706565641c3da3d70a010005636c696d6205000100",
            "09646972656374696f6e27000000010000000000000002",
        ));
        let up = unhex(concat!(
            "4627f47a4613024f00000000000001001b7a6f6d6269652e61692e7374617465732e436c696d62",
            "53746174650000000003010009646972656374696f6e2700000000010005636c696d6205010100",
            "0573706565641c3da3d70a00000001000e4576656e74436c696d62526f7065000000000000",
        ));
        let top = unhex(concat!(
            "4627f47a4613024f3f800000000001001b7a6f6d6269652e61692e7374617465732e436c696d62",
            "53746174650000000003010009646972656374696f6e2700000000010005636c696d6205000100",
            "0573706565641c3da3d70a0000000100104576656e74436c696d6257696e646f77000000000002",
        ));
        let inside = unhex(concat!(
            "4627f47a4613024f3f80000000000100287a6f6d6269652e61692e7374617465732e436c696d62",
            "5468726f75676857696e646f77537461746500000000050100076f7574636f6d65010007737563",
            "63657373010006706172616d7322000029fd000024c0000029fd000024c101000029fd000024c1",
            "04000001010002000029fd000024c1010901000a707265765f737461746521001b7a6f6d626965",
            "2e61692e7374617465732e436c696d62537461746501000f7a6f6d6269655f6f6e5f666c6f6f72",
            "050001000973637261746368656405000000000100104576656e74436c696d6257696e646f7700",
            "0000000000",
        ));
        game.on_player_state(0, &out);
        assert!(matches!(game.active_climbs[&0].kind, ActiveClimbKind::RopeEdge(_)));
        game.outbox.clear();
        let mut distant = down.clone();
        distant[..4].copy_from_slice(&10752.5_f32.to_be_bytes());
        game.on_player_state(0, &distant);
        game.on_player_state(0, &up);
        assert!(game.outbox.is_empty());
        game.on_player_state(0, &down);
        assert!(matches!(game.active_climbs[&0].kind, ActiveClimbKind::Vertical(VerticalClimb::Down)));
        game.advance_condition(game.last_condition_ms + 1_000);
        assert!(game.bodies[&0].condition.body.parts[0].stiffness > 0.1);
        game.on_player_state(0, &stop);
        assert!(!game.active_climbs.contains_key(&0));
        game.on_player_state(0, &up);
        game.on_player_state(0, &top);
        assert!(!game.active_climbs.contains_key(&0));
        game.on_player_state(0, &inside);
        assert!(matches!(game.active_climbs[&0].kind, ActiveClimbKind::Window));
        let relayed: Vec<_> = game.outbox.iter()
            .filter(|m| m.kind == PacketType::State && m.target == Target::Player(1))
            .map(|m| &m.payload)
            .collect();
        assert_eq!(relayed, [&down, &stop, &up, &top, &inside]);
    }

    #[test]
    fn fence_rope_transitions_relay_the_descent_and_return_vault() {
        let mut game = two_players();
        game.positions.insert(1, (10751.5, 9407.5, 1.0));
        game.positions.insert(2, (10744.5, 9409.5, 0.0));
        game.remote_players.insert((2, 1));
        game.health_sync.insert(1, [0; 3]);
        let packet = |hex: &str| {
            let mut payload = unhex(hex);
            payload[12..14].copy_from_slice(&1_i16.to_be_bytes());
            payload
        };
        // Stock fencerope 89/172/303 and ropefence 69/196/197.
        let over = packet(concat!(
            "4627fe004612fe003f80000000000100247a6f6d6269652e61692e7374617465732e436c696d624f",
            "76657246656e63655374617465000000001001000773746172745f7800000029ff01000a636f6c6c",
            "696461626c650500010005656e645f7900000024be0100076f7574636f6d65010004726f70650100",
            "05656e645f7800000029ff01000f7a6f6d6269655f6f6e5f666c6f6f72050001000773746172745f",
            "7900000024bf0100036469722000000000010007636f756e746572050001000372756e0500010001",
            "7a000000000101000a73686565745f726f7065050101000b736f6c69645f666c6f6f720500010007",
            "73637261746368050001000a707265765f737461746521001a7a6f6d6269652e61692e7374617465",
            "732e49646c655374617465010006737072696e74050000000001000f4576656e74436c696d624665",
            "6e6365000000000000",
        ));
        let down = packet(concat!(
            "4627fd9e4612fb8d3f800000000001001f7a6f6d6269652e61692e7374617465732e436c696d6244",
            "6f776e53746174650000000003010005636c696d62050101000573706565641c3da3d70a01000964",
            "6972656374696f6e27000000010000000000000000",
        ));
        let bottom = packet(concat!(
            "4627fc7a4612fa4f00000000000001001f7a6f6d6269652e61692e7374617465732e436c696d6244",
            "6f776e53746174650000000003010005636c696d62050001000573706565641c3da3d70a01000964",
            "6972656374696f6e27000000010000000000000002",
        ));
        let up = packet(concat!(
            "4627fc7a4612fa4f00000000000001001b7a6f6d6269652e61692e7374617465732e436c696d6253",
            "74617465000000000301000573706565641c3da3d70a010009646972656374696f6e270000000001",
            "0005636c696d62050100000001000e4576656e74436c696d62526f7065000000000000",
        ));
        let top = packet(concat!(
            "4627fc7a4612fa4f3f800000000001001b7a6f6d6269652e61692e7374617465732e436c696d6253",
            "74617465000000000301000573706565641c3da3d70a010009646972656374696f6e270000000001",
            "0005636c696d62050000000001000f4576656e74436c696d6246656e6365000000000002",
        ));
        let back = packet(concat!(
            "4627fc7a4612fa4f3f80000000000100247a6f6d6269652e61692e7374617465732e436c696d624f",
            "76657246656e63655374617465000000001001000773746172745f7800000029ff01000a636f6c6c",
            "696461626c650500010005656e645f7900000024bf0100076f7574636f6d65010007737563636573",
            "73010005656e645f7800000029ff01000f7a6f6d6269655f6f6e5f666c6f6f720500010007737461",
            "72745f7900000024be0100036469722000000004010007636f756e746572050001000372756e0500",
            "0100017a000000000101000a73686565745f726f7065050001000b736f6c69645f666c6f6f720501",
            "01000773637261746368050001000a707265765f737461746521001b7a6f6d6269652e61692e7374",
            "617465732e436c696d625374617465010006737072696e74050000000001000f4576656e74436c69",
            "6d6246656e6365000000000000",
        ));
        let mut plain = over.clone();
        let field = b"sheet_rope\x05\x01";
        let offset = plain.windows(field.len()).position(|v| v == field).unwrap();
        plain[offset + field.len() - 1] = 0;
        game.on_player_state(1, &plain);
        assert!(matches!(game.active_climbs[&1].kind, ActiveClimbKind::Edge { .. }));
        game.outbox.clear();
        game.on_player_state(1, &down);
        assert!(game.outbox.is_empty());
        game.on_player_state(1, &nec_proto::player_state::idle_entry(1, [10751.5, 9407.5, 1.0]));
        assert!(!game.active_climbs.contains_key(&1));

        game.outbox.clear();
        game.on_player_state(1, &over);
        assert!(matches!(game.active_climbs[&1].kind, ActiveClimbKind::RopeEdge(_)));
        game.on_player_state(1, &down);
        assert!(matches!(game.active_climbs[&1].kind, ActiveClimbKind::Vertical(VerticalClimb::Down)));
        game.positions.insert(1, (10751.12, 9406.58, 0.0));
        game.on_player_state(1, &bottom);
        assert!(!game.active_climbs.contains_key(&1));
        game.on_player_state(1, &up);
        game.positions.insert(1, (10751.12, 9406.58, 1.0));
        game.on_player_state(1, &top);
        assert!(!game.active_climbs.contains_key(&1));
        game.on_player_state(1, &back);
        assert!(matches!(game.active_climbs[&1].kind, ActiveClimbKind::Edge { wall: false, .. }));
        let relayed: Vec<_> = game.outbox.iter()
            .filter(|m| m.kind == PacketType::State && m.target == Target::Player(2))
            .map(|m| &m.payload)
            .collect();
        assert_eq!(relayed, [&over, &down, &bottom, &up, &top, &back]);
    }

    #[test]
    fn captured_fence_trip_with_turn_is_charged_and_relayed() {
        let mut game = two_players();
        let trousers = nec_proto::item::ItemRecord::fresh_clothing(5, 401, &Default::default());
        let worn = vec![worn_garment(&trousers, "Base.Item5", "base:pants")];
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 1 }, trousers)
            .unwrap();
        game.worn_garments.insert(1, worn.clone());
        let inventory = game.inventory.player_inventory(1).unwrap();
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.set_health_rules(nec_game::condition::Rules::load(&media));
        // Stock dedicated fence-trip capture, frame 62.
        let mut entry = unhex(concat!(
            "45fe0c00463722000000000000000100247a6f6d6269652e61692e7374617465732e436c696d",
            "624f76657246656e63655374617465000000001001000f7a6f6d6269655f6f6e5f666c6f6f72",
            "0500010003646972200000000001000a73686565745f726f706505000100017a000000000001",
            "000773746172745f790000002dc801000a707265765f737461746521001a7a6f6d6269652e61",
            "692e7374617465732e49646c655374617465010005656e645f790000002dc7010005656e645f",
            "780000001fc101000773746172745f780000001fc1010007636f756e74657205000100037275",
            "6e050001000b736f6c69645f666c6f6f72050101000773637261746368050001000a636f6c6c",
            "696461626c650500010006737072696e7405010100076f7574636f6d6501000466616c6c0000",
            "0002000e5475726e313830537461727465640000000f4576656e74436c696d6246656e636500",
            "0000000000",
        ));
        entry[12..14].copy_from_slice(&1_i16.to_be_bytes());
        let [x, y, z] = nec_proto::player_state::PlayerLocomotionState::decode(&entry)
            .unwrap()
            .position;
        game.positions.insert(1, (x, y, z));
        game.positions.insert(2, (x + 1.0, y, z));
        game.remote_players.insert((2, 1));
        game.health_sync.insert(1, [0; 3]);
        game.outbox.clear();

        let endurance = nec_proto::health::ENDURANCE;
        let before = game.bodies[&1].condition.stats[endurance];
        let before_trip = game.bodies[&1].condition.body.clone();
        game.on_player_state(1, &entry);
        let cost = game.health_rules.climb_endurance_cost(700.0);
        assert!(cost > 0.0);
        assert_eq!(game.bodies[&1].condition.stats[endurance], before - cost);
        // Dedicated ClimbOverFenceState.processOnEnter only charges Endurance.
        // VaultSprintFallLanded runs on the client, where fallenOnKnees is inert.
        assert_eq!(game.bodies[&1].condition.body, before_trip);
        assert!(game.outbox.iter().any(|packet| {
            packet.kind == PacketType::State
                && packet.target == Target::Player(2)
                && packet.payload == entry
        }));

        game.sandbox.nutrition = true;
        game.bodies.get_mut(&1).unwrap().condition.nutrition[4] = 80.0;
        let calories = |game: &Game| game.bodies[&1].condition.nutrition[0];
        let before = calories(&game);
        let start = game.last_condition_ms;
        game.advance_condition(start + 500);
        let vault_cost = before - calories(&game);
        let before_idle = game.bodies[&1].condition.body.clone();
        game.on_player_state(1, &seating_state(1, [x, y, z], None, true));
        assert!(!game.active_climbs.contains_key(&1));
        assert_eq!(game.bodies[&1].condition.body, before_idle);
        assert_eq!(game.worn_garments[&1], worn);
        assert_eq!(game.inventory.player_inventory(1).unwrap(), inventory);
        assert!(of_kind(&game.outbox, PacketType::SyncClothing).is_empty());
        let before = calories(&game);
        game.advance_condition(start + 1000);
        let rest_cost = before - calories(&game);
        assert!(rest_cost > 0.0 && (vault_cost - rest_cost).abs() < 0.001);
    }

    #[test]
    fn captured_get_up_is_relayed_only_for_its_owner() {
        let mut game = two_players();
        let mut entry = unhex(concat!(
            "45fe50fb4637a8070000000000010100217a6f6d6269652e61692e7374617465732e506c61796572",
            "47657455705374617465000000000301000d69736f5f646972656374696f6e200000000601000566",
            "6f72636505000100066d6f76696e6705000000000000000000",
        ));
        entry[12..14].copy_from_slice(&1_i16.to_be_bytes());
        let position = nec_proto::player_state::PlayerLocomotionState::decode(&entry).unwrap().position;
        game.positions.insert(1, (position[0], position[1], position[2]));
        game.positions.insert(2, (position[0] + 1.0, position[1], position[2]));
        game.remote_players.insert((2, 1));
        game.outbox.clear();
        game.on_player_state(2, &entry);
        assert!(game.outbox.is_empty());
        game.on_player_state(1, &entry);
        assert!(game.outbox.iter().any(|out| out.kind == PacketType::State && out.target == Target::Player(2) && out.payload == entry));
    }

    #[test]
    fn falling_is_not_relayed_before_health_is_loaded() {
        let mut game = two_players();
        let mut entry = unhex(concat!(
            "45fe4c504637a9913eb5911100000100237a6f6d6269652e61692e7374617465732e506c61796572",
            "46616c6c696e6753746174650000000001010008636c696d62696e6705000000000000000000",
        ));
        entry[12..14].copy_from_slice(&1_i16.to_be_bytes());
        let position = nec_proto::player_state::PlayerLocomotionState::decode(&entry).unwrap().position;
        game.positions.insert(1, (position[0], position[1], position[2]));
        game.positions.insert(2, (position[0]+1.0, position[1], position[2]));
        game.outbox.clear();
        game.on_player_state(1, &entry);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn captured_ladder_reversal_switches_the_authoritative_direction() {
        let game = game();
        let exit = unhex(concat!(
            "45fe4c504637aa653fbfbe80000001001b7a6f6d6269652e61692e7374617465732e436c696d6253",
            "746174650000000003010009646972656374696f6e270000000001000573706565641c3ca3d70a01",
            "0005636c696d62050000000001000e4576656e74436c696d62446f776e000000000002",
        ));
        let enter = unhex(concat!(
            "45fe4c504637aa653fbfbe80000001001f7a6f6d6269652e61692e7374617465732e436c696d6244",
            "6f776e5374617465000000000401000573706565641c3da3d70a010005636c696d62050101000964",
            "6972656374696f6e270000000101000e636c696d62696e674c61646465720701000000001fc90000",
            "2dea0100000001000e4576656e74436c696d62446f776e000000000000",
        ));
        check_ladder_reversal(game, exit, enter);
    }

    #[test]
    fn stock_4223_ladder_reversal_without_direction_switches_strain() {
        let exit = unhex(concat!(
            "45fe4c504637aa653fc6e982000401001b7a6f6d6269652e61692e7374617465732e436c696d625374",
            "617465000000000201000573706565641c3da3d70a010005636c696d62050000000001000e4576656e",
            "74436c696d62446f776e000000000002",
        ));
        let enter = unhex(concat!(
            "45fe4c504637aa653fc6e982000401001f7a6f6d6269652e61692e7374617465732e436c696d62446f",
            "776e5374617465000000000301000e636c696d62696e674c61646465720701000000001fc900002dea",
            "0101000573706565641c3da3d70a010005636c696d62050100000001000e4576656e74436c696d6244",
            "6f776e000000000000",
        ));
        check_ladder_reversal(game(), exit, enter);
    }

    #[test]
    fn accelerated_climb_reversal_follows_the_last_vertical_prediction() {
        // Stock strain frames 1176/1177 reversed at 2.635 after a
        // prediction at 1.038. Neither message changes authoritative XYZ.
        let mut game = game();
        let mut exit = unhex(concat!(
            "45fe4c504637aa654028abcb000001001b7a6f6d6269652e61692e7374617465732e436c696d625374",
            "6174650000000002010005636c696d62050001000573706565641c3da3d70a00000001000e4576656e",
            "74436c696d62446f776e000000000002",
        ));
        let mut enter = unhex(concat!(
            "45fe4c504637aa654028abcb000001001f7a6f6d6269652e61692e7374617465732e436c696d62446f",
            "776e5374617465000000000301000e636c696d62696e674c61646465720701000000001fc900002dea",
            "02010005636c696d62050101000573706565641c3da3d70a00000001000e4576656e74436c696d6244",
            "6f776e000000000000",
        ));
        for packet in [&mut exit, &mut enter] {
            packet[12..14].copy_from_slice(&1_i16.to_be_bytes());
        }
        let position = (8137.539, 11754.599, 1.038);
        game.positions.insert(1, position);
        game.health_sync.insert(1, [0; 3]);
        game.active_climbs.insert(1, ActiveClimb {
            kind: ActiveClimbKind::Vertical(VerticalClimb::Up),
            enter: Vec::new(),
        });
        for (speed, prediction) in [(1.0, 11), (2.0, 12), (2.0, 0), (2.0, 11)] {
            game.time_speed = speed;
            game.latest_player_motion.insert(1, vec![0, 1, prediction]);
            game.on_player_state(1, &exit);
            game.on_player_state(1, &enter);
            let expected = if speed == 2.0 && prediction == 11 {
                VerticalClimb::Down
            } else {
                VerticalClimb::Up
            };
            assert!(game.active_climbs[&1].kind == ActiveClimbKind::Vertical(expected));
            assert_eq!(game.positions[&1], position);
        }
    }

    fn check_ladder_reversal(mut game: Game, mut exit: Vec<u8>, mut enter: Vec<u8>) {
        exit[12..14].copy_from_slice(&1_i16.to_be_bytes());
        enter[12..14].copy_from_slice(&1_i16.to_be_bytes());
        let position = nec_proto::player_state::PlayerLocomotionState::decode(&exit).unwrap().position;
        game.positions.insert(1, (position[0], position[1], position[2]));
        game.health_sync.insert(1, [0; 3]);
        game.active_climbs.insert(1, ActiveClimb { kind: ActiveClimbKind::Vertical(VerticalClimb::Up), enter: vec![] });
        game.on_player_state(1, &exit);
        assert!(game.active_climbs.get(&1).is_none());
        game.on_player_state(1, &enter);
        assert!(matches!(game.active_climbs.get(&1).map(|climb| climb.kind), Some(ActiveClimbKind::Vertical(VerticalClimb::Down))));
    }

    #[test]
    fn fitness_enter_waits_for_admission_and_replays_only_during_the_set() {
        // Native squats request and FitnessState Enter, 42.22.2 latefitness frames 48â€“49.
        let request = unhex(concat!(
            "04010000000f49534669746e657373416374696f6e0000000000050100096368617261637465",
            "7208000000010008657865726369736501000673717561747301000974696d65546f45786502",
            "404e000000000000010007657865446174610300000005000004747970650000067371756174",
            "730000046e616d65000006537175617473000007746f6f6c74697000002a496d70726f766573",
            "206669746e657373207768656e20706572666f726d656420726567756c61726c792e00000973",
            "746966666e6573730000046c65677300000578704d6f64013ff000000000000001000b657865",
            "4461746154797065010006737175617473",
        ));
        let mut enter = unhex(concat!(
            "4620d3e4461203fa00000000000001001d7a6f6d6269652e61692e7374617465732e4669746e",
            "6573735374617465000000000601000e65786572636973655f656e646564050001000d657865",
            "72636973655f68616e640100000100106669746e6573735f7374727567676c65050001001066",
            "69746e6573735f66696e6973686564050001000d6669746e6573735f73706565641c3f68ba2e",
            "01000d65786572636973655f747970650100067371756174730000000200124576656e745570",
            "646174654669746e6573730000000c4576656e744669746e657373000000000000",
        ));
        enter[12..14].copy_from_slice(&1i16.to_be_bytes());
        let [x, y, z] = nec_proto::player_state::PlayerLocomotionState::decode(&enter)
            .unwrap()
            .position;
        let peer = "127.0.0.1:62120".parse().unwrap();
        let setup = || {
            let mut game = two_players();
            game.slots.insert(1, 0);
            assert!(game.player_ready(1, (x, y, z)));
            game.on_player_update(2, &player_update(2, x + 2.0, y));
            game.outbox.clear();
            game
        };
        for early in [true, false] {
            let mut game = setup();
            if early {
                game.on_player_state(1, &enter);
                assert!(game.outbox.is_empty());
            }
            game.on_net_timed_action(peer, 1, &request);
            if !early {
                game.on_player_state(1, &enter);
            }
            let sent = of_kind(&game.outbox, PacketType::State);
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].payload, enter);
            assert_eq!(sent[0].target, Target::Player(2));
            game.outbox.clear();
            let mut execute = enter.clone();
            *execute.last_mut().unwrap() = 1;
            game.on_player_state(1, &execute);
            assert!(game.outbox.is_empty());
            game.on_player_data_request(2, &1i16.to_be_bytes());
            assert_eq!(game.outbox[0].kind, PacketType::ConnectedPlayer);
            let replay = of_kind(&game.outbox, PacketType::State);
            assert_eq!(replay.len(), 1);
            assert_eq!(replay[0].payload, enter);
            assert!(replay[0].ordered_with_profile);
            game.on_general_action(1, &[4, 0, 0, 0]);
            game.outbox.clear();
            game.on_player_data_request(2, &1i16.to_be_bytes());
            assert!(of_kind(&game.outbox, PacketType::State).is_empty());
        }

        let mut game = setup();
        game.on_player_state(1, &enter);
        game.skew_ms += 1_001;
        game.on_net_timed_action(peer, 1, &request);
        game.on_player_data_request(2, &1i16.to_be_bytes());
        assert!(of_kind(&game.outbox, PacketType::State).is_empty());

        let mut game = setup();
        game.on_player_state(1, &enter);
        let mut invalid = request.clone();
        let minutes = invalid.windows(8).position(|w| w == 60f64.to_be_bytes()).unwrap();
        invalid[minutes..minutes + 8].copy_from_slice(&5f64.to_be_bytes());
        game.on_net_timed_action(peer, 1, &invalid);
        assert!(game.timed.is_empty());
        game.on_net_timed_action(peer, 1, &request);
        game.on_player_data_request(2, &1i16.to_be_bytes());
        assert!(of_kind(&game.outbox, PacketType::State).is_empty());
    }

    #[test]
    fn eat_body_relays_every_shape_to_nearby_connections_including_sender() {
        let mut game = two_players();
        game.prepare_character(3, "distant", 0, &[], &[], &[]).unwrap();
        game.set_relevant_range(3, 19);
        game.on_player_update(3, &player_update(3, 900.0, 900.0));
        game.zombies.insert(nec_proto::zombie::ZombiePacket::new(7, 50.0, 0.0));
        game.outbox.clear();
        for bad in ["00070000", "000701", "000702017fc000003f8000000002", "000703", "000800"] {
            game.on_eat_body(&unhex(bad));
        }
        assert!(game.outbox.is_empty());
        for body in ["000700", "000701003f8000003f80000000000000424800000000000000000000",
                     "000702013f8000003f8000000002"] {
            let bytes = unhex(body);
            game.on_eat_body(&bytes);
            let packets = of_kind(&game.outbox, PacketType::EatBody);
            assert_eq!(packets.len(), 2);
            for id in [1, 2] {
                assert!(packets.iter().any(|p| p.target == Target::Player(id) && p.payload == bytes));
            }
            game.outbox.clear();
        }
    }

    #[test]
    fn speech_colour_is_global_and_replayed_but_empty_shots_are_local_and_transient() {
        let mut game = two_players();
        game.prepare_character(3, "distant", 0, &[], &[], &[]).unwrap();
        game.set_relevant_range(3, 19);
        game.on_player_update(3, &player_update(3, 900.0, 900.0));
        game.outbox.clear();
        let original = game.speak_colours.clone();
        let rgb = unhex("00003e8000003f0000003f400000");
        for bad in ["0000", "00013e8000003f0000003f400000", "00007fc000003f0000003f400000",
                    "00003e8000003f0000003f40000000"] {
            game.on_text_color(2, &unhex(bad));
        }
        for bad in ["0001", "00", "000000"] {
            game.on_empty_shot(2, &unhex(bad));
        }
        assert!(game.outbox.is_empty());
        assert_eq!(game.speak_colours, original);
        game.on_text_color(2, &rgb);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].kind, PacketType::ChangeTextColor);
        assert_eq!(game.outbox[0].target, Target::OthersOfPlayer(2));
        assert_eq!(game.outbox[0].payload, unhex("00023e8000003f0000003f400000"));
        game.on_empty_shot(2, &[0, 0]);
        let shots = of_kind(&game.outbox, PacketType::PlayerEmptyShot);
        assert_eq!(shots.len(), 1);
        assert_eq!(shots[0].target, Target::Player(1));
        assert_eq!(shots[0].payload, [0, 2]);
        game.outbox.clear();
        assert!(game.teleport_service_player(2, (59.0, 0.0, 0.0)));
        game.on_player_data_request(1, &2i16.to_be_bytes());
        let profiles = of_kind(&game.outbox, PacketType::ConnectedPlayer);
        assert_eq!(profiles.len(), 1);
        assert!(profiles[0].payload.windows(12).any(|w| w == &rgb[2..]));
        assert!(of_kind(&game.outbox, PacketType::PlayerEmptyShot).is_empty());
        game.session_gone(2);
        game.prepare_character(2, "replacement", 0, &[], &[], &[]).unwrap();
        assert!(game.speak_colours[&2].iter().all(|v| (120.0/255.0..=254.0/255.0).contains(v)));
    }

    #[test]
    fn variable_sync_maps_slots_filters_range_and_replays_current_life() {
        let mut game = two_players();
        game.prepare_character(3, "distant", 0, &[], &[], &[]).unwrap();
        game.set_relevant_range(3, 19);
        game.on_player_update(3, &player_update(3, 900.0, 900.0));
        game.outbox.clear();
        for bad in ["00010001610101", "000000000101", "0000000161027fc00000",
                    "000000016103", "0000000161010101"] {
            game.on_variable_sync(2, &unhex(bad));
        }
        assert!(game.synced_variables.is_empty());
        for body in ["0001610101", "0001620240200000", "00016300000178"] {
            game.on_variable_sync(2, &unhex(&format!("0000{body}")));
            let packets = of_kind(&game.outbox, PacketType::VariableSync);
            assert_eq!(packets.len(), 1);
            assert_eq!(packets[0].target, Target::Player(1));
            assert_eq!(packets[0].payload, unhex(&format!("0002{body}")));
            game.outbox.clear();
        }
        game.on_player_data_request(1, &2i16.to_be_bytes());
        let packets = of_kind(&game.outbox, PacketType::VariableSync);
        assert_eq!(packets.len(), 3);
        assert_eq!(packets[0].payload, unhex("000200016100000474727565"));
        assert_eq!(packets[1].payload, unhex("0002000162000003322e35"));
        game.session_gone(2);
        game.prepare_character(2, "replacement", 0, &[], &[], &[]).unwrap();
        assert!(!game.synced_variables.contains_key(&2));
    }

    #[test]
    fn a_captured_run_state_reaches_only_nearby_observers() {
        let mut game = two_players();
        game.prepare_character(3, "distant", 0, &[], &[], &[])
            .unwrap();
        // 42.22.2 frame 25544, with run=true and a Turn180Started event.
        let run = unhex(concat!(
            "4627888a46261bf600000000000101002b7a6f6d6269652e61692e7374617465732e706c6179",
            "65722e506c617965724d6f76656d656e745374617465000000000201000372756e0501010006",
            "737072696e74050000000001000e5475726e31383053746172746564000000000000"
        ));
        let state = nec_proto::player_state::PlayerLocomotionState::decode(&run).unwrap();
        let [x, y, _] = state.position;
        game.on_player_update(1, &player_update(1, x, y));
        game.on_player_update(2, &player_update(2, x + 2.0, y));
        game.on_player_update(3, &player_update(3, x + 200.0, y));

        let mut execute = run.clone();
        *execute.last_mut().unwrap() = 1;
        game.on_player_state(1, &execute);
        game.on_player_state(2, &run); // Cannot name another online player.
        game.on_player_state(1, &run[..run.len() - 1]);
        assert!(game.outbox.is_empty());

        game.on_player_state(1, &run);
        assert_eq!(game.outbox.len(), 3);
        assert_eq!(game.outbox[0].kind, PacketType::ConnectedPlayer);
        assert_eq!(game.outbox[1].kind, PacketType::PlayerRole);
        let relay = &game.outbox[2];
        assert_eq!(relay.target, Target::Player(2));
        assert_eq!(relay.kind, PacketType::State);
        assert_eq!(
            relay.kind.reliability(),
            nec_proto::Reliability::ReliableOrdered
        );
        assert_eq!(relay.payload, run);
    }

    fn seating_state(
        player: i16,
        [x, y, z]: [f32; 3],
        seating: Option<Seating>,
        entering: bool,
    ) -> Vec<u8> {
        fn utf(out: &mut Vec<u8>, value: &str) {
            out.extend((value.len() as u16).to_be_bytes());
            out.extend(value.as_bytes());
        }
        let mut out: Vec<_> = [x, y, z].into_iter().flat_map(f32::to_be_bytes).collect();
        out.extend(player.to_be_bytes());
        out.push(1);
        utf(
            &mut out,
            match seating {
                None => "zombie.ai.states.IdleState",
                Some(Seating::Ground) => "zombie.ai.states.PlayerSitOnGroundState",
                Some(Seating::Furniture) => "zombie.ai.states.PlayerSitOnFurnitureState",
            },
        );
        out.push(0);
        if seating == Some(Seating::Furniture) {
            out.extend(3i32.to_be_bytes());
            out.push(1);
            utf(&mut out, "dir");
            out.push(32);
            out.extend(6i32.to_be_bytes());
            out.push(1);
            utf(&mut out, "before_sit_dir");
            out.push(1);
            utf(&mut out, "SW");
            out.push(1);
            utf(&mut out, "sit_object");
            out.extend([7, 1]);
            out.extend(3i16.to_be_bytes());
            out.extend((x.floor() as i32).to_be_bytes());
            out.extend((y.floor() as i32).to_be_bytes());
            out.push(z.floor() as i8 as u8);
            out.extend(1i32.to_be_bytes());
            utf(&mut out, "EventSitOnFurniture");
            utf(&mut out, "");
        } else {
            out.extend([0; 8]);
        }
        out.extend(if entering { 0i32 } else { 2i32 }.to_be_bytes());
        out
    }

    #[test]
    fn fence_discovery_replays_the_entry_only_until_the_owner_enters_idle() {
        // Stock latefence frames 78 and 363. The observer may load after
        // the owner has crossed the edge but before the next state arrives.
        let mut entry = unhex(concat!(
            "45fe0be4463722000000000000000100247a6f6d6269652e61692e7374617465732e436c696d",
            "624f76657246656e63655374617465000000001001000773746172745f780000001fc101000a",
            "636f6c6c696461626c650500010005656e645f790000002dc70100076f7574636f6d65010007",
            "73756363657373010005656e645f780000001fc101000f7a6f6d6269655f6f6e5f666c6f6f72",
            "050001000773746172745f790000002dc80100036469722000000000010007636f756e746572",
            "050001000372756e05000100017a000000000001000a73686565745f726f7065050001000b73",
            "6f6c69645f666c6f6f72050101000773637261746368050001000a707265765f737461746521",
            "001a7a6f6d6269652e61692e7374617465732e49646c655374617465010006737072696e7405",
            "0000000001000f4576656e74436c696d6246656e6365000000000000",
        ));
        let mut idle = unhex(concat!(
            "45fe0be446371f5f00000000000001001a7a6f6d6269652e61692e7374617465732e49646c65",
            "537461746500000000000000000000000000",
        ));
        for packet in [&mut entry, &mut idle] {
            packet[12..14].copy_from_slice(&1_i16.to_be_bytes());
        }
        let mut game = two_players();
        let position = |bytes: &[u8]| {
            let [x, y, z] = nec_proto::player_state::PlayerLocomotionState::decode(bytes).unwrap().position;
            (x, y, z)
        };
        game.positions.insert(1, position(&entry));
        game.positions.insert(2, (8127.5, 11720.5, 0.0));
        game.health_sync.insert(1, [0; 3]);
        game.on_player_state(1, &entry);
        game.positions.insert(1, position(&idle));
        game.remote_players.remove(&(2, 1));
        game.outbox.clear();
        assert!(game.ensure_remote_player(2, 1));
        assert!(game.ensure_remote_player(2, 1));
        let states = of_kind(&game.outbox, PacketType::State);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].target, Target::Player(2));
        assert!(states[0].ordered_with_profile);
        assert_eq!(states[0].payload, entry);
        game.on_player_state(1, &idle);
        assert!(!game.active_climbs.contains_key(&1));
        game.remote_players.remove(&(2, 1));
        game.outbox.clear();
        assert!(game.ensure_remote_player(2, 1));
        assert!(of_kind(&game.outbox, PacketType::State).is_empty());
    }

    #[test]
    fn late_climb_observer_receives_current_prediction_with_original_entry_fields() {
        let mut game = two_players();
        let mut entry = unhex(concat!(
            "4627f47a4613024c00000000000001001b7a6f6d6269652e61692e7374617465732e436c696d625374617465",
            "0000000003010005636c696d620501010009646972656374696f6e270000000001000573706565641c3da3d70a",
            "00000001000e4576656e74436c696d62526f7065000000000000",
        ));
        entry[12..14].copy_from_slice(&1_i16.to_be_bytes());
        let [x, y, z] = nec_proto::player_state::PlayerLocomotionState::decode(&entry).unwrap().position;
        game.player_ready(1, (x, y, z));
        game.on_player_state(1, &entry);
        let mut motion = player_update(1, x + 0.1, y + 0.2);
        motion.extend([0; 19]);
        let mut expected = entry;
        for (prediction, height) in [(9, 0.7_f32), (11, 1.0), (12, 0.9), (10, 0.4), (0, 0.0)] {
            motion[2] = prediction;
            motion[11..15].copy_from_slice(&height.to_be_bytes());
            game.on_player_motion(PacketType::PlayerUpdateUnreliable, 1, &motion);
            if prediction != 0 {
                expected[..4].copy_from_slice(&(x + 0.1).to_be_bytes());
                expected[4..8].copy_from_slice(&(y + 0.2).to_be_bytes());
                expected[8..12].copy_from_slice(&height.to_be_bytes());
            }
            assert_eq!(game.active_climbs[&1].enter, expected);
        }
        game.positions.insert(2, (x + 1.0, y, z));
        game.remote_players.remove(&(2, 1));
        game.outbox.clear();
        assert!(game.ensure_remote_player(2, 1));
        let states = of_kind(&game.outbox, PacketType::State);
        assert_eq!(states.len(), 1);
        assert!(states[0].ordered_with_profile);
        assert_eq!(states[0].payload, expected);
    }

    #[test]
    fn late_fall_observer_receives_landing_and_idle_before_death_once() {
        check_late_fall(false);
    }

    #[test]
    fn disconnect_during_landing_finishes_the_pending_death_once() {
        check_late_fall(true);
    }

    fn check_late_fall(disconnect: bool) {
        let mut game = two_players();
        let mut entry = unhex(concat!(
            "45e2440046020200417a5fb100040100237a6f6d6269652e61692e7374617465732e506c6179",
            "657246616c6c696e6753746174650000000001010008636c696d62696e670500000000000000",
            "0000",
        ));
        let mut exit = unhex(concat!(
            "45e24400460202000000000000040100237a6f6d6269652e61692e7374617465732e506c6179",
            "657246616c6c696e675374617465000000000201000e6c616e64696e675f696d706163741c41",
            "4a6816010008636c696d62696e6705000000000000000002",
        ));
        let mut idle = unhex(concat!(
            "45e244004602020000000000000401001a7a6f6d6269652e61692e7374617465732e49646c65",
            "537461746500000000000000000000000000",
        ));
        for state in [&mut entry, &mut exit, &mut idle] {
            state[12..14].copy_from_slice(&1_i16.to_be_bytes());
        }
        let start = (7240.5, 8320.5, 16.0);
        assert!(game.player_ready(1, start));
        game.teleport_service_player(1, start);
        game.on_player_state(1, &entry);
        assert!(game.player_ready(2, (7238.5, 8320.5, 0.0)));
        game.remote_players.remove(&(2, 1));
        game.outbox.clear();
        assert!(game.ensure_remote_player(2, 1));
        assert_eq!(of_kind(&game.outbox, PacketType::State)[0].payload, entry);
        // The last motion can still be above the accepted landing square.
        game.positions.insert(1, (7240.5, 8320.5, 0.2));
        game.bite_rng = nec_game::loot::Rng::new(15);
        game.outbox.clear();
        game.on_player_state(1, &exit);
        game.on_player_state(1, &idle);
        game.on_player_state(1, &exit);
        assert_eq!(game.positions[&1], (7240.5, 8320.5, 0.0));
        assert!(game.pending_player_deaths.contains_key(&1));
        assert!(of_kind(&game.outbox, PacketType::PlayerDeath).is_empty());
        assert_eq!(of_kind(&game.outbox, PacketType::State).len(), 2);
        game.on_net_timed_action(peer(), 1, &action(7, "ISOpenCloseWindow", 2));
        assert!(game.timed.is_empty());
        assert_eq!(game.outbox.last().unwrap().payload, NetTimedAction::reject(7, 1).encode());
        let transfer = ItemTransaction {
            id: 8,
            state: TransactionState::Request,
            player: 1,
            entries: vec![TransactionEntry {
                item_id: 4_000_001,
                source: crate_container(),
                destination: ContainerId::PlayerInventory { player: 1 },
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        game.on_item_transaction(peer(), 1, &transfer.encode());
        assert_eq!(game.outbox.last().unwrap().payload, reject(8).encode());
        if disconnect {
            game.session_gone(1);
            assert!(!game.pending_player_deaths.contains_key(&1));
        }
        game.skew_ms = 1_010;
        game.tick();
        if !disconnect {
            assert!(game.dead.contains(&1));
        }
        assert!(!game.pending_player_deaths.contains_key(&1));
        let events: Vec<_> = game.outbox.iter().filter(|out| {
            out.target == Target::Player(2)
                && matches!(out.kind, PacketType::State | PacketType::PlayerDeath)
        }).collect();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].payload, exit);
        assert_eq!(events[1].payload, idle);
        assert_eq!(events[2].kind, PacketType::PlayerDeath);
        assert_eq!(of_kind(&game.outbox, PacketType::State).len(), 2);
        assert!(!game.fall_history.contains_key(&1));
    }

    #[test]
    fn falling_replay_is_ordered_and_sent_once_on_discovery() {
        let mut game = two_players();
        let mut entry = unhex(concat!(
            "45fe4c504637a9913eb5911100000100237a6f6d6269652e61692e7374617465732e506c61796572",
            "46616c6c696e6753746174650000000001010008636c696d62696e6705000000000000000000",
        ));
        entry[12..14].copy_from_slice(&1_i16.to_be_bytes());
        let p = nec_proto::player_state::PlayerLocomotionState::decode(&entry).unwrap().position;
        game.player_ready(1, (p[0], p[1], p[2]));
        game.positions.insert(2, (p[0] + 1.0, p[1], p[2]));
        game.outbox.clear();
        game.on_player_state(1, &entry);
        let states: Vec<_> = game.outbox.iter().filter(|packet| packet.target == Target::Player(2) && packet.kind == PacketType::State).collect();
        assert_eq!(states.len(), 1);
        assert!(states[0].ordered_with_profile);
        assert_eq!(states[0].payload, entry);
        game.remote_players.remove(&(2, 1));
        game.outbox.clear();
        assert!(game.ensure_remote_player(2, 1));
        let replay = game.outbox.iter().find(|packet| packet.kind == PacketType::State).unwrap();
        assert_eq!(replay.payload, entry);
        assert!(replay.ordered_with_profile);
        game.teleport_service_player(1, (10.0, 10.0, 0.0));
        game.remote_players.remove(&(2, 1));
        game.outbox.clear();
        assert!(game.ensure_remote_player(2, 1));
        assert!(!game.outbox.iter().any(|packet| packet.kind == PacketType::State));
    }

    #[test]
    fn wake_other_rechecks_sleep_and_relevance_before_the_stock_state_zero_reply() {
        let mut game = game();
        game.setup_m7_options("SleepAllowed=true", None, None).unwrap();
        game.player_ready(1, (60.5, 0.5, 0.));
        game.slots.insert(1, 0);
        for (id, name, x) in [(300, "sleeper", 61.5), (9, "witness", 62.5), (10, "far", 900.)] {
            game.prepare_character(id, name, 0, &[], &[], &[]).unwrap();
            game.player_ready(id, (x, 0.5, 0.));
            game.remote_players.insert((id, 300));
        }
        // Stock wakePlain, rewritten for owner slot zero and remote ID 300.
        let request = unhex(concat!(
            "370100000011495357616b654f74686572506c61796572000000000002",
            "0100096368617261637465720800010001000b6f74686572506c6179657208012cff"
        ));
        let begin = |game: &mut Game| {
            game.outbox.clear();
            game.on_net_timed_action(peer(), 1, &request);
            assert_eq!(game.outbox[0].payload, NetTimedAction::accept(55, 1, 600).encode());
            game.outbox.clear();
            game.timed[0].due_ms
        };
        let reject = NetTimedAction::reject(55, 1).encode();
        game.outbox.clear();
        game.on_net_timed_action(peer(), 1, &request);
        assert_eq!(game.outbox[0].payload, reject);
        assert!(game.timed.is_empty());
        game.bodies.get_mut(&300).unwrap().condition.asleep = true;
        let end = begin(&mut game);
        game.finish_after_animals(end - 1);
        assert!(game.bodies[&300].condition.asleep);
        game.positions.insert(1, (90., 0.5, 0.));
        game.finish_after_animals(end);
        assert!(game.bodies[&300].condition.asleep);
        assert!(of_kind(&game.outbox, PacketType::ObjectChange).is_empty());
        game.positions.insert(1, (60.5, 0.5, 0.));
        game.health_rules.sleep_allowed = false;
        let end = begin(&mut game);
        game.finish_after_animals(end);
        assert!(!game.bodies[&300].condition.asleep);
        game.health_rules.sleep_allowed = true;
        let changes = of_kind(&game.outbox, PacketType::ObjectChange);
        assert_eq!(changes.len(), 3);
        for id in [1, 9, 300] {
            assert!(changes.iter().any(|p| p.target == Target::Player(id)
                && p.payload == [1, 1, 44, 31]));
        }
        assert_eq!(game.outbox.last().unwrap().payload, reject);
        game.bodies.get_mut(&300).unwrap().condition.asleep = true;
        let end = begin(&mut game);
        game.forget_medical_life(300);
        game.finish_after_animals(end);
        assert!(game.timed.is_empty());
        assert!(game.bodies[&300].condition.asleep);
        assert!(of_kind(&game.outbox, PacketType::ObjectChange).is_empty());
    }

    #[test]
    fn chair_rest_keeps_the_stock_timer_until_exit_cancel_or_timeout() {
        let mut game = game();
        let pos = [10747.67, 9414.715, 0.];
        game.player_ready(1, (pos[0], pos[1], pos[2]));
        game.slots.insert(1, 0);
        // 42.23.0 stock chairPlain frame 319, character mapped to local slot 0.
        let request = unhex(concat!(
            "20010000000c495352657374416374696f6e00000000000301000963686172616374657208000000",
            "01000362656407010002000029fb000024c60001000d757365416e696d6174696f6e730501"
        ));
        let begin = |g: &mut Game| {
            g.outbox.clear();
            g.on_net_timed_action(peer(), 1, &request);
            assert_eq!(g.outbox[0].payload, NetTimedAction::accept(32, 1, 200_000).encode());
            g.timed[0].due_ms
        };
        let done = |g: &Game| of_kind(&g.outbox, PacketType::NetTimedAction)
            .iter().filter(|p| p.payload == NetTimedAction::done(32, 1).encode()).count();
        let first = begin(&mut game);
        game.finish_after_animals(first);
        assert_eq!(done(&game), 1);
        assert!(!game.player_seating.contains_key(&1));
        let seat = seating_state(1, pos, Some(Seating::Furniture), true);
        game.on_player_state(1, &seat);
        let first = begin(&mut game);
        game.finish_after_animals(first + 8_000);
        assert_eq!(done(&game), 0);
        game.on_player_state(1, &seating_state(1, pos, Some(Seating::Furniture), false));
        game.finish_after_animals(first + 8_100);
        assert_eq!(done(&game), 1);
        assert!(game.timed.is_empty());
        game.on_player_state(1, &seat);
        let first = begin(&mut game);
        game.stop_timed_actions(1, Some(32));
        game.finish_after_animals(first + 200_000);
        assert_eq!(done(&game), 0);
        let first = begin(&mut game);
        game.finish_after_animals(first + 200_000);
        assert_eq!(done(&game), 1);
        assert_eq!(game.player_seating[&1].kind(), Seating::Furniture);
        game.positions.insert(1, (10760., 9414., 0.));
        game.on_net_timed_action(peer(), 1, &request);
        assert_eq!(game.outbox.last().unwrap().payload, NetTimedAction::reject(32, 1).encode());
    }

    #[test]
    fn chair_replay_is_delivered_once_between_profile_and_movement_on_enter_discovery() {
        let mut game = two_players();
        game.player_ready(1, (60.5, 0.5, 0.0));
        let mut motion = player_update(1, 60.5, 0.5);
        motion.extend([0; 19]);
        game.latest_player_motion.insert(1, motion.clone());
        let chair = seating_state(1, [60.75, 0.625, 0.0], Some(Seating::Furniture), true);
        game.outbox.clear();
        game.on_player_state(1, &chair);
        assert_eq!(
            game.outbox
                .iter()
                .map(|packet| (packet.target, packet.kind, packet.ordered_with_profile))
                .collect::<Vec<_>>(),
            [
                (Target::Player(2), PacketType::ConnectedPlayer, false),
                (Target::Player(2), PacketType::PlayerRole, false),
                (Target::Player(2), PacketType::State, true),
                (Target::Player(2), PacketType::PlayerInjuries, true),
                (Target::Player(2), PacketType::PlayerUpdateReliable, true),
            ]
        );
        assert_eq!(game.outbox[2].payload, chair);
        assert_eq!(game.outbox[4].payload, motion);
        assert_eq!(game.player_seating[&1].kind(), Seating::Furniture);

        // Later transitions of an already visible actor follow the ordinary live relay.
        game.outbox.clear();
        game.on_player_state(1, &chair);
        assert_eq!(
            game.outbox,
            [Outgoing {
                target: Target::Player(2),
                kind: PacketType::State,
                payload: chair,
                ordered_with_profile: false
            }]
        );
    }

    #[test]
    fn chair_replay_follows_late_relevance_and_only_permitted_profile_refreshes() {
        let mut game = two_players();
        game.player_ready(1, (60.5, 0.5, 0.0));
        game.on_player_update(2, &player_update(2, 250.0, 0.5));
        game.prepare_character(3, "distant", 0, &[], &[], &[])
            .unwrap();
        game.on_player_update(3, &player_update(3, 260.0, 0.5));
        let chair = seating_state(1, [60.75, 0.625, 0.0], Some(Seating::Furniture), true);
        game.outbox.clear();
        game.on_player_state(1, &chair);
        assert!(game.outbox.is_empty());
        for requester in [1, 2, 3, 4] {
            game.on_player_data_request(requester, &1i16.to_be_bytes());
        }
        assert!(game.outbox.is_empty());

        let mut motion = player_update(2, 61.0, 0.5);
        motion.extend([0; 19]);
        game.on_player_motion(PacketType::PlayerUpdateUnreliable, 2, &motion);
        let check_baseline = |outbox: &[Outgoing]| {
            let owner_baseline: Vec<_> = outbox
                .iter()
                .filter(|packet| packet.target == Target::Player(2))
                .collect();
            assert_eq!(
                owner_baseline
                    .iter()
                    .map(|packet| packet.kind)
                    .collect::<Vec<_>>(),
                [
                    PacketType::ConnectedPlayer,
                    PacketType::PlayerRole,
                    PacketType::State,
                    PacketType::PlayerInjuries
                ]
            );
            assert!(owner_baseline[2].ordered_with_profile);
            assert_eq!(owner_baseline[2].payload, chair);
        };
        check_baseline(&game.outbox);

        for rejected in [
            seating_state(2, [60.5, 0.5, 0.0], Some(Seating::Furniture), false),
            seating_state(1, [200.0, 0.5, 0.0], Some(Seating::Furniture), false),
            seating_state(1, [60.5, 0.5, 0.0], Some(Seating::Ground), false),
        ] {
            game.on_player_state(1, &rejected);
        }
        game.outbox.clear();
        game.on_player_data_request(2, &1i16.to_be_bytes());
        check_baseline(&game.outbox);
    }

    #[test]
    fn chair_replay_clears_on_exit_ground_idle_teleport_disconnect_death_and_replacement() {
        let at = [60.5, 0.5, 0.0];
        let position = (at[0], at[1], at[2]);
        let seat = seating_state(1, at, Some(Seating::Furniture), true);
        let transitions: [(&str, fn(&mut Game, [f32; 3])); 7] = [
            ("furniture exit", |game, at| {
                game.on_player_state(1, &seating_state(1, at, Some(Seating::Furniture), false))
            }),
            ("ground enter", |game, at| {
                game.on_player_state(1, &seating_state(1, at, Some(Seating::Ground), true))
            }),
            ("idle enter", |game, at| {
                game.on_player_state(1, &seating_state(1, at, None, true))
            }),
            ("teleport", |game, [x, y, z]| {
                game.teleport_service_player(1, (x + 3.0, y, z));
            }),
            ("disconnect", |game, _| game.session_gone(1)),
            ("death", |game, _| game.kill_player(1, 7, 0.0)),
            ("replacement", |game, at| {
                game.prepare_character(1, "replacement", 0, &[], &[], &[])
                    .unwrap();
                game.player_ready(1, (at[0], at[1], at[2]));
            }),
        ];
        for (name, transition) in transitions {
            let mut game = two_players();
            game.player_ready(1, position);
            game.on_player_state(1, &seat);
            assert_eq!(game.player_seating[&1].kind(), Seating::Furniture);
            transition(&mut game, at);
            assert_eq!(
                game.player_seating.get(&1).map(PlayerSeating::kind),
                (name == "ground enter").then_some(Seating::Ground),
                "{name}"
            );
            game.outbox.clear();
            game.on_player_data_request(2, &1i16.to_be_bytes());
            if !matches!(name, "disconnect" | "death") {
                assert!(
                    game.outbox
                        .iter()
                        .any(|packet| packet.kind == PacketType::ConnectedPlayer),
                    "{name}"
                );
            }
            assert!(
                of_kind(&game.outbox, PacketType::State).is_empty(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_player_update_sets_the_position_and_the_range_is_the_grid_width_over_two_plus_two() {
        let game = two_players();
        let connections = game.zombie_connections();
        let ids: Vec<i16> = connections.iter().map(|c| c.id).collect();
        assert_eq!(ids, [1, 2]);
        assert_eq!(
            (connections[1].players[0].x, connections[1].players[0].y),
            (60.0, 0.0)
        );
        // Grid width 19: 19 / 2 + 2 = 11.
        assert_eq!(connections[0].relevant_range, 11);
        // The decoder reads the same bytes.
        let position = PlayerPosition::decode(&player_update(2, 60.0, 0.0)).unwrap();
        assert_eq!((position.player, position.x), (2, 60.0));
    }

    #[test]
    fn with_no_zombies_nothing_is_sent_and_an_empty_client_update_is_harmless() {
        let mut game = two_players();
        game.tick();
        assert!(game.outbox.is_empty());
        game.on_zombie_packet(
            PacketType::ZombieSimulationUnreliable,
            1,
            &ZombieSimulation(vec![]).encode(),
        );
        game.on_zombie_packet(PacketType::ZombieRequest, 1, &IdList(vec![]).encode());
        game.tick();
        assert!(game.outbox.is_empty());
    }

    fn open_chunk(intensity: u8) -> nec_world::Chunk {
        nec_world::Chunk {
            wilderness: false,
            squares: (0..8)
                .flat_map(|x| {
                    (0..8).map(move |y| nec_world::ChunkSquare {
                        x,
                        y,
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
                    })
                })
                .collect(),
            unresolved: 0,
            intensity,
        }
    }

    #[test]
    fn population_cells_keep_their_first_visit_age_across_later_streaming_and_restart() {
        let mut game = game();
        let population = nec_game::population::Population {
            sandbox: nec_game::population::Sandbox::parse(
                "VERSION = 6,\nZombies = 4,\nZombieConfig = {\nPopulationMultiplier = 1.0,\nPopulationStartMultiplier = 0.5,\nPopulationPeakMultiplier = 1.5,\nPopulationPeakDay = 3,\n},",
            ),
            ..Default::default()
        };
        let chunk = open_chunk(10);
        game.world_age = 0.0;
        assert_eq!(game.spawn_chunk_zombies(&population, 0, 0, &chunk), 5);
        game.world_age = 36.0;
        assert_eq!(game.spawn_chunk_zombies(&population, 1, 0, &chunk), 5);
        assert_eq!(game.spawn_chunk_zombies(&population, 32, 0, &chunk), 10);
        game.world_age = 72.0;
        assert_eq!(game.spawn_chunk_zombies(&population, 64, 0, &chunk), 15);

        let mut restarted = Game::new(game.inventory);
        restarted.load_ordinary_zombies().unwrap();
        restarted.load_population_history().unwrap();
        restarted.world_age = 100.0;
        assert_eq!(restarted.spawn_chunk_zombies(&population, 2, 0, &chunk), 5);
        assert_eq!(restarted.spawn_chunk_zombies(&population, 33, 0, &chunk), 10);
        assert_eq!(restarted.spawn_chunk_zombies(&population, 65, 0, &chunk), 15);
    }

    #[test]
    fn room_only_spawn_guard_preserves_zombies_in_the_next_room() {
        let media = nec_game::find_media_dir().unwrap();
        let mut data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 1));
        game.set_world(data.world.clone());
        let (x, y) = (10638, 10267);
        let room = data.world.room_id_at(x, y, 0).unwrap();
        let bounds = data.world.building_bounds_at(x, y, 0).unwrap();
        let (other_x, other_y) = (bounds.0..=bounds.2)
            .flat_map(|x| (bounds.1..=bounds.3).map(move |y| (x, y)))
            .find(|&(x, y)| data.world.room_id_at(x, y, 0).is_some_and(|id| id != room))
            .expect("the test building has a second room");
        for (id, x, y) in [(1, x, y), (2, other_x, other_y)] {
            game.zombies.insert(nec_proto::zombie::ZombiePacket::new(id, x as f32 + 0.5, y as f32 + 0.5));
        }
        assert_eq!(game.player_spawned_at(9, 3, Some(bounds), Some((x, y, 0))), 1);
        assert!(game.spawn_refused(x, y, 0));
        assert!(!game.spawn_refused(other_x, other_y, 0));
        assert!(game.zombies.contains(2));
        // The upper level can be inside the horizontal bounds without
        // belonging to the spawn building.
        let mut above = nec_proto::zombie::ZombiePacket::new(3, x as f32 + 0.5, y as f32 + 0.5);
        above.z = Some(7);
        game.zombies.insert(above);
        assert_eq!(game.player_spawned_at(9, 2, Some(bounds), Some((x, y, 0))), 1);
        assert!(game.spawn_refused(other_x, other_y, 0));
        assert!(!game.spawn_refused(x, y, 7));
        assert!(game.zombies.contains(3));

        game.player_spawned_at(9, 4, Some(bounds), Some((x, y, 0)));
        data.spawn_regions = vec![nec_game::SpawnRegionData {
            name: "Fixture".into(),
            file: String::new(),
            points: vec![("unemployed".into(), vec![(f64::from(x), f64::from(y), 0.0)])],
        }];
        game.set_spawn_buildings(&data);
        game.zombies.insert(nec_proto::zombie::ZombiePacket::new(4, other_x as f32 + 0.5, other_y as f32 + 0.5));
        game.prepare_character(9, "registered-spawn", 0, &[], &[], &[]).unwrap();
        let spawn = (x as f32 + 0.5, y as f32 + 0.5, 0.0);
        assert!(game.player_ready(9, spawn));
        assert!(game.zombies.contains(4));
        let connections = game.zombie_connections();
        game.zombies.tick(game.now_ms(), &connections);
        assert_eq!(game.zombies.owner_of(4), Some(9));
        game.prepare_character(10, "warm-registered-spawn", 0, &[], &[], &[]).unwrap();
        assert!(game.player_ready(10, spawn));
        assert!(!game.zombies.contains(4));
        assert!(game.zombies.contains(3));
        assert!(!game.spawn_refused(other_x, other_y, 0));
    }

    #[test]
    fn authored_zombie_population_uses_squares_with_supporting_terrain() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 1));
        game.set_world(data.world.clone());

        let tiles = data.world.tiles();
        let terrain = data.world.chunk(1329, 1283).unwrap();
        let floor = terrain
            .squares
            .iter()
            .flat_map(|square| &square.sprites)
            .copied()
            .find(|&sprite| tiles.is_floor(sprite))
            .unwrap();
        let mut chunk = open_chunk(2);
        for square in &mut chunk.squares {
            square.sprites.clear();
        }
        let population = nec_game::population::Population::default();
        assert_eq!(game.spawn_chunk_zombies(&population, 1329, 1283, &chunk), 0);

        chunk.squares[0].sprites.push(floor);
        assert_eq!(game.spawn_chunk_zombies(&population, 1330, 1283, &chunk), 8);
        assert!(game.zombies.ordinary_ids().into_iter().all(|id| {
            let zombie = game.zombies.packet(id).unwrap();
            (zombie.x, zombie.y) == (10640.5, 10264.5)
        }));

        chunk.squares[0].sprites.clear();
        game.commit_topology((10648, 10264, 0), vec![topology::Object {
            id: 1,
            name: "Wooden Floor".into(),
            sprite: floor,
            health: 100,
            max_health: 100,
            form: topology::Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
        }], &[], vec![]).unwrap();
        assert_eq!(game.spawn_chunk_zombies(&population, 1331, 1283, &chunk), 8);
    }

    #[test]
    fn a_served_chunk_is_populated_once_with_unique_ids_and_the_next_tick_lists_them() {
        let mut game = two_players();
        let population = nec_game::population::Population::default();
        // Chunk (7, 0) covers x 56..64: nearest to player 2 at (60, 0).
        assert!(game.chunk_needs_zombies(7, 0));
        let made = game.spawn_chunk_zombies(&population, 7, 0, &open_chunk(2));
        assert_eq!(made, 8, "intensity 2 times the default Zombies 4");
        assert_eq!(game.zombies.len(), 8);
        assert!(!game.chunk_needs_zombies(7, 0));
        // Serving the chunk again makes nobody more.
        assert_eq!(
            game.spawn_chunk_zombies(&population, 7, 0, &open_chunk(2)),
            0
        );
        // A second chunk adds more, with ids that do not repeat.
        game.spawn_chunk_zombies(&population, 7, 1, &open_chunk(1));
        assert_eq!(game.zombies.len(), 12);
        game.tick();
        let lists = of_kind(&game.outbox, PacketType::ZombieList);
        assert_eq!(lists.len(), 1, "one connection is in range");
        assert_eq!(lists[0].target, Target::Player(2));
        let ids = IdList::decode(&lists[0].payload).unwrap().0;
        assert_eq!(ids.len(), 12);
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 12);
        // And the state came with the list, in the same pass.
        let syncs = of_kind(&game.outbox, PacketType::ZombieSynchronizationReliable);
        assert_eq!(syncs.len(), 1);
        let body = ZombieSynchronization::decode(&syncs[0].payload).unwrap();
        assert_eq!(body.zombies.len(), 12);
    }

    #[test]
    fn the_population_stops_when_the_ids_run_out() {
        let mut game = two_players();
        let population = nec_game::population::Population::default();
        // 255 intensity times 4 is 1020 a chunk: 33 chunks pass the 32 768 ids there are.
        let mut total = 0;
        for chunk in 0..40 {
            total += game.spawn_chunk_zombies(&population, chunk, 0, &open_chunk(255));
        }
        assert_eq!(total, nec_game::zombies::MAX_LIVE_ZOMBIES);
        assert_eq!(game.zombies.len(), nec_game::zombies::MAX_LIVE_ZOMBIES);
    }

    #[test]
    fn a_new_zombie_is_listed_to_its_nearest_player_only() {
        let mut game = two_players();
        game.zombies.insert(ZombiePacket::new(7, 50.0, 0.0));
        game.tick();
        let lists = of_kind(&game.outbox, PacketType::ZombieList);
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].target, Target::Player(2));
        assert_eq!(IdList::decode(&lists[0].payload).unwrap(), IdList(vec![7]));
        // Nothing more on the next tick.
        game.outbox.clear();
        game.tick();
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn a_request_is_answered_with_one_synchronization_and_the_owner_is_unchanged() {
        let mut game = two_players();
        game.zombies.insert(ZombiePacket::new(7, 50.0, 0.0));
        game.tick();
        game.outbox.clear();
        let owner = game.zombies.owner_of(7);
        let request = IdList(vec![7, 500]).encode();
        let (tx, rx) = std::sync::mpsc::channel();
        game.after_commit(rx, |_, result| result.unwrap());
        tx.send(Ok(())).unwrap();
        game.before_game_packet(1, PacketType::ZombieRequest, &request);
        game.on_zombie_packet(PacketType::ZombieRequest, 1, &request);
        assert!(game.pending_publication.is_some());
        assert!(!game.resolve_world_writes(true));
        let syncs = of_kind(&game.outbox, PacketType::ZombieSynchronizationReliable);
        assert_eq!(syncs.len(), 1);
        assert_eq!(syncs[0].target, Target::Player(1));
        let body = ZombieSynchronization::decode(&syncs[0].payload).unwrap();
        assert!(body.has_neighbor_player, "player 2 is 60 squares away");
        assert_eq!(body.zombies.len(), 1);
        assert_eq!(body.zombies[0].id, 7);
        assert_eq!(game.zombies.owner_of(7), owner, "a request grants nothing");
        assert!(of_kind(&game.outbox, PacketType::ZombieList).is_empty());
    }

    #[test]
    fn player_preferences_survive_sqlite_reopen_without_transient_counters() {
        use nec_proto::table::{self, Value::*};
        let path = std::env::temp_dir().join(format!(
            "necrod-prefs-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let open = || {
            Game::new(Inventory::new(
                Box::new(nec_game::fixtures::FakeMap),
                Box::new(nec_persist::SqliteStore::open(&path).unwrap()),
                nec_game::fixtures::catalog(),
                LootTables::default(),
                1,
            ))
        };
        let mut fields = vec![
            (Text("hotbar".into()), Table(vec![(Number(1.), Text("Back".into()))])),
            (Text("recipeFavourite:Composter".into()), Bool(true)),
            (Text("itemUnwanted:Base.Hammer".into()), Bool(false)),
            (Text("strengthMod".into()), Number(123.)),
        ];
        let mut msg = vec![2, 0, 1, 1];
        table::write_save(&fields, &mut msg);
        fields.pop();
        {
            let mut game = open();
            let desc = nec_proto::default_survivor_desc("peer", "");
            for (id, name, slot) in [(1, "peer", 0), (2, "peer", 1), (3, "other", 0)] {
                game.prepare_character(id, name, slot, &[], &desc, &[]).unwrap();
                game.player_ready(id, (10.5, 10.5, 0.));
            }
            game.on_player_object_data(3, &msg);
            assert!(game.saved_player_preferences(1).is_none());
            game.on_player_object_data(1, &msg);
            game.on_player_object_data(1, &msg[..msg.len() - 1]);
            for id in 1..=3 {
                game.session_gone(id);
            }
        }
        {
            let mut game = open();
            let player = game.resume_profile(8, "peer", 0).unwrap();
            let wire = player.encode();
            assert_eq!(wire[26], 1);
            let mut reader = nec_proto::Reader::new(&wire[27..]);
            assert_eq!(table::read(&mut reader).unwrap(), fields);
            assert_eq!(reader.u8().unwrap(), 1);
            assert_eq!(reader.take(player.descriptor.len()).unwrap(), player.descriptor);
            for (id, name, slot) in [(9, "peer", 1), (10, "other", 0)] {
                assert_eq!(game.resume_profile(id, name, slot).unwrap().encode()[26], 0);
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn stock_hotbar_metadata_reaches_only_nearby_peers_of_the_owner() {
        let mut game = two_players();
        game.prepare_character(3, "distant", 0, &[], &[], &[]).unwrap();
        game.on_player_update(3, &player_update(3, 500.0, 0.0));
        game.outbox.clear();
        // 42.23.0 stock co-op frames 3116 and 3119, substituting the online ID.
        let mut body = unhex(concat!(
            "0200000100000005000006686f746261720200000003013ff00000000000000000044261636b01400000",
            "000000000000000d536d616c6c42656c744c65667401400800000000000000000e536d616c6c42656c74",
            "526967687400000f737472656e677468557054696d657201c0e865000000000000000b737472656e6774",
            "684d6f6401000000000000000000000e6669746e657373557054696d657201c0e865000000000000000a",
            "6669746e6573734d6f64010000000000000000",
        ));
        body[2] = 1;
        game.on_player_object_data(2, &body);
        game.on_player_object_data(1, &body[..body.len()-1]);
        game.on_player_object_data(1, &[body.as_slice(), &[0]].concat());
        assert!(game.outbox.is_empty());
        game.on_player_object_data(1, &body);
        let sent = of_kind(&game.outbox, PacketType::ObjectModData);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].target, Target::Player(2));
        assert_eq!(sent[0].payload, body);

        // The native recipe and inventory callbacks send their flags with
        // any existing hotbar, including explicit false when clearing.
        let mut reader = nec_proto::Reader::new(&body[4..]);
        let mut fields = nec_proto::table::read(&mut reader).unwrap();
        let send = |game: &mut Game, owner, fields: &nec_proto::table::Table| {
            let mut msg = vec![2, 0, 1, 1];
            nec_proto::table::write(fields, &mut msg);
            game.outbox.clear();
            game.on_player_object_data(owner, &msg);
            msg
        };
        use nec_proto::table::Value::{Bool, Text};
        for enabled in [true, false] {
            fields.push((Text("recipeFavourite:Composter".into()), Bool(enabled)));
            fields.push((Text("itemUnwanted:Base.Hammer".into()), Bool(enabled)));
            send(&mut game, 2, &fields);
            assert!(game.outbox.is_empty());
            let expected = send(&mut game, 1, &fields);
            let sent = of_kind(&game.outbox, PacketType::ObjectModData);
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].target, Target::Player(2));
            assert_eq!(sent[0].payload, expected);
            fields.truncate(fields.len() - 2);
        }
        for (name, value) in [
            ("itemUnwanted:", Bool(true)),
            ("recipeFavourite:Composter", Text("true".into())),
            ("unrelated", Bool(true)),
        ] {
            fields.push((Text(name.into()), value));
            send(&mut game, 1, &fields);
            assert!(game.outbox.is_empty());
            fields.pop();
        }
    }

    #[test]
    fn peer_metadata_replaces_the_local_slot_and_checks_lengths() {
        use PacketType::{SyncEquippedRadioFreq as Radio, SyncPerks as Perks};
        let mut game = two_players();
        game.outbox.clear();
        // Stock 42.23 join frame 11859 and empty radio relay 11866.
        let perks = [0, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 5];
        for (kind, body) in [
            (Perks, perks.as_slice()),
            (Radio, &[0, 0, 0, 0, 0]),
            (Radio, &[0, 0, 0, 0, 2, 0, 1, 0, 2, 0, 1, 0, 3]),
        ] {
            game.on_peer_metadata(kind, 2, body);
            let sent = game.outbox.pop().unwrap();
            assert_eq!(sent.target, Target::OthersOfPlayer(2));
            assert_eq!(sent.kind, kind);
            assert_eq!(&sent.payload[..2], &2_i16.to_be_bytes());
            assert_eq!(&sent.payload[2..], &body[1..]);
            assert_eq!(kind.reliability(), nec_proto::Reliability::Reliable);
            game.on_peer_metadata(kind, 2, &body[..body.len() - 1]);
            game.on_peer_metadata(kind, 2, &[body, &[0]].concat());
            game.on_peer_metadata(kind, 2, &[&[1], &body[1..]].concat());
        }
        game.on_peer_metadata(Radio, 2, &[0, 255, 255, 255, 255]);
        game.on_peer_metadata(Radio, 2, &[0, 127, 255, 255, 255]);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn the_owners_update_is_relayed_to_the_other_player_with_its_reliability() {
        let mut game = two_players();
        let mut original = ZombiePacket::new(7, 50.0, 0.0);
        original.health = 1500;
        game.zombies.insert(original);
        game.tick();
        game.outbox.clear();
        let mut moved = ZombiePacket::new(7, 52.0, 1.0);
        moved.health = 1500;
        for (kind, relay) in [
            (
                PacketType::ZombieSimulationUnreliable,
                PacketType::ZombieSynchronizationUnreliable,
            ),
            (
                PacketType::ZombieSimulationReliable,
                PacketType::ZombieSynchronizationReliable,
            ),
        ] {
            game.on_zombie_packet(kind, 2, &ZombieSimulation(vec![moved.clone()]).encode());
            let relayed = of_kind(&game.outbox, relay);
            assert_eq!(relayed.len(), 1, "{kind:?}");
            assert_eq!(
                relayed[0].target,
                Target::Player(1),
                "never back to the owner"
            );
            let body = ZombieSynchronization::decode(&relayed[0].payload).unwrap();
            assert_eq!(body.zombies, [moved.clone()]);
            game.outbox.clear();
        }
    }

    #[test]
    fn an_update_from_a_player_that_does_not_own_the_zombie_is_not_relayed() {
        let mut game = two_players();
        game.zombies.insert(ZombiePacket::new(7, 50.0, 0.0));
        game.tick();
        game.outbox.clear();
        game.on_zombie_packet(
            PacketType::ZombieSimulationReliable,
            1,
            &ZombieSimulation(vec![ZombiePacket::new(7, 0.0, 0.0)]).encode(),
        );
        assert!(game.outbox.is_empty());
        assert_eq!(game.zombies.stats.not_owner_updates, 1);
    }

    #[test]
    fn a_disconnect_gives_the_zombies_to_the_player_that_is_left() {
        let mut game = two_players();
        game.zombies.insert(ZombiePacket::new(7, 50.0, 0.0));
        game.tick();
        assert_eq!(game.zombies.owner_of(7), Some(2));
        game.outbox.clear();
        game.session_gone(2);
        game.tick();
        let lists = of_kind(&game.outbox, PacketType::ZombieList);
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].target, Target::Player(1));
        assert_eq!(game.zombies.owner_of(7), Some(1));
    }

    #[test]
    fn packets_a_client_may_not_send_or_cannot_be_decoded_are_dropped() {
        let mut game = two_players();
        game.zombies.insert(ZombiePacket::new(7, 50.0, 0.0));
        game.tick();
        game.outbox.clear();
        // A client has no business sending a list, a delete or a control packet.
        game.on_zombie_packet(PacketType::ZombieList, 1, &IdList(vec![7]).encode());
        game.on_zombie_packet(
            PacketType::ZombieDeleteOnClient,
            1,
            &IdList(vec![7]).encode(),
        );
        // Garbage.
        game.on_zombie_packet(PacketType::ZombieSimulationReliable, 1, &[0x7f, 0xff, 1]);
        game.on_zombie_packet(PacketType::ZombieRequest, 1, &[1]);
        assert!(game.outbox.is_empty());
        assert_eq!(game.zombies.owner_of(7), Some(2));
    }

    #[test]
    fn ordinary_drop_batch_uses_separate_surface_offsets_and_keeps_saved_headings() {
        let mut game = game();
        let source = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor { x: 12, y: 10, z: 0, squares: vec![] };
        let mut entries = Vec::new();
        for item_id in [4_100_000, 4_100_001] {
            let mut item = nec_proto::item::ItemRecord::plain(7, item_id);
            item.set_world_rotation([10.0, 20.0, 90.0]).unwrap();
            game.inventory.insert_item(&source, item).unwrap();
            entries.push(TransactionEntry { item_id, source: source.clone(), destination: floor.clone() });
        }
        let request = ItemTransaction {
            id: 1, state: TransactionState::Request, player: 1, entries,
            extra: None, direction: None, duration: None, offset: None,
        };
        game.on_item_transaction(peer(), 1, &request.encode());
        game.skew_ms = 60_000;
        game.tick();
        let items = game.inventory.floor_items_at((12, 10, 0));
        assert_eq!(items.len(), 2);
        assert_ne!(items[0].offset, items[1].offset);
        let updates: Vec<_> = game.outbox.iter()
            .filter(|out| out.kind == PacketType::AddItemToMap)
            .map(|out| nec_proto::world_item::AddItemToMap::decode(&out.payload).unwrap().object)
            .collect();
        assert_eq!(updates.len(), 2);
        for (ground, update) in items.iter().zip(updates) {
            let (x, y, z) = ground.offset;
            assert!((0.0..1.0).contains(&x) && (0.0..1.0).contains(&y));
            assert_eq!(z, 0.0);
            assert_eq!(ground.offset, (update.xoff, update.yoff, update.zoff));
            let mut expected = nec_proto::item::ItemRecord::plain(7, ground.record.id());
            expected.set_world_rotation([0.0, 0.0, 90.0]).unwrap();
            assert_eq!(ground.record, expected);
            assert_eq!(update.item, expected);
        }
    }

    #[test]
    fn world_item_removal_waits_for_cell_reentry_and_keeps_shared_indices() {
        let mut game = game();
        game.sandbox.world_item_removal_list = "Base.Item7".into();
        game.positions.insert(1, (12., 10., 0.));
        game.update_loaded_server_cells();
        let at = (12, 10, 0);
        game.inventory.drop_on_ground(12, 10, 0, nec_game::fixtures::plain(7, 101), (0., 0., 0.)).unwrap();
        game.inventory.set_food_clock(99., 3);
        game.prepare_floor_items(1, 1).unwrap();
        assert_eq!(game.inventory.floor_items_at(at).len(), 1);
        game.positions.clear();
        game.update_loaded_server_cells();
        game.positions.insert(1, (12., 10., 0.));
        game.update_loaded_server_cells();
        assert!(game.inventory.floor_items_at(at).is_empty());
    }

    #[test]
    fn a_drop_and_a_pickup_reach_every_client_as_add_item_to_map_and_remove_item_from_square() {
        let mut game = game();
        let item = nec_proto::item::ItemRecord::plain(7, 4_100_000);
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 1 }, item.clone())
            .unwrap();
        let floor = ContainerId::Floor {
            x: 12,
            y: 10,
            z: 0,
            squares: Vec::new(),
        };
        let transaction = |id, source: ContainerId, destination: ContainerId| ItemTransaction {
            id,
            state: TransactionState::Request,
            player: 1,
            entries: vec![TransactionEntry {
                item_id: 4_100_000,
                source,
                destination,
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: Some((0.5, 0.25, 0.0)),
        };
        game.on_item_transaction(
            peer(),
            1,
            &transaction(1, ContainerId::PlayerInventory { player: 1 }, floor.clone()).encode(),
        );
        game.skew_ms = 60_000;
        game.tick();
        // To everyone near, not just the player: that is how a third party sees it.
        let add = game
            .outbox
            .iter()
            .find(|out| out.kind == PacketType::AddItemToMap)
            .expect("AddItemToMap queued");
        assert_eq!(add.target, Target::Near);
        let decoded = nec_proto::world_item::AddItemToMap::decode(&add.payload).unwrap();
        assert_eq!((decoded.x, decoded.y, decoded.z), (12, 10, 0));
        assert_eq!(decoded.object_index, 2, "after the floor and the crate");
        assert!(decoded.is_world_object && !decoded.is_special_object);
        assert_eq!(decoded.object.item, item, "the exact item bytes");
        assert!(decoded.object.drop_time > 0.0);
        let saved = game.inventory.floor_items_at((12, 10, 0));
        assert_eq!(Some(decoded.object.drop_time), saved[0].drop_time);
        assert_eq!(decoded.object.xoff, 0.5);
        game.outbox.clear();
        game.skew_ms = 120_000;
        game.on_item_transaction(
            peer(),
            1,
            &transaction(2, floor, ContainerId::PlayerInventory { player: 1 }).encode(),
        );
        game.skew_ms = 400_000;
        game.tick();
        let remove = game
            .outbox
            .iter()
            .find(|out| out.kind == PacketType::RemoveItemFromSquare)
            .expect("RemoveItemFromSquare queued");
        assert_eq!(remove.target, Target::Near);
        assert_eq!(
            inventory::decode_remove_item_from_square(&remove.payload).unwrap(),
            (12, 10, 0, 2),
            "the same index the drop announced"
        );
    }

    #[test]
    fn a_player_cannot_move_items_out_of_someone_elses_inventory() {
        let mut game = game();
        game.inventory.player_joined(2, "mallory", 0);
        let request = ItemTransaction {
            id: 1,
            state: TransactionState::Request,
            player: 2,
            entries: vec![TransactionEntry {
                item_id: 5,
                source: ContainerId::PlayerInventory { player: 1 },
                destination: crate_container(),
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        game.on_item_transaction(peer(), 2, &request.encode());
        let reply = &game.outbox[0];
        assert_eq!(reply.kind, PacketType::ItemTransaction);
        assert_eq!(reply.payload, [1, 0], "rejected: id 1, state Reject");
    }

    #[test]
    fn a_request_for_a_container_is_answered_to_the_asker() {
        let mut game = game();
        let request = RequestItemsForContainer {
            player: 1,
            container: crate_container(),
        };
        game.on_request_items(peer(), 1, &request.encode());
        let sent = &game.outbox[0];
        assert_eq!(sent.kind, PacketType::AddInventoryItemToContainer);
        assert_eq!(
            &sent.payload[..sent.payload.len() - 2],
            crate_container().encode()
        );
        // The first opening is told to everyone; a second only to the asker.
        assert_eq!(sent.target, Target::Near);
        game.on_request_items(peer(), 1, &request.encode());
        assert_eq!(game.outbox[1].target, Target::Peer(peer()));
    }

    #[test]
    fn nobody_can_open_another_players_inventory() {
        let mut game = game();
        let request = RequestItemsForContainer {
            player: 2,
            container: ContainerId::PlayerInventory { player: 1 },
        };
        game.on_request_items(peer(), 2, &request.encode());
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn garbage_is_logged_not_fatal() {
        let mut game = game();
        game.on_item_transaction(peer(), 1, &[1]);
        game.on_request_items(peer(), 1, &[0xff, 0xff]);
        game.on_chunk_object_state_request(peer(), &[0, 0, 0, 9]);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn a_chunk_with_object_state_gets_a_response_and_an_empty_one_does_not() {
        let mut game = game();
        let request = inventory::encode_chunk_object_state_request(&[(1, 1)]);
        game.on_chunk_object_state_request(peer(), &request);
        assert!(game.outbox.is_empty(), "no state: the packet is not sent");
        object_state::set_door(game.inventory.store_mut(), (8, 8, 0), 1, true, false).unwrap();
        game.on_chunk_object_state_request(peer(), &request);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].kind, PacketType::ChunkObjectStateResponse);
    }

    fn bite(zombie: i16, target: i16, outcome: &str) -> Vec<u8> {
        nec_proto::lifecycle::ZombieHit {
            zombie,
            kind: 2,
            character_flags: 0,
            character_reaction: String::new(),
            player_reaction: String::new(),
            zombie_reaction: String::new(),
            zombie_flags: 0,
            attack_outcome: outcome.into(),
            attack_position: "front".into(),
            target,
            target_character_flags: 0,
            bite_flags: if outcome == "success" { 2 } else { 4 },
            hit_direction: 1.0,
            hit_reaction: "Bite".into(),
            body_part: 0,
        }
        .encode()
    }

    fn bite_on(zombie: i16, target: i16, part: i8) -> Vec<u8> {
        let mut hit =
            nec_proto::lifecycle::ZombieHit::decode(&bite(zombie, target, "success")).unwrap();
        hit.body_part = part;
        hit.encode()
    }

    /// A game with zombie 7 owned by player 1 and both players alive and dressed.
    fn biting_game() -> Game {
        let mut game = two_players();
        game.zombies
            .insert(nec_proto::zombie::ZombiePacket::new(7, 1.0, 1.0));
        game.zombies.zombie_mut(7).unwrap().owner = Some(1);
        game
    }

    #[test]
    fn carried_food_death_saves_the_packet_record_and_closes_carry_atomically() {
        use nec_proto::{classes::FoodTail, item::ItemRecord, lifecycle::PlayerDeath};

        let mut world = nec_game::fixtures::World::new();
        world.inventory.set_food_clock(2.0, 3);
        let id = world.give_player(ItemRecord::fresh_food(
            9,
            0,
            &FoodTail {
                age: 1.0,
                ..Default::default()
            },
        ));
        let marker = nec_persist::Key::Meta(format!("m6:carried_food:{id}"));
        world.fail_next_store_commit();
        let mut game = Game::new(world.inventory);
        game.positions.insert(1, (11.5, 10.5, 0.0));
        game.world_age = 14.0;
        let before = game.inventory.player_inventory(1).unwrap();
        game.kill_player(1, 7, 1.0);
        assert!(game.pending_player_deaths.contains_key(&1));
        assert!(of_kind(&game.outbox, PacketType::PlayerDeath).is_empty());
        assert_eq!(game.inventory.player_inventory(1).unwrap(), before);
        assert!(game.inventory.store().get(&marker).is_some());
        assert_eq!(health::load_world_age(&game.inventory), 2.0);

        game.skew_ms += CORPSE_SAVE_RETRY_MS;
        game.tick();
        let pending = of_kind(&game.outbox, PacketType::PlayerDeath);
        assert_eq!(pending.len(), 1);
        let (death, contents) = PlayerDeath::decode_with_inventory(&pending[0].payload).unwrap();
        assert!(!game.pending_player_deaths.contains_key(&1));
        let corpse = ContainerId::DeadBody {
            x: 11,
            y: 10,
            z: 0,
            index: death.index,
        };
        let stored = game.inventory.items_in(&corpse).unwrap();
        assert_eq!(stored, contents.container.items);
        assert_eq!(stored[0].id(), id);
        let food = stored[0].food().unwrap();
        assert_eq!((food.age, food.last_aged), (1.5, 14.0));
        assert!(game.inventory.store().get(&marker).is_none());
        assert_eq!(health::load_world_age(&game.inventory), 14.0);
    }

    #[test]
    fn climbing_death_uses_the_supporting_square_for_packet_and_loot() {
        let mut game = two_players();
        assert_eq!(game.player_death_height(8137.5, 11754.5, 1.59), 1.59);
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        game.set_world(data.world.clone());
        assert_eq!(game.player_death_height(10747.5, 9416.5, 1.6), 1.0);
        for (player, x, z) in [(1, 8137.539, 1.59), (2, 8135.539, 0.58)] {
            game.positions.insert(player, (x, 11754.599, z));
            game.active_climbs.insert(player, ActiveClimb {
                kind: ActiveClimbKind::Vertical(VerticalClimb::Up),
                enter: Vec::new(),
            });
            game.outbox.clear();
            game.kill_player_with_pose(player, (-1, 0), 0.0, true);
            let packets = of_kind(&game.outbox, PacketType::PlayerDeath);
            assert_eq!(packets.len(), 1);
            let (death, _) = nec_proto::lifecycle::PlayerDeath::decode_with_inventory(
                &packets[0].payload,
            ).unwrap();
            assert_eq!(death.position, [x, 11754.599, 0.0]);
            assert!(death.fall_on_front);
            assert_eq!(game.death_squares[&player], (x as i32, 11754, 0));
            assert_eq!(game.inventory.corpses_on(x as i32, 11754, 0), 1);
            assert_eq!(game.inventory.corpses_on(x as i32, 11754, 1), 0);
            assert!(!game.active_climbs.contains_key(&player));
        }
    }

    #[test]
    fn the_death_chain_runs_once_in_order_and_takes_the_player_out_of_ownership() {
        let mut game = biting_game();
        let item = nec_proto::item::ItemRecord::plain(7, 4_000_006);
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 2 }, item.clone())
            .unwrap();
        game.kill_player(2, 7, 1.0);
        game.kill_player(2, 7, 1.0);
        assert!(game.is_dead(2));
        assert_eq!(of_kind(&game.outbox, PacketType::PlayerDeath).len(), 1);
        assert!(of_kind(&game.outbox, PacketType::AddCorpseToMap).is_empty());
        let death = of_kind(&game.outbox, PacketType::PlayerDeath)[0];
        assert_eq!(death.target, Target::Near);
        let (decoded, contents) =
            nec_proto::lifecycle::PlayerDeath::decode_with_inventory(&death.payload).unwrap();
        assert_eq!(decoded.character, (2, 1));
        assert_eq!(decoded.killer, (7, 2));
        assert_eq!(
            decoded.object_id.unwrap().1,
            nec_proto::lifecycle::DEAD_BODY_TYPE
        );
        assert_eq!(contents.container.kind, "inventorymale");
        assert_eq!(contents.container.capacity, 12);
        assert_eq!(contents.container.items, std::slice::from_ref(&item));
        assert!(contents.attached.is_empty());
        assert_eq!(game.inventory.corpses_on(60, 0, 0), 1);
        let body = ContainerId::DeadBody {
            x: 60,
            y: 0,
            z: 0,
            index: decoded.index,
        };
        let request = RequestItemsForContainer {
            player: 0,
            container: body.clone(),
        };
        game.on_request_items(peer(), 1, &request.encode());
        let reply = of_kind(&game.outbox, PacketType::AddInventoryItemToContainer)[0];
        assert_eq!(
            reply.payload,
            inventory::encode_add_items(&body, std::slice::from_ref(&item))
        );
        assert!(game.inventory.player_inventory(2).unwrap().items.is_empty());
        let before = game.inventory.corpses_in_chunk(7, 0);
        let before = &before[0].1[0];
        let id = item.id().to_be_bytes();
        assert!(before.windows(id.len()).any(|bytes| bytes == id));
        game.inventory.remove_item(&body, item.id()).unwrap();
        let after = game.inventory.corpses_in_chunk(7, 0);
        let after = &after[0].1[0];
        assert!(!after.windows(id.len()).any(|bytes| bytes == id));
        let ids: Vec<i16> = game.zombie_connections().iter().map(|c| c.id).collect();
        assert_eq!(ids, [1]);
        game.on_player_update(2, &player_update(2, 5.0, 5.0));
        assert_eq!(game.zombie_connections().len(), 1);
    }

    #[test]
    fn zombie_player_distance_uses_the_owned_zombie_before_target_validation() {
        let mut game = biting_game();
        let login = nec_proto::Login {
            username: "tester".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(1);
        game.positions.insert(1, (11.0, 1.0, 0.0));
        game.on_zombie_hit_player(1, &bite(7, 1, "miss"));
        game.on_zombie_hit_player(1, &bite(7, 2, "success"));
        assert!(game.has_login(1));
        assert_eq!(game.bodies[&2].overall(), 100.0);
        let saved = game.inventory.store().meta("m7:accounts:v1").unwrap();
        let log = String::from_utf8(saved).unwrap();
        assert!(log.contains("ZombieHitPlayerPacket: distance="));
        assert!(!log.contains("invalid target"));
        game.on_zombie_hit_player(1, &bite(7, 2, "success"));
        assert!(!game.has_login(1));
        assert_eq!(game.bodies[&2].overall(), 100.0);
    }

    #[test]
    fn player_validation_checks_zombie_target_only_after_owner_and_body() {
        let mut game = biting_game();
        // Keep both recipients local to the zombie to isolate Target.
        game.positions.insert(2, (2.0, 1.0, 0.0));
        let login = nec_proto::Login {
            username: "tester".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(1);
        game.on_zombie_hit_player(1, &bite(99, 2, "success"));
        game.on_zombie_hit_player(1, &bite(7, 99, "success"));
        game.on_zombie_hit_player(1, &bite(7, 1, "miss"));
        game.on_zombie_hit_player(1, &bite(7, 2, "success"));
        assert!(game.has_login(1));
        assert_eq!(game.bodies[&2].overall(), 100.0);
        game.on_zombie_hit_player(1, &bite(7, 2, "success"));
        assert!(!game.has_login(1));
        assert_eq!(game.bodies[&2].overall(), 100.0);
    }

    #[test]
    fn zombie_contact_relay_is_local_excludes_owner_and_preserves_defended_body() {
        let mut game = biting_game();
        game.health_sync.insert(1, [0; 3]);
        game.health_sync.insert(2, [0; 3]);
        game.positions.insert(3, (850., 1., 0.));
        game.health_sync.insert(3, [0; 3]);
        game.positions.insert(4, (1., 1., 0.)); // Still loading
        let defended = bite(7, 1, "miss");
        let landed = bite(7, 1, "success");
        game.outbox.clear();
        game.on_zombie_hit_player(2, &landed);
        game.on_zombie_hit_player(1, &landed[..landed.len() - 1]);
        game.on_zombie_hit_player(1, &bite(99, 1, "success"));
        assert!(of_kind(&game.outbox, PacketType::ZombieHitPlayer).is_empty());
        let before = game.bodies[&1].clone();
        game.on_zombie_hit_player(1, &defended);
        assert_eq!(game.bodies[&1], before);
        game.on_zombie_hit_player(1, &landed);
        let relays = of_kind(&game.outbox, PacketType::ZombieHitPlayer);
        assert_eq!(relays.len(), 2);
        assert!(relays.iter().all(|m| m.target == Target::Player(2)));
        assert_eq!(relays[0].payload, defended);
        assert_eq!(relays[1].payload, landed);
    }

    #[test]
    fn bites_from_a_non_owner_or_defended_or_unknown_do_nothing() {
        let mut game = biting_game();
        for _ in 0..400 {
            game.on_zombie_hit_player(2, &bite(7, 2, "success"));
            game.on_zombie_hit_player(1, &bite(7, 2, "miss"));
            game.on_zombie_hit_player(1, &bite(99, 2, "success"));
        }
        assert!(!game.is_dead(2));
        assert_eq!(game.bodies[&2].overall(), 100.0);
    }

    #[test]
    fn zombie_owner_result_is_not_rolled_again_for_heavy_load() {
        // Stock applies the Heavy Load moodle in the owner's AttackState.
        // Keep the accepted result independent of the target's carried weight.
        let replay = |level: u8, ratio: f32| {
            let mut game = biting_game();
            game.bite_rng = nec_game::loot::Rng::new(4242);
            let (capacity, _, initial) = game.player_carry_sample(2).unwrap();
            let item = nec_proto::item::ItemRecord::plain(7, 4_000_007)
                .with_custom_weight(capacity as f32 * ratio - initial)
                .unwrap();
            game.inventory
                .insert_item(&ContainerId::PlayerInventory { player: 2 }, item)
                .unwrap();
            assert_eq!(game.player_carry_sample(2).unwrap().1, level);
            let original = game.bodies[&2].condition.body.clone();
            game.on_zombie_hit_player(1, &bite(7, 2, "miss"));
            assert_eq!(game.bodies[&2].condition.body, original);

            let mut outcomes = Vec::new();
            for _ in 0..8 {
                game.on_zombie_hit_player(1, &bite(7, 2, "success"));
                outcomes.push(game.bodies[&2].condition.body.clone());
            }
            assert!(outcomes.iter().any(|body| body != &original));
            outcomes
        };
        let baseline = replay(0, 0.5);
        for (level, ratio) in [(1, 1.1), (2, 1.3), (3, 1.6), (4, 1.8)] {
            assert!(replay(level, ratio) == baseline, "Heavy Load {level}");
        }
    }

    #[test]
    fn landed_bites_wear_the_bar_down_and_a_player_dies_when_it_reaches_zero() {
        let mut game = biting_game();
        // One part alone cannot empty the bar: a part clamps at 0, so the neck (6c2: 0.70)
        // takes at most 70 of the 100. The bites go round all 17 parts.
        let mut bites = 0;
        while !game.is_dead(2) {
            game.on_zombie_hit_player(1, &bite_on(7, 2, (bites % 17) as i8));
            bites += 1;
            assert!(bites < 20_000, "the bar never emptied");
        }
        assert!(bites > 10, "not a handful of bites: {bites}");
        assert_eq!(of_kind(&game.outbox, PacketType::PlayerDeath).len(), 1);
        assert_eq!(game.inventory.corpses_on(60, 0, 0), 1);
        let ids: Vec<i16> = game.zombie_connections().iter().map(|c| c.id).collect();
        assert_eq!(ids, [1]);
    }

    #[test]
    fn zombie_bites_on_spikes_stain_clothing_and_a_penetrating_bite_kills_the_zombie() {
        use nec_game::body_damage::Part;
        use nec_game::scripts::{ItemScript, ScriptCatalog, ScriptName};
        for (defense, rear) in [(0.0, false), (100.0, false), (0.0, true)] {
            let catalog = nec_game::inventory::ItemCatalog::from_scripts(&ScriptCatalog {
                items: vec![ScriptName { module: "Base".into(), name: "SpikedHelmet".into() }],
                item_scripts: vec![ItemScript {
                    kind: "clothing".into(),
                    body_location: Some("Hat".into()),
                    clothing_item: Some("SpikedHelmet".into()),
                    blood_location: vec!["Head".into()],
                    tags: vec![if rear { "base:spikedbehind" } else { "base:spiked" }.into()],
                    bite_defense: defense,
                    ..Default::default()
                }],
                ..Default::default()
            });
            let mut game = Game::new(Inventory::new(
                Box::new(nec_game::fixtures::FakeMap), Box::new(MemoryStore::new()),
                catalog, LootTables::default(), 42,
            ));
            let media = nec_game::find_media_dir();
            game.load_sound_content(media.as_deref());
            game.prepare_character(1, "wearer", 0, &[], &[], &[]).unwrap();
            game.player_ready(1, (2.0, 1.0, 0.0));
            let owned = ContainerId::PlayerInventory { player: 1 };
            let helmet = game.inventory.build_item(0, 782).unwrap();
            game.inventory.insert_item(&owned, helmet).unwrap();
            game.complete_wear(1, 782).unwrap();
            let mut living = nec_proto::zombie::ZombiePacket::new(7, 1.25, 1.5);
            living.health = 1250;
            game.zombies.insert(living.clone());
            game.zombies.zombie_mut(7).unwrap().owner = Some(1);
            let toward_zombie = 0.5_f32.atan2(-0.75);
            // A dot of -0.55 is behind in the stock zombie hit calculation.
            let facing = toward_zombie + if rear { (-0.55_f32).acos() } else { 0.0 };
            let mut motion = player_update(0, 2.0, 1.0);
            motion.extend_from_slice(&facing.to_be_bytes());
            motion.extend([0; 15]);
            game.on_player_motion(PacketType::PlayerUpdateUnreliable, 1, &motion);
            let seed = (0..1000).find(|&seed| {
                let mut rng = nec_game::loot::Rng::new(seed);
                let contact = rng.below(100);
                let _laceration = rng.below(100);
                let bite = rng.below(100);
                contact > 40 && if rear { (61..=78).contains(&bite) } else { bite > 85 }
            }).unwrap();
            game.bite_rng = nec_game::loot::Rng::new(seed);
            game.outbox.clear();
            let contact = bite_on(7, 1, Part::Head as i8);
            game.on_zombie_hit_player(1, &contact);
            let blocked = defense == 100.0;
            assert_eq!(game.bodies[&1].overall() == 100.0, blocked);
            assert_eq!(game.zombies.contains(7), blocked);
            assert_eq!(game.inventory.corpses_on(1, 1, 0), usize::from(!blocked));
            assert!(!of_kind(&game.outbox, PacketType::SyncClothing).is_empty());
            let splats = of_kind(&game.outbox, PacketType::AddBlood);
            assert_eq!(splats.len(), if blocked { 1 } else { 4 });
            let spike_splat = splats.last().unwrap();
            assert_eq!(spike_splat.target, Target::Player(1));
            let kind = i32::from_be_bytes(spike_splat.payload[12..16].try_into().unwrap());
            assert!((0..20).contains(&kind));
            let coords = |range: std::ops::Range<usize>| {
                spike_splat.payload[range].chunks_exact(4)
                    .map(|field| f32::from_be_bytes(field.try_into().unwrap()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(coords(0..12), [1.25, 1.5, 0.0]);
            assert_eq!(coords(16..28), [1.0, 1.0, 0.0]);
            let saved = game.floor_blood_splats(0, 0);
            assert_eq!(saved.len(), splats.len());
            assert_eq!(i32::from(saved.last().unwrap().kind()), kind);
            if media.is_some() {
                let sounds = of_kind(&game.outbox, PacketType::PlayWorldSound);
                assert!(sounds.iter().any(|sound| {
                    sound.target == Target::Player(1) && sound.payload.windows(10).any(|bytes| bytes == b"IcePickHit")
                }));
            }
            let helmet = game.inventory.items_in(&owned).unwrap().pop().unwrap();
            assert!(helmet.visual().unwrap().arrays[0][Part::Head as usize] > 0);
            if !blocked {
                let stale = nec_proto::zombie::ZombieSimulation(vec![living]).encode();
                game.on_zombie_packet(PacketType::ZombieSimulationUnreliable, 1, &stale);
                game.on_zombie_hit_player(1, &contact);
                assert!(!game.zombies.contains(7));
                assert_eq!(of_kind(&game.outbox, PacketType::ZombieDeath).len(), 1);
                assert_eq!(game.inventory.corpses_on(1, 1, 0), 1);
                assert_eq!(game.floor_blood_splats(0, 0), saved);
            }
            let mut reopened = Game::new(game.inventory);
            assert_eq!(reopened.floor_blood_splats(0, 0), saved);
            reopened.sandbox.blood_splat_lifespan_days = 1;
            let deposited = f64::from(saved.last().unwrap().world_age());
            reopened.world_age = deposited + 23.0;
            assert_eq!(reopened.floor_blood_splats(0, 0), saved);
            reopened.world_age = deposited + 24.0;
            assert!(reopened.floor_blood_splats(0, 0).is_empty());
        }
    }

    #[test]
    fn a_part_that_is_no_part_applies_nothing_and_a_negative_one_is_chosen_by_the_server() {
        let mut game = biting_game();
        for _ in 0..50 {
            game.on_zombie_hit_player(1, &bite_on(7, 2, 17));
        }
        assert_eq!(game.bodies[&2].overall(), 100.0);
        // `partIndex < 0` (6c2): the server picks the part, so damage lands.
        for _ in 0..200 {
            game.on_zombie_hit_player(1, &bite_on(7, 2, -1));
        }
        assert!(game.is_dead(2) || game.bodies[&2].overall() < 100.0);
    }

    #[test]
    fn god_mode_prevents_group_death_until_disabled() {
        let mut game = surrounded_game();
        let login = nec_proto::Login {
            username: "alice".into(),
            password: services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(2, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(2);
        game.console_command("godmodeplayer alice -true");
        assert!(game.player_god_mode(2));
        for _ in 0..12 {
            game.on_zombie_hit_player(1, &bite_on(7, 2, 0));
        }
        assert!(!game.is_dead(2));
        assert_eq!(game.bodies[&2].overall(), 100.0);
        assert!(of_kind(&game.outbox, PacketType::PlayerDeath).is_empty());
        game.console_command("godmodeplayer alice -false");
        assert!(!game.player_god_mode(2));
        game.on_zombie_hit_player(1, &bite_on(7, 2, 0));
        assert!(game.is_dead(2));
    }

    fn surrounded_game() -> Game {
        use nec_proto::zombie::{TargetBlock, ZombiePacket};
        let mut game = biting_game();
        // Player 2 stands at (60, 0); strength 2 needs 3 attackers within 0.9 squares.
        for id in [7, 8, 9] {
            let mut zombie = ZombiePacket::new(id, 60.2, 0.1);
            zombie.target = Some(TargetBlock {
                target: 2,
                time_since_seen_flesh: 0,
                sm_param_target_angle: 0,
            });
            zombie.real_state = Some(10); // Attack
            game.zombies.insert(zombie);
            game.zombies.zombie_mut(id).unwrap().owner = Some(1);
        }
        game
    }

    #[test]
    fn enough_zombies_attacking_drag_the_player_down_with_one_bite() {
        let mut game = surrounded_game();
        // The first update that carries the state is what the registry remembers.
        game.on_zombie_hit_player(1, &bite_on(7, 2, 0));
        assert!(game.is_dead(2), "three attackers drag down");
        assert_eq!(of_kind(&game.outbox, PacketType::PlayerDeath).len(), 1);
    }

    #[test]
    fn a_new_character_after_a_death_counts_again() {
        let mut game = biting_game();
        game.kill_player(2, 7, 0.0);
        assert!(game.is_dead(2));
        let start = game
            .prepare_character(2, "alice", 0, &[], &[], &[])
            .unwrap();
        assert!(!start.returning);
        assert!(game.is_dead(2));
        game.finish_respawn(2);
        assert!(!game.is_dead(2));
        game.on_player_update(2, &player_update(2, 1.0, 1.0));
        assert_eq!(game.zombie_connections().len(), 2);
    }

    #[test]
    fn a_player_spawn_removes_zombies_in_its_building_and_refuses_new_ones_for_ten_seconds() {
        let mut game = two_players();
        let population = nec_game::population::Population::default();
        game.zombies
            .insert(nec_proto::zombie::ZombiePacket::new(7, 105.0, 105.0));
        game.zombies
            .insert(nec_proto::zombie::ZombiePacket::new(8, 300.0, 300.0));
        // A building (100,100)-(110,110): the zone is it plus 15 squares.
        let removed = game.player_spawned_at(1, 1, Some((100, 100, 110, 110)), None);
        assert_eq!(removed, 1);
        assert!(!game.zombies.contains(7) && game.zombies.contains(8));
        // The spawning connection is told to forget the removed zombie.
        let deletes = of_kind(&game.outbox, PacketType::ZombieDeleteOnClient);
        assert!(deletes.iter().any(|d| d.target == Target::Player(1)));
        assert!(game.spawn_refused(86, 86, 0) && game.spawn_refused(125, 125, 0));
        assert!(!game.spawn_refused(84, 100, 0) && !game.spawn_refused(126, 100, 0));
        // Chunk (11, 11) covers 88..96: refused; chunk (30, 30) is not.
        assert_eq!(
            game.spawn_chunk_zombies(&population, 11, 11, &open_chunk(2)),
            0
        );
        assert!(game.spawn_chunk_zombies(&population, 30, 30, &open_chunk(2)) > 0);
        // The ten seconds start with the character's first position, not before.
        game.skew_ms += 3 * SPAWN_GRACE_MS;
        assert!(game.spawn_refused(105, 105, 0), "still loading");
        game.on_player_update(1, &player_update(1, 105.0, 105.0));
        assert!(game.spawn_refused(105, 105, 0));
        game.skew_ms += SPAWN_GRACE_MS + 1;
        assert!(!game.spawn_refused(105, 105, 0));
        // Removal 4 is off, 2 is the building only.
        assert_eq!(game.player_spawned_at(1, 4, Some((0, 0, 9, 9)), None), 0);
        game.player_spawned_at(1, 2, Some((0, 0, 9, 9)), None);
        assert!(game.spawn_refused(9, 9, 0) && !game.spawn_refused(10, 10, 0));
        game.player_spawned_at(2, 2, Some((100, 100, 109, 109)), None);
        game.session_gone(1);
        assert!(!game.spawn_refused(9, 9, 0));
        assert!(game.spawn_refused(105, 105, 0));
        game.player_spawned_at(2, 4, Some((100, 100, 109, 109)), None);
        assert!(!game.spawn_refused(105, 105, 0));
    }

    #[test]
    fn spawn_rolls_differ_per_call() {
        let mut game = game();
        let a = game.spawn_roll();
        let b = game.spawn_roll();
        assert_ne!(a, b);
    }

    fn command_line(text: &str) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(text.len() as i16).to_be_bytes());
        body.extend_from_slice(text.as_bytes());
        body
    }

    #[test]
    fn a_player_without_the_capability_is_not_teleported() {
        let mut game = two_players();
        game.on_receive_command(1, &command_line("/tpto 500,600,0"));
        assert!(of_kind(&game.outbox, PacketType::Teleport).is_empty());
        assert!(of_kind(&game.outbox, PacketType::ChatMessageToPlayer).is_empty());
        let connections = game.zombie_connections();
        assert_eq!(connections[0].players[0].x, 0.0);
    }

    #[test]
    fn a_role_with_the_capability_teleports_itself_and_receives_the_destination() {
        let mut game = two_players();
        game.login_account(
            1,
            "127.0.0.1".parse().unwrap(),
            &nec_proto::Login {
                username: "bob".into(),
                password: FIXTURE_VERIFIER.into(),
                client_version: "42.23.0".into(),
                auth_type: 1,
            },
        )
        .unwrap();
        assert_eq!(
            game.console_command("setrole bob observer"),
            "Account updated."
        );
        game.mark_services_joined(1);
        game.initial_chat(1);
        game.on_receive_command(1, &command_line("/teleportto 500.5,600,1"));
        let teleports = of_kind(&game.outbox, PacketType::Teleport);
        assert_eq!(teleports.len(), 1);
        assert_eq!(teleports[0].target, Target::Player(1));
        assert_eq!(
            nec_proto::command::decode_teleport(&teleports[0].payload).unwrap(),
            (1, 500.5, 600.0, 1.0)
        );
        let chat = of_kind(&game.outbox, PacketType::ChatMessageToPlayer);
        assert_eq!(chat.len(), 1);
        let mut reader = nec_proto::Reader::new(&chat[0].payload);
        reader.i32().unwrap();
        assert_eq!(reader.utf().unwrap(), "Server");
        assert_eq!(reader.utf().unwrap(), "teleported to 500,600,1");
        // Moving someone else is a second capability, which this role lacks.
        game.outbox.clear();
        game.on_receive_command(1, &command_line("/tpto \"alice\" 1,2,0"));
        assert!(of_kind(&game.outbox, PacketType::Teleport).is_empty());
        let connections = game.zombie_connections();
        assert_eq!(
            (connections[0].players[0].x, connections[0].players[0].y),
            (500.5, 600.0)
        );
    }

    #[test]
    fn the_console_moves_any_player_next_to_another() {
        let mut game = two_players();
        game.console_command("tpto \"alice\" 3,4,0");
        let teleports = of_kind(&game.outbox, PacketType::Teleport);
        assert_eq!(teleports.len(), 1);
        assert_eq!(teleports[0].target, Target::Player(2));
        let connections = game.zombie_connections();
        assert_eq!(
            (connections[1].players[0].x, connections[1].players[0].y),
            (3.0, 4.0)
        );
        // A name nobody has moves nobody.
        game.outbox.clear();
        game.console_command("tpto \"carol\" 3,4,0");
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn a_second_client_sends_its_slot_and_receives_its_online_id_for_timed_actions() {
        // Both clients use slot 0, but the second client has online ID 1.
        let mut game = game();
        game.prepare_character(0, "observer", 0, &[], &[], &[])
            .unwrap();
        let mut request = action(7, "ISOpenCloseWindow", 2);
        request[3] = 0; // the packet's player: its slot
        game.on_net_timed_action(peer(), 1, &request);
        let sent = only(&mut game);
        assert_eq!(sent[0].target, Target::Peer(peer()));
        let accept = NetTimedAction::decode(&sent[0].payload).unwrap();
        assert_eq!(accept.state, TransactionState::Accept);
        assert_eq!(accept.player, 1);
        game.skew_ms = 100_000;
        game.tick();
        let sent = only(&mut game);
        assert_eq!(sent[0].target, Target::Player(1));
        let done = NetTimedAction::decode(&sent[0].payload).unwrap();
        assert_eq!(done.state, TransactionState::Done);
        assert_eq!(done.player, 1);
        // Another player's value is still refused.
        let mut other = action(8, "ISOpenCloseWindow", 2);
        other[3] = 5;
        game.on_net_timed_action(peer(), 1, &other);
        let sent = only(&mut game);
        let reject = NetTimedAction::decode(&sent[0].payload).unwrap();
        assert_eq!(reject.state, TransactionState::Reject);
        assert_eq!(reject.player, 1);
    }

    #[test]
    fn a_second_clients_transaction_by_slot_is_applied_to_its_own_inventory() {
        let mut game = game();
        game.prepare_character(0, "observer", 0, &[], &[], &[])
            .unwrap();
        let item = nec_proto::item::ItemRecord::plain(7, 4_000_001);
        game.inventory
            .insert_item(&crate_container(), item.clone())
            .unwrap();
        let request = ItemTransaction {
            id: 3,
            state: TransactionState::Request,
            player: 0,
            entries: vec![TransactionEntry {
                item_id: 4_000_001,
                source: crate_container(),
                destination: ContainerId::PlayerInventory { player: 0 },
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        game.on_item_transaction(peer(), 1, &request.encode());
        let accept = ItemTransaction::decode(&game.outbox[0].payload).unwrap();
        assert_eq!(accept.state, TransactionState::Accept);
        assert_eq!(accept.player, 1);
        let destination = ContainerId::PlayerInventory { player: 1 };
        assert_eq!(accept.entries[0].destination, destination);
        game.skew_ms = 100_000;
        game.tick();
        let done = game
            .outbox
            .iter()
            .filter(|out| out.kind == PacketType::ItemTransaction)
            .next_back()
            .unwrap();
        let done = ItemTransaction::decode(&done.payload).unwrap();
        assert_eq!(done.state, TransactionState::Done);
        assert_eq!(done.player, 1);
        assert_eq!(done.entries[0].destination, destination);
        let expected_notice =
            inventory::encode_add_items(&destination, std::slice::from_ref(&item));
        assert!(game
            .outbox
            .iter()
            .any(|out| out.kind == PacketType::AddInventoryItemToContainer
                && out.target == Target::Player(1)
                && out.payload == expected_notice));
        assert_eq!(game.inventory.items_in(&destination).unwrap(), [item]);
        assert!(game.inventory.player_inventory(0).unwrap().items.is_empty());
    }

    #[test]
    fn a_second_clients_bag_move_and_open_use_its_online_id_in_responses() {
        use nec_game::fixtures::bag_item;
        use nec_proto::item::ItemRecord;

        let mut game = game();
        game.prepare_character(0, "observer", 0, &[], &[], &[])
            .unwrap();
        let main = ContainerId::PlayerInventory { player: 1 };
        let mut bag = bag_item(1, 10);
        bag.set_id(4_000_001);
        let bag_id = bag.id();
        let bag_container = |player| ContainerId::InventoryContainer {
            player,
            world_item_id: bag_id,
        };
        let marker = ItemRecord::plain(7, 4_000_002);
        game.inventory.insert_item(&main, bag).unwrap();
        game.inventory.insert_item(&main, marker.clone()).unwrap();
        let request = ItemTransaction {
            id: 4,
            state: TransactionState::Request,
            player: 0,
            entries: vec![TransactionEntry {
                item_id: marker.id(),
                source: ContainerId::PlayerInventory { player: 0 },
                destination: bag_container(0),
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        game.on_item_transaction(peer(), 1, &request.encode());
        game.skew_ms = 100_000;
        game.tick();
        let replies = of_kind(&game.outbox, PacketType::ItemTransaction);
        assert_eq!(replies.len(), 2);
        for (reply, state) in replies
            .iter()
            .zip([TransactionState::Accept, TransactionState::Done])
        {
            let reply = ItemTransaction::decode(&reply.payload).unwrap();
            assert_eq!(reply.state, state);
            assert_eq!(reply.player, 1);
            assert_eq!(reply.entries[0].source, main);
            assert_eq!(reply.entries[0].destination, bag_container(1));
        }

        game.outbox.clear();
        let request = RequestItemsForContainer {
            player: 0,
            container: bag_container(0),
        };
        game.on_request_items(peer(), 1, &request.encode());
        let reply = &game.outbox[0];
        assert_eq!(reply.kind, PacketType::AddInventoryItemToContainer);
        assert_eq!(reply.target, Target::Peer(peer()));
        assert_eq!(
            reply.payload,
            inventory::encode_add_items(&bag_container(1), &[marker])
        );

        game.outbox.clear();
        let foreign_bag = RequestItemsForContainer {
            player: 0,
            container: bag_container(1),
        };
        game.on_request_items(peer(), 0, &foreign_bag.encode());
        assert!(game.outbox.is_empty());
    }

    /// A real swing captured from the stock client: a punch on zombie 3355 (0.304 damage) and one
    /// at a square.
    const PUNCH: &str = "000000000000020000009c0000010000000000000000000200000000000000003f615e9309090000000000000000000000000001030d1b004627833f461f4c333e9d96543f4040de3e9b8d200000006400000000013e400384beffe8c9bc5a033a00000100003e9b87f8000d1b020000000000044269746500000001000773756363657373000546524f4e54462780cd461f4ccd000000003cda0a00000000990000010000000000000000000200000000000000003f615e9309090000000000000000000000000001030d1b004627833f461f4c333e9d96543f4040de3e9b8d200000006400000000010000000000000000000000000000000000000000000046277c00461f480000000000";

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len() / 2)
            .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    }

    fn swing_in_test_session(capture: &str, player_flags: i16) -> Vec<u8> {
        let mut swing = unhex(capture);
        // The recording used online ID 0. These tests send from local slot 0 as online ID 1.
        for entry in PlayerHit::decode(&swing).unwrap().entries {
            let start = entry.wire_range.start;
            swing[start + 4..start + 6].copy_from_slice(&1i16.to_be_bytes());
            // The three captured character reactions are empty.
            swing[start + 15..start + 17].copy_from_slice(&player_flags.to_be_bytes());
        }
        swing
    }

    /// The captured swing's zombie hit has `isIgnoreDamage` set.
    fn shove() -> Vec<u8> {
        swing_in_test_session(PUNCH, 2)
    }

    /// The same swing with the flag cleared: a blow that wounds.
    fn punch() -> Vec<u8> {
        swing_in_test_session(&PUNCH.replace("00000100003e9b87f8", "00000000003e9b87f8"), 0)
    }

    #[test]
    fn saved_item_modifier_reaches_contact_stamina_with_identical_input() {
        use nec_game::scripts::{ItemScript, ScriptCatalog, ScriptName, WeaponScript};
        use nec_proto::{item::ItemRecord, tails::WeaponTail};

        let catalog = nec_game::inventory::ItemCatalog::from_scripts(&ScriptCatalog {
            items: vec![ScriptName { module: "Base".into(), name: "Fixture".into() }],
            item_scripts: vec![ItemScript {
                kind: "weapon".into(),
                weight: 1.0,
                sharpness: Some(1.0),
                weapon: WeaponScript { melee: true, ..Default::default() },
                ..Default::default()
            }],
            ..Default::default()
        });
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            catalog,
            LootTables::default(),
            1,
        ));
        let desc = nec_proto::default_survivor_desc("activity", "");
        game.prepare_character(1, "activity", 0, &[], &desc, &[]).unwrap();
        game.bodies.get_mut(&1).unwrap().condition.set_skill_level("Fitness", 5);
        let payload = weapon_swing(1, 2, 401, 0, 0.75);
        let entry = PlayerHit::decode(&payload).unwrap().entries.remove(0);
        assert!(matches!(entry.target, HitTarget::Player { .. }));
        let inventory = ContainerId::PlayerInventory { player: 1 };
        let tail = WeaponTail { min_damage: 0.5, max_damage: 1.5, ..Default::default() };
        // Stock getter outputs for the same saved bounds, followed by
        // CombatManager's contact fraction. Only the saved attribute varies.
        for (saved, maximum) in [(0.0_f32, 1.0), (0.5, 1.25), (1.0, 1.5)] {
            let item = ItemRecord::fresh_weapon(0, 401, &tail)
                .with_weapon_attributes(&[(0, saved.to_be_bytes())])
                .unwrap();
            game.inventory.insert_item(&inventory, item).unwrap();
            let cost = game.melee_contact_endurance(1, &entry, 1.0, 0);
            assert!((cost - 0.002856 * 0.75 / maximum).abs() < 1e-7, "{saved}: {cost}");
            game.inventory.remove_item(&inventory, 401).unwrap();
        }
    }

    #[test]
    fn recorded_animal_contact_exertion_matches_stock_at_each_fitness_level() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 29));
        let desc = nec_proto::default_survivor_desc("activity", "");
        game.prepare_character(1, "activity", 0, &[], &desc, &[]).unwrap();
        assert!(game.player_ready(1, (10720.0, 10067.0, 0.0)));
        let registry = game.inventory.catalog().lookup("Base.BaseballBat").unwrap();
        let item = game.inventory.build_item(registry, 401).unwrap();
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 1 }, item)
            .unwrap();
        game.hands.insert(1, (401, 401));
        let mut entry = PlayerHit::decode(&punch()).unwrap().entries.remove(0);
        entry.target = HitTarget::Animal(42);
        entry.weapon = 401;
        assert_eq!(entry.hits.len(), 1);
        // IsoGameCharacter.getFatigueMod and the two 20261203 capture samples.
        // Hold the roll fixed instead of comparing different random outcomes.
        let fatigue = [1.0, 0.95, 0.92, 0.89, 0.87, 0.85, 0.83, 0.81, 0.79, 0.77, 0.75];
        for (level, multiplier) in fatigue.into_iter().enumerate() {
            game.bodies.get_mut(&1).unwrap().condition.set_skill_level("Fitness", level as u8);
            for (sample, reference) in [(0.311994_f32, 0.001620), (0.470790, 0.002445)] {
                entry.hits[0].damage = sample;
                for health in [1.0_f32, 0.01] {
                    let expected = 0.00672 * multiplier * (sample.min(health) / 1.1);
                    let cost = game.melee_contact_endurance(1, &entry, health, 0);
                    assert!((cost - expected).abs() < 1e-7, "{level} {sample} {health} {cost}");
                    if level == 5 && health == 1.0 {
                        assert!((cost - reference).abs() < 1e-6);
                    }
                }
            }
        }
    }

    #[test]
    fn same_connection_respawn_starts_without_prior_kills_or_pending_credit() {
        let mut game = biting_game();
        assert!(game.player_ready(2, (1.0, 1.0, 0.0)));
        let condition = &mut game.bodies.get_mut(&2).unwrap().condition;
        condition.zombie_kills = 3;
        condition.hours_survived = 5.0;
        game.zombies.insert(ZombiePacket::new(73, 1.0, 2.0));
        game.pending_zombie_deaths.push(PendingZombieDeath {
            zombie: 73, killer: 2, angle: 0.0, position: (1.0, 2.0, 0),
            knife: Some(51), retry_at_ms: 0, extra: Vec::new(),
        });
        game.kill_player(2, 7, 0.0);
        assert!(game.is_dead(2));
        let start = game.prepare_character(2, "alice", 0, &[], &[], &[]).unwrap();
        assert!(!start.returning);
        assert_eq!(game.pending_zombie_deaths[0].knife, None);
        game.finish_respawn(2);
        assert!(game.player_ready(2, (1.0, 1.0, 0.0)));
        assert_eq!(game.bodies[&2].condition.hours_survived, 0.0);
        game.tick();
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
        assert_eq!(game.bodies[&2].condition.zombie_kills, 0);
    }

    #[test]
    fn pending_corpse_does_not_credit_a_reused_player_id() {
        let mut game = two_players();
        game.zombies.insert(ZombiePacket::new(73, 1.0, 2.0));
        game.pending_zombie_deaths.push(PendingZombieDeath {
            zombie: 73, killer: 1, angle: 0.0, position: (1.0, 2.0, 0),
            knife: Some(51), retry_at_ms: 0, extra: Vec::new(),
        });
        game.session_gone(1);
        assert_eq!(game.pending_zombie_deaths[0].knife, None);
        game.prepare_character(1, "new-owner", 0, &[], &[], &[]).unwrap();
        assert!(game.player_ready(1, (1.0, 2.0, 0.0)));
        game.tick();
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
        assert_eq!(game.bodies[&1].condition.zombie_kills, 0);
    }

    #[test]
    fn zombie_kill_relief_is_saved_once_for_the_attacker_and_clamped_at_zero() {
        use nec_proto::health::{SavedProfile, STRESS};
        let mut game = two_players();
        for id in [1, 2] {
            assert!(game.player_ready(id, (10720.0, 10067.0, 0.0)));
            game.bodies.get_mut(&id).unwrap().condition.stats[STRESS] = 0.18;
        }
        let mut zombie = ZombiePacket::new(3355, 10721.0, 10067.0);
        zombie.health = 60;
        game.zombies.insert(zombie);
        game.on_player_hit(1, &shove());
        game.on_player_hit(1, &punch());
        assert!(game.zombies.contains(3355));
        assert_eq!(game.bodies[&1].condition.stats[STRESS], 0.18);
        assert_eq!(game.bodies[&1].condition.zombie_kills, 0);
        game.on_player_hit(1, &punch());
        assert!(!game.zombies.contains(3355));
        game.on_player_hit(1, &punch());
        assert!((game.bodies[&1].condition.stats[STRESS] - 0.16).abs() < 1e-6);
        assert_eq!(game.bodies[&2].condition.stats[STRESS], 0.18);
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let saved = SavedProfile::decode(&game.inventory.store().get(&key).unwrap()).unwrap();
        assert_eq!(saved.condition.stats[STRESS], game.bodies[&1].condition.stats[STRESS]);
        assert_eq!(saved.condition.zombie_kills, 1);
        assert_eq!(game.bodies[&1].condition.zombie_kills, 1);
        assert_eq!(game.bodies[&2].condition.zombie_kills, 0);
        game.bodies.get_mut(&1).unwrap().condition.stats[STRESS] = 0.03;
        assert!(game.apply_combat_stats(1, 0.0, 2));
        assert_eq!(game.bodies[&1].condition.stats[STRESS], 0.0);
    }

    fn bare_hands_catalog() -> nec_game::inventory::ItemCatalog {
        use nec_game::scripts::{ItemScript, ScriptCatalog, ScriptName, WeaponScript};
        nec_game::inventory::ItemCatalog::from_scripts(&ScriptCatalog {
            items: vec![ScriptName {
                module: "Base".to_owned(),
                name: "BareHands".to_owned(),
            }],
            item_scripts: vec![ItemScript {
                kind: "weapon".to_owned(),
                weight: 1.0,
                weapon: WeaponScript {
                    melee: true,
                    endurance_mod: Some(1.7),
                    max_damage: Some(0.4),
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        })
    }

    #[test]
    fn zombie_melee_contact_uses_damage_and_the_remaining_target_health() {
        use nec_proto::{health::ENDURANCE, zombie::ZombiePacket};
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            bare_hands_catalog(),
            LootTables::default(),
            1,
        ));
        let desc = nec_proto::default_survivor_desc("fighter", "");
        game.prepare_character(1, "fighter", 0, &[], &desc, &[])
            .unwrap();
        assert!(game.player_ready(1, (10720.0, 10067.0, 0.0)));
        game.bodies
            .get_mut(&1)
            .unwrap()
            .condition
            .set_skill_level("Fitness", 5);
        let attack = punch();
        let decoded = PlayerHit::decode(&attack).unwrap();
        let entry = &decoded.entries[0];
        let damage = entry.hits[0].damage;
        let base_cost = 0.0048552;
        assert!((game.melee_contact_endurance(1, entry, 1.5, 2) - base_cost * 0.2).abs() < 0.000001);
        assert_eq!(game.melee_contact_endurance(1, entry, 0.01, 0), 0.0);
        let mut animal_hit = entry.clone();
        animal_hit.target = HitTarget::Animal(42);
        let animal_cost = game.melee_contact_endurance(1, &animal_hit, 0.01, 0);
        assert!((animal_cost - base_cost * 0.01 / 0.4).abs() < 0.000001);
        let stomp = PlayerHit::decode(&swing_in_test_session(
            &PUNCH.replace("00000100003e9b87f8", "00000000003e9b87f8"),
            3,
        ))
        .unwrap();
        assert!(
            (game.melee_contact_endurance(1, &stomp.entries[0], 1.5, 0)
                - base_cost * 2.0 * damage / 0.4)
                .abs()
                < 0.000001
        );
        let mut zombie = ZombiePacket::new(3355, 10721.0, 10067.0);
        zombie.health = 200;
        game.zombies.insert(zombie);
        let initial_health = game.zombies.health(3355).unwrap();
        let initial_endurance = game.bodies[&1].condition.stats[ENDURANCE];
        game.outbox.clear();
        game.on_player_hit(1, &attack);
        let health = game.zombies.health(3355).unwrap();
        assert!((initial_health - health - damage * MELEE_DAMAGE_MULTIPLIER).abs() < 0.000001);
        let cost = base_cost * damage.min(health) / 0.4;
        let endurance = game.bodies[&1].condition.stats[ENDURANCE];
        assert!((initial_endurance - endurance - cost).abs() < 0.000001);
        assert!(of_kind(&game.outbox, PacketType::PlayerStats).is_empty());
    }

    #[test]
    fn zombie_shove_saves_strength_and_endurance_atomically() {
        use nec_proto::health::{ENDURANCE, SavedProfile};
        let (store, fail_next) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap), store, bare_hands_catalog(), LootTables::default(), 1,
        ));
        game.prepare_character(1, "bob", 0, &[], &[], &[]).unwrap();
        assert!(game.player_ready(1, (10720.0, 10067.0, 0.0)));
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let check = |game: &Game, xp, endurance| {
            let saved = SavedProfile::decode(&game.inventory.store().get(&key).unwrap()).unwrap();
            for state in [&saved.condition, &game.bodies[&1].condition] {
                assert_eq!(state.strength_xp, xp);
                assert_eq!(state.stats[ENDURANCE], endurance);
            }
        };
        let before = &game.bodies[&1].condition;
        let (xp, endurance) = (before.strength_xp, before.stats[ENDURANCE]);
        let attack = shove();
        let decoded = PlayerHit::decode(&attack).unwrap();
        assert!(matches!(decoded.entries[1].target, HitTarget::Square(_)));
        let mut zombie = ZombiePacket::new(3355, 10721.0, 10067.0);
        zombie.health = 1500;
        game.zombies.insert(zombie);
        let HitTarget::Zombie { character_flags, .. } = decoded.entries[0].target else {
            panic!("expected zombie contact");
        };
        let cost = game.melee_contact_endurance(1, &decoded.entries[0], 1.5, character_flags);
        assert!(cost > 0.0 && endurance > cost);
        fail_next();
        game.on_player_hit(1, &attack);
        check(&game, xp, endurance);
        game.on_player_hit(1, &attack);
        check(&game, xp + 2.0, endurance - cost);
    }

    #[test]
    fn movement_within_one_tile_relays_while_exertion_is_locked() {
        use nec_persist::SqliteStore;
        use nec_proto::zombie::PlayerPosition;
        let path = std::env::temp_dir().join(format!("necrod-drift-{}.db", std::process::id()));
        assert!(!path.exists());
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap), Box::new(SqliteStore::open_writer_fixture(&path).unwrap()),
            bare_hands_catalog(), LootTables::default(), 1,
        ));
        game.frozen_elapsed_ms = Some(0);
        for (id, name) in [(1, "bob"), (2, "alice")] {
            game.prepare_character(id, name, 0, &[], &[], &[]).unwrap();
            game.set_relevant_range(id, 19);
            assert!(game.player_ready(id, (10748.5, 9411.5, 0.0)));
        }
        // Native reliable updates on either side of the shove in contact26,
        // frames 23913 and 23940. The second moves ten float steps east.
        let start = unhex("0000004627f20046130e00000000003e8f368000000000000000000040a001003c23d70a00ffff");
        let step = unhex("0000004627f20a46130e00000000003e8f9b6000000000000000000040a001003c23d70a00ffff");
        let kind = PacketType::PlayerUpdateReliable;
        game.on_player_motion(kind, 1, &start);
        let mut db = rusqlite::Connection::open(&path).unwrap();
        let lock = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        let mut collision = [0; 12];
        collision[11] = 2;
        let before = game.bodies[&1].condition.stats[nec_proto::health::ENDURANCE];
        game.on_attack_collision(1, &collision);
        game.outbox.clear();
        game.before_game_packet(1, kind, &step);
        game.on_player_motion(kind, 1, &step);
        assert!(game.exertion_pending());
        assert_eq!(game.positions[&1].0, f32::from_bits(0x4627f20a));
        assert_eq!(game.bodies[&1].condition.stats[nec_proto::health::ENDURANCE], before);
        assert!(game.outbox.iter().any(|p| p.kind == kind && p.target == Target::Player(2)
            && p.payload[2..] == step[2..]));
        lock.rollback().unwrap();
        game.finish_exertion();
        assert!(game.bodies[&1].condition.stats[nec_proto::health::ENDURANCE] < before);

        let mut crossing = step.clone();
        crossing[3..7].copy_from_slice(&10749.0f32.to_be_bytes());
        let mut floor = step.clone();
        floor[11..15].copy_from_slice(&1.0f32.to_be_bytes());
        let mut running = step.clone();
        running[29] ^= PlayerPosition::RUNNING as u8;
        let mut wrong_slot = step.clone();
        wrong_slot[1] = 3;
        for dependent in [crossing, floor, running, wrong_slot] {
            game.on_attack_collision(1, &collision);
            assert!(game.pending_exertion.is_some());
            game.before_game_packet(1, kind, &dependent);
            assert!(game.pending_exertion.is_none());
        }
        drop(game);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn locked_shove_relays_before_ordered_costs_and_only_publishes_saved_stats() {
        use nec_persist::{SqliteStore, Store};
        use nec_proto::health::{ENDURANCE, SavedProfile};
        let path = std::env::temp_dir().join(format!("necrod-shove-{}.db", std::process::id()));
        assert!(!path.exists());
        let store = SqliteStore::open_writer_fixture(&path).unwrap();
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap), Box::new(store), bare_hands_catalog(),
            LootTables::default(), 1,
        ));
        for (id, name) in [(1, "bob"), (2, "alice")] {
            game.prepare_character(id, name, 0, &[], &[], &[]).unwrap();
            game.set_relevant_range(id, 19);
            assert!(game.player_ready(id, (10720.0, 10067.0, 0.0)));
            game.on_player_update(id, &player_update(id, 10720.0, 10067.0));
        }
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let mut zombie = ZombiePacket::new(3355, 10721.0, 10067.0);
        zombie.health = 1500;
        game.zombies.insert(zombie);
        let mut db = rusqlite::Connection::open(&path).unwrap();
        // The fall barrier advances the simulation clock. Keep natural
        // recovery out of the committed-versus-rejected cost comparison.
        game.frozen_elapsed_ms = Some(0);
        let mut collision = [0; 12];
        collision[11] = 2;
        let attack = shove();
        for reject in [false, true] {
            let before = game.bodies[&1].condition.clone();
            let lock = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
            game.outbox.clear();
            game.on_attack_collision(1, &collision);
            assert!(game.exertion_pending());
            game.before_game_packet(1, PacketType::PlayerHit, &attack);
            game.on_player_hit(1, &attack);
            game.before_game_packet(1, PacketType::ZombieStagger, &[]);
            let fall = [0x0d, 0x1b, 0]; // live zombie 3355, no corpse
            game.before_game_packet(1, PacketType::ZombieFall, &fall);
            game.on_zombie_reaction(PacketType::ZombieFall, 1, &fall);
            assert!(of_kind(&game.outbox, PacketType::ZombieFall).is_empty());
            let mut motion = player_update(0, 10720.1, 10067.0);
            motion.resize(34, 0);
            let kind = PacketType::PlayerUpdateReliable;
            game.before_game_packet(2, kind, &motion);
            game.on_player_motion(kind, 2, &motion);
            assert!(game.exertion_pending());
            assert!(game.outbox.iter().any(|p| p.kind == PacketType::PlayerHit
                && p.target == Target::Player(2)));
            assert!(game.outbox.iter().any(|p| p.kind == kind && p.target == Target::Player(1)));
            // Attack heat is sampled immediately, independently of exertion.
            let current = &game.bodies[&1].condition;
            assert_eq!(current.strength_xp, before.strength_xp);
            assert_eq!(current.stats[ENDURANCE], before.stats[ENDURANCE]);
            assert_eq!(current.body.parts, before.body.parts);
            lock.rollback().unwrap();
            let first = SavedProfile::decode(&game.inventory.store().get(&key).unwrap()).unwrap();
            assert!(first.condition.stats[ENDURANCE] < before.stats[ENDURANCE]);
            assert_eq!(first.condition.strength_xp, before.strength_xp);
            if reject {
                db.execute_batch("CREATE TRIGGER reject_shove BEFORE INSERT ON meta
                    WHEN NEW.name='profile:0:bob' BEGIN SELECT RAISE(ABORT, 'rejected shove'); END;").unwrap();
            }
            game.corpse_expiry.remember_zombie(100, 77,
                CorpseSquare { x: 10721, y: 10067, z: 0, index: 0 });
            game.before_game_packet(1, PacketType::ZombieFall, &[0, 77, 1]);
            assert!(game.pending_exertion.is_none());
            let after = &game.bodies[&1].condition;
            if reject {
                assert_eq!(after, &first.condition);
            } else {
                assert!(after.stats[ENDURANCE] < first.condition.stats[ENDURANCE]);
                assert_eq!(after.strength_xp, before.strength_xp + 2.0);
            }
        }
        let expected = game.bodies[&1].condition.clone();
        drop(game);
        drop(db);
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(SavedProfile::decode(&store.get(&key).unwrap()).unwrap().condition, expected);
        drop(store);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_shove_never_wounds_however_often_it_lands() {
        use nec_proto::zombie::ZombiePacket;
        let mut game = game();
        let mut zombie = ZombiePacket::new(3355, 10_720.0, 10_067.0);
        zombie.health = 1500;
        game.zombies.insert(zombie);
        let unmarked =
            swing_in_test_session(&PUNCH.replace("00000100003e9b87f8", "00000000003e9b87f8"), 2);
        for attack in [shove(), unmarked] {
            for _ in 0..20 {
                game.on_player_hit(1, &attack);
            }
        }
        assert_eq!(game.zombies.packet(3355).unwrap().health, 1500);
        assert!(of_kind(&game.outbox, PacketType::ZombieDeath).is_empty());
    }

    #[test]
    fn thump_target_and_release_reach_the_sender_and_nearby_observer() {
        let mut game = two_players();
        game.on_player_update(3, &player_update(0, 500.0, 500.0));
        game.zombies.insert(ZombiePacket::new(7, 1.0, 2.0));
        let kind = PacketType::Thump;
        let fence = [0, 7, 2, 1, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0];
        let clear = [0, 7, 2, 0, 0, 0];
        let vehicle = [0, 7, 1, 5, 0, 3];
        for packet in [&fence[..], &clear, &vehicle] {
            game.outbox.clear();
            game.on_zombie_reaction(kind, 1, packet);
            assert_eq!(game.outbox.len(), 2);
            for player in [1, 2] {
                assert!(game.outbox.iter().any(|entry| entry.kind == kind
                    && entry.target == Target::Player(player) && entry.payload == packet));
            }
        }
        game.outbox.clear();
        for packet in [&fence[..14], &clear[..5], &[0, 7, 4, 0, 0, 0],
                       &[0, 7, 1, 8, 0, 0], &[0, 8, 2, 0, 0, 0], &[0, 7, 2, 0, 0, 0, 1]] {
            game.on_zombie_reaction(kind, 1, packet);
        }
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn stock_shove_and_reaction_packets_reach_the_nearby_observer() {
        let mut game = two_players();
        game.on_player_update(1, &player_update(0, 10_720.0, 10_067.0));
        game.on_player_update(2, &player_update(0, 10_722.0, 10_067.0));
        game.on_player_update(3, &player_update(0, 0.0, 0.0));
        let mut zombie = ZombiePacket::new(3355, 10_721.0, 10_067.0);
        zombie.health = 1500;
        game.zombies.insert(zombie);

        let attack = shove();
        game.on_player_hit(1, &attack);
        let relay = of_kind(&game.outbox, PacketType::PlayerHit);
        assert_eq!(relay.len(), 2);
        assert_eq!(relay[1].target, Target::Player(1));
        assert_eq!(relay[1].payload, relay[0].payload);
        assert_eq!(relay[0].target, Target::Player(2));
        let swing = nec_proto::lifecycle::PlayerHit::decode(&relay[0].payload).unwrap();
        assert_eq!(swing.player, 1);
        assert_eq!(swing.entries.len(), 2);
        assert_eq!(swing.entries[0].attacker, 1);
        assert!(swing.entries[0].hits[0].ignore_damage);
        assert!(matches!(swing.entries[1].target, HitTarget::Square(_)));
        assert_eq!(game.outbox[0].kind, PacketType::ConnectedPlayer);
        assert_eq!(game.outbox[0].target, Target::Player(2));

        // Written by the stock 42.23 ZombieStaggerPacket for zombie 3355.
        let stagger = [
            0x0d, 0x1b, 0x46, 0x27, 0x86, 0, 0x46, 0x1d, 0x4c, 0, 0, 0, 0, 0, 0x3f, 0, 0, 0,
        ];
        game.on_player_update(2, &player_update(0, 10_723.0, 10_067.0));
        game.zombies.tick(5000, &game.zombie_connections());
        assert_eq!(game.zombies.owner_of(3355), Some(1));
        let kind = PacketType::ZombieStagger;
        game.on_zombie_reaction(kind, 2, &stagger);
        game.on_zombie_reaction(kind, 1, &stagger[..16]);
        for (start, bytes) in [
            (0, &3356i16.to_be_bytes()[..]),
            (2, &10_725f32.to_be_bytes()[..]),
            (10, &f32::NAN.to_be_bytes()[..]),
            (14, &f32::INFINITY.to_be_bytes()[..]),
        ] {
            let mut invalid = stagger;
            invalid[start..start + bytes.len()].copy_from_slice(bytes);
            game.on_zombie_reaction(kind, 1, &invalid);
        }
        assert!(of_kind(&game.outbox, kind).is_empty());
        assert_eq!(game.zombies.zombie(3355).unwrap().x, 10_721.0);
        let fall = [0x0d, 0x1b, 1];
        game.on_zombie_reaction(PacketType::ZombieStagger, 1, &stagger);
        assert_eq!(game.zombies.zombie(3355).unwrap().x, 10_721.5);
        assert_eq!(game.zombies.packet(3355).unwrap().dir_angle_rads, 0.5);
        game.on_zombie_reaction(PacketType::ZombieFall, 1, &fall);
        game.on_zombie_reaction(PacketType::ZombieFall, 1, &fall[..2]);
        let relayed = of_kind(&game.outbox, kind);
        assert_eq!(relayed.len(), 1);
        assert_eq!(relayed[0].target, Target::Player(2));
        assert_eq!(relayed[0].payload, stagger);
        assert!(of_kind(&game.outbox, PacketType::ZombieFall).is_empty());
        assert_eq!(game.zombies.packet(3355).unwrap().health, 1500);
        assert!(of_kind(&game.outbox, PacketType::ZombieDeath).is_empty());
    }

    #[test]
    fn zombie_fall_updates_the_dead_body_and_echoes_only_after_commit() {
        let mut game = two_players();
        use nec_proto::lifecycle::DeadBody;
        let mut backup = nec_game::fixtures::World::new();
        std::mem::swap(&mut game.inventory, &mut backup.inventory);
        let kind = PacketType::ZombieFall;
        game.on_player_update(1, &player_update(0, 65.0, 1.0));
        game.on_player_update(3, &player_update(0, 900.0, 1.0));
        game.zombies.insert(ZombiePacket::new(77, 65.5, 1.5));
        game.zombie_died(77, (65.5, 1.5, 0), 1, 0.0);
        let appearance = |game: &Game| game.inventory.store().corpse_appearances_in_cell(1, 0).remove(0).1;
        let before = appearance(&game);
        let front = DeadBody::saved_human(&before).unwrap().unwrap().fall_on_front;
        let event = [0, 77, u8::from(!front)];
        game.on_zombie_reaction(kind, 1, &[0, 78, 1]);
        game.on_zombie_reaction(kind, 1, &event[..2]);
        backup.fail_next_store_commit();
        game.on_zombie_reaction(kind, 1, &event);
        assert!(of_kind(&game.outbox, kind).is_empty());
        assert_eq!(appearance(&game), before);
        game.on_zombie_reaction(kind, 1, &event);
        let after = appearance(&game);
        assert_eq!(DeadBody::saved_human(&after).unwrap().unwrap().fall_on_front, !front);
        assert_eq!(before.iter().zip(&after).filter(|(a, b)| a != b).count(), 1);
        let relayed = of_kind(&game.outbox, kind);
        assert_eq!(relayed.len(), 2);
        for (message, player) in relayed.iter().zip([1, 2]) {
            assert_eq!(message.target, Target::Player(player));
            assert_eq!(message.payload, event);
        }
    }

    #[test]
    fn late_zombie_hit_relays_only_the_empty_swing_after_another_player_kills() {
        let mut game = two_players();
        game.on_player_update(1, &player_update(0, 10_720.0, 10_067.0));
        game.on_player_update(2, &player_update(0, 10_722.0, 10_067.0));
        let mut first = punch();
        first[22..24].copy_from_slice(&3i16.to_be_bytes());
        let mut late = first.clone();
        let end = PlayerHit::decode(&late).unwrap().entries[0].wire_range.end;
        late.truncate(end);
        late[6] = 1;
        late[11..13].copy_from_slice(&2i16.to_be_bytes());
        game.outbox.clear();
        game.on_player_hit(2, &late);
        assert!(of_kind(&game.outbox, PacketType::PlayerHit).is_empty());
        let mut zombie = ZombiePacket::new(3355, 10_721.0, 10_067.0);
        zombie.health = 1;
        game.zombies.insert(zombie);
        game.on_player_hit(1, &first);
        assert!(!game.zombies.contains(3355));
        assert!(game.corpse_expiry.has_zombie_body(3355));
        game.outbox.clear();
        game.on_player_hit(2, &late);
        let relays = of_kind(&game.outbox, PacketType::PlayerHit);
        assert_eq!(relays.len(), 2);
        for relay in relays {
            let swing = PlayerHit::decode(&relay.payload).unwrap();
            assert_eq!(swing.player, 2);
            assert!(swing.entries.is_empty());
        }
        assert!(of_kind(&game.outbox, PacketType::ZombieDeath).is_empty());
        assert!(!game.zombies.contains(3355));
        game.outbox.clear();
        late[11..13].copy_from_slice(&1i16.to_be_bytes());
        game.on_player_hit(2, &late);
        assert!(of_kind(&game.outbox, PacketType::PlayerHit).is_empty());
    }

    #[test]
    fn a_lethal_zombie_hit_publishes_death_before_the_resolved_attack() {
        let mut game = two_players();
        game.on_player_update(1, &player_update(0, 10_720.0, 10_067.0));
        game.on_player_update(2, &player_update(0, 10_722.0, 10_067.0));
        let mut zombie = ZombiePacket::new(3355, 10_721.0, 10_067.0);
        zombie.health = 1;
        game.zombies.insert(zombie);

        let mut attack = punch();
        attack[11..13].copy_from_slice(&1i16.to_be_bytes());
        attack[22..24].copy_from_slice(&3i16.to_be_bytes()); // AimAtFloor and DoShove.
        game.on_player_hit(1, &attack);

        let swing = of_kind(&game.outbox, PacketType::PlayerHit)[0];
        assert_eq!(swing.target, Target::Player(2));
        let decoded = PlayerHit::decode(&swing.payload).unwrap();
        let entry = &decoded.entries[0];
        assert!(!entry.hits[0].ignore_damage);
        assert_eq!(
            &swing.payload[entry.wire_range.clone()],
            &attack[7..entry.wire_range.end]
        );
        let delivered: Vec<_> = game.outbox.iter().map(|message| message.kind).collect();
        assert!(
            delivered
                .iter()
                .position(|kind| *kind == PacketType::ZombieDeath).unwrap()
                < delivered
                    .iter()
                    .position(|kind| *kind == PacketType::PlayerHit).unwrap()
        );
        assert!(game.zombies.packet(3355).is_none());
    }

    pub(super) fn player_swing(attacker: i16, victim: i16) -> Vec<u8> {
        weapon_swing(attacker, victim, 0, 2, 2.0)
    }

    fn weapon_swing(attacker: i16, victim: i16, weapon: i32, flags: i16, damage: f32) -> Vec<u8> {
        weapon_swing_hits(attacker, victim, weapon, flags, 0, &[(damage, false)])
    }

    fn weapon_swing_hits(
        attacker: i16,
        victim: i16,
        weapon: i32,
        flags: i16,
        target_flags: i16,
        hits: &[(f32, bool)],
    ) -> Vec<u8> {
        fn hit_player(out: &mut Vec<u8>, id: i16, flags: i16, character_flags: i16) {
            out.extend(id.to_be_bytes());
            out.push(1); // CharacterID: player.
            out.extend(character_flags.to_be_bytes());
            out.extend([0; 6]); // Three empty reactions.
            out.extend(flags.to_be_bytes()); // Player flags.
            out.extend([0; 12]); // Charge, aiming perk and combat speed.
            out.extend([0, 8]); // Attack type and AttackVars: shove.
            out.extend([0; 3]); // AttackVars' MovingObject: type, ID.
            out.extend([0; 8]); // Charge delta and recoil.
            out.extend([0; 3]); // Three empty HitInfo lists.
        }

        let mut out = 0i16.to_be_bytes().to_vec(); // Local slot.
        out.extend(weapon.to_be_bytes());
        out.push(1); // One entry.
        out.extend(157i32.to_be_bytes());
        hit_player(&mut out, attacker, flags, 0);
        out.extend(weapon.to_be_bytes());
        out.push(hits.len() as u8);
        for &(damage, ignored) in hits {
            for value in [0.5f32, 1.0, 0.0] {
                out.extend(value.to_be_bytes()); // Force and direction.
            }
            out.extend([0, 0, u8::from(ignored), 0, 1]); // Head, legs, ignore damage, miss, remove knife.
            out.extend(damage.to_be_bytes());
        }
        out.push(0); // No tracers.
        hit_player(&mut out, victim, 2, target_flags);
        out.extend([0; 12]); // Fall position and level filled by the server.
        out.extend(0.25f32.to_be_bytes());
        out
    }

    #[test]
    fn player_hit_relay_refreshes_only_landed_reactions() {
        let payload = weapon_swing(1, 2, 100, 0, 0.0);
        let mut swing = PlayerHit::decode(&payload).unwrap();
        let entry = &mut swing.entries[0];
        let relay = |entry: &nec_proto::lifecycle::PlayerHitEntry| {
            let mut out = payload[..7].to_vec();
            entry.append_player_relay(&mut out, &payload, (3.0, 4.0, 0.0));
            let decoded = PlayerHit::decode(&out).unwrap();
            assert_eq!(decoded.entries[0].hits, entry.hits);
            out.windows(13).any(|s| s == b"\x00\x0bHitReaction")
        };
        assert!(relay(entry));
        entry.hits[0].is_miss = true;
        assert!(!relay(entry));
        entry.hits.clear();
        assert!(!relay(entry));
    }

    #[test]
    fn player_hit_relay_uses_the_resolved_pellet_list() {
        let payload = weapon_swing_hits(1, 2, 100, 0, 0, &[(0.2, false), (0.4, false)]);
        let mut swing = PlayerHit::decode(&payload).unwrap();
        let entry = &mut swing.entries[0];
        entry.hits.remove(0);
        entry.hits[0].ignore_damage = true;
        entry.hits[0].is_miss = true;
        let mut relay = payload[..7].to_vec();
        entry.append_player_relay(&mut relay, &payload, (3.0, 4.0, -0.5));

        let decoded = PlayerHit::decode(&relay).unwrap();
        assert_eq!(decoded.entries[0].hits, entry.hits);
        assert!(matches!(decoded.entries[0].target, HitTarget::Player {
            id: 2, fall: (3.0, 4.0, -1.0, _), ..
        }));
    }

    #[test]
    fn stock_stomp_uses_bare_hands_for_pvp_health() {
        use nec_game::body_damage::Part;
        use nec_game::loot::Rng;

        let media = nec_game::find_media_dir().unwrap();
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = nec_game::inventory::ItemCatalog::from_scripts(&scripts);
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            catalog,
            LootTables::default(),
            42,
        ));
        for id in [1, 2] {
            let name = id.to_string();
            let descriptor = nec_proto::default_survivor_desc(&name, "");
            game.prepare_character(id, &name, 0, &[], &descriptor, &[])
                .unwrap();
            game.player_ready(id, (60.0 + f32::from(id), 0.5, 0.0));
        }
        game.health_rules.pvp = true;
        game.health_rules.safety = false;
        game.health_rules.pvp_melee = 1.0;
        let inventory = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.Shoes_ArmyBoots").unwrap();
        let item = game.inventory.build_item(registry, 100).unwrap();
        game.inventory.insert_item(&inventory, item).unwrap();
        game.complete_wear(1, 100).unwrap();

        let body = game.bodies[&2].clone();
        for (attacker_flags, target_flags) in [(0x03, 0x20), (0x43, 0x00)] {
            let swing = weapon_swing_hits(1, 2, 0, attacker_flags, target_flags, &[(10.0, false)]);
            game.on_player_hit(1, &swing);
            assert_eq!(game.bodies[&2], body);
            let parsed = PlayerHit::decode(&swing).unwrap();
            let mut relay = swing[..7].to_vec();
            parsed.entries[0].append_player_relay(&mut relay, &swing, game.positions[&2]);
            let relayed = PlayerHit::decode(&relay).unwrap();
            assert!(relayed.entries[0].hits[0].ignore_damage);
            assert_eq!(relayed.entries[0].hits[0].damage, 0.0);
        }

        let seed = (1..)
            .find(|&seed| Rng::new(seed).below(Part::ALL.len() as u32) == Part::HandL as u32)
            .unwrap();
        game.bite_rng = Rng::new(seed);
        game.on_player_hit(1, &weapon_swing_hits(1, 2, 0, 0x43, 0x20, &[(10.0, false)]));
        let health = game.bodies[&2].part(Part::HandL);
        assert!((94.0..=97.0).contains(&health), "victim hand health {health}");

        // Shoe StompPower and attacker Strength affect the attack's impact,
        // while the victim's wound uses the same BareHands damage range.
        let wound = game.bodies[&2].condition.body.parts[Part::HandL as usize].clone();
        *game.bodies.get_mut(&2).unwrap().part_mut(Part::HandL) = Default::default();
        game.complete_unequip(1, 100).unwrap();
        game.bodies.get_mut(&1).unwrap().condition.set_skill_level("Strength", 10);
        game.bite_rng = Rng::new(seed);
        game.on_player_hit(1, &weapon_swing_hits(1, 2, 0, 0x43, 0x20, &[(5.0, false)]));
        assert_eq!(
            game.bodies[&2].condition.body.parts[Part::HandL as usize],
            wound,
        );

        let bat = game.inventory.catalog().lookup("Base.BaseballBat").unwrap();
        let item = game.inventory.build_item(bat, 101).unwrap();
        game.inventory.insert_item(&inventory, item).unwrap();
        game.hands.insert(1, (101, 101));
        let swing = weapon_swing(1, 2, 101, 0, 0.1);
        let entry = PlayerHit::decode(&swing).unwrap().entries.remove(0);
        game.melee_impact_rng = Rng::new(44);
        let contact = game.player_melee_contact(1, 2, &entry, 0).0;
        assert!(contact > 0.0);
        let mut high_damage_claim = entry;
        high_damage_claim.hits[0].damage = 100.0;
        game.melee_impact_rng = Rng::new(44);
        assert_eq!(game.player_melee_contact(1, 2, &high_damage_claim, 0).0, contact);
        let endurance = |game: &Game| game.bodies[&1].condition.stats[nec_proto::health::ENDURANCE];
        let before = endurance(&game);
        game.melee_impact_rng = Rng::new(44);
        game.health_sync.insert(1, [500, 1000, 2000]);
        game.outbox.clear();
        game.on_player_hit(1, &swing);
        assert!((before - endurance(&game) - contact).abs() < 0.000001);
        assert!(of_kind(&game.outbox, PacketType::PlayerDamage)
            .iter().any(|out| out.target == Target::Player(2)));
        let attacker_stats = |game: &Game| game.outbox.iter()
            .filter(|out| out.kind == PacketType::PlayerStats && out.target == Target::Player(1))
            .count();
        game.tick_condition_sync(999);
        assert_eq!(attacker_stats(&game), 0);
        game.tick_condition_sync(1000);
        assert_eq!(attacker_stats(&game), 1);

        let stats = &mut game.bodies.get_mut(&1).unwrap().condition.stats;
        stats[nec_proto::health::ENDURANCE] = before;
        stats[nec_proto::health::STRESS] = 0.3;
        stats[nec_proto::health::NICOTINE_WITHDRAWAL] = 0.3;
        game.melee_impact_rng = Rng::new(44);
        let stressed_contact = game.player_melee_contact(1, 2, &high_damage_claim, 0).0;
        assert!(stressed_contact < contact);
    }

    #[test]
    fn stock_shotgun_awards_aiming_once_across_targets_and_ignores_misses() {
        use nec_game::loot::Rng;

        let media = nec_game::find_media_dir().unwrap();
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = nec_game::inventory::ItemCatalog::from_scripts(&scripts);
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            catalog,
            LootTables::default(),
            42,
        ));
        for id in [1, 2, 3, 4, 5, 6] {
            let name = id.to_string();
            let descriptor = nec_proto::default_survivor_desc(&name, "");
            game.prepare_character(id, &name, 0, &[], &descriptor, &[])
                .unwrap();
            game.player_ready(id, (60.0 + f32::from(id), 0.5, 0.0));
        }
        game.health_rules.pvp = true;
        game.health_rules.safety = false;
        let inventory = ContainerId::PlayerInventory { player: 1 };
        let prime = |game: &mut Game, name: &str, id| {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            let mut tail = item.weapon().unwrap();
            tail.round_chambered = true;
            let item = item
                .with_weapon(&tail)
                .unwrap()
                .with_current_ammo_count(2)
                .unwrap();
            game.inventory.insert_item(&inventory, item).unwrap();
            game.hands.insert(1, (id, -1));
        };
        let aim_xp = |game: &Game| {
            game.bodies[&1]
                .condition
                .other_skill_xp
                .get("Aiming")
                .copied()
                .unwrap_or_default()
        };
        prime(&mut game, "Base.Shotgun", 100);
        // Stock 42.23 Revolver_Short, frame 28326. A zombie miss can
        // carry real damage without firing OnWeaponHitXp.
        let miss = PlayerHit::decode(&unhex(concat!(
            "000030734192010000009c000001000000000000000453686f74000000000000000000003f7f94af09000000",
            "00000000000000000b020200080046261e4c4613e9c4000000003c41f0284078d7b40000002a032b99004626",
            "278d4613d2a03effb3d43f7ffe8942078462000000000001032b9900462626444613d1b43f0906313c41f028",
            "420a6b4c0000002630734192013d91eebf3b9caa76be99949b00000001003c8356df01010041000000462626",
            "444613d1b43f0906312b99020000000e53686f7443686573745374657052000000000000000000044c454654",
            "4626268f4613d257000000003f490fdc",
        ))).unwrap();
        let entry = &miss.entries[0];
        assert!(matches!(entry.target, HitTarget::Zombie { .. }));
        let hit = &entry.hits[0];
        assert!(hit.is_miss && !hit.ignore_damage && hit.damage > 0.0);
        game.award_ranged_hit_xp(1, 100, &[entry]);
        assert_eq!(aim_xp(&game), 0.0);

        let target_pos = game.positions.insert(2, (91.0, 0.5, 0.0)).unwrap();
        let chance = game.firearm_pvp_hit_chance(1, 2, 100).unwrap();
        assert_eq!(chance, 5);
        let miss_seed = (0..100).find(|&seed| Rng::new(seed).below(100) > u32::from(chance)).unwrap();
        game.firearm_hit_rng = Rng::new(miss_seed);
        game.player_aiming_since.insert(1, (100, game.now_ms(), None));
        game.outbox.clear();
        let target_health = game.bodies[&2].overall();
        game.on_player_hit(1, &weapon_swing(1, 2, 100, 0, 0.1));
        assert_eq!(aim_xp(&game), 0.0);
        assert_eq!(game.bodies[&2].overall(), target_health);
        assert!(game.player_aiming_since[&1].2.unwrap().delay > 0.0);
        let relays = of_kind(&game.outbox, PacketType::PlayerHit);
        let target_relay = relays.iter().find(|out| out.target == Target::Player(2)).unwrap();
        let miss = PlayerHit::decode(&target_relay.payload).unwrap();
        assert_eq!(miss.entries.len(), 1);
        assert!(miss.entries[0].hits.is_empty());
        let statistics = of_kind(&game.outbox, PacketType::HitStatistic);
        assert_eq!(statistics.len(), 1);
        assert_eq!(statistics[0].target, Target::Player(1));
        assert_eq!(
            statistics[0].payload,
            [0.0_f32, 1.0, 0.0].into_iter().flat_map(f32::to_be_bytes).collect::<Vec<_>>(),
        );
        assert!(!game.outbox.iter().any(|out| out.kind == PacketType::PlayerXp));
        let missed = game.inventory.remove_item(&inventory, 100).unwrap();
        let mut tail = missed.weapon().unwrap();
        assert!(!tail.round_chambered);
        tail.round_chambered = true;
        game.inventory
            .insert_item(&inventory, missed.with_weapon(&tail).unwrap())
            .unwrap();

        game.sandbox.firearm_damage_chance = 3;
        game.firearm_hit_rng = Rng::new(miss_seed);
        game.outbox.clear();
        let strength_before = game.bodies[&1].condition.strength_xp;
        game.on_player_hit(1, &weapon_swing(1, 2, 100, 0, 0.1));
        let reaction = &of_kind(&game.outbox, PacketType::PlayerHit)[0].payload;
        assert!(PlayerHit::decode(reaction).unwrap().entries[0].hits[0].ignore_damage);
        let statistics = of_kind(&game.outbox, PacketType::HitStatistic);
        assert_eq!(
            statistics[0].payload,
            [1.0_f32, 1.0, 1.0].into_iter().flat_map(f32::to_be_bytes).collect::<Vec<_>>(),
        );
        assert_eq!(game.bodies[&2].overall(), target_health);
        assert_eq!(aim_xp(&game), 0.0);
        assert_eq!(game.bodies[&1].condition.strength_xp, strength_before + 2.0);
        game.inventory.remove_item(&inventory, 100).unwrap();
        game.positions.insert(2, target_pos);
        game.sandbox.firearm_damage_chance = 2;
        game.health_rules.pvp_firearm = 0.1;
        prime(&mut game, "Base.Shotgun", 100);

        let hit_seed = (0..50_000).find(|&seed| {
            let mut rng = Rng::new(seed);
            (0..3).all(|_| rng.below(100) <= 5)
        }).unwrap();
        game.firearm_hit_rng = Rng::new(hit_seed);
        let mut shotgun = weapon_swing_hits(1, 2, 100, 0, 0, &[(0.1, true), (0.1, false)]);
        shotgun[6] = 2;
        shotgun.extend_from_slice(&weapon_swing(1, 3, 100, 0, 0.1)[7..]);
        game.on_player_hit(1, &shotgun);
        let relay = &of_kind(&game.outbox, PacketType::PlayerHit).last().unwrap().payload;
        let relay = PlayerHit::decode(relay).unwrap();
        assert_eq!(relay.entries[0].hits.len(), 2);
        assert!(relay.entries[0].hits.iter().all(|hit| !hit.ignore_damage));
        for (target, pellets) in [(2, 2.0), (3, 1.0)] {
            use nec_game::body_damage::Part;

            // Stock BodyDamage rolls the authored JS-2000 bounds for each
            // pellet, separately from the damage reported by the swing.
            let damage: f32 = Part::ALL.into_iter().map(|part| {
                let region = match part {
                    Part::Head | Part::Neck => 4.0,
                    Part::TorsoUpper => 2.0,
                    _ => 1.0,
                };
                (100.0 - game.bodies[&target].part(part)) / region
            }).sum();
            assert!((pellets * 2.25..=pellets * 3.30).contains(&damage), "{damage}");
        }
        assert!((aim_xp(&game) - 0.675).abs() < 1e-6);
        assert!(game.outbox.iter().any(|out| out.kind == PacketType::PlayerXp
            && out.target == Target::Player(1)
            && out.payload == game.bodies[&1].condition.player_xp(1)));
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let saved = nec_proto::health::SavedProfile::decode(
            &game.inventory.store().get(&key).unwrap(),
        ).unwrap();
        assert_eq!(saved.condition.other_skill_xp["Aiming"], aim_xp(&game));
        game.on_player_hit(1, &shotgun);
        assert!((aim_xp(&game) - 0.675).abs() < 1e-6); // Empty chamber, so no second award.

        prime(&mut game, "Base.AssaultRifle", 101);
        game.bodies.get_mut(&1).unwrap().condition.set_skill_level("Aiming", 5);
        let rank_five = aim_xp(&game);
        // The shotgun can kill its targets. Give the rifle two fresh targets.
        let mut rifle = weapon_swing(1, 4, 101, 0, 0.1);
        rifle[6] = 2;
        rifle.extend_from_slice(&weapon_swing(1, 5, 101, 0, 0.1)[7..]);
        game.firearm_hit_rng = Rng::new(hit_seed);
        game.on_player_hit(1, &rifle);
        assert_eq!(aim_xp(&game), rank_five + 0.5);

        for (weapon, id) in [("Base.Revolver_CapGun", 102), ("Base.Rifle_CapGun", 103)] {
            prime(&mut game, weapon, id);
            let victim_before = game.bodies[&6].clone();
            let aim_before = aim_xp(&game);
            game.outbox.clear();
            game.on_player_hit(1, &weapon_swing(1, 6, id, 0, 0.5));
            assert_eq!(game.bodies[&6], victim_before);
            assert_eq!(aim_xp(&game), aim_before);
            assert!(!game.outbox.iter().any(|out| out.kind == PacketType::PlayerHit));
        }
    }

    #[test]
    fn firearm_pvp_uses_the_server_weapon_and_bullet_defenses() {
        check_pvp_clothing_wear(true);
    }

    #[test]
    fn blunt_pvp_uses_scratch_defense_and_publishes_garment_wear() {
        check_pvp_clothing_wear(false);
    }

    #[test]
    fn a_blocked_stab_can_trigger_armour_spikes_against_the_attacker() {
        use nec_game::{body_damage::Part, condition::random_unit, loot::Rng};
        use nec_game::scripts::{ItemScript, ScriptCatalog, ScriptName, WeaponScript};
        let knife = ItemScript {
            kind: "weapon".into(),
            weapon: WeaponScript {
                melee: true,
                swing_animation: Some("Stab".into()),
                min_damage: Some(0.5),
                max_damage: Some(0.5),
                ..Default::default()
            },
            ..Default::default()
        };
        let guarded = ItemScript { tags: vec!["base:handguard".into()], ..knife.clone() };
        let catalog = nec_game::inventory::ItemCatalog::from_scripts(&ScriptCatalog {
            items: ["Knife", "SpikedArmor", "IcePick", "GuardedKnife", "PaddedGloves"].map(|name| ScriptName {
                module: "Base".into(), name: name.into(),
            }).to_vec(),
            item_scripts: vec![knife.clone(), ItemScript {
                kind: "clothing".into(),
                body_location: Some("Jacket".into()),
                clothing_item: Some("TestArmor".into()),
                blood_location: vec!["Hands".to_owned()],
                tags: vec!["base:spiked".into()],
                bite_defense: 100.0,
                can_have_holes: false,
                ..Default::default()
            }, knife, guarded, ItemScript {
                kind: "clothing".into(),
                body_location: Some("Hands".into()),
                clothing_item: Some("TestGloves".into()),
                blood_location: vec!["Hands".into()],
                weapon_hit_armour_sound: Some("ArmourMeleeHitSportsPadding".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap), Box::new(MemoryStore::new()),
            catalog, LootTables::default(), 42,
        ));
        for id in [1, 2] {
            game.prepare_character(id, &id.to_string(), 0, &[], &[], &[]).unwrap();
            game.player_ready(id, (60.0 + f32::from(id), 0.5, 0.0));
            let item = game.inventory.build_item(id - 1, i32::from(id)).unwrap();
            game.inventory.insert_item(&ContainerId::PlayerInventory { player: id }, item).unwrap();
        }
        game.complete_wear(2, 2).unwrap();
        let gloves = game.inventory.build_item(4, 4).unwrap();
        game.inventory.insert_item(&ContainerId::PlayerInventory { player: 1 }, gloves).unwrap();
        game.complete_wear(1, 4).unwrap();
        game.health_rules.pvp = true;
        game.health_rules.safety = false;
        game.health_rules.pvp_melee = 1.0;
        // Keep the separate contact roll away from the spiked hands in this test.
        let impact_seed = (1..).find(|&seed| {
            let mut rng = Rng::new(seed);
            random_unit(&mut rng);
            rng.below(10) == Part::ForeArmL as u32
        }).unwrap();
        let wound_seed = (1..).find(|&seed| {
            Rng::new(seed).below(Part::ALL.len() as u32) == Part::HandL as u32
        }).unwrap();
        game.melee_impact_rng = Rng::new(impact_seed);
        game.bite_rng = Rng::new(wound_seed);
        game.on_player_hit(1, &weapon_swing(1, 2, 1, 0, 0.0));
        assert_eq!(game.bodies[&2].overall(), 100.0);
        let parts = &game.bodies[&1].condition.body.parts;
        assert!(parts[nec_game::body_damage::Part::HandR as usize].health < 100.0);
        assert_eq!(parts[nec_game::body_damage::Part::HandL as usize].health, 100.0);
        let blood = game.floor_blood_splats(7, 0);
        assert_eq!(blood.len(), 3);
        assert!(blood.iter().all(|mark| mark.as_bytes()[..3] == [159, 15, 0]));
        let mut recoil_sound = vec![2, 0, 1];
        nec_proto::services::put_utf(&mut recoil_sound, "ArmourMeleeHitSportsPadding");
        recoil_sound.push(0);
        for id in [1, 2] {
            assert!(game.outbox.iter().any(|message| {
                message.kind == PacketType::PlaySound && message.target == Target::Player(id)
                    && message.payload == recoil_sound
            }));
        }
        let right_hand = parts[nec_game::body_damage::Part::HandR as usize].health;
        let guard = game.inventory.build_item(3, 3).unwrap();
        game.inventory.insert_item(&ContainerId::PlayerInventory { player: 1 }, guard).unwrap();
        game.melee_impact_rng = Rng::new(impact_seed);
        game.bite_rng = Rng::new(wound_seed);
        game.on_player_hit(1, &weapon_swing(1, 2, 3, 0, 0.0));
        assert_eq!(game.bodies[&1].condition.body.parts[1].health, right_hand);
        assert_eq!(game.floor_blood_splats(7, 0).len(), 3);

        // The defender faces east, away from the attacker. Front-only spikes
        // cannot retaliate against this hit.
        let mut motion = player_update(2, 62.0, 0.5);
        motion.extend([0; 19]);
        game.latest_player_motion.insert(2, motion);
        game.melee_impact_rng = Rng::new(impact_seed);
        game.bite_rng = Rng::new(wound_seed);
        game.on_player_hit(1, &weapon_swing(1, 2, 1, 0, 0.0));
        assert_eq!(game.bodies[&1].condition.body.parts[1].health, right_hand);

        // The handguard suppresses the blocked-wound branch. Stock still
        // checks physical contact against spikes during the separate impact.
        game.latest_player_motion.remove(&2);
        let guarded_contact = (1..).find(|&seed| {
            let mut rng = Rng::new(seed);
            random_unit(&mut rng);
            rng.below(10) == Part::HandL as u32
        }).unwrap();
        game.bite_rng = Rng::new(wound_seed);
        game.melee_impact_rng = Rng::new(guarded_contact);
        game.on_player_hit(1, &weapon_swing(1, 2, 3, 0, 0.0));
        assert!(game.bodies[&1].part(Part::HandR) < right_hand);
    }

    #[test]
    fn pvp_shoves_retaliate_from_spike_contact_and_stomp_wounds() {
        use nec_game::{body_damage::Part, condition::random_unit, loot::Rng};

        let media = nec_game::find_media_dir().unwrap();
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = nec_game::inventory::ItemCatalog::from_scripts(&scripts);
        for (armor, part, defense, pose, flags, penetrates, expected) in [
            ("Base.GreaveSpike_Left", Part::LowerLegL, 60, 0x20, 0x43, true, &[Part::FootR][..]),
            ("Base.GreaveSpike_Left", Part::LowerLegL, 60, 0x28, 0x43, true, &[][..]),
            ("Base.GreaveSpike_Left", Part::LowerLegL, 60, 0x20, 0x43, false, &[][..]),
            ("Base.VambraceSpike_Left", Part::ForeArmL, 80, 0x28, 0x43, true, &[Part::FootR][..]),
            ("Base.Hat_CrashHelmetFULL_Spiked", Part::Head, 100, 0x20, 0x03, false, &[Part::FootR][..]),
            ("Base.Hat_CrashHelmetFULL_Spiked", Part::Head, 100, 0x28, 0x03, false, &[][..]),
            ("Base.Hat_CrashHelmetFULL_Spiked", Part::Head, 100, 0x00, 0x02, false, &[Part::HandL, Part::HandR][..]),
        ] {
            let mut game = Game::new(Inventory::new(
                Box::new(nec_game::fixtures::FakeMap),
                Box::new(MemoryStore::new()),
                catalog.clone(),
                LootTables::default(),
                42,
            ));
            for id in [1, 2] {
                let name = id.to_string();
                let descriptor = nec_proto::default_survivor_desc(&name, "");
                game.prepare_character(id, &name, 0, &[], &descriptor, &[]).unwrap();
                game.player_ready(id, (61.0 + f32::from(id - 1) * 0.4, 0.5, 0.0));
            }
            game.health_rules.pvp = true;
            game.health_rules.safety = false;
            game.health_rules.pvp_melee = 1.0;
            let registry = game.inventory.catalog().lookup(armor).unwrap();
            let item = game.inventory.build_item(registry, 100).unwrap();
            game.inventory.insert_item(&ContainerId::PlayerInventory { player: 2 }, item).unwrap();
            game.complete_wear(2, 100).unwrap();

            let seed = (1..).find(|&seed| {
                let mut rng = Rng::new(seed);
                let rolled_part = rng.below(Part::ALL.len() as u32);
                let blocked = rng.below(100) < defense;
                rolled_part == part as u32 && blocked != penetrates
            }).unwrap();
            game.bite_rng = Rng::new(seed);
            let impact_part = if flags == 0x43 { Part::TorsoLower } else { Part::Head };
            let impact_seed = (1..).find(|&seed| {
                let mut rng = Rng::new(seed);
                random_unit(&mut rng);
                rng.below(10) == impact_part as u32
            }).unwrap();
            game.melee_impact_rng = Rng::new(impact_seed);
            let hit = weapon_swing_hits(1, 2, 0, flags, pose, &[(10.0, flags != 0x43)]);
            game.on_player_hit(1, &hit);

            let case = format!("{armor}, flags={flags:#x}, pose={pose:#x}, penetrates={penetrates}");
            assert_eq!(game.bodies[&2].part(part) < 100.0, penetrates, "{case}");
            for part in Part::ALL {
                let health = game.bodies[&1].part(part);
                if expected.contains(&part) {
                    // The stock Ice Pick rolls 0.6â€“0.9 damage, scaled by 15.
                    assert!((86.5..=91.0).contains(&health), "{case}: health={health}");
                    let wound = &game.bodies[&1].condition.body.parts[part as usize];
                    assert!(
                        wound.scratch_time > 0.0 || wound.cut_time > 0.0 || wound.deep_wound_time > 0.0,
                        "{case}"
                    );
                } else {
                    assert_eq!(health, 100.0, "{case}: {part:?}");
                }
            }
        }
    }

    pub(super) fn pvp_fixture(firearm: bool) -> (Game, Vec<u8>) {
        use nec_game::scripts::{ItemScript, ScriptCatalog, ScriptName, WeaponScript};
        let catalog = nec_game::inventory::ItemCatalog::from_scripts(&ScriptCatalog {
            items: [if firearm { "Pistol" } else { "Club" }, "TestArmor"]
                .into_iter()
                .map(|name| ScriptName {
                    module: "Base".into(),
                    name: name.into(),
                })
                .collect(),
            item_scripts: vec![
                ItemScript {
                    kind: "weapon".into(),
                    weapon: WeaponScript {
                        ranged: firearm,
                        aimed_firearm: firearm,
                        blunt: !firearm,
                        min_damage: Some(0.5),
                        max_damage: Some(0.5),
                        hit_chance: Some(0),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ItemScript {
                    kind: "clothing".into(),
                    body_location: Some("Jacket".into()),
                    clothing_item: Some("TestArmor".into()),
                    blood_location: ["Hands", "Jacket", "Head", "Trousers", "Shoes"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                    bullet_defense: if firearm { 0.5 } else { 0.0 },
                    scratch_defense: if firearm { 0.0 } else { 100.0 },
                    bullet_hit_armour_sound: Some("ArmourFirearmHitChainmail".to_owned()),
                    weapon_hit_armour_sound: Some("ArmourMeleeHitChainmail".to_owned()),
                    condition_lower_chance: 1,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            catalog,
            LootTables::default(),
            42,
        ));
        for id in [1, 2] {
            game.prepare_character(id, &id.to_string(), 0, &[], &[], &[])
                .unwrap();
            game.player_ready(id, (60.0 + f32::from(id), 0.5, 0.0));
        }
        let mut weapon = game.inventory.build_item(0, 781).unwrap();
        if firearm {
            let mut tail = weapon.weapon().unwrap();
            tail.min_damage = 0.01;
            tail.max_damage = 0.01;
            weapon = weapon.with_weapon(&tail).unwrap();
        }
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 1 }, weapon)
            .unwrap();
        (game, weapon_swing(1, 2, 781, 0, 0.0))
    }

    fn check_pvp_clothing_wear(firearm: bool) {
        let (mut game, packet) = pvp_fixture(firearm);
        game.health_rules.pvp = false;
        game.health_rules.safety = false;
        game.on_player_hit(1, &packet);
        assert_eq!(game.bodies[&2].overall(), 100.0);
        let armor = game.inventory.build_item(1, 782).unwrap();
        let armored = ContainerId::PlayerInventory { player: 2 };
        game.inventory.insert_item(&armored, armor).unwrap();
        game.complete_wear(2, 782).unwrap();
        let initial_armor = game.inventory.items_in(&armored).unwrap();
        let initial_body = game.bodies[&2].clone();
        game.outbox.clear();
        game.on_player_hit(1, &packet);
        assert_eq!(game.inventory.items_in(&armored).unwrap(), initial_armor);
        assert_eq!(game.bodies[&2], initial_body);
        assert_eq!(game.outbox.len(), 2);
        assert_eq!(game.outbox[1].target, Target::Player(1));
        let relay = &game.outbox[0];
        assert_eq!(relay.kind, PacketType::PlayerHit);
        assert_eq!(relay.target, Target::Player(2));
        let swing = PlayerHit::decode(&relay.payload).unwrap();
        assert_eq!((swing.player, swing.weapon), (1, 781));
        assert!(swing.entries.is_empty());
        game.outbox.clear();

        game.health_rules.pvp = true;
        // This fixture tests armor and damage after a hit, so force both accuracy rolls to land.
        use nec_game::loot::Rng;
        let hit_seed = (0..10_000).find(|&seed| {
            let mut rng = Rng::new(seed);
            (0..2).all(|_| rng.below(100) <= 5)
        }).unwrap();
        game.firearm_hit_rng = Rng::new(hit_seed);
        if firearm {
            // A stock integer roll of zero blocks even fractional defense.
            let defense_seed = (0..10_000).find(|&seed| {
                let mut rng = Rng::new(seed);
                rng.below(17) == 0 && rng.below(100) == 0
            }).unwrap();
            game.bite_rng = Rng::new(defense_seed);
        }
        game.on_player_hit(1, &packet);
        assert_eq!(game.bodies[&2].overall(), 100.0);
        assert!(game.floor_blood_splats(7, 0).is_empty());
        let sound = if firearm { "ArmourFirearmHitChainmail" } else { "ArmourMeleeHitChainmail" };
        let mut expected = vec![2, 0, 2];
        nec_proto::services::put_utf(&mut expected, sound);
        expected.push(0);
        for id in [1, 2] {
            assert!(game.outbox.iter().any(|message| {
                message.kind == PacketType::PlaySound && message.target == Target::Player(id)
                    && message.payload == expected
            }));
        }
        let armor = game.inventory.items_in(&armored).unwrap().pop().unwrap();
        assert_eq!(armor.condition(), Some(9));
        let visual_events: Vec<_> = game
            .outbox
            .iter()
            .filter(|event| {
                event.target == Target::Player(2)
                    && matches!(
                        event.kind,
                        PacketType::SyncClothing
                            | PacketType::SyncVisuals
                            | PacketType::HumanVisual
                    )
            })
            .map(|event| event.kind)
            .collect();
        assert_eq!(
            visual_events,
            [
                PacketType::SyncClothing,
                PacketType::SyncVisuals,
                PacketType::HumanVisual
            ]
        );
        game.remove_worn_item(2, 782).unwrap();
        if firearm {
            let hand_seed = (0..100).find(|&seed| Rng::new(seed).below(17) == 0).unwrap();
            game.bite_rng = Rng::new(hand_seed);
        }
        game.on_player_hit(1, &packet);
        assert!(game.bodies[&2].overall() < 100.0);
        assert_eq!(game.floor_blood_splats(7, 0).len(), 3);
        let marks = of_kind(&game.outbox, PacketType::AddBlood);
        for id in [1, 2] {
            assert_eq!(marks.iter().filter(|mark| mark.target == Target::Player(id)).count(), 3);
        }
        if firearm {
            let hand = nec_game::body_damage::Part::HandL;
            assert!((game.bodies[&2].part(hand) - 92.5).abs() < 0.001);
        }
        assert_eq!(
            game.bodies[&2]
                .condition
                .body
                .parts
                .iter()
                .filter(|part| part.bullet)
                .count(),
            usize::from(firearm)
        );
        if firearm {
            use nec_game::body_damage::Part;
            let body = game.bodies.get_mut(&2).unwrap();
            body.condition.body = Default::default();
            body.part_mut(Part::Head).health = 10.0;
            body.part_mut(Part::Neck).health = 35.0;
            assert!((body.overall() - 0.5).abs() < 0.001);
            let pellet_seed = (0..10_000).find(|&seed| {
                let mut rng = Rng::new(seed);
                let first = rng.below(17);
                rng.below(100); // Clothing roll.
                nec_game::condition::random_unit(&mut rng); // Bleeding timer.
                first == Part::Head as u32 && rng.below(17) == Part::HandL as u32
            }).unwrap();
            game.bite_rng = Rng::new(pellet_seed);
            let packet = weapon_swing_hits(1, 2, 781, 0, 0, &[(0.0, false), (0.0, false)]);
            let swing = PlayerHit::decode(&packet).unwrap();
            game.outbox.clear();
            game.hit_player(1, 2, &swing.entries[0], &[]);
            assert!(game.dead.contains(&2));
            assert_eq!(game.floor_blood_splats(7, 0).len(), 9);
            let health = &of_kind(&game.outbox, PacketType::PlayerHealth)[0].payload;
            let hand = f32::from_be_bytes(health[2..6].try_into().unwrap());
            assert!((hand - 92.5).abs() < 0.001);
        }
    }

    #[test]
    fn safety_wheel_request_during_option_change_matches_stock() {
        let mut game = two_players();
        let request = SafetyState::default().encode_update(0);
        game.health_rules.safety = false;
        game.health_rules.pvp = false;
        game.on_change_safety(2, &request);
        assert!(of_kind(&game.outbox, PacketType::ChangeSafety).is_empty());

        game.health_rules.pvp = true;
        game.on_change_safety(2, &SafetyState::default().encode_update(1));
        assert!(of_kind(&game.outbox, PacketType::ChangeSafety).is_empty());
        game.on_change_safety(2, &request);
        let state = game.safety_state(2);
        assert!(!state.enabled && state.last && state.toggle > 0.0);
        assert!(game.safety_state(1).enabled);
        let updates = of_kind(&game.outbox, PacketType::ChangeSafety);
        assert_eq!(updates.len(), 1);
        let payload = &updates[0].payload;
        assert_eq!(payload[..8], state.encode_update(2)[..8]);
        // The live countdown can advance between send and readback.
        assert!(f32::from_be_bytes(payload[8..].try_into().unwrap()) >= state.toggle);

        game.reload_player_safety();
        for id in [1, 2] {
            let state = game.safety_state(id);
            assert!(!state.enabled && !state.last && state.toggle == 0.0);
        }
    }

    #[test]
    fn option_reload_replicates_forced_safety_and_preserves_free_choice() {
        let mut game = two_players();
        let path = std::env::temp_dir().join(format!("necrod-safety-{}.ini", std::process::id()));
        game.setup_m7_options("PVP=true\nSafetySystem=true", Some(&path), None).unwrap();
        game.on_change_safety(2, &SafetyState::default().encode_update(0));
        assert!(game.safety_state(2).toggle > 0.0);
        for (pvp, safety, enabled, updates) in [
            (false, false, true, 2),
            (true, false, false, 2),
            (true, true, false, 0),
            (false, true, true, 2),
            (true, true, true, 0),
        ] {
            game.outbox.clear();
            std::fs::write(&path, format!("PVP={pvp}\nSafetySystem={safety}")).unwrap();
            game.reload_m7_options().unwrap();
            let packets = of_kind(&game.outbox, PacketType::ChangeSafety);
            assert_eq!(packets.len(), updates);
            for id in [1, 2] {
                let state = game.safety_state(id);
                assert_eq!(state, SafetyState { enabled, last: false, cooldown: 0.0, toggle: 0.0 });
                if updates > 0 {
                    assert!(packets.iter().any(|p| matches!(p.target, Target::Near)
                        && p.payload == state.encode_update(id)));
                }
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn empty_player_event_rewrites_local_slot_and_includes_sender() {
        let mut game = two_players();
        game.on_player_update(2, &player_update(0, 1.25, 0.5));
        game.outbox.clear();
        game.on_player_hit(1, &[0; 7]);
        let packets = of_kind(&game.outbox, PacketType::PlayerHit);
        assert_eq!(packets.len(), 2);
        assert_eq!(packets[1].target, Target::Player(1));
        assert_eq!(packets[1].payload, packets[0].payload);
        assert_eq!(packets[0].target, Target::Player(2));
        assert_eq!(packets[0].payload, [0, 1, 0, 0, 0, 0, 0]);
        game.outbox.clear();
        game.on_player_hit(1, &[0, 2, 0, 0, 0, 0, 0]);
        game.on_player_hit(1, &[0, 0, 0, 0, 0, 42, 0]);
        game.on_player_hit(1, &[0; 6]);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn player_hit_reactions_follow_the_stock_safety_toggle() {
        let mut game = two_players();
        game.on_player_update(2, &player_update(0, 1.25, 0.5));
        let attack = player_swing(1, 2);
        game.on_player_hit(1, &attack);
        let empty = of_kind(&game.outbox, PacketType::PlayerHit);
        assert_eq!(empty.len(), 2);
        assert_eq!(empty[1].payload, empty[0].payload);
        assert_eq!(empty[0].payload, [0, 1, 0, 0, 0, 0, 0]);
        game.outbox.clear();

        // A request must name the sender's local slot. Its state fields have no authority.
        game.on_change_safety(2, &SafetyState::default().encode_update(2));
        assert!(game.safety_state(2).enabled);
        let request = SafetyState::default().encode_update(0);
        game.on_change_safety(2, &request);
        let update = of_kind(&game.outbox, PacketType::ChangeSafety);
        assert_eq!(update.len(), 1);
        assert_eq!(&update[0].payload[..4], &[0, 2, 0, 1]);
        game.on_change_safety(2, &request);
        assert_eq!(of_kind(&game.outbox, PacketType::ChangeSafety).len(), 1);

        game.on_player_hit(1, &attack);
        let relay = of_kind(&game.outbox, PacketType::PlayerHit);
        assert_eq!(relay.len(), 2);
        assert_eq!(relay[1].target, Target::Player(1));
        assert_eq!(relay[1].payload, relay[0].payload);
        assert_eq!(relay[0].target, Target::Player(2));
        let forwarded = PlayerHit::decode(&relay[0].payload).unwrap();
        assert_eq!(forwarded.player, 1);
        assert_eq!(forwarded.entries.len(), 1);
        let entry = &forwarded.entries[0];
        assert!(entry.standing_shove);
        assert_eq!(
            entry.target,
            HitTarget::Player {
                id: 2,
                character_flags: 0,
                fall: (1.25, 0.5, 0.0, 0.25)
            }
        );
        assert_eq!(entry.hits[0].force, 0.5);
        assert_eq!(entry.hits[0].direction, (1.0, 0.0));
        assert!(entry.hits[0].ignore_damage);
        assert!(!entry.hits[0].remove_knife);
        assert_eq!(entry.hits[0].damage, 0.0);
        assert_eq!(game.bodies[&2].overall(), 100.0);

        // Returning to safe waits for the stock toggle duration.
        game.skew_ms += 2_000;
        game.on_change_safety(2, &request);
        assert!(!game.safety_state(2).enabled);
        game.skew_ms += 2_000;
        assert!(game.safety_state(2).enabled);
        game.outbox.clear();
        game.on_player_hit(1, &attack);
        assert_eq!(game.outbox.len(), 2);
        assert_eq!(game.outbox[1].target, Target::Player(1));
        assert_eq!(game.outbox[1].payload, game.outbox[0].payload);
        assert_eq!(game.outbox[0].payload, [0, 1, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn punches_wear_a_zombie_down_and_the_server_announces_its_death_once() {
        use nec_proto::zombie::ZombiePacket;
        let mut game = game();
        let mut zombie = ZombiePacket::new(3355, 10_720.0, 10_067.0);
        zombie.health = 1500;
        game.zombies.insert(zombie);
        let mut deaths = 0;
        for swing in 0..40 {
            game.on_player_hit(1, &punch());
            deaths += of_kind(&game.outbox, PacketType::ZombieDeath).len();
            game.outbox.clear();
            if deaths > 0 {
                // Each 0.304 punch removes about 0.046 of the zombie's 1.5 health.
                assert_eq!(swing, 32);
                break;
            }
        }
        assert_eq!(deaths, 1);
        assert!(!game.zombies.contains(3355), "it left the registry");
        // Punching a zombie that is gone does nothing.
        game.on_player_hit(1, &punch());
        assert!(of_kind(&game.outbox, PacketType::ZombieDeath).is_empty());
    }

    #[test]
    fn an_aim_at_floor_melee_hit_applies_stock_damage() {
        use nec_proto::zombie::ZombiePacket;
        let mut game = game();
        let mut zombie = ZombiePacket::new(3355, 1.0, 2.0);
        zombie.health = 1776;
        game.zombies.insert(zombie);
        // Frame 12059 in example-packets-inworld: 7.045 damage, 1776 before and 719 after.
        let swing = swing_in_test_session(
            &PUNCH.replace("00000100003e9b87f8", "000000000040e170a4"),
            3, // AimAtFloor and DoShove together describe a stomp.
        );
        game.on_player_hit(1, &swing);
        assert_eq!(game.zombies.packet(3355).unwrap().health, 719);
        assert!(of_kind(&game.outbox, PacketType::ZombieDeath).is_empty());
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 0);
        game.on_player_hit(1, &swing);
        assert!(!game.zombies.contains(3355));
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
    }

    #[test]
    fn native_knife_death_transfers_only_the_attached_blade() {
        let scripts = nec_game::scripts::scan(&nec_game::find_media_dir().unwrap().join("scripts")).unwrap();
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            nec_game::inventory::ItemCatalog::from_scripts(&scripts),
            LootTables::default(),
            1,
        ));
        game.prepare_character(1, "bob", 0, &[], &[], &[]).unwrap();
        game.player_ready(1, (10747.5, 9418.1, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.KitchenKnife").unwrap();
        // Native 42.23 events at two adjacent windows, actor remapped to this session.
        for (capture, attached, x) in [
            (concat!(
                "00006abc0cea010000009c000001000000000000000a4b6e6966654465617468000c00000000",
                "000000003f8e49200a040000000000000000000000010355b0004627ee004613265d3e9f5c18",
                "3f7fffe33e6f28800000006400010355b0004627ee004613265c3e9f5c183f7fffe93e701f40",
                "000000646abc0cea013f4ccccdba4b3942bc2358d000000000014566557d0055b0020017000a",
                "4b6e696665446561746800000000003000000006424548494e444627ee004613262100000000",
                "bfc90fdb",
            ), true, 10747.5),
            (concat!(
                "0000684e646d010000009c000001000000000000000a4b6e6966654465617468000c00000000",
                "000000003f91655f02040000000000000000000000010355b1004627e6004613264d3e9f5c18",
                "3f7f9d323e7850000000006400010355b1004627e6004613264d3e9f5c183f7f9d323e785000",
                "00000064684e646d013f4ccccdb9975b16bc23c58e00000000004503034c0055b1020017000a",
                "4b6e696665446561746800000000001000000006424548494e444627e6004613261b00000000",
                "bfc90fdb",
            ), false, 10745.5),
        ] {
            let mut payload = unhex(capture);
            payload[11..13].copy_from_slice(&1i16.to_be_bytes());
            let swing = PlayerHit::decode(&payload).unwrap();
            let entry = &swing.entries[0];
            assert!(entry.knife_death && entry.hits[0].damage > 200.0);
            let HitTarget::Zombie { id, .. } = entry.target else { panic!() };
            let blade = game.inventory.build_item(registry, swing.weapon).unwrap();
            game.inventory.insert_item(&root, blade.clone()).unwrap();
            game.zombies.insert(ZombiePacket::new(id, x, 9417.55));
            game.positions.insert(1, (x, 9418.1, 0.0));
            game.hands.insert(1, (-1, -1));
            game.on_player_hit(1, &payload);
            assert!(game.zombies.contains(id));
            game.hands.insert(1, (swing.weapon, -1));
            game.positions.insert(1, (x + 5.0, 9418.1, 0.0));
            game.on_player_hit(1, &payload);
            assert!(game.zombies.contains(id));
            game.positions.insert(1, (x, 9418.1, 0.0));
            game.outbox.clear();
            game.on_player_hit(1, &payload);
            assert!(!game.zombies.contains(id));
            let death = of_kind(&game.outbox, PacketType::ZombieDeath);
            let (_, corpse) = nec_proto::lifecycle::PlayerDeath::decode_with_inventory(&death[0].payload).unwrap();
            let slot = corpse.attached.iter().find(|(slot, _)| slot == "JawStab");
            assert_eq!(slot.is_some(), attached);
            if let Some((_, index)) = slot {
                assert_eq!(corpse.container.items[*index as usize], blade);
            }
            assert_eq!(game.inventory.items_in(&root).unwrap().contains(&blade), !attached);
            assert_eq!(game.hands[&1].0 == swing.weapon, !attached);
        }
    }

    #[test]
    fn installed_crowbar_and_pistol_use_their_own_zombie_damage_scale() {
        use nec_game::inventory::ItemCatalog;
        use nec_proto::zombie::ZombiePacket;

        let Some(media) = nec_game::find_media_dir() else {
            return;
        };
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            catalog,
            LootTables::default(),
            1,
        ));
        game.prepare_character(1, "bob", 0, &[], &[], &[]).unwrap();
        game.player_ready(1, (10_720.0, 10_067.0, 0.0));
        let inventory = ContainerId::PlayerInventory { player: 1 };
        for (item_type, weapon_id, remaining) in [
            ("Base.Crowbar", 5_000_001, 1425),
            ("Base.Pistol", 5_000_002, 1000),
        ] {
            let registry = game.inventory.catalog().lookup(item_type).unwrap();
            let mut item = game.inventory.build_item(registry, weapon_id).unwrap();
            if item_type == "Base.Pistol" {
                let mut weapon = item.weapon().unwrap();
                weapon.round_chambered = true;
                item = item.with_weapon(&weapon).unwrap();
            }
            game.inventory.insert_item(&inventory, item).unwrap();
            game.hands.insert(1, (weapon_id, -1));
            let mut zombie = ZombiePacket::new(3355, 10_720.0, 10_067.0);
            zombie.health = 1500;
            game.zombies.insert(zombie);

            // Replace each entry's bare-hands ID following its last HitInfo, then the header ID.
            let capture = PUNCH
                .replace("000000640000000001", &format!("00000064{weapon_id:08x}01"))
                .replace("00000100003e9b87f8", "00000000003f000000");
            let mut swing = swing_in_test_session(&capture, 0);
            swing[2..6].copy_from_slice(&weapon_id.to_be_bytes());
            let decoded = PlayerHit::decode(&swing).unwrap();
            assert!(decoded
                .entries
                .iter()
                .all(|entry| entry.weapon == weapon_id));
            assert_eq!(decoded.entries[0].hits[0].damage, 0.5);

            game.on_player_hit(1, &swing);
            assert_eq!(
                game.zombies.packet(3355).unwrap().health,
                remaining,
                "{item_type}"
            );
            if item_type == "Base.Pistol" {
                let fired = game.own_inventory_item(1, &inventory, weapon_id).unwrap();
                assert!(!fired.weapon().unwrap().round_chambered);
            }
        }
    }

    #[test]
    fn a_zombie_death_carries_its_container_to_everyone() {
        use nec_proto::zombie::ZombiePacket;
        let mut game = game();
        let mut zombie = ZombiePacket::new(3355, 1.0, 2.0);
        zombie.health = 1;
        game.zombies.insert(zombie);
        game.on_player_hit(1, &punch());
        let sent = of_kind(&game.outbox, PacketType::ZombieDeath);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].target, Target::Near);
        let (death, items) =
            nec_proto::lifecycle::PlayerDeath::decode_with_inventory(&sent[0].payload).unwrap();
        assert_eq!(death.character, (3355, 2));
        assert_eq!(death.killer, (1, 1));
        assert_eq!(
            death.object_id.unwrap().1,
            nec_proto::lifecycle::DEAD_BODY_TYPE
        );
        assert_eq!(death.reanimate_time, -1.0);
        assert_eq!(items.container.kind, "inventorymale");
        assert_eq!(items.container.capacity, 12);
        assert!(items.worn.is_empty() && items.attached.is_empty());
    }

    #[test]
    fn a_swing_with_damage_outside_the_range_is_discarded() {
        use nec_proto::zombie::ZombiePacket;
        let mut game = game();
        let mut zombie = ZombiePacket::new(3355, 1.0, 2.0);
        zombie.health = 1;
        game.zombies.insert(zombie);
        let mut bytes = punch();
        // The Hit's damage is the f32 `0.304` (3e9b87f8): make it 500.
        let at = bytes
            .windows(4)
            .position(|w| w == [0x3e, 0x9b, 0x87, 0xf8])
            .unwrap();
        bytes[at..at + 4].copy_from_slice(&500.0f32.to_be_bytes());
        game.on_player_hit(1, &bytes);
        assert!(of_kind(&game.outbox, PacketType::ZombieDeath).is_empty());
        assert!(game.zombies.contains(3355));
    }

    #[test]
    fn a_rejected_zombie_hit_cannot_change_health_or_create_a_corpse() {
        let mut game = two_players();
        let mut zombie = ZombiePacket::new(3355, 1.0, 2.0);
        zombie.health = 1;
        game.zombies.insert(zombie);
        let mut bytes = punch();
        bytes[11..13].copy_from_slice(&2i16.to_be_bytes()); // The zombie entry names the other player.

        game.on_player_hit(1, &bytes);

        assert_eq!(game.zombies.packet(3355).unwrap().health, 1);
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 0);
        assert!(of_kind(&game.outbox, PacketType::ZombieDeath).is_empty());
        let relay = of_kind(&game.outbox, PacketType::PlayerHit);
        assert_eq!(relay.len(), 2);
        assert_eq!(relay[1].target, Target::Player(1));
        assert_eq!(relay[1].payload, relay[0].payload);
        let entries = PlayerHit::decode(&relay[0].payload).unwrap().entries;
        assert_eq!(entries.len(), 1);
        assert!(matches!(entries[0].target, HitTarget::Square(_)));
    }

    #[test]
    fn zombie_death_retries_impact_marker_with_corpse() {
        let world = nec_game::fixtures::World::new();
        world.fail_next_store_commit();
        let mut game = Game::new(world.inventory);
        game.zombies.insert(ZombiePacket::new(3355, 1.0, 2.0));
        let marker = nec_persist::Key::Meta("test:zombie-impact".into());
        game.zombie_died_with_records(3355, (1.0, 2.0, 0), 1, 0.0,
            vec![nec_persist::StoreWrite::put(marker.clone(), vec![1])]);
        assert!(game.inventory.store().get(&marker).is_none());
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 0);
        game.skew_ms += CORPSE_SAVE_RETRY_MS;
        game.tick();
        assert_eq!(game.inventory.store().get(&marker), Some(vec![1]));
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
        game.tick();
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
    }

    #[test]
    fn contact_corpse_keeps_death_and_hit_order_across_save_and_retry() {
        for fail in [false, true] {
            let path = std::env::temp_dir().join(format!("necrod-contact-body-{}-{fail}.db", std::process::id()));
            assert!(!path.exists());
            let open = || Game::new(Inventory::new(
                Box::new(nec_game::fixtures::FakeMap),
                Box::new(nec_persist::SqliteStore::open_writer_fixture(&path).unwrap()),
                bare_hands_catalog(), LootTables::default(), 1,
            ));
            let mut game = open();
            game.prepare_character(1, "bob", 0, &[], &[], &[]).unwrap();
            game.player_ready(1, (10., 20., 0.));
            game.slots.insert(1, 0);
            let mut zombie = ZombiePacket::new(3355, 10., 20.);
            zombie.health = 1;
            game.zombies.insert(zombie);
            game.outbox.clear();
            let mut writer = rusqlite::Connection::open(&path).unwrap();
            if fail {
                writer.execute_batch("CREATE TRIGGER reject_body AFTER UPDATE OF inventory ON corpses
                    BEGIN SELECT RAISE(ABORT, 'reject body'); END;").unwrap();
            }
            let lock = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
            let mut hit = punch();
            hit.truncate(PlayerHit::decode(&hit).unwrap().entries[0].wire_range.end);
            hit[6] = 1;
            game.process_player_hit(1, &hit, true);
            game.before_game_packet(1, PacketType::ZombieSimulationUnreliable, &[]);
            assert!(game.write_pending());
            assert_eq!(game.bodies[&1].condition.zombie_kills, 0);
            assert!(game.outbox.is_empty());
            assert!(game.zombies.contains(3355));
            assert_eq!(lock.query_row("SELECT count(*) FROM corpses", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
            lock.rollback().unwrap();
            assert!(!game.resolve_world_writes(true));
            if fail {
                assert!(of_kind(&game.outbox, PacketType::ZombieDeath).is_empty());
                assert_eq!(game.inventory.corpses_on(10, 20, 0), 0);
                assert_eq!(game.pending_zombie_deaths.len(), 1);
                assert_eq!(game.bodies[&1].condition.zombie_kills, 0);
                writer.execute_batch("DROP TRIGGER reject_body").unwrap();
                game.skew_ms += CORPSE_SAVE_RETRY_MS;
                game.tick();
                game.tick();
            } else {
                let kinds: Vec<_> = game.outbox.iter().map(|m| m.kind)
                    .filter(|k| matches!(k, PacketType::PlayerHit | PacketType::ZombieDeath)).collect();
                assert_eq!(kinds, [PacketType::ZombieDeath, PacketType::PlayerHit]);
            }
            assert!(!game.zombies.contains(3355));
            assert_eq!(of_kind(&game.outbox, PacketType::ZombieDeath).len(), 1);
            assert_eq!(of_kind(&game.outbox, PacketType::PlayerHit).len(), 1);
            assert_eq!(game.bodies[&1].condition.zombie_kills, 1);
            let key = game.inventory.loaded_player_profile_key(1).unwrap();
            drop(writer);
            drop(game);
            let restored = open();
            assert_eq!(restored.inventory.corpses_on(10, 20, 0), 1);
            let bytes = restored.inventory.store().get(&key).unwrap();
            assert_eq!(nec_proto::health::SavedProfile::decode(&bytes).unwrap().condition.zombie_kills, 1);
            drop(restored);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn a_lethal_hit_retries_a_failed_corpse_save_without_creating_duplicates() {
        let world = nec_game::fixtures::World::new();
        world.fail_next_store_commit();
        let mut game = Game::new(world.inventory);
        game.slots.insert(1, 0);
        let mut zombie = ZombiePacket::new(3355, 1.0, 2.0);
        zombie.health = 1;
        game.zombies.insert(zombie);

        game.on_player_hit(1, &punch());
        assert_eq!(game.zombies.packet(3355).unwrap().health, 0);
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 0);
        assert!(of_kind(&game.outbox, PacketType::ZombieDeath).is_empty());

        game.on_player_hit(1, &punch());
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 0);
        game.skew_ms += CORPSE_SAVE_RETRY_MS;
        game.tick();
        game.tick();
        assert!(!game.zombies.contains(3355));
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
        assert_eq!(of_kind(&game.outbox, PacketType::ZombieDeath).len(), 1);
        let corpse = ContainerId::DeadBody {
            x: 1,
            y: 2,
            z: 0,
            index: 0,
        };
        assert!(game.inventory.open_container(&corpse).is_ok());
    }

    /// The equip request the stock client sent (round 10): item `0x11b4b3fd` to the main hand,
    /// `maxTimeInit` 50, from the character in slot 0.
    const EQUIP_ACTION: &str = "01010000001349534571756970576561706f6e416374696f6e000000000006010009636861726163746572080000000100046974656d0607000011b4b3fd01000b6d617854696d65496e69740240490000000000000100077072696d617279050101000874776f48616e6473050001000c616c776179735475726e4f6e1b";

    fn equip_action() -> Vec<u8> {
        (0..EQUIP_ACTION.len() / 2)
            .map(|i| u8::from_str_radix(&EQUIP_ACTION[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    }

    fn game_with_a_held_item() -> Game {
        let mut game = game();
        game.prepare_character(2, "alice", 1, &[], &[], &[])
            .unwrap();
        game.inventory
            .insert_item(
                &ContainerId::PlayerInventory { player: 1 },
                nec_proto::item::ItemRecord::plain(7, 0x11b4_b3fd),
            )
            .unwrap();
        game
    }

    #[test]
    fn an_equip_action_sends_the_new_hand_to_everyone_before_done() {
        let mut game = game_with_a_held_item();
        game.on_net_timed_action(peer(), 1, &equip_action());
        let accept = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
        assert_eq!(accept.state, TransactionState::Accept);
        assert_eq!(accept.duration, Some(1_000), "50 ticks");
        assert_eq!(
            game.hands[&1],
            (-1, -1),
            "nothing is held before it is done"
        );
        game.skew_ms = 10_000;
        game.tick();
        assert_eq!(game.hands[&1], (0x11b4_b3fd, -1));
        let sent = of_kind(&game.outbox, PacketType::Equip);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].target, Target::Near);
        assert_eq!(sent[0].payload[2], 1, "ItemExist");
        assert_eq!(game.outbox[0].kind, PacketType::Equip);
        assert_eq!(
            NetTimedAction::decode(&game.outbox[1].payload)
                .unwrap()
                .state,
            TransactionState::Done
        );
    }

    #[test]
    fn an_item_the_character_does_not_have_is_not_equipped() {
        let mut game = game();
        game.on_net_timed_action(peer(), 1, &equip_action());
        game.outbox.clear();
        game.skew_ms = 10_000;
        game.tick();
        assert_eq!(game.hands[&1], (-1, -1));
        assert!(of_kind(&game.outbox, PacketType::Equip).is_empty());
    }

    #[test]
    fn a_received_equip_sets_the_hands_and_is_relayed_to_the_others() {
        let mut game = game_with_a_held_item();
        let mut body = vec![0, 0];
        body.extend_from_slice(&0x11b4_b3fdi32.to_be_bytes());
        body.extend_from_slice(&0x11b4_b3fdi32.to_be_bytes());
        game.on_equip(1, &body);
        assert_eq!(game.hands[&1], (0x11b4_b3fd, 0x11b4_b3fd));
        let sent = of_kind(&game.outbox, PacketType::Equip);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].target, Target::OthersOfPlayer(1));
        assert_eq!(
            *sent[0].payload.last().unwrap(),
            2,
            "the off hand is the same item"
        );
        // `-1` clears both hands.
        game.outbox.clear();
        let mut empty = vec![0, 0];
        empty.extend_from_slice(&(-1i32).to_be_bytes());
        empty.extend_from_slice(&(-1i32).to_be_bytes());
        game.on_equip(1, &empty);
        assert_eq!(game.hands[&1], (-1, -1));
        // An id it does not have is ignored.
        let mut other = vec![0, 0];
        other.extend_from_slice(&12345i32.to_be_bytes());
        other.extend_from_slice(&(-1i32).to_be_bytes());
        game.on_equip(1, &other);
        assert_eq!(game.hands[&1], (-1, -1));
    }

    #[test]
    fn stock_corpse_drag_requests_restore_the_same_loot_at_release() {
        check_corpse_release(false);
    }

    #[test]
    fn stock_corpse_drag_direct_release_restores_the_same_loot() {
        check_corpse_release(true);
    }

    fn check_corpse_release(direct: bool) {
        use nec_persist::Key;
        use nec_proto::lifecycle::{DeadBody, PlayerDeath};

        let mut game = game();
        let mut contents = nec_proto::item::ItemContainerData::new(
            nec_game::inventory::PLAYER_INVENTORY_KIND,
            nec_game::inventory::DEFAULT_CAPACITY,
        );
        contents
            .items
            .push(nec_proto::item::ItemRecord::plain(7, 4_000_005));
        let source = [100.5, 200.5, 0.0];
        let destination = [103.5, 204.5, 0.0];
        let (square, object_id) = game.next_corpse(source).unwrap();
        let body = DeadBody {
            position: source,
            female: false,
            descriptor: None,
            was_zombie: true,
            persistent_outfit_id: 0,
            visual: &nec_proto::lifecycle::default_visual(),
            object_id,
            container_id: 1,
            inventory: &contents,
            worn: &[("base:shirt".into(), 0)],
            attached: &[],
            fall_on_front: false,
            angle: 0.0,
            death_time: 0.0,
            reanimate_time: -1.0,
        };
        game.inventory.add_corpse(square, &body, None).unwrap();
        game.corpse_expiry.remember_zombie(object_id.0, 77, square);
        let decode = |hex: &str| {
            (0..hex.len())
                .step_by(2)
                .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
                .collect::<Vec<_>>()
        };
        let grab = decode(concat!(
            "010100000012495347726162436f72707365416374696f6e000000000002",
            "0100096368617261637465720800000001000a636f72707365426f647910000104",
        ));
        let release = decode(concat!(
            "020100000012495344726f70436f72707365416374696f6e000000000002",
            "0100096368617261637465720800000001000c7461726765745371756172651b",
        ));
        let mut drag_state = decode(concat!(
            "46285e0046136e000000000000000100257a6f6d6269652e61692e7374617465732e506c617965724472616767",
            "696e67436f72707365000000000901001b62656172696e675f66726f6d5f67726170706c655f7461726765741c",
            "0000000001001369735f7468726f775f6f75745f77696e646f77050001001369735f7468726f775f6f7665725f",
            "66656e6365050001000e67726170706c696e675f7479706501000742776444726167010013646f5f636f6e7469",
            "6e75655f67726170706c65050101001067726170706c696e675f746172676574233acd01000a646f5f67726170",
            "706c65050001001769735f7468726f775f696e746f5f636f6e7461696e6572050001000d6772756e745f636f75",
            "6e74657200000000000000000000000000",
        ));
        for (field, coordinate) in drag_state[..12].chunks_exact_mut(4).zip(source) {
            field.copy_from_slice(&coordinate.to_be_bytes());
        }
        drag_state[12..14].copy_from_slice(&1i16.to_be_bytes());
        game.positions.insert(1, source.into());
        game.prepare_character(2, "observer", 0, &[], &[], &[]).unwrap();
        game.positions.insert(2, (101.5, 200.5, 0.0));
        game.on_net_timed_action(peer(), 1, &grab);
        assert_eq!(game.timed.len(), 1);
        game.timed[0].due_ms = 0;
        game.tick();
        let key = Key::Meta("corpse_drag".into());
        assert!(game.inventory.store().get(&key).is_some());
        assert!(game.inventory.corpse_at(100, 200, 0, object_id).is_none());
        assert_eq!(game.zombies.len(), 1);
        game.on_player_state(1, &drag_state);
        assert!(of_kind(&game.outbox, PacketType::State).is_empty());
        let target = drag_state.windows(3).position(|bytes| bytes == [0x23, 0x3a, 0xcd]).unwrap() + 1;
        drag_state[target..target + 2].copy_from_slice(&game.corpse_drags[&1].zombie.to_be_bytes());
        game.on_player_state(1, &drag_state);
        let states = of_kind(&game.outbox, PacketType::State);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].target, Target::Player(2));
        assert_eq!(states[0].payload, drag_state);
        game.health_sync.insert(1, [0; 3]);
        game.sandbox.nutrition = true;
        game.bodies.get_mut(&1).unwrap().condition.nutrition[4] = 80.0;
        let stationary_cost = |game: &mut Game| {
            let before = game.bodies[&1].condition.nutrition[0];
            game.skew_ms += 1000;
            game.advance_condition(game.last_condition_ms + 1000);
            before - game.bodies[&1].condition.nutrition[0]
        };
        let holding = stationary_cost(&mut game);
        game.positions.insert(1, destination.into());
        if direct {
            let key = b"do_continue_grapple";
            let flag = drag_state.windows(key.len()).position(|v| v == key).unwrap() + key.len() + 1;
            drag_state[flag] = 0;
            game.on_player_state(1, &drag_state);
            game.on_player_state(1, &drag_state);
        } else {
            game.on_net_timed_action(peer(), 1, &release);
            assert_eq!(game.timed.len(), 1);
            game.timed[0].due_ms = 0;
            game.tick();
        }
        assert!(of_kind(&game.outbox, PacketType::ZombieDeath).is_empty());
        assert!(game.finish_corpse_drag(1, corpse_drag::Job::Drop).is_err());
        let zombie = game.corpse_drags[&1].zombie;
        let mut landed = game.zombies.packet(zombie).unwrap().clone();
        landed.grapple = None;
        landed.real_state = Some(28);
        landed.dir_angle_rads = -0.75;
        landed.x = destination[0] + 0.125;
        landed.y = destination[1];
        let connections = game.zombie_connections();
        game.zombies.tick(5000, &connections);
        assert_eq!(game.zombies.owner_of(zombie), Some(1));
        game.zombies.simulation(2, vec![landed.clone()], false, &connections);
        game.tick_corpse_throws(game.now_ms());
        assert!(game.corpse_drags.contains_key(&1));
        game.zombies.simulation(1, vec![landed.clone()], false, &connections);
        game.tick_corpse_throws(game.now_ms());
        let deaths = of_kind(&game.outbox, PacketType::ZombieDeath);
        assert_eq!(deaths.len(), 1);
        let death = PlayerDeath::decode(&deaths[0].payload[..32]).unwrap();
        let new_id = death.object_id.unwrap();
        assert_eq!(death.position, [landed.x, landed.y, destination[2]]);
        assert_eq!(death.angle, landed.dir_angle_rads);
        let saved = game.inventory.store().get(&Key::CorpseAppearance(CorpseSquare {
            x: 103, y: 204, z: 0, index: 0,
        })).unwrap();
        assert_eq!(DeadBody::saved_human(&saved).unwrap().unwrap().angle, death.angle);
        assert!(game.zombies.is_empty());
        assert_ne!(new_id, object_id);
        assert!(game.inventory.store().get(&key).is_none());
        let (_, inventory, links) = game.inventory.corpse_at(103, 204, 0, new_id).unwrap();
        assert_eq!(inventory.items[0].id(), 4_000_005);
        assert_eq!(links[0], [("base:shirt".into(), 4_000_005)]);
        // Late events for the original character must not change the new body.
        assert_ne!(zombie, 77);
        let front = DeadBody::saved_human(&saved).unwrap().unwrap().fall_on_front;
        assert!(game.apply_zombie_fall(77, !front).is_none());
        assert_eq!(game.apply_zombie_fall(zombie, !front), Some(death.position));
        let updated = game.inventory.store().get(&Key::CorpseAppearance(CorpseSquare {
            x: 103, y: 204, z: 0, index: 0,
        })).unwrap();
        assert_eq!(DeadBody::saved_human(&updated).unwrap().unwrap().fall_on_front, !front);
        let (_, inventory, links) = game.inventory.corpse_at(103, 204, 0, new_id).unwrap();
        assert_eq!(inventory.items[0].id(), 4_000_005);
        assert_eq!(links[0], [("base:shirt".into(), 4_000_005)]);
        let released = stationary_cost(&mut game);
        assert!(released > 0.0 && (holding - 8.0 * released).abs() < 0.001);
    }

    #[test]
    fn a_zombies_body_opens_and_gives_up_its_items_to_the_player() {
        let mut game = game();
        let mut contents = nec_proto::item::ItemContainerData::new(
            nec_game::inventory::PLAYER_INVENTORY_KIND,
            nec_game::inventory::DEFAULT_CAPACITY,
        );
        contents
            .items
            .push(nec_proto::item::ItemRecord::plain(7, 4_000_005));
        let position = [100.0, 200.0, 0.0];
        let (square, object_id) = game.next_corpse(position).unwrap();
        let body = nec_proto::lifecycle::DeadBody {
            position,
            female: false,
            descriptor: None,
            was_zombie: true,
            persistent_outfit_id: 0,
            visual: &nec_proto::lifecycle::default_visual(),
            object_id,
            container_id: 1,
            inventory: &contents,
            worn: &[],
            attached: &[],
            fall_on_front: false,
            angle: 0.0,
            death_time: 0.0,
            reanimate_time: -1.0,
        };
        game.inventory.add_corpse(square, &body, None).unwrap();
        let body = ContainerId::DeadBody {
            x: 100,
            y: 200,
            z: 0,
            index: 0,
        };
        assert_eq!(game.inventory.open_container(&body).unwrap().len(), 1);
        assert_eq!(game.inventory.corpses_on(100, 200, 0), 1);
        let request = ItemTransaction {
            id: 4,
            state: TransactionState::Request,
            player: 1,
            entries: vec![TransactionEntry {
                item_id: 4_000_005,
                source: body.clone(),
                destination: ContainerId::PlayerInventory { player: 1 },
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        game.on_item_transaction(peer(), 1, &request.encode());
        let accept = ItemTransaction::decode(&game.outbox[0].payload).unwrap();
        assert_eq!(accept.state, TransactionState::Accept);
        game.skew_ms = 100_000;
        game.tick();
        assert!(game.inventory.open_container(&body).unwrap().is_empty());
    }

    #[test]
    fn first_corpse_open_waits_for_durability_and_retries_without_a_second_roll() {
        use nec_proto::zombie::ZombiePacket;
        let path = std::env::temp_dir().join(format!("necrod-loot-{}.db", std::process::id()));
        assert!(!path.exists());
        let open = || Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(nec_persist::SqliteStore::open_writer_fixture(&path).unwrap()),
            bare_hands_catalog(), LootTables::default(), 1,
        ));
        let mut game = open();
        game.prepare_character(1, "bob", 0, &[], &[], &[]).unwrap();
        game.prepare_character(2, "eve", 0, &[], &[], &[]).unwrap();
        game.player_ready(1, (10.0, 20.0, 0.0));
        game.player_ready(2, (11.0, 20.0, 0.0));
        game.slots.insert(1, 0);
        let mut zombie = ZombiePacket::new(3355, 10.0, 20.0);
        zombie.health = 1;
        game.zombies.insert(zombie);
        game.on_player_hit(1, &punch());
        game.outbox.clear();
        let container = ContainerId::DeadBody { x: 10, y: 20, z: 0, index: 0 };
        let request = RequestItemsForContainer { player: 0, container: container.clone() }.encode();
        assert!(!game.inventory.is_explored(&container).unwrap());
        let mut writer = rusqlite::Connection::open(&path).unwrap();
        writer.execute_batch("CREATE TRIGGER fail_loot AFTER UPDATE OF inventory ON corpses
            BEGIN SELECT RAISE(ABORT, 'reject fill'); END;").unwrap();
        game.on_request_items(peer(), 1, &request);
        assert!(game.pending_publication.is_some());
        assert!(!game.resolve_world_writes(true));
        assert!(game.outbox.is_empty());
        assert!(!game.inventory.is_explored(&container).unwrap());
        writer.execute_batch("DROP TRIGGER fail_loot").unwrap();
        let lock = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        game.on_request_items(peer(), 1, &request);
        game.before_game_packet(2, PacketType::ZombieSimulationUnreliable, &[]);
        assert!(game.resolve_world_writes(false));
        assert!(game.outbox.is_empty());
        // Contact37 frames 32310 and 32312, adapted to the local player
        // and bare hands. Only the empty square can relay before unlock.
        let cost = [0; 12];
        let before = game.bodies[&1].condition.stats[nec_proto::health::ENDURANCE];
        game.before_game_packet(1, PacketType::AttackCollisionCheck, &cost);
        game.on_attack_collision(1, &cost);
        assert!(game.exertion_pending());
        let miss = swing_in_test_session(&concat!(
            "000006ef243101000000990000010000000000000008486561644c656674000000000000000000003f879be708",
            "00000000000000000000000000000006ef243101000000000000000000000000000000000000000000004627f40046132c0000000000"
        ).replace("06ef2431", "00000000"), 0);
        game.before_game_packet(1, PacketType::PlayerHit, &miss);
        game.on_player_hit(1, &miss);
        assert!(game.resolve_world_writes(false));
        assert!(game.exertion_pending());
        assert_eq!(game.bodies[&1].condition.stats[nec_proto::health::ENDURANCE], before);
        let relays = of_kind(&game.outbox, PacketType::PlayerHit);
        assert_eq!(relays.len(), 2);
        for id in [1, 2] {
            assert!(relays.iter().any(|relay| matches!(relay.target, Target::Player(dst) if dst == id)));
        }
        assert!(of_kind(&game.outbox, PacketType::AddInventoryItemToContainer).is_empty());
        game.outbox.clear();
        lock.rollback().unwrap();
        game.before_game_packet(2, PacketType::RequestItemsForContainer, &request);
        assert!(game.bodies[&1].condition.stats[nec_proto::health::ENDURANCE] < before);
        assert!(game.pending_publication.is_none());
        assert_eq!(game.outbox.len(), 1);
        assert!(matches!(game.outbox[0].target, Target::Near));
        game.on_request_items(peer(), 2, &request);
        assert_eq!(game.outbox.len(), 2);
        assert!(matches!(game.outbox[1].target, Target::Peer(_)));
        assert_eq!(game.outbox[0].payload, game.outbox[1].payload);
        let reply = game.outbox.remove(0).payload;
        drop(writer);
        drop(game);
        let mut restored = open();
        assert!(restored.inventory.is_explored(&container).unwrap());
        let items = restored.inventory.open_container(&container).unwrap();
        assert_eq!(reply, inventory::encode_add_items(&container, &items));
        drop(restored);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_dead_zombie_registers_a_lootable_body_without_broadcasting_a_duplicate() {
        use nec_proto::zombie::ZombiePacket;
        let mut game = game();
        let mut zombie = ZombiePacket::new(3355, 10.0, 20.0);
        zombie.health = 1;
        game.zombies.insert(zombie);
        game.on_player_hit(1, &punch());
        let order: Vec<PacketType> = game.outbox.iter().map(|out| out.kind).collect();
        assert_eq!(order, [PacketType::ZombieDeath]);
        assert_eq!(game.inventory.corpses_on(10, 20, 0), 1);
        assert!(game.inventory.corpses_in_chunk(0, 2).is_empty());
        let bodies = game.inventory.corpses_in_chunk(1, 2);
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0].0, (2, 4, 0));
        assert_eq!(bodies[0].1.len(), 1);
    }

    #[test]
    fn spawned_zombie_keys_and_wear_survive_death_looting_and_sqlite_reload() {
        use nec_game::population::Outfits;
        use nec_game::GameData;
        use nec_persist::SqliteStore;
        use nec_proto::lifecycle::{visual_with_marks, PlayerDeath};

        let Some(media) = nec_game::find_media_dir() else {
            return;
        };
        let mut data = GameData::load(&media, "Muldraugh, KY").unwrap();
        let world = &data.world;
        let (mut door, mut inside, mut outside) = (None, (0, 0, 0), (0, 0, 0));
        'chunks: for wy in 1174..1180 {
            for wx in 1340..1346 {
                let chunk = world.chunk(wx, wy).unwrap();
                for square in chunk.squares.iter().filter(|square| square.z == 0) {
                    let (x, y) = (wx * 8 + i32::from(square.x), wy * 8 + i32::from(square.y));
                    for (index, sprite) in square.sprites.iter().enumerate() {
                        let Some(ObjectClass::Door(tile)) = world.tiles().class_of(*sprite) else {
                            continue;
                        };
                        let at = (x, y, 0);
                        let other = if tile.north {
                            (x, y - 1, 0)
                        } else {
                            (x - 1, y, 0)
                        };
                        let ids = [at, other].map(|(x, y, z)| world.building_id_at(x, y, z));
                        (inside, outside) = match ids {
                            [Some(_), None] => (at, other),
                            [None, Some(_)] => (other, at),
                            _ => continue,
                        };
                        if world.room_id_at(outside.0, outside.1, 0).is_some() {
                            continue;
                        }
                        door = Some(ObjectRef {
                            x,
                            y,
                            z: 0,
                            index: index as i16,
                        });
                        break 'chunks;
                    }
                }
            }
        }
        let door = door.expect("installed Muldraugh fixture has an exterior door");
        let door_chunk = (door.x.div_euclid(8), door.y.div_euclid(8));
        let door_square = (door.x, door.y, 0);
        let spawn_chunk = (inside.0.div_euclid(8), inside.1.div_euclid(8));
        let mut spawn = world.chunk(spawn_chunk.0, spawn_chunk.1).unwrap();
        spawn.squares.retain(|square| {
            square.z == 0
                && i32::from(square.x) == inside.0.rem_euclid(8)
                && i32::from(square.y) == inside.1.rem_euclid(8)
        });
        assert_eq!(spawn.squares.len(), 1);
        assert!(world.tiles().is_walkable_floor(&spawn.squares[0].sprites));
        spawn.intensity = 24;
        data.population.sandbox.zombies = nec_game::population::ZombiePopulation::Legacy(1);
        data.population.sandbox = data.population.sandbox.clone().overridden_by("KeyLootNew = 1.1,");
        data.population.outfits = Outfits::parse(
            "table.insert(ZombiesZoneDefinition.Default, {name = 'Security', chance = 100})",
        );

        let dir = std::env::temp_dir().join(format!("necrod-m5-corpse-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let save = dir.join("world.db");
        let mut game = Game::new(data.inventory(Box::new(SqliteStore::open(&save).unwrap()), 17));
        game.set_zombie_seed(17);
        game.set_sandbox(data.population.sandbox.clone());
        game.set_world(world.clone());
        game.set_outfits(data.outfit_items.clone(), data.population.table.clone());
        game.key_names = data.key_names.clone();
        game.prepare_character(1, "first", 0, &[], &[], &[])
            .unwrap();
        game.prepare_character(2, "second", 0, &[], &[], &[])
            .unwrap();

        object_state::set_door(
            game.inventory.store_mut(),
            door_square,
            door.index,
            false,
            true,
        )
        .unwrap();
        game.prepare_chunk_apertures(
            door_chunk.0,
            door_chunk.1,
            &world.chunk(door_chunk.0, door_chunk.1).unwrap(),
        ).unwrap();
        let door_state = |game: &Game| {
            object_state::door_of(game.inventory.store(), door_square, door.index).unwrap()
        };
        let (false, true, true, lock) = door_state(&game) else {
            panic!("the closed exterior door should have a building lock");
        };
        assert!(lock >= 0);
        assert_eq!(
            game.spawn_chunk_zombies(&data.population, spawn_chunk.0, spawn_chunk.1, &spawn),
            24
        );
        let (ring_id, ring) = game
            .zombie_keys
            .iter()
            .filter(|(_, item)| item.bag().is_some())
            .min_by_key(|(id, _)| *id)
            .map(|(&id, item)| (id, item.clone()))
            .expect("spawn creates a key ring");
        let (loose_id, loose) = game
            .zombie_keys
            .iter()
            .filter(|(_, item)| item.key().is_some())
            .min_by_key(|(id, _)| *id)
            .map(|(&id, item)| (id, item.clone()))
            .expect("spawn creates a loose key");
        let ring_data = ring.bag().unwrap();
        let [nested] = ring_data.contents.items.as_slice() else {
            panic!("ring should contain one building key");
        };
        for key in [nested, &loose] {
            assert_eq!(key.key().unwrap().key_id, lock);
            assert_ne!(key.id(), lock);
        }
        assert_ne!(nested.id(), loose.id());

        let stand = |(x, y, z): (i32, i32, i32)| (x as f32 + 0.5, y as f32 + 0.5, z as f32);
        let (x, y, z) = stand(outside);
        game.positions.insert(1, (x, y, z));
        let mut moved = game.zombies.packet(ring_id).unwrap().clone();
        let outfit = moved.outfit_id;
        let skin_index = moved.skin_texture_index as i8;
        assert!(game.zombie_appearances[&ring_id].1.garments.len() > 1);
        let appearance_bytes = |game: &Game| {
            let appearance = &game.zombie_appearances[&ring_id].1;
            visual_with_marks(skin_index, &appearance.hair, &appearance.marks)
        };
        let visual_at_spawn = appearance_bytes(&game);
        assert!(game.zombie_appearances[&ring_id]
            .1
            .garments
            .iter()
            .any(|garment| {
                garment.visual.arrays[0].iter().any(|value| *value > 0)
                    && garment.visual.arrays[1].iter().any(|value| *value > 0)
            }));

        game.tick();
        assert_eq!(game.zombies.owner_of(ring_id), Some(1));
        (moved.x, moved.y) = (x, y);
        let connections = game.zombie_connections();
        game.zombies.simulation(1, vec![moved], true, &connections);
        game.positions.remove(&1);
        game.zombies.connection_gone(1, game.now_ms());
        game.positions.insert(2, (x, y, z));
        game.tick();
        assert_eq!(game.zombies.owner_of(ring_id), Some(2));
        game.ensure_zombie_appearance(ring_id, outfit);
        assert_eq!(appearance_bytes(&game), visual_at_spawn);

        let mut hit = punch();
        let decoded = PlayerHit::decode(&hit).unwrap();
        let first = &decoded.entries[0];
        let hit_at = hit
            .windows(4)
            .position(|bytes| bytes == [0x3e, 0x40, 0x03, 0x84])
            .expect("first hit force in the captured punch");
        let zombie_at = hit_at + 21 + 1; // Hit fields and the zero tracer count.
        hit[zombie_at..zombie_at + 2].copy_from_slice(&ring_id.to_be_bytes());
        hit[hit_at + 12] = 1; // Report a head hit.
        hit[first.wire_range.start + 4..first.wire_range.start + 6]
            .copy_from_slice(&2i16.to_be_bytes());
        hit[6] = 1;
        hit.truncate(first.wire_range.end);
        game.on_player_hit(1, &hit); // Online ID 1 cannot submit an attack by online ID 2.
        assert_eq!(appearance_bytes(&game), visual_at_spawn);
        game.on_player_hit(2, &hit);
        let visual_after_hit = appearance_bytes(&game);
        assert_ne!(visual_after_hit, visual_at_spawn);

        let live_garments = game.zombie_appearances[&ring_id]
            .1
            .garments
            .iter()
            .map(|garment| garment.visual.clone())
            .collect::<Vec<_>>();
        game.zombie_died(ring_id, (x, y, 0), 2, 0.0);
        let ring_death_packet = of_kind(&game.outbox, PacketType::ZombieDeath)
            .pop()
            .unwrap();
        let (death, inventory) =
            PlayerDeath::decode_with_inventory(&ring_death_packet.payload).unwrap();
        assert_eq!(death.position, [x, y, z]);
        assert!(inventory.container.items.contains(&ring));
        assert!(inventory.worn.iter().all(|(_, index)| {
            inventory.container.items[*index as usize]
                .visual()
                .is_some_and(|visual| live_garments.contains(&visual))
        }));
        let garment = inventory
            .container
            .items
            .iter()
            .find(|item| {
                item.clothing().is_some()
                    && item.visual()
                    .is_some_and(|visual| visual.arrays[0].iter().any(|value| *value > 0))
            })
            .expect("death has a bloodied garment")
            .clone();
        let corpse = ContainerId::DeadBody {
            x: outside.0,
            y: outside.1,
            z: 0,
            index: death.index,
        };
        let inside_pos = stand(inside);
        game.zombie_died(loose_id, (inside_pos.0, inside_pos.1, 0), 2, 0.0);
        assert!(PlayerDeath::decode_with_inventory(
            &of_kind(&game.outbox, PacketType::ZombieDeath)
                .pop()
                .unwrap()
                .payload
        )
        .unwrap()
        .1
        .container
        .items
        .contains(&loose));

        let body_chunk = (outside.0.div_euclid(8), outside.1.div_euclid(8));
        let before = game.inventory.corpses_in_chunk(body_chunk.0, body_chunk.1);
        let saved = &before
            .iter()
            .find(|(square, _)| {
                *square
                    == (
                        outside.0.rem_euclid(8) as u8,
                        outside.1.rem_euclid(8) as u8,
                        0,
                    )
            })
            .unwrap()
            .1[0];
        let body_header_len = 40;
        let human_visual = &saved[body_header_len..];
        let visual_len = nec_proto::lifecycle::human_visual_length(human_visual).unwrap();
        let human_visual = &human_visual[..visual_len];
        let mut expected = visual_after_hit;
        let rot = 3 + 3 * (expected[0] & 14).count_ones() as usize;
        assert!((1..=3).contains(&human_visual[rot]));
        expected[rot] = human_visual[rot];
        assert_eq!(human_visual, expected);

        drop(game);
        let mut game = Game::new(data.inventory(Box::new(SqliteStore::open(&save).unwrap()), 17));
        game.set_world(world.clone());
        game.prepare_character(2, "second", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(2, (x, y, z));
        assert_eq!(
            game.inventory.corpses_in_chunk(body_chunk.0, body_chunk.1),
            before
        );
        let lock_action = |id, lock| {
            let mut bytes = vec![id, 1, 0, 0];
            for value in ["ISLockDoor", ""] {
                bytes.extend((value.len() as i16).to_be_bytes());
                bytes.extend(value.as_bytes());
            }
            bytes.extend(2i32.to_be_bytes());
            bytes.extend([1, 0, 4, b'd', b'o', b'o', b'r', 7, 1]);
            bytes.extend(door.index.to_be_bytes());
            bytes.extend(door.x.to_be_bytes());
            bytes.extend(door.y.to_be_bytes());
            bytes.extend([0, 1, 0, 4, b'l', b'o', b'c', b'k', 5, u8::from(lock)]);
            bytes
        };
        let wrong = game
            .inventory
            .mint_building_key(lock + 1, false, None)
            .unwrap();
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 2 }, wrong)
            .unwrap();
        game.on_net_timed_action(peer(), 2, &lock_action(1, false));
        let reply = of_kind(&game.outbox, PacketType::NetTimedAction)
            .pop()
            .unwrap();
        assert_eq!(
            NetTimedAction::decode(&reply.payload).unwrap().state,
            TransactionState::Reject
        );
        game.tick();
        assert_eq!(door_state(&game), (false, true, true, lock));

        let request = ItemTransaction {
            id: 4,
            state: TransactionState::Request,
            player: 0,
            entries: [ring.id(), garment.id()]
                .into_iter()
                .map(|item_id| TransactionEntry {
                    item_id,
                    source: corpse.clone(),
                    destination: ContainerId::PlayerInventory { player: 0 },
                })
                .collect(),
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        game.on_item_transaction(peer(), 2, &request.encode());
        game.skew_ms = 100_000;
        game.tick();
        let player = game.inventory.player_inventory(2).unwrap();
        assert!(player.items.contains(&ring));
        let looted_garment = player
            .items
            .iter()
            .find(|item| item.id() == garment.id())
            .expect("the bloodied garment moved to the player");
        let mut expected_garment = garment.clone();
        let mut tail = expected_garment.clothing().unwrap();
        tail.last_wetness_update = Some(game.world_age as f32);
        expected_garment.set_clothing_tail(&tail).unwrap();
        assert_eq!(looted_garment, &expected_garment);
        assert!(!game
            .inventory
            .open_container(&corpse)
            .unwrap()
            .iter()
            .any(|item| item.id() == ring.id() || item.id() == garment.id()));
        game.on_net_timed_action(peer(), 2, &lock_action(2, false));
        game.tick();
        assert_eq!(door_state(&game), (false, false, false, lock));

        drop(game);
        let mut game = Game::new(data.inventory(Box::new(SqliteStore::open(&save).unwrap()), 17));
        game.prepare_character(2, "second", 0, &[], &[], &[])
            .unwrap();
        let reloaded = game.inventory.player_inventory(2).unwrap();
        assert!(reloaded.items.contains(&ring) && reloaded.items.contains(&expected_garment));
        assert!(game.inventory.has_building_key(2, lock));
        assert_eq!(door_state(&game), (false, false, false, lock));
        assert!(game
            .inventory
            .corpses_in_chunk(body_chunk.0, body_chunk.1)
            .iter()
            .flat_map(|(_, bodies)| bodies)
            .any(|body| body
                .windows(human_visual.len())
                .any(|bytes| bytes == human_visual)));
        drop(game);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_looters_contend_for_one_body_and_both_body_slots_survive_restart() {
        use nec_game::fixtures::{crate_id, World};
        use nec_proto::item::ItemRecord;
        use nec_proto::lifecycle::{PlayerDeath, WornItemDesc};

        let dir = std::env::temp_dir().join(format!("necrod-live-looters-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("save.db");
        let mut world = World::live_server(path.clone());
        let removed = world.put_in_crate(1, ItemRecord::plain(7, 0));
        let remaining = world.put_in_crate(1, ItemRecord::plain(8, 0));
        world.remove_from_crate(1, removed);
        let freezer = ContainerId::ObjectContainer {
            x: 10,
            y: 10,
            z: 0,
            index: 1,
            container_index: 1,
        };
        let frozen = ItemRecord::plain(8, 4_000_010);
        world
            .inventory
            .insert_item(&freezer, frozen.clone())
            .unwrap();
        let mut game = Game::new(world.inventory);
        let worn_bag = WornItemDesc {
            location: "base:back".to_owned(),
            item_type: "Item25".to_owned(),
            texture: String::new(),
            color: [1.0; 4],
            base_texture: 0,
            texture_choice: 0,
            tint: [1.0; 4],
        };
        let alice = game
            .prepare_character(2, "alice", 0, &[worn_bag], &[], &[])
            .unwrap();
        game.prepare_character(3, "eve", 0, &[], &[], &[]).unwrap();
        let bag_id = alice.inventory.items[0].id();
        let bag_container = |player| ContainerId::InventoryContainer {
            player,
            world_item_id: bag_id,
        };
        let bag_contents = [ItemRecord::plain(7, 4_000_011)];
        game.inventory
            .insert_item(&bag_container(2), bag_contents[0].clone())
            .unwrap();
        let kept = ItemRecord::plain(8, 4_000_012);
        let player = ContainerId::PlayerInventory { player: 2 };
        game.inventory.insert_item(&player, kept.clone()).unwrap();

        let pos = (11.5, 10.5, 0);
        game.positions.insert(2, (pos.0, pos.1, f32::from(pos.2)));
        game.kill_player(2, 7, 1.0);
        let (death, death_inventory) =
            PlayerDeath::decode_with_inventory(&game.outbox[0].payload).unwrap();
        assert_eq!(death.index, 0);
        assert_eq!(death_inventory.worn, [("base:back".to_owned(), 0)]);
        let bag = &death_inventory.container.items[0];
        assert_eq!(bag.id(), bag_id);
        assert_eq!(bag.bag().unwrap().contents.items, bag_contents);
        game.zombies
            .insert(nec_proto::zombie::ZombiePacket::new(7, pos.0, pos.1));
        game.zombie_died(7, pos, 1, 0.0);
        assert_eq!(game.inventory.corpses_on(11, 10, 0), 2);
        let zombie = PlayerDeath::decode_with_inventory(&game.outbox[1].payload)
            .unwrap()
            .0;
        assert_eq!(zombie.index, 1);
        assert_ne!(death.object_id, zombie.object_id);
        let corpse = ContainerId::DeadBody {
            x: 11,
            y: 10,
            z: 0,
            index: 0,
        };
        let second_corpse = ContainerId::DeadBody {
            x: 11,
            y: 10,
            z: 0,
            index: 1,
        };
        let other_item = ItemRecord::plain(7, 4_000_013);
        game.inventory
            .insert_item(&second_corpse, other_item.clone())
            .unwrap();
        let request = ItemTransaction {
            id: 4,
            state: TransactionState::Request,
            player: 1,
            entries: vec![TransactionEntry {
                item_id: bag_id,
                source: corpse.clone(),
                destination: ContainerId::PlayerInventory { player: 1 },
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        game.inventory.store_mut().flush().unwrap();
        let disk = rusqlite::Connection::open(&path).unwrap();
        disk.execute_batch("BEGIN IMMEDIATE").unwrap();
        game.on_item_transaction(peer(), 1, &request.encode());
        let rival_peer = "127.0.0.1:2".parse().unwrap();
        let mut rival = request;
        rival.player = 0; // The other connection sends its own local slot.
        rival.entries[0].destination = ContainerId::PlayerInventory { player: 0 };
        game.on_item_transaction(rival_peer, 3, &rival.encode());
        let replies = of_kind(&game.outbox, PacketType::ItemTransaction);
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0].target, Target::Peer(peer()));
        assert_eq!(replies[1].target, Target::Peer(rival_peer));
        assert_eq!(
            ItemTransaction::decode(&replies[0].payload).unwrap().state,
            TransactionState::Accept
        );
        assert_eq!(
            ItemTransaction::decode(&replies[1].payload).unwrap().state,
            TransactionState::Reject
        );
        game.skew_ms = 100_000;
        game.tick();
        let replies = of_kind(&game.outbox, PacketType::ItemTransaction);
        assert_eq!(replies.len(), 3, "only the winner completes the transfer");
        assert_eq!(replies[2].target, Target::Player(1));
        assert_eq!(
            ItemTransaction::decode(&replies[2].payload).unwrap().state,
            TransactionState::Done
        );
        assert_eq!(
            game.inventory.open_container(&bag_container(1)).unwrap(),
            bag_contents
        );
        assert!(game.inventory.open_container(&bag_container(3)).is_err());
        let before = game.inventory.corpses_in_chunk(1, 1);
        assert_eq!(disk.query_row("SELECT count(*) FROM corpses", [], |row| row.get::<_, i64>(0)).unwrap(), 2);
        disk.execute_batch("ROLLBACK").unwrap();
        drop(disk);
        world.inventory = game.inventory;
        let mut world = world.restart();

        assert_eq!(world.inventory.corpses_in_chunk(1, 1), before);
        assert_eq!(before[0].0, (3, 2, 0));
        assert_eq!(before[0].1.len(), 2);
        assert!(world.inventory.corpses_in_chunk(0, 1).is_empty());
        assert_eq!(world.inventory.open_container(&corpse).unwrap(), [kept]);
        assert_eq!(
            world.inventory.open_container(&second_corpse).unwrap(),
            [other_item]
        );
        assert_eq!(
            world.inventory.player_inventory(1).unwrap().items,
            std::slice::from_ref(bag)
        );
        assert_eq!(
            world.inventory.open_container(&bag_container(1)).unwrap(),
            bag_contents
        );
        world.inventory.player_joined(3, "eve", 0);
        assert!(world
            .inventory
            .player_inventory(3)
            .unwrap()
            .items
            .is_empty());
        assert!(world.inventory.open_container(&bag_container(3)).is_err());
        let crate_items = world.inventory.open_container(&crate_id(1)).unwrap();
        assert_eq!(crate_items.len(), 1);
        assert_eq!(crate_items[0].id(), remaining);
        assert!(world
            .inventory
            .open_container(&crate_id(0))
            .unwrap()
            .is_empty());
        world.inventory.player_joined(2, "alice", 0);
        assert!(!world.inventory.start_character(2, &[]).unwrap().returning);
        assert!(world
            .inventory
            .player_inventory(2)
            .unwrap()
            .items
            .is_empty());
        assert_eq!(
            world.inventory.next_corpse_id(),
            Some(zombie.object_id.unwrap().0 + 1)
        );
        let mut game = Game::new(world.inventory);
        game.prepare_character(1, "bob", 0, &[], &[], &[]).unwrap();
        let request = RequestItemsForContainer {
            player: 0,
            container: freezer.clone(),
        };
        game.on_request_items(peer(), 1, &request.encode());
        let reply = of_kind(&game.outbox, PacketType::AddInventoryItemToContainer)[0];
        assert_eq!(
            reply.payload,
            inventory::encode_add_items(&freezer, &[frozen])
        );
        drop(game);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn garment_desc(location: &str) -> nec_proto::lifecycle::WornItemDesc {
        nec_proto::lifecycle::WornItemDesc {
            location: location.to_owned(),
            item_type: "Item7".to_owned(),
            texture: String::new(),
            color: [1.0; 4],
            base_texture: 0,
            texture_choice: 0,
            tint: [1.0; 4],
        }
    }

    #[test]
    fn local_action_packets_use_the_entered_slot_and_cancel_only_its_transaction() {
        let mut game = game();
        let pos = (19.5, 10.5, 0.);
        let outfit = [garment_desc("base:tshirt")];
        game.prepare_character(4, "keeper", 0, &outfit, &[], &[]).unwrap();
        assert!(game.player_ready(4, pos));
        game.prepare_character(5, "keeper", 1, &outfit, &[], &[]).unwrap();
        game.stage_local(4, 5, 1, pos);
        game.outbox.clear();
        let send = |g: &mut Game, k, bytes: &[u8]| g.on_local_action_packet(peer(), 4, k, bytes);
        send(&mut game, PacketType::BuildAction, &[2, 1, 0, 1]);
        assert!(game.outbox.is_empty());
        send(&mut game, PacketType::SyncClothing, &[0, 1, 0]);
        assert_eq!(game.worn_garments[&5].len(), 1);
        game.reserve_local(4, 1, "localtwo".into(), (pos.0, pos.1), 13).unwrap();
        game.enter_local(4, 1, 13).unwrap();
        game.outbox.clear();
        for invalid in [&[0, 4, 0][..], &[0, 5, 0], &[0, 2, 0], &[1, 0, 0], &[0]] {
            send(&mut game, PacketType::SyncClothing, invalid);
        }
        assert!(game.outbox.is_empty());
        // A truncated request to an entered slot gets a denial addressed
        // to that character. An online ID cannot be used in place of a slot.
        send(&mut game, PacketType::BuildAction, &[2, 1, 0, 5]);
        assert!(game.outbox.is_empty());
        send(&mut game, PacketType::BuildAction, &[2, 1, 0, 1]);
        let reply = only(&mut game);
        assert_eq!(reply[0].kind, PacketType::BuildAction);
        assert_eq!(reply[0].payload, [2, 0, 0, 5]);
        send(&mut game, PacketType::SyncClothing, &[0, 1, 0]);
        assert_eq!(game.worn_garments[&4].len(), 1);
        assert!(game.worn_garments[&5].is_empty());
        assert_eq!(of_kind(&game.outbox, PacketType::SyncClothing)[0].payload, [0, 5, 0]);
        let shirt = game.inventory.player_inventory(5).unwrap().items[0].id();
        let mut equip = vec![0, 1];
        equip.extend_from_slice(&shirt.to_be_bytes());
        equip.extend_from_slice(&(-1i32).to_be_bytes());
        let primary = game.hands.get(&4).copied();
        send(&mut game, PacketType::Equip, &equip);
        assert_eq!(game.hands[&5], (shirt, -1));
        assert_eq!(game.hands.get(&4).copied(), primary);
        game.outbox.clear();
        for slot in [0, 1] {
            let mut sit = action(7, "ISSitOnGround", 0);
            sit[3] = slot;
            let start = sit.windows(9).position(|w| w == b"character").unwrap() + 9;
            sit[start + 2] = 4 + slot;
            sit[start + 3] = slot;
            send(&mut game, PacketType::NetTimedAction, &sit);
            let reply = NetTimedAction::decode(&only(&mut game)[0].payload).unwrap();
            assert_eq!(reply, NetTimedAction::accept(7, i16::from(4 + slot), -1));
        }
        assert_eq!(game.timed.len(), 2);
        send(&mut game, PacketType::GeneralAction, &[7, 0, 0, 1]);
        assert_eq!(game.timed.len(), 1);
        assert_eq!(game.timed[0].online_id, 4);
    }

    #[test]
    fn clothing_sync_preserves_unset_texture_indices() {
        let item = nec_proto::item::ItemRecord::plain(0, 5);
        let belt = worn_garment(&item, "Base.Belt2", "base:belt");
        assert_eq!((belt.texture_choice, belt.base_texture), (-1, -1));
    }

    #[test]
    fn clothing_echo_requires_the_same_items_slots_and_local_player() {
        let mut game = game();
        let outfit = ["base:belt", "base:tshirt"].map(garment_desc);
        game.prepare_character(2, "alice", 0, &outfit, &[], &[]).unwrap();
        let mut worn = game.worn_garments[&2].clone();
        assert_eq!(worn.len(), 2);
        let same = |items: &[nec_proto::equip::WornGarment]|
            game.repeats_worn_items(2, &nec_proto::equip::encode_sync_clothing(0, items));
        assert!(same(&worn));
        assert!(!same(&worn[1..]));
        assert!(!game.repeats_worn_items(2, &nec_proto::equip::encode_sync_clothing(1, &worn)));
        let id = worn[0].item_id;
        worn[0].item_id = worn[1].item_id;
        assert!(!same(&worn));
        worn[0].item_id = id;
        worn[0].location = "base:hat".into();
        assert!(!same(&worn));
    }

    #[test]
    fn clothing_sync_preserves_bandage_and_wound_slots_on_removal() {
        let mut game = game();
        let outfit = ["base:bandage", "base:wound", "base:tshirt"].map(garment_desc);
        game.prepare_character(2, "alice", 0, &outfit, &[], &[]).unwrap();
        assert_eq!(game.worn_garments[&2].len(), 3);
        game.on_sync_clothing(2, &[0, 2, 0]);
        let worn = &game.worn_garments[&2];
        assert_eq!(worn.len(), 2);
        for location in ["base:bandage", "base:wound"] {
            assert!(worn.iter().any(|g| g.location == location));
        }
        let sync = of_kind(&game.outbox, PacketType::SyncClothing);
        assert_eq!(sync.len(), 1);
        assert_eq!(sync[0].payload, nec_proto::equip::encode_sync_clothing(2, worn));
    }

    #[test]
    fn taking_off_a_garment_removes_it_from_the_worn_list_and_syncs_everyone() {
        let mut game = game();
        game.prepare_character(2, "alice", 0, &[garment_desc("Tshirt")], &[], &[])
            .unwrap();
        let before = game.worn_garments[&2].clone();
        assert_eq!(before.len(), 1, "the garment was built and is worn");
        let item = before[0].item_id;
        game.complete_unequip(2, item).unwrap();
        assert!(game.worn_garments[&2].is_empty());
        let sync = of_kind(&game.outbox, PacketType::SyncClothing);
        assert_eq!(sync.len(), 1, "the sender and the others");
        assert_eq!(sync[0].target, Target::Near);
        assert_eq!(sync[0].payload, [0, 2, 0], "online id 2, nothing worn");
        assert!(game
            .inventory
            .start_character(2, &[])
            .unwrap()
            .worn
            .is_empty());
        assert_eq!(of_kind(&game.outbox, PacketType::Equip).len(), 1);
    }

    fn wear_action(id: i8, item: i32) -> Vec<u8> {
        let kind = b"ISWearClothing";
        let mut out = vec![id as u8, 1, 0, 0]; // Request from local slot 0.
        out.extend_from_slice(&(kind.len() as i16).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(&[0, 0]); // Empty custom name.
        out.extend_from_slice(&2i32.to_be_bytes());
        out.extend_from_slice(b"\x01\x00\x09character\x08\x00\x01\x00");
        out.extend_from_slice(b"\x01\x00\x04item\x06");
        out.extend(ContainerId::PlayerInventory { player: 0 }.encode());
        out.extend_from_slice(&item.to_be_bytes());
        out
    }

    #[test]
    fn wearing_a_shirt_and_backpack_syncs_both_clients_and_survives_rejoin() {
        check_contact_wear(Box::new(MemoryStore::new()), None);
    }

    #[test]
    fn contact_wear_waits_for_durability_and_retries_after_abort() {
        let path = std::env::temp_dir().join(format!("necrod-contact-{}.db", std::process::id()));
        assert!(!path.exists());
        let store = nec_persist::SqliteStore::open_writer_fixture(&path).unwrap();
        check_contact_wear(Box::new(store), Some(&path));
        std::fs::remove_file(path).unwrap();
    }

    fn check_contact_wear(store: Box<dyn nec_persist::Store>, path: Option<&std::path::Path>) {
        use nec_game::inventory::ItemCatalog;
        use nec_game::scripts::{ItemScript, ScriptCatalog, ScriptName};
        use nec_proto::item::ItemRecord;

        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: ["Tshirt", "Backpack"]
                .into_iter()
                .map(|name| ScriptName {
                    module: "Base".into(),
                    name: name.into(),
                })
                .collect(),
            item_scripts: vec![
                ItemScript {
                    kind: "clothing".into(),
                    body_location: Some("base:tshirt".into()),
                    clothing_item: Some("Tshirt".into()),
                    ..Default::default()
                },
                ItemScript {
                    kind: "container".into(),
                    can_be_equipped: Some("base:back".into()),
                    capacity: 20,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            store,
            catalog,
            LootTables::default(),
            1,
        ));
        game.prepare_character(0, "observer", 0, &[], &[], &[])
            .unwrap();
        game.prepare_character(1, "bob", 0, &[], &[], &[]).unwrap();
        let shirt_id = 4_000_001;
        let bag_id = 4_000_002;
        let player = ContainerId::PlayerInventory { player: 1 };
        for (registry, id) in [(0, shirt_id), (1, bag_id)] {
            let mut item = game.inventory.build_item(registry, id).unwrap();
            if id == shirt_id {
                let info = game.inventory.catalog().info(registry).unwrap();
                let mut visual = health::wear_visual(&item, info).unwrap();
                visual.arrays[2] = vec![255]; // A pre-existing hole on the first visual region.
                item.set_visual(&visual).unwrap();
            }
            game.inventory.insert_item(&player, item).unwrap();
        }
        let bag = ContainerId::InventoryContainer {
            player: 1,
            world_item_id: bag_id,
        };
        let marker = ItemRecord::plain(0, 4_000_003);
        game.inventory.insert_item(&bag, marker.clone()).unwrap();
        game.hands.insert(1, (bag_id, -1));

        for (id, item, location) in [(1, shirt_id, "base:tshirt"), (2, bag_id, "base:back")] {
            game.on_net_timed_action(peer(), 1, &wear_action(id, item));
            let accepted = only(&mut game);
            assert_eq!(accepted.len(), 1);
            let accept = NetTimedAction::decode(&accepted[0].payload).unwrap();
            assert_eq!(accept, NetTimedAction::accept(id, 1, 1_000));

            game.skew_ms += 2_000;
            game.tick();
            let completed = only(&mut game);
            assert_eq!(completed[0].kind, PacketType::SyncClothing);
            assert_eq!(completed[0].target, Target::Near);
            assert_eq!(&completed[0].payload[..3], &[0, 1, id as u8]);
            assert_eq!(completed[1].kind, PacketType::SyncVisuals);
            assert_eq!(completed[1].target, Target::Near);
            assert_eq!(&completed[1].payload[..7], &[0, 1, 1, 0, 0, 0, 1]);
            let garment = game.worn_garments[&1].last().unwrap();
            assert_eq!(
                (garment.item_id, garment.location.as_str()),
                (item, location)
            );
            let done = completed.last().unwrap();
            assert_eq!(done.kind, PacketType::NetTimedAction);
            assert_eq!(done.target, Target::Player(1));
            assert_eq!(
                NetTimedAction::decode(&done.payload).unwrap(),
                NetTimedAction::done(id, 1)
            );
        }
        assert_eq!(game.hands[&1], (-1, -1));
        assert_eq!(game.inventory.open_container(&bag).unwrap(), [marker]);

        // Full-list sync uses the owned item, never a new item from a
        // client-provided type. The omitted backpack is taken off.
        use nec_proto::equip::encode_sync_clothing;
        game.slots.insert(1, 0);
        let outfit = game.worn_garments[&1].clone();
        let mut unknown = outfit[0].clone();
        unknown.item_id = 99_999;
        let mut shirt = outfit[0].clone();
        shirt.item_type = "Base.Other".into();
        shirt.tint = [0.; 4];
        game.on_sync_clothing(1, &encode_sync_clothing(2, &[]));
        game.on_sync_clothing(1, &[0, 0, 1]);
        assert!(game.outbox.is_empty());
        game.on_sync_clothing(1, &encode_sync_clothing(0, &[shirt, unknown]));
        assert_eq!(game.worn_garments[&1], outfit[..1]);
        let removed = only(&mut game);
        assert_eq!(removed[0].target, Target::Near);
        assert_eq!(removed[0].payload, encode_sync_clothing(1, &outfit[..1]));
        game.on_sync_clothing(1, &encode_sync_clothing(0, &outfit));
        assert_eq!(game.worn_garments[&1], outfit);
        game.outbox.clear();
        game.on_sync_clothing(1, &encode_sync_clothing(0, &outfit));
        let echo = only(&mut game);
        assert_eq!(echo.len(), 1);
        assert_eq!(echo[0].kind, PacketType::SyncClothing);
        assert_eq!(echo[0].payload, encode_sync_clothing(1, &outfit));

        let items = game.inventory.player_inventory(1).unwrap().items;
        let mut report = health::armor::worn_visual_payload(&game, 1, &items, &outfit);
        report[6] = 0; // Reporting no hole must not repair this shirt.
        report[11..15].copy_from_slice(&0.2f32.to_be_bytes());
        game.on_local_action_packet(peer(), 1, PacketType::SyncVisuals, &report);
        assert!(game.outbox.is_empty()); // Slot 1 is not connected.
        report[1] = 0;
        if let Some(path) = path {
            let mut other = rusqlite::Connection::open(path).unwrap();
            other.execute_batch("CREATE TRIGGER reject_stain BEFORE UPDATE ON player_inventories
                BEGIN SELECT RAISE(ABORT, 'stain test'); END;").unwrap();
            let lock = other.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
            game.on_local_action_packet(peer(), 1, PacketType::SyncVisuals, &report);
            assert!(game.write_pending());
            assert!(game.outbox.is_empty());
            assert_eq!(game.inventory.player_inventory(1).unwrap().items, items);
            game.before_game_packet(0, PacketType::ZombieSimulationUnreliable, &[0, 0]);
            assert!(game.write_pending());
            let death = b"\x03\x00\x4c\x00\x11FemaleZombieDeath\x00";
            game.before_game_packet(0, PacketType::PlaySound, death);
            game.on_sound_packet(0, PacketType::PlaySound, death);
            assert!(game.write_pending());
            assert!(game.outbox.is_empty());
            assert!(!game.can_defer_contact(0, PacketType::HumanVisual, &[0, 0]));
            assert!(!game.can_defer_contact(1, PacketType::HumanVisual, &[0, 1]));
            assert!(!game.can_defer_contact(1, PacketType::HumanVisual, &[0; 8193]));
            assert!(game.can_defer_contact(1, PacketType::HumanVisual, &[0, 0]));
            lock.commit().unwrap();
            assert!(!game.resolve_world_writes(true));
            assert!(game.pending_contact.is_none());
            assert!(game.outbox.is_empty());
            assert_eq!(game.inventory.player_inventory(1).unwrap().items, items);
            other.execute_batch("DROP TRIGGER reject_stain").unwrap();
        }
        game.on_local_action_packet(peer(), 1, PacketType::SyncVisuals, &report);
        if game.pending_publication.is_some() {
            // Contact38 frame 5857. The zombie is absent here, so after
            // the flush normal validation must discard the queued hit.
            let hit = swing_in_test_session(concat!(
                "000024f790bd010000009c0000010000000000000008557070657263757400000000000000000000",
                "3f892a7b0f00000000000000000000000001030044004627f58746130cc03e9f5c183f7fff0d3f60",
                "1310000000640001030044004627f58746130cc13e9f5c183f7ffeac3f5feb200000006424f790bd",
                "01400000003ef7424ebe04a65100000000003f9dec77000044020001000855707065726375740000",
                "00000000000000044c4546544627f66446130cd2000000003f970a3e",
            ), 0);
            assert!(game.can_defer_contact(1, PacketType::PlayerHit, &hit));
            game.defer_contact(PacketType::PlayerHit, &hit);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !game.contact_needs_flush() {
                assert!(game.write_pending());
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert!(game.write_pending());
            assert!(game.pending_contact.is_some());
        }
        let updates = only(&mut game);
        assert!(!game.contact_needs_flush());
        assert!(!game.write_pending());
        assert!(game.pending_contact.is_none());
        assert!(game.outbox.is_empty());
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].target, Target::Others(peer()));
        assert_eq!(updates[0].kind, PacketType::SyncVisuals);
        assert_eq!(&updates[0].payload[..3], &[0, 1, report[2]]);
        assert_eq!(updates[0].payload[6], 1);
        assert_eq!(&updates[0].payload[11..15], &0.2f32.to_be_bytes());

        game.positions.insert(1, (10.5, 10.5, 0.));
        let original = game.visuals[&1].clone();
        let marked = nec_proto::lifecycle::with_human_visual_stain(&original, 0, false).unwrap();
        let mut skin = vec![0, 0];
        skin.extend_from_slice(&marked);
        game.on_local_action_packet(peer(), 1, PacketType::HumanVisual, &skin);
        assert!(!game.resolve_world_writes(true));
        let updates = only(&mut game);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].target, Target::Others(peer()));
        assert_eq!(&updates[0].payload[2..], marked);
        assert_eq!(nec_proto::lifecycle::merge_human_stains(&marked, &original), Some(marked.clone()));

        game.session_gone(1);
        let returned = game.prepare_character(2, "bob", 0, &[], &[], &[]).unwrap();
        assert!(returned.returning);
        let saved = game.inventory.player_inventory(2).unwrap();
        let shirt = saved.items.iter().find(|it| it.id() == shirt_id).unwrap();
        assert_eq!(shirt.visual().unwrap().arrays[0][0], 51);
        assert_eq!(
            returned.worn,
            [("base:tshirt".to_owned(), 0), ("base:back".to_owned(), 1)]
        );
        game.session_gone(2);
        assert_eq!(game.resume_profile(3, "bob", 0).unwrap().visual, marked);
    }

    #[test]
    fn a_wear_action_cannot_put_an_unowned_item_on_a_player() {
        let mut game = game();
        game.on_net_timed_action(peer(), 1, &wear_action(5, 4_000_001));
        game.outbox.clear();
        game.skew_ms = 2_000;
        game.tick();
        let replies = only(&mut game);
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].kind, PacketType::NetTimedAction);
        assert_eq!(
            NetTimedAction::decode(&replies[0].payload).unwrap(),
            NetTimedAction::reject(5, 1)
        );
        assert!(game.worn_garments[&1].is_empty());
    }

    #[test]
    fn wear_actions_replace_conflicting_slots_keep_allowed_layers_and_save_them() {
        use nec_game::content::{BodyLocations, ItemContent};
        use nec_game::inventory::ItemCatalog;
        use nec_game::scripts::{ItemScript, ScriptCatalog, ScriptName};

        let body_locations = BodyLocations::parse(
            "group:getOrCreateLocation(ItemBodyLocation.BANDAGE)\n\
             group:getOrCreateLocation(ItemBodyLocation.HAT)\n\
             group:getOrCreateLocation(ItemBodyLocation.FULL_HAT)\n\
             group:setExclusive(ItemBodyLocation.FULL_HAT, ItemBodyLocation.HAT)\n\
             group:setMultiItem(ItemBodyLocation.BANDAGE, true)",
        );
        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: ["Hat", "FullHat", "Bandage"]
                .into_iter()
                .map(|name| ScriptName {
                    module: "Base".into(),
                    name: name.into(),
                })
                .collect(),
            item_scripts: ["base:hat", "base:fullhat", "base:bandage"]
                .into_iter()
                .map(|location| ItemScript {
                    kind: "clothing".into(),
                    body_location: Some(location.into()),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        })
        .with_content(ItemContent {
            body_locations,
            ..Default::default()
        });
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            catalog,
            LootTables::default(),
            1,
        ));
        game.prepare_character(1, "bob", 0, &[], &[], &[]).unwrap();
        let inventory = ContainerId::PlayerInventory { player: 1 };
        let [hat, full_hat, first_bandage, second_bandage] =
            [4_000_001, 4_000_002, 4_000_003, 4_000_004];
        for (registry, id) in [
            (0, hat),
            (1, full_hat),
            (2, first_bandage),
            (2, second_bandage),
        ] {
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&inventory, item).unwrap();
            game.on_net_timed_action(peer(), 1, &wear_action(1, id));
            game.skew_ms += 2_000;
            game.tick();
        }
        let worn_ids = |game: &Game, player| {
            game.worn_garments[&player]
                .iter()
                .map(|item| item.item_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            worn_ids(&game, 1),
            [first_bandage, second_bandage, full_hat]
        );
        let sync = of_kind(&game.outbox, PacketType::SyncClothing);
        assert_eq!(sync.len(), 4);
        assert_eq!(sync.last().unwrap().payload[..3], [0, 1, 3]);

        game.session_gone(1);
        game.prepare_character(2, "bob", 0, &[], &[], &[]).unwrap();
        assert_eq!(
            worn_ids(&game, 2),
            [first_bandage, second_bandage, full_hat]
        );
        let saved = game.inventory.player_inventory(2).unwrap();
        assert!(saved.items.iter().any(|item| item.id() == hat));
    }
}
