use super::{Effect, Game, Target};
use nec_game::inventory::{Inventory, ItemEdit, VehicleInventory};
use nec_game::vehicle_content::{Part, Script, Spawn, VehicleContent};
use nec_persist::{Key, StoreWrite};
use nec_proto::inventory::ContainerId;
use nec_proto::item::{ItemContainerData, ItemRecord};
use nec_proto::services::{put_f32, put_i16, put_i32, put_i64};
use nec_proto::table::{Command, Value};
use nec_proto::timed_action::{Argument, ObjectRef, TimedRequest, DURATION_UNIT_MS};
use nec_proto::vehicle::{self, Physics};
use nec_proto::{PacketType, Reader};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::sync::Arc;

const RECORD_PREFIX: &str = "m8:vehicle:";
#[cfg(test)]
mod generation_audit;
mod generation;
mod crash;
mod stories;
mod fire_crew;
mod mechanics;
mod service;
mod dismantle;
mod fixing;
pub(super) use fixing::CarriedRepair;
mod trails;
mod pump;
mod pump_fill;
pub(super) use pump_fill::PumpFill;
mod thermal;
mod tire;
mod wash;
mod command;
mod editor;
mod loot_keys;
mod removal;
mod clearance;
use pump::{pump_fields, write_supply, Change as PumpChange, Supply as PumpSupply};

const LITRES_PER_PUMP_UNIT: f32 = 10.0 / 8.0;
const COLLIDE_LEASE_MS: i64 = 1_500;
const DRIVER_COLLIDE_RANGE: f32 = 16.0;
const PASSENGER_REFRESH_MS: i64 = 1_000;
const STARTER_FAILURE_MS: i64 = 1_500;
mod starter;
const ENGINE_STARTING: u8 = 1;
const ENGINE_RETRY: u8 = 2;
const ENGINE_STARTING_SUCCESS: u8 = 3;
const ENGINE_STARTING_FAILED: u8 = 4;
const ENGINE_SHUTTING_DOWN: u8 = 7;
const ENGINE_TURNED_OFF: u8 = 6;
const ENGINE_SHUTDOWN_MS: i64 = 2_000;
const ENGINE_NO_POWER: u8 = 3;

pub(super) struct SeatExposure {
    pub position: [f32; 3],
    pub has_roof: bool,
    pub windshield_hittable: bool,
    pub broken_windshield_speed: Option<f32>,
    pub temperature_delta: f32,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct PartState {
    #[serde(default)]
    installer_skill: u8,
    condition: i32,
    item: Option<Vec<u8>>,
    door_open: bool,
    door_locked: bool,
    lock_broken: bool,
    window_open: bool,
    fuel: Option<f32>,
}

impl PartState {
    fn initialize_storage(&mut self, inventory: &Inventory, spec: &Part) {
        if spec.container.is_none() {
            return;
        }
        let Some(mut item) = installed_item(self) else {
            return;
        };
        if item
            .base_fields()
            .and_then(|fields| fields.max_capacity)
            .is_some_and(|capacity| capacity > 0)
        {
            return;
        }
        let Some(info) = inventory.catalog().info(item.registry_id()) else {
            return;
        };
        // VehicleUtils.createPartInventoryItem copies an explicit container
        // capacity to the new item. With no override, retain the item default.
        // Never substitute the parser's generic fallback for an authored value.
        let capacity = if spec.container_base_capacity > 0 {
            spec.container_base_capacity
        } else {
            info.script.max_item_capacity as i32
        };
        // Stock InventoryItem.load clears max capacity unless it is on the wire.
        if capacity > 0 && item.set_max_capacity(capacity).is_some() {
            self.item = Some(item.into_bytes());
        }
    }

    fn storage_capacity(&self, spec: &Part) -> Option<i32> {
        let (_, script_capacity) = spec.container.as_ref()?;
        let capacity = installed_item(self)
            .and_then(|item| item.base_fields()?.max_capacity)
            .filter(|&capacity| capacity > 0);
        let fallback = if spec.container_condition_affects_capacity {
            spec.container_base_capacity
        } else {
            *script_capacity
        };
        Some(capacity.map_or(fallback, |capacity| {
            if !spec.container_condition_affects_capacity {
                return capacity;
            }
            // Stock VehiclePart.getNumberByCondition uses a 20% baseline and floors
            // the result to an integer after rounding to two decimal places.
            worn_capacity(capacity as f32, self.condition as i32)
        }))
    }

    fn initialize_tank(&mut self, inventory: &Inventory, amount: f32) {
        if let Some((mut item, capacity)) = installed_item(self).and_then(|item| {
            let capacity = inventory
                .catalog()
                .info(item.registry_id())?
                .script
                .max_item_capacity;
            Some((item, capacity))
        }) {
            if item.set_max_capacity(capacity.max(0.0) as i32).is_some() {
                self.item = Some(item.into_bytes());
            }
        }
        self.set_fuel(amount);
    }

    fn set_fuel(&mut self, amount: f32) {
        self.fuel = Some(amount);
        // Stock rebuilds container mod data from the installed item's capacity.
        if let Some(mut item) = installed_item(self) {
            if item.set_item_capacity(amount).is_some() {
                self.item = Some(item.into_bytes());
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Edge {
    to: i32,
    first: String,
    second: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Saved {
    // Claims on existing vehicles become visible only after the new
    // vehicle and its cargo have been committed together.
    #[serde(skip)]
    cargo_claims: Option<Box<nec_game::inventory::CargoKeys>>,
    durable: i32,
    spawn: String,
    script: String,
    position: [f32; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    physics_height: Option<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    wheel_suspension: Vec<f32>,
    quaternion: [f32; 4],
    skin: i32,
    condition: [i32; 2],
    #[serde(default = "parked_quality")]
    engine_quality: u8,
    // A live edit does not rerun BaseVehicle.updatePartStats. Rebuilding
    // physics on load always uses the current rules, so do not persist this.
    #[serde(skip)]
    previous_attraction: Option<f64>,
    key_id: i32,
    ignition: Option<Vec<u8>>,
    #[serde(default)]
    door_key: Option<Vec<u8>>,
    hotwired: bool,
    #[serde(default)]
    hotwire_broken: bool,
    alarms: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alarm_started: Option<f64>,
    #[serde(default)]
    blood: [u8; 4],
    #[serde(default)]
    rusty: bool,
    // Older saves and authored stories store only a binary rust choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rust_level: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paint: Option<[f32; 3]>,
    headlights: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    active_headlights: BTreeSet<String>,
    lightbar: u8,
    siren: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    siren_started: Option<f64>,
    parts: BTreeMap<String, PartState>,
    #[serde(default, skip_serializing_if = "thermal::Cabin::is_default")]
    cabin: thermal::Cabin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cabin_updated_at: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    thermal_part_updates: BTreeMap<String, f64>,
    towing: Option<Edge>,
    #[serde(default)]
    entered: bool,
    moved: bool,
    #[serde(default = "legacy_key_spawned")]
    key_spawned: bool,
}

// Old saves always advertised an issued key. An absent key could already
// be in a player's inventory, so never reissue one based on absence alone.
fn legacy_key_spawned() -> bool { true }

fn parked_quality() -> u8 { 90 }

impl Saved {
    fn color(&self) -> [f32; 4] {
        let [h, s, v] = self.paint.unwrap_or([0.64, 0.55, 0.65]);
        [self.rust_level.unwrap_or(f32::from(u8::from(self.rusty))), h, s, v]
    }

    fn alarm_sound<'a>(&self, script: &'a Script) -> &'a str {
        let sounds = &script.alarm_loops;
        if sounds.is_empty() {
            return "";
        }
        &sounds[self.key_id.unsigned_abs() as usize % sounds.len()]
    }

    fn write(&self) -> io::Result<StoreWrite> {
        Ok(StoreWrite::put(
            Key::Meta(format!("{RECORD_PREFIX}{}", self.durable)),
            serde_json::to_vec(self)?,
        ))
    }
}

#[derive(Clone, Copy)]
struct Lease {
    owner: i16,
    until: i64,
}

#[derive(Default)]
struct VehiclePath {
    samples: std::collections::VecDeque<(u64, [f32; 2])>,
}

impl VehiclePath {
    fn record(&mut self, now: u64, [x, y, _]: [f32; 3]) {
        if self.samples.back().is_some_and(|(last, _)| now.saturating_sub(*last) <= 500) {
            return;
        }
        if self.samples.len() == 8 {
            self.samples.pop_front();
        }
        self.samples.push_back((now, [x, y]));
    }

    fn near(&self, [x, y]: [f32; 2]) -> bool {
        self.samples.iter().zip(self.samples.iter().skip(1)).any(
            |(&(start, [ax, ay]), &(end, [bx, by]))| {
                let (dx, dy) = (bx - ax, by - ay);
                let dt = end.saturating_sub(start);
                if dt == 0 || dx.hypot(dy) * 1000.0 / (dt as f32) < 8.0 {
                    return false;
                }
                let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                (x - ax - t * dx).hypot(y - ay - t * dy) < 6.0
            },
        )
    }
}

struct Live {
    path: VehiclePath,
    saved: Saved,
    seats: Vec<i16>,
    physics: Physics,
    lease: Option<Lease>,
    last_physics: Option<i64>,
    last_impact_motion: Option<(i16, u64, f32)>,
    pedestrian_contacts: [Option<(i16, u64, i32)>; 2],
    crash: crash::CrashPair,
    engine: bool,
    starter_failure_until: Option<i64>,
    starter: Option<starter::Pending>,
    failure_reason: u8,
    shutdown_until: Option<i64>,
    driver_control: bool,
    ignition_ring: Option<i32>,
    cabin_sync: thermal::SyncClocks,
    last_cabin_update: Option<f64>,
    horn: bool,
    backup_beep: bool,
    towed_by: Option<i16>,
}

impl Live {
    fn new(id: i16, mut saved: Saved, script: &Script) -> Self {
        let [x, y, floor] = saved.position;
        let last_cabin_update = saved.cabin_updated_at;
        if saved.thermal_part_updates.is_empty() {
            if let Some(hour) = last_cabin_update {
                saved.thermal_part_updates.extend(script.parts.iter()
                    .filter(|part| part.thermal_update.is_some())
                    .map(|part| (part.name.clone(), hour)));
            }
        }
        let height = saved.physics_height.unwrap_or(floor + script.parked_height);
        let wheels = (0..script.wheels)
            .map(|index| {
                let suspension = saved
                    .wheel_suspension
                    .get(index)
                    .copied()
                    .unwrap_or(script.suspension_rest);
                [0.0, 0.0, 1.0, suspension]
            })
            .collect();
        Self {
            seats: vec![-1; script.passengers.len()],
            physics: Physics {
                id,
                time: 0,
                force: 0.0,
                position: [x, y, height],
                quaternion: saved.quaternion,
                velocity: [0.0; 3],
                engine_speed: 0.0,
                throttle: 0.0,
                transmission: 1, // TransmissionNumber.N ordinal
                wheels,
                speed_kmh: 0.0,
            },
            saved,
            lease: None,
            path: VehiclePath::default(),
            last_physics: None,
            last_impact_motion: None,
            pedestrian_contacts: [None; 2],
            crash: crash::CrashPair::default(),
            engine: false,
            starter_failure_until: None,
            starter: None,
            failure_reason: ENGINE_NO_POWER,
            shutdown_until: None,
            driver_control: false,
            ignition_ring: None,
            cabin_sync: thermal::SyncClocks::default(),
            last_cabin_update,
            horn: false,
            backup_beep: false,
            towed_by: None,
        }
    }

    fn position(&self) -> [f32; 3] {
        self.saved.position
    }

    fn tile(&self) -> [i32; 3] {
        self.position().map(|value| value.floor() as i32)
    }

    fn chunk(&self) -> (i32, i32) {
        let [x, y, _] = self.tile();
        (x.div_euclid(8), y.div_euclid(8))
    }

    fn note_bodywork(&mut self, actor: i16, end: usize, now: u64, limit: i32) {
        let previous = self.pedestrian_contacts[end]
            .filter(|&(driver, at, _)| driver == actor && now.saturating_sub(at) <= 450)
            .map_or(0, |(_, _, damage)| damage);
        self.pedestrian_contacts[end] = Some((actor, now, previous + limit));
    }

    fn driver(&self) -> Option<i16> {
        self.seats.first().copied().filter(|&driver| driver >= 0)
    }

    fn auth(&self, now: i64) -> (i32, i16) {
        self.driver()
            .filter(|_| self.driver_control)
            .map(|driver| (3, driver))
            .or_else(|| {
                self.lease
                    .filter(|lease| lease.until > now)
                    .map(|lease| (1, lease.owner))
            })
            .unwrap_or((0, -1))
    }

    fn seat(&self, actor: i16) -> Option<usize> {
        self.seats.iter().position(|&id| id == actor)
    }

    fn still(&self) -> bool {
        self.physics.speed_kmh.abs() < 5.0
    }

    fn horizontal_axes(&self) -> Option<[f32; 6]> {
        let [x, y, z, w] = self.physics.quaternion;
        let norm = x * x + y * y + z * z + w * w;
        if !norm.is_finite() || norm <= f32::EPSILON {
            return None;
        }
        // The stock area and character are projected onto the map plane before
        // being placed into the vehicle's local x/z axes.
        let q2 = 2.0 / norm;
        let xx = 1.0 - q2 * (y * y + z * z);
        let xz = q2 * (x * z + w * y);
        let zx = q2 * (x * z - w * y);
        let zz = 1.0 - q2 * (x * x + y * y);
        let xy = q2 * (x * y - w * z);
        let zy = q2 * (y * z + w * x);
        Some([xx, xz, zx, zz, xy, zy])
    }

    fn entry_distance(&self, script: &Script, seat: usize, (x, y, _): (f32, f32, f32)) -> f32 {
        let [ox, oy, _] = self.position();
        let fallback = (x - ox).hypot(y - oy);
        let Some(access) = script.passengers.get(seat)
            .and_then(|name| script.passenger_access.get(name)) else { return fallback };
        let Some([xx, xz, zx, zz, xy, zy]) = self.horizontal_axes() else { return fallback };
        let [mx, my, mz] = script.model_offset;
        let outside = access.outside_offsets.iter().flatten().map(|[sx, sy, sz]| {
            let px = ox + xx * (sx + mx) + xy * (sy + my) + xz * (sz + mz);
            let py = oy + zx * (sx + mx) + zy * (sy + my) + zz * (sz + mz);
            (px - x).hypot(py - y)
        }).reduce(f32::min);
        outside.or_else(|| {
            let door = access.door.as_ref()?;
            let part = script.parts.iter().find(|p| p.name == *door)?;
            let [px, py, _] = self.area_center(*script.areas.get(part.area.as_ref()?)?)?;
            Some((px - x).hypot(py - y))
        }).unwrap_or(fallback)
    }

    fn area_center(&self, area: [f32; 4]) -> Option<[f32; 3]> {
        let [xx, xz, zx, zz, ..] = self.horizontal_axes()?;
        let [origin_x, origin_y, z] = self.position();
        let [center_x, center_z, _, _] = area;
        Some([
            origin_x + (xx * center_x + xz * center_z),
            origin_y + (zx * center_x + zz * center_z),
            z,
        ])
    }

    fn footprint(&self, script: &Script, origin: [f32; 2], margin: f32) -> Option<[[f32; 2]; 4]> {
        let [ox, oy, _] = self.position();
        let [xx, xz, zx, zz, xy, zy] = self.horizontal_axes()?;
        let qx = self.physics.quaternion[0];
        let [w, h, l] = script.extents.map(|value| value * 0.5 + margin);
        let [cx, _, cz] = script.center_of_mass;
        let heights = if qx < 0.0 { [0.0, h] } else { [h, 0.0] };
        let quad = [
            (-w, l, heights[0]),
            (w, l, heights[1]),
            (w, -l, heights[1]),
            (-w, -l, heights[0]),
        ]
        .map(|(dx, dz, height)| {
            [
                ox - origin[0] + xx * (cx + dx) + xz * (cz + dz) + xy * height,
                oy - origin[1] + zx * (cx + dx) + zz * (cz + dz) + zy * height,
            ]
        });
        Some(quad)
    }

    fn intersects_square(&self, script: &Script, (x, y, z): (i32, i32, i32)) -> bool {
        if self.tile()[2] != z {
            return false;
        }
        let Some(quad) = self.footprint(script, [x as f32, y as f32], 0.0) else {
            return false;
        };
        let axes = [
            [1.0, 0.0],
            [0.0, 1.0],
            [quad[1][1] - quad[0][1], quad[0][0] - quad[1][0]],
            [quad[2][1] - quad[1][1], quad[1][0] - quad[2][0]],
        ];
        axes.into_iter().all(|[ax, ay]| {
            let (min, max) = quad
                .iter()
                .map(|[px, py]| ax * px + ay * py)
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), value| {
                    (min.min(value), max.max(value))
                });
            max >= ax.min(0.0) + ay.min(0.0) && min <= ax.max(0.0) + ay.max(0.0)
        })
    }

    fn in_area(&self, position: (f32, f32, f32), area: [f32; 4]) -> bool {
        let Some([xx, xz, zx, zz, ..]) = self.horizontal_axes() else {
            return false;
        };
        let [center_x, center_z, width, depth] = area;
        let [origin_x, origin_y, _] = self.position();
        let dx = position.0 - origin_x - (xx * center_x + xz * center_z);
        let dy = position.1 - origin_y - (zx * center_x + zz * center_z);
        let local_x = xx * dx + zx * dy;
        let local_z = xz * dx + zz * dy;
        (-width / 2.0..width / 2.0).contains(&local_x)
            && (-depth / 2.0..depth / 2.0).contains(&local_z)
    }

    fn door_access(&self, door: Option<&Part>, allow_uninstalled: bool) -> bool {
        door.filter(|part| part.door).is_none_or(|part| {
            let installed = self.saved.parts.get(&part.name);
            installed.is_some_and(|state| state.door_open)
                || (allow_uninstalled && installed.is_none_or(|state| state.item.is_none()))
        })
    }
}

#[derive(Clone, Copy)]
pub struct VehicleRules {
    enabled: bool,
    traffic_jam: bool,
    spawn_rate: u8,
    story_chance: u8,
    car_alarm: u8,
    locked_car: u8,
    recent_survivors: u8,
    attraction: f64,
    general_condition: u8,
    gas: u8,
    chance_has_gas: u8,
    consumption: f64,
    siren_hours: f64,
    siren_attracts: bool,
    easy: bool,
}

impl Default for VehicleRules {
    fn default() -> Self {
        Self {
            enabled: true,
            traffic_jam: true,
            spawn_rate: 4,
            story_chance: 3,
            car_alarm: 4,
            locked_car: 4,
            recent_survivors: 3,
            attraction: 1.,
            general_condition: 3,
            gas: 3,
            chance_has_gas: 2,
            consumption: 1.0,
            siren_hours: 0.0,
            siren_attracts: true,
            easy: false,
        }
    }
}

impl VehicleRules {
    fn armed(self, script: &str, roll: u32) -> bool {
        let script = script.to_ascii_lowercase();
        let chance = [0, 0, 3, 8, 15, 25, 50][usize::from(self.car_alarm)];
        roll < chance && !script.contains("burnt") && !script.contains("smashed")
    }

    pub fn overlay(self, lua: &str) -> Self {
        self.with_options(nec_game::population::sandbox_options(lua))
    }

    fn with_options<'a>(mut self, entries: impl Iterator<Item = (&'a str, &'a str)>) -> Self {
        for (key, value) in entries {
            match key {
                "EnableVehicles" => self.enabled = value == "true",
                "TrafficJam" => self.traffic_jam = value == "true",
                "VehicleEasyUse" => self.easy = value == "true",
                "SirenEffectsZombies" => self.siren_attracts = value == "true",
                "CarGasConsumption" | "SirenShutoffHours" => {
                    let Some(n) = value.parse::<f64>().ok().filter(|n| n.is_finite()) else { continue };
                    if key == "CarGasConsumption" {
                        self.consumption = n.clamp(0.0, 100.0);
                    } else {
                        self.siren_hours = n.clamp(0.0, 168.0);
                    }
                }
                "LockedCar" => self.locked_car = value.parse().unwrap_or(self.locked_car).clamp(1, 6),
                "RecentlySurvivorVehicles" => {
                    self.recent_survivors = value.parse().unwrap_or(self.recent_survivors).clamp(1, 4)
                }
                "VehicleStoryChance" => {
                    self.story_chance = value.parse().unwrap_or(self.story_chance).clamp(1, 7)
                }
                "CarSpawnRate" => {
                    self.spawn_rate = value.parse().unwrap_or(self.spawn_rate).clamp(1, 5)
                }
                "ZombieAttractionMultiplier" => {
                    if let Ok(n) = value.parse::<f64>() {
                        if (0.0..=100.0).contains(&n) {
                            self.attraction = n;
                        }
                    }
                }
                "CarGeneralCondition" => self.general_condition = value.parse().unwrap_or(self.general_condition).clamp(1, 5),
                "CarAlarm" => self.car_alarm = value.parse().unwrap_or(self.car_alarm).clamp(1, 6),
                "ChanceHasGas" => {
                    self.chance_has_gas = value.parse().unwrap_or(self.chance_has_gas).clamp(1, 3)
                }
                "InitialGas" => self.gas = value.parse().unwrap_or(self.gas).clamp(1, 6),
                _ => {}
            }
        }
        self
    }
}

// NetworkZombiePacker.applyZombie imports the owner's health. Only open
// a correction window for a confirmed, nonlethal vehicle contact.
#[derive(Clone, Copy)]
struct ZombieContact {
    incarnation: u64,
    owner: i16,
    owner_since: u64,
    expires: u64,
    before: f32,
    after: f32,
}

#[derive(Default)]
pub(super) struct Vehicles {
    last_idle_tick: Option<u64>,
    zombie_contacts: HashMap<i16, ZombieContact>,
    content: Arc<VehicleContent>,
    pub(super) cargo: Arc<nec_game::loot::vehicles::VehicleLoot>,
    rules: VehicleRules,
    live: BTreeMap<i16, Live>,
    ids: HashMap<i32, i16>,
    spawns: HashSet<String>,
    road_water: HashMap<(i32, i32), (usize, bool)>,
    // Authored pumps streamed before a finite, powered draw was possible.
    // Key by map object, not by player, to share one draw across clients.
    pending_pumps: HashMap<ObjectRef, i32>,
    seeded_chunks: HashSet<(i32, i32)>,
    generated_parking: HashSet<(i32, i32)>,
    loaded: HashMap<i16, HashSet<(i32, i32)>>,
    known: HashMap<i16, HashSet<i16>>,
    next_passenger_update_ms: i64,
    last_durable: i32,
    last_runtime: i16,
    impacts: HashMap<(i16, i16, u16), u64>,
    trails: Vec<trails::Trail>,
    body_turns: HashMap<i16, trails::BodyTurn>,
    sound_known: HashMap<(i16, i16), Vec<u8>>,
    sound_tick: u64,
    engine_noise_due: u64,
    siren_noise_due: u64,
    alarm_noise_due: u64,
}

impl Vehicles {
    pub(super) fn clear_road_water(&mut self) {
        self.road_water.clear();
    }

    fn load(
        content: Arc<VehicleContent>,
        rules: VehicleRules,
        inventory: &mut Inventory,
    ) -> io::Result<Self> {
        let mut vehicles = Self {
            cargo: content.cargo.clone(),
            content,
            rules,
            ..Self::default()
        };
        for (_, bytes) in inventory.store().meta_entries("m8:parking:")? {
            vehicles.generated_parking.insert(serde_json::from_slice(&bytes)?);
        }
        // Preserve the ID high-water mark and spent parking spawns across restarts.
        for (key, bytes) in inventory.store().meta_entries(removal::REMOVED)? {
            let id = key[removal::REMOVED.len()..].parse::<i32>().map_err(io::Error::other)?;
            vehicles.last_durable = vehicles.last_durable.max(id);
            if !bytes.is_empty() {
                vehicles.spawns.insert(String::from_utf8(bytes).map_err(io::Error::other)?);
            }
        }
        for (_, bytes) in inventory.store().meta_entries(RECORD_PREFIX)? {
            let mut saved: Saved = serde_json::from_slice(&bytes)?;
            for part in saved.parts.values_mut() {
                if let Some(amount) = part.fuel {
                    part.initialize_tank(inventory, amount);
                }
            }
            vehicles.last_durable = vehicles.last_durable.max(saved.durable);
            if !saved.spawn.is_empty() {
                vehicles.spawns.insert(saved.spawn.clone());
            }
            vehicles.add(saved, inventory);
        }
        let edges: Vec<_> = vehicles
            .live
            .iter()
            .filter_map(|(&runtime, live)| {
                let edge = live.saved.towing.as_ref()?;
                Some((runtime, *vehicles.ids.get(&edge.to)?))
            })
            .collect();
        for (from, to) in edges {
            if let Some(trailer) = vehicles.live.get_mut(&to) {
                trailer.towed_by = Some(from);
            }
        }
        Ok(vehicles)
    }

    fn add(&mut self, mut saved: Saved, inventory: &mut Inventory) -> Option<i16> {
        let script = self.content.scripts.get(&saved.script)?;
        // Older parking records can contain the impossible McCoy override.
        // Repair the live copy without rerolling paint, cargo or valid skins.
        if !(0..script.skins.max(1) as i32).contains(&saved.skin) {
            saved.skin = 0;
        }
        let id = self.last_runtime.checked_add(1)?;
        self.last_runtime = id;
        if let Some(claims) = saved.cargo_claims.take() {
            for claim in &claims.vehicles {
                let existing = self.live.get_mut(claim).expect("committed cargo key vehicle");
                existing.saved.moved = true;
                existing.saved.key_spawned = true;
            }
            claims.publish(inventory);
        }
        let durable = saved.durable;
        for spec in &script.parts {
            if let Some(part) = saved.parts.get_mut(&spec.name) {
                part.initialize_storage(inventory, spec);
                if spec.air {
                    part.initialize_tire(inventory, saved.spawn.starts_with("command:"), durable);
                }
            }
        }
        let live = Live::new(id, saved, script);
        inventory.register_vehicle(
            id,
            VehicleInventory {
                durable,
                square: live.tile(),
                parts: script
                    .parts
                    .iter()
                    .map(|part| {
                        let mut container = part.container.clone();
                        if let Some((_, capacity)) = &mut container {
                            if let Some(current) = live
                                .saved
                                .parts
                                .get(&part.name)
                                .and_then(|state| state.storage_capacity(part))
                            {
                                *capacity = current;
                            }
                        }
                        (part.name.clone(), container)
                    })
                    .collect(),
            },
        );
        self.ids.insert(durable, id);
        self.live.insert(id, live);
        Some(id)
    }

    pub(super) fn container_allowed(
        &self,
        actor: i16,
        at: Option<(f32, f32, f32)>,
        container: &ContainerId,
    ) -> bool {
        self.check_container_access(actor, at, container, false)
    }

    // Stock allows an accepted trunk or seat pickup to finish after the
    // door closes. Recheck the actor, vehicle and reach at completion.
    pub(super) fn pickup_still_allowed(
        &self,
        actor: i16,
        at: Option<(f32, f32, f32)>,
        container: &ContainerId,
    ) -> bool {
        self.check_container_access(actor, at, container, true)
    }

    fn check_container_access(
        &self,
        actor: i16,
        at: Option<(f32, f32, f32)>,
        container: &ContainerId,
        accepted_pickup: bool,
    ) -> bool {
        let (id, part, square) = match container {
            ContainerId::Vehicle {
                vehicle,
                part,
                x,
                y,
                z,
            }
            | ContainerId::ObjectInVehicle {
                vehicle,
                part,
                x,
                y,
                z,
                ..
            } => (*vehicle, *part as usize, [*x, *y, i32::from(*z)]),
            _ => return true,
        };
        let Some(car) = self.live.get(&id) else {
            return false;
        };
        if car.tile() != square || !self.knows(actor, id) || !car.still() {
            return false;
        }
        let Some(script) = self.content.scripts.get(&car.saved.script) else {
            return false;
        };
        let Some(part) = script
            .parts
            .get(part)
            .filter(|part| part.container.is_some())
        else {
            return false;
        };
        let installed = car
            .saved
            .parts
            .get(&part.name)
            .and_then(|part| part.item.as_ref())
            .is_some();
        if !installed && !part.items.is_empty() && part.container_base_capacity == 0 {
            return false;
        }
        let seat = car.seat(actor);
        if seat.is_none()
            && (!near(at, car.position(), 4.0)
                || self.live.values().any(|other| other.seat(actor).is_some()))
        {
            return false;
        }
        let in_area = || {
            at.zip(part.area.as_ref().and_then(|area| script.areas.get(area)))
                .is_some_and(|(at, area)| car.in_area(at, *area))
        };
        let door_part = |name: &str| script.parts.iter().find(|part| part.name == name);
        let trunk = |names: &[&str]| names.iter().find_map(|name| door_part(name));
        let passenger = seat.and_then(|seat| script.passenger_access.get(&script.passengers[seat]));
        let Some(callback) = part.container_test.as_deref() else {
            return true;
        };
        match callback.strip_prefix("Vehicles.ContainerAccess.") {
            Some("TruckBed") => {
                seat.is_none()
                    && in_area()
                    && (accepted_pickup
                        || car.door_access(trunk(&["TrunkDoor", "DoorRear", "TrunkDoorOpened"]), true))
            }
            Some("TruckBedOpen" | "GasTank") => seat.is_none() && in_area(),
            Some("TruckBedOpenInside") if seat.is_some() => {
                script.passengers.len() <= 2
                    || passenger
                        .and_then(|p| p.area.as_deref())
                        .is_some_and(|id| id.contains("SeatRear"))
            }
            Some("TruckBedOpenInside") => {
                in_area()
                    && (accepted_pickup
                        || car.door_access(trunk(&["TrunkDoor", "DoorRear"]), true))
            }
            Some("GloveBox") => match seat {
                Some(seat) => seat <= 1,
                None => in_area() && car.door_access(door_part("DoorFrontRight"), false),
            },
            Some("Seat") if installed => {
                let Some(target) = part.container_seat.as_ref() else {
                    return false;
                };
                match seat {
                    Some(seat) => {
                        script.passengers.get(seat) == Some(target)
                            || passenger.is_some_and(|p| p.switches.contains(target))
                    }
                    None => {
                        let door = script
                            .passenger_access
                            .get(target)
                            .and_then(|passenger| passenger.door.as_deref())
                            .and_then(door_part);
                        in_area()
                            && (door.is_some() || door_part("DoorFrontLeft").is_none())
                            && (accepted_pickup || car.door_access(door, true))
                    }
                }
            }
            _ => false,
        }
    }

    pub(super) fn corpse_storage_is_seat(&self, vehicle: i16, part: i16) -> bool {
        self.live.get(&vehicle)
            .and_then(|car| self.content.scripts.get(&car.saved.script))
            .and_then(|script| script.parts.get(part as usize))
            .is_some_and(|part| part.container_seat.is_some())
    }

    fn knows(&self, actor: i16, vehicle: i16) -> bool {
        self.known
            .get(&actor)
            .is_some_and(|ids| ids.contains(&vehicle))
    }

    fn contact_driver(&self, id: i16) -> Option<i16> {
        let car = self.live.get(&id)?;
        car.driver().or_else(|| self.live.get(&car.towed_by?)?.driver())
    }

    fn auth(&self, id: i16, now: i64) -> (i32, i16) {
        let Some(car) = self.live.get(&id) else {
            return (0, -1);
        };
        car.towed_by
            .and_then(|parent| self.live.get(&parent))
            .map_or_else(|| car.auth(now), |parent| parent.auth(now))
    }

    // WorldSimulation reports zero speed under server authority. The
    // trailer shares the root's owner, but keeps its own last motion.
    fn stop_server_pair(&mut self, root: i16) {
        let towed = self.live.get(&root)
            .and_then(|car| car.saved.towing.as_ref())
            .and_then(|edge| self.ids.get(&edge.to))
            .copied();
        for id in std::iter::once(root).chain(towed) {
            if let Some(car) = self.live.get_mut(&id) {
                car.physics.speed_kmh = 0.0;
                car.physics.velocity = [0.0; 3];
            }
        }
    }

    fn links(&self, actor: i16) -> Vec<(i16, i16)> {
        self.live
            .iter()
            .filter_map(|(&from, car)| {
                let edge = car.saved.towing.as_ref()?;
                let to = *self.ids.get(&edge.to)?;
                (self.knows(actor, from) && self.knows(actor, to)).then_some((from, to))
            })
            .collect()
    }
}

fn near(at: Option<(f32, f32, f32)>, position: [f32; 3], radius: f32) -> bool {
    let Some((x, y, z)) = at else { return false };
    (x - position[0]).hypot(y - position[1]) <= radius && (z - position[2]).abs() < 0.75
}

fn sample(
    thing: &Spawn,
    id: i32,
    script: &Script,
    inventory: &mut Inventory,
    rules: VehicleRules,
    mut choices: Option<&mut nec_game::loot::Rng>,
) -> Saved {
    let half_turn = std::f32::consts::FRAC_1_SQRT_2;
    let quaternion = if thing.facing_east {
        [0.0, half_turn, 0.0, half_turn]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    let mut saved = Saved {
        cargo_claims: Default::default(),
        durable: id,
        spawn: thing.key.clone(),
        script: script.name.clone(),
        position: thing.position,
        physics_height: None,
        wheel_suspension: Vec::new(),
        quaternion,
        skin: id % script.skins.max(1) as i32,
        condition: script.durability,
        engine_quality: parked_quality(),
        previous_attraction: None,
        key_id: -1_000_000 - id,
        ignition: None,
        door_key: None,
        hotwired: false,
        hotwire_broken: false,
        alarms: false,
        alarm_started: None,
        blood: [0; 4],
        rusty: false,
        rust_level: None,
        paint: None,
        headlights: false,
        active_headlights: BTreeSet::new(),
        lightbar: 0,
        siren: 0,
        siren_started: None,
        parts: BTreeMap::new(),
        cabin: thermal::Cabin::default(),
        cabin_updated_at: None,
        thermal_part_updates: BTreeMap::new(),
        towing: None,
        entered: false,
        moved: false,
        key_spawned: false,
    };
    let mut chosen = HashMap::new();
    for part in &script.parts {
        let mut options = part.items.as_slice();
        let selected;
        if part.empty_on_create {
            // VehiclePart.repair picks uniformly from the raw list. It does
            // not run the creation callback or its radio substitutions.
            options = if thing.key.starts_with("command:") && !options.is_empty() {
                let index = choices.as_deref_mut().map_or(0, |r| r.below(options.len() as u32) as usize);
                &options[index..=index]
            } else {
                &[]
            };
        } else if let Some(rng) = choices.as_deref_mut().filter(|_| !options.is_empty()) {
            // Vehicles.lua caches the first successful quality roll per ordered
            // item list, so matching tires, seats and brakes share a variant.
            let index = *chosen.entry(part.items.as_slice()).or_insert_with(|| {
                let threshold = 100.0 - 100.0 / options.len() as f64;
                (0..options.len()).find(|&i| f64::from(rng.below(100)) > threshold
                    || i + 1 == options.len()).unwrap()
            });
            let mut item = options[index].replace("OldBrake", "NormalBrake");
            // Vehicles.lua replaces makeshift radios before creating the item.
            if item.starts_with("Base.Radio") {
                item = item.replace("RadioMakeShift", "RadioBlack");
                if script.name.contains("Modern") || script.name.contains("Luxury") {
                    item = item.replace("RadioBlack", "RadioRed");
                }
            } else if item.starts_with("Base.HamRadio") {
                item = item.replace("HamRadioMakeShift", "HamRadio1");
                item = if script.name.contains("Police") {
                    item.replace("HamRadio1", "HamRadio2")
                } else {
                    item.replace("HamRadio2", "HamRadio1")
                };
            }
            selected = item;
            options = std::slice::from_ref(&selected);
        }
        let item_id = options.iter().find_map(|name| {
            inventory
                .catalog()
                .lookup(name)
                .or_else(|| inventory.catalog().lookup(&format!("Base.{name}")))
        });
        let item = item_id.and_then(|item_id| {
            let id = inventory.allocate_container_id();
            inventory
                .build_item(item_id, id)
                .map(ItemRecord::into_bytes)
        });
        let mut state = PartState {
            condition: 100,
            item,
            ..PartState::default()
        };
        state.initialize_storage(inventory, part);
        if part.air {
            state.initialize_tire(inventory, thing.key.starts_with("command:"), id);
        }
        if part.gas_tank {
            let max = tank_capacity(inventory, &state);
            let fuel = if rules.easy {
                max
            } else {
                f32::from(rules.gas) * max / 6.0
            };
            state.initialize_tank(inventory, fuel);
        }
        saved.parts.insert(part.name.clone(), state);
    }
    // Story and command vehicles also run BaseVehicle.doVehicleColor. Use a
    // separate draw so introducing paint does not perturb story decisions.
    if let Some(rng) = choices {
        let mut visual = nec_game::loot::Rng::new(rng.clone().next_u64() ^ 0x5041494e54);
        saved.paint = Some(generation::paint(script, false, &mut visual));
        saved.skin = visual.below(script.skins.max(1) as u32) as i32;
    }
    saved
}

impl Game {
    pub(super) fn vehicle_intersects_square(&self, at: (i32, i32, i32)) -> bool {
        self.vehicles.live.values().any(|vehicle| {
            self.vehicles
                .content
                .scripts
                .get(&vehicle.saved.script)
                .is_some_and(|script| vehicle.intersects_square(script, at))
        })
    }

    pub(super) fn vehicle_straddles_edge(&self, at: (i32, i32, i32), north: bool) -> bool {
        let opposite = (at.0 - i32::from(!north), at.1 - i32::from(north), at.2);
        self.vehicles.live.values().any(|vehicle| {
            self.vehicles.content.scripts.get(&vehicle.saved.script).is_some_and(|script| {
                vehicle.intersects_square(script, at) && vehicle.intersects_square(script, opposite)
            })
        })
    }
    pub(super) fn sensor_vehicle_positions(&self) -> impl Iterator<Item = [f32; 3]> + '_ {
        self.vehicles.live.values().map(|vehicle| vehicle.position())
    }
    // Existing vehicles and visited chunks retain their generated state.
    pub(super) fn edit_vehicle_options(&mut self, values: &BTreeMap<String, String>) {
        let before = self.vehicles.rules.attraction;
        self.apply_vehicle_options(values);
        if self.vehicles.rules.attraction != before {
            for car in self.vehicles.live.values_mut() {
                car.saved.previous_attraction.get_or_insert(before);
            }
        }
    }

    pub(super) fn apply_vehicle_options(&mut self, values: &BTreeMap<String, String>) {
        self.vehicles.rules = self.vehicles.rules.with_options(
            values.iter().map(|(key, value)| (key.as_str(), value.as_str())),
        );
    }

    pub(crate) fn vehicle_sandbox_options(&self) -> [(&'static str, String); 15] {
        let rules = self.vehicles.rules;
        [
            ("EnableVehicles", rules.enabled.to_string()),
            ("VehicleEasyUse", rules.easy.to_string()),
            ("CarSpawnRate", rules.spawn_rate.to_string()),
            ("InitialGas", rules.gas.to_string()),
            ("ChanceHasGas", rules.chance_has_gas.to_string()),
            ("CarAlarm", rules.car_alarm.to_string()),
            ("VehicleStoryChance", rules.story_chance.to_string()),
            ("CarGeneralCondition", rules.general_condition.to_string()),
            ("LockedCar", rules.locked_car.to_string()),
            ("RecentlySurvivorVehicles", rules.recent_survivors.to_string()),
            ("TrafficJam", rules.traffic_jam.to_string()),
            ("ZombieAttractionMultiplier", rules.attraction.to_string()),
            ("CarGasConsumption", rules.consumption.to_string()),
            ("SirenShutoffHours", rules.siren_hours.to_string()),
            ("SirenEffectsZombies", rules.siren_attracts.to_string()),
        ]
    }

    pub fn set_vehicle_content(
        &mut self,
        content: Arc<VehicleContent>,
        rules: VehicleRules,
    ) -> io::Result<()> {
        self.vehicles = Vehicles::load(content, rules, &mut self.inventory)?;
        Ok(())
    }

    pub fn vehicle_chunk(&mut self, actor: i16, wx: i32, wy: i32) {
        let chunks = self.vehicles.loaded.entry(actor).or_default();
        if chunks.len() >= 6_400 {
            chunks.retain(|&(x, y)| x.abs_diff(wx) < 40 && y.abs_diff(wy) < 40);
        }
        chunks.insert((wx, wy));
        self.seed_vehicle_chunk(wx, wy);
    }

    pub(crate) fn prepare_adjacent_roads(&mut self, requests: impl Iterator<Item = (i32, i32)>) {
        if self.vehicles.rules.story_chance == 1 {
            return;
        }
        // Keep delivery order and per-peer visibility unchanged. Seed parked
        // cars before the road draw just as for the origin's own baseline.
        for (x, y) in requests {
            if !self.vehicles.content.roads((x, y)).is_empty()
                && !self.vehicles.seeded_chunks.contains(&(x, y))
                && self.map.as_ref().is_some_and(|map| map.chunk(x, y).is_some())
            {
                self.seed_vehicle_chunk(x, y);
            }
        }
    }

    fn seed_vehicle_chunk(&mut self, wx: i32, wy: i32) {
        let rules = self.vehicles.rules;
        let chunk = (wx, wy);
        if self.vehicles.seeded_chunks.contains(&chunk) {
            return;
        }
        let enabled = rules.enabled && rules.spawn_rate != 1;
        let content = self.vehicles.content.clone();
        // Keep the first visit even for an empty lot. A later sandbox change
        // or removal must not refill rejected stalls after a restart.
        if !self.vehicles.generated_parking.contains(&chunk) {
            if enabled && !self.populate_parking(chunk) {
                return;
            }
            if content.has_parking(chunk) {
                let mark = StoreWrite::put(Key::Meta(format!("m8:parking:{wx}:{wy}")),
                    serde_json::to_vec(&chunk).expect("integer pair"));
                if let Err(e) = self.inventory.store_mut().commit(&[mark]) {
                    eprintln!("parking completion {wx},{wy}: {e}");
                    return;
                }
                self.vehicles.generated_parking.insert(chunk);
            }
        }
        if !enabled || self.road_story(chunk) {
            self.vehicles.seeded_chunks.insert(chunk);
        }
    }

    fn populate_parking(&mut self, (wx, wy): (i32, i32)) -> bool {
        let rules = self.vehicles.rules;
        let content = self.vehicles.content.clone();
        let mut parked = content.parked((wx, wy), rules.spawn_rate, self.zombie_seed);
        if rules.traffic_jam {
            parked.extend(content.traffic((wx, wy), self.zombie_seed));
        }
        let explicit = content.spawns.get(&(wx, wy)).into_iter().flatten();
        for (spawn, placement) in explicit.map(|s| (s, None))
            .chain(parked.iter().map(|p| (&p.spawn, Some(p))))
        {
            // A pre-stall save already populated this zone. Respect its
            // original vehicle or removal marker even after it has moved.
            if self.vehicles.spawns.contains(&spawn.key)
                || placement.is_some_and(|p| self.vehicles.spawns.contains(&p.legacy_key))
            {
                continue;
            }
            let sample_number = spawn.key.bytes().fold(0_u32, |hash, byte| {
                hash.wrapping_mul(31).wrapping_add(u32::from(byte))
            });
            let Some(script) = content.scripts.get(&spawn.script) else {
                continue;
            };
            let Some(id) = self.vehicles.last_durable.checked_add(1) else {
                return false;
            };
            let mut rng = nec_game::loot::Rng::new(self.zombie_seed ^ u64::from(sample_number));
            let mut writes = Vec::new();
            let script = if placement.is_some() {
                let [x, y, _] = spawn.position;
                let square = (x.floor() as i32, y.floor() as i32);
                let Ok(resolved) = self.spawn_script(&content, script, square, &mut rng, &mut writes) else {
                    return false;
                };
                resolved
            } else {
                script
            };
            let mut saved = sample(spawn, id, script, &mut self.inventory, rules, placement.map(|_| &mut rng));
            let jam = placement.is_some_and(|p| p.traffic_jam);
            saved.alarms = !jam && !placement.is_some_and(|p| p.secondary) && rules.armed(&spawn.script, rng.below(100));
            if let Some(p) = placement {
                if self.initialize_parked(&mut saved, script, p, &mut rng).is_none() {
                    eprintln!("vehicle initialization failed: {}", spawn.key);
                    return false;
                }
                if self.vehicles.parking_overlap(&saved, script) {
                    continue;
                }
            }
            if !self.seed_vehicle(saved, script, &mut rng, placement.map(|p| p.key_chance), jam, writes) {
                return false;
            }
        }
        true
    }

    // Stock randomizes the containers once per vehicle. Choose a shared
    // normal/special room and write its contents with the initialized parts.
    fn initial_vehicle_cargo(
        &mut self,
        saved: &mut Saved,
        script: &Script,
        rng: &mut nec_game::loot::Rng,
        glove_key: bool,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<(), nec_game::inventory::Reject> {
        let mut keys = vec![];
        if glove_key && script.parts.iter().any(|part| part.name == "GloveBox" && part.container.is_some()) {
            if let Some(reg) = self.inventory.catalog().lookup("Base.CarKey") {
                keys = self.story_vehicle_key(reg, saved.key_id, None, None);
            }
        }
        self.vehicle_cargo_for_scene(saved, script, rng, keys, None, writes)
    }

    fn vehicle_cargo_for_scene(
        &mut self,
        saved: &mut Saved,
        script: &Script,
        rng: &mut nec_game::loot::Rng,
        mut glove_items: Vec<ItemRecord>,
        distribution: Option<&str>,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<(), nec_game::inventory::Reject> {
        let cargo = self.vehicles.cargo.clone();
        let ordinary = cargo.choose(
            &script.name, saved.skin, script.special_loot_chance, rng,
        );
        let room = distribution.or_else(|| saved.spawn.starts_with("store-supplies:").then_some("Survivalist"))
            .and_then(|id| cargo.specific_room(&script.name, saved.skin, id))
            .or(ordinary);
        for part in &script.parts {
            let Some((kind, _)) = &part.container else { continue };
            let dist = room.and_then(|r| r.get(&part.name).or_else(|| r.get(kind)));
            let is_glove = part.name == "GloveBox";
            if dist.is_none() && (!is_glove || glove_items.is_empty()) {
                continue;
            }
            let state = saved.parts.get_mut(&part.name).expect("sampled part");
            state.initialize_storage(&self.inventory, part);
            let Some(capacity) = state.storage_capacity(part) else { continue };
            let mut data = ItemContainerData::new(kind, capacity);
            data.explored = true;
            if is_glove {
                // Storage rolls can put a house key here instead of a vehicle key.
                let is_car_key = |item: &ItemRecord| {
                    item.key().is_some_and(|k| k.key_id == saved.key_id)
                        && Some(item.registry_id()) == self.inventory.catalog().lookup("Base.CarKey")
                };
                saved.key_spawned |= glove_items.iter().any(|item| {
                    is_car_key(item) || item.bag().is_some_and(|bag| bag.contents.items.iter().any(is_car_key))
                });
                data.items.append(&mut glove_items);
            }
            if let Some(dist) = dist {
                self.fill_cargo_with_keys(saved, dist, rng, &mut data, writes)?;
            }
            writes.push(StoreWrite::put(
                Key::Meta(format!("m8:vehicle-container:{}:{}", saved.durable, part.name)),
                data.encode(),
            ));
        }
        Ok(())
    }

    fn seed_vehicle(&mut self, mut saved: Saved, script: &Script, rng: &mut nec_game::loot::Rng, chance: Option<u32>, jam: bool, mut extra: Vec<StoreWrite>) -> bool {
        let mut scene = super::outdoor::Outdoor::default();
        if let Some(chance) = chance {
            if let Err(reason) = self.scene_car_cargo(&mut saved, script, None, None, jam, 0,
                chance, &mut scene, rng, &mut extra) {
                eprintln!("parked vehicle cargo: {reason}");
                return false;
            }
        } else if self.initial_vehicle_cargo(&mut saved, script, rng, true, &mut extra).is_err() {
            // Explicit injected fixtures do not use the ParkingStall distribution.
            return false;
        }
        let Ok(write) = saved.write() else { return false };
        extra.push(write);
        if let Err(reason) = scene.commit_vehicle(self, extra) {
            eprintln!("m8: vehicle seed commit failed: {reason}");
            return false;
        }
        self.vehicles.last_durable = saved.durable;
        self.vehicles.spawns.insert(saved.spawn.clone());
        self.vehicles.add(saved, &mut self.inventory).is_some()
    }

    fn relevant_vehicle(&self, actor: i16, id: i16) -> bool {
        let Some(at) = self.positions.get(&actor).copied() else {
            return false;
        };
        let Some(car) = self.vehicles.live.get(&id) else {
            return false;
        };
        if car.seat(actor).is_some() {
            return true;
        }
        let range = f32::from(self.relevant_ranges.get(&actor).copied().unwrap_or(12)) * 8.0;
        let [x, y, _] = car.position();
        (x - at.0).abs() < range
            && (y - at.1).abs() < range
            && self
                .vehicles
                .loaded
                .get(&actor)
                .is_some_and(|chunks| chunks.contains(&car.chunk()))
    }

    pub(super) fn tick_vehicles(&mut self) {
        let clock = self.now_ms();
        // BaseVehicle.update moves an unattended running engine 20 RPM per
        // nominal 60 Hz frame. Use elapsed time so server tick jitter cancels.
        let previous = self.vehicles.last_idle_tick.replace(clock).unwrap_or(clock);
        let rpm_step = clock.saturating_sub(previous) as f32 * 1.2;
        self.vehicles.zombie_contacts.retain(|_, hit| hit.expires >= clock);
        if !self.vehicles.trails.is_empty() {
            self.tick_vehicle_trails(self.now_ms());
        }
        let now = crate::server_nanos() / 1_000_000;
        self.advance_starters(now);
        let mut idle = Vec::new();
        let scripts = &self.vehicles.content.scripts;
        let expired: Vec<_> = self
            .vehicles
            .live
            .iter_mut()
            .filter_map(|(&id, car)| {
                if car.engine && car.driver().is_some() {
                    let position = car.position();
                    car.path.record(clock, position);
                } else {
                    car.path.samples.clear();
                    if car.engine {
                        let target = scripts[&car.saved.script].engine_idle_speed;
                        let rpm = &mut car.physics.engine_speed;
                        *rpm += (target - *rpm).clamp(-rpm_step, rpm_step);
                    }
                }
                car.crash.expire(now);
                if car.shutdown_until.is_some_and(|until| until <= now) {
                    car.shutdown_until = None;
                    idle.push(id);
                }
                if car.starter_failure_until.is_some_and(|until| until <= now) {
                    car.starter_failure_until = None;
                    idle.push(id);
                }
                if car.lease.is_some_and(|lease| lease.until <= now) {
                    car.lease = None;
                    Some(id)
                } else {
                    None
                }
            })
            .collect();
        for id in expired {
            self.vehicles.stop_server_pair(id);
            self.broadcast_vehicle_delta(id, vehicle::AUTHORIZATION, now, None);
        }
        for id in idle {
            self.broadcast_vehicle_delta(id, vehicle::ENGINE, now, None);
        }
        let actors: Vec<_> = self.positions.keys().copied().collect();
        for actor in actors {
            let known = self.vehicles.known.get(&actor).cloned().unwrap_or_default();
            let visible: HashSet<_> = self
                .vehicles
                .live
                .keys()
                .copied()
                .filter(|&id| self.relevant_vehicle(actor, id))
                .collect();
            if visible == known {
                continue;
            }
            let mut lost: Vec<_> = known.difference(&visible).copied().collect();
            lost.sort_unstable();
            for id in lost {
                self.push(
                    Target::Player(actor),
                    PacketType::VehicleRemove,
                    id.to_be_bytes().to_vec(),
                );
            }
            let mut gained: Vec<_> = visible.difference(&known).copied().collect();
            gained.sort_unstable();
            for id in gained {
                self.send_vehicle_full(actor, id, now);
            }
            self.vehicles.known.insert(actor, visible);
            self.send_towing_state(actor);
        }
        self.refresh_vehicle_passengers(now);
    }

    fn refresh_vehicle_passengers(&mut self, now: i64) {
        if now < self.vehicles.next_passenger_update_ms {
            return;
        }
        self.vehicles.next_passenger_update_ms = now + PASSENGER_REFRESH_MS;
        // Stock refreshes passengers every second. VehiclePassengers.parse uses these
        // rows to keep remote occupants alive when they have no on-foot updates.
        let occupied: Vec<_> = self
            .vehicles
            .live
            .iter()
            .filter_map(|(&id, car)| car.seats.iter().any(|&player| player >= 0).then_some(id))
            .collect();
        for id in occupied {
            self.broadcast_vehicle_delta(id, vehicle::PASSENGERS, now, None);
        }
    }
    fn send_vehicle_full(&mut self, actor: i16, id: i16, now: i64) {
        let Some(seats) = self.vehicles.live.get(&id).map(|car| car.seats.clone()) else {
            return;
        };
        for occupant in seats
            .into_iter()
            .filter(|&player| player >= 0 && player != actor)
        {
            self.ensure_remote_player(actor, occupant);
        }
        let Some(car) = self.vehicles.live.get(&id) else {
            return;
        };
        let Some(script) = self.vehicles.content.scripts.get(&car.saved.script) else {
            return;
        };
        let saved = &car.saved;
        let contents: Vec<_> = script
            .parts
            .iter()
            .enumerate()
            .map(|(index, _)| {
                self.inventory
                    .vehicle_contents(id, index)
                    .map(|data| data.encode())
            })
            .collect();
        let states: Vec<_> = script
            .parts
            .iter()
            .map(|part| saved.parts.get(&part.name).cloned().unwrap_or_default())
            .collect();
        let part_data: Vec<_> = script
            .parts
            .iter()
            .zip(&states)
            .map(|(part, state)| part_mod_data(part, state, &saved.cabin))
            .collect();
        let parts: Vec<_> = script
            .parts
            .iter()
            .enumerate()
            .map(|(index, part)| {
                let state = &states[index];
                vehicle::Part {
                    name: &part.name,
                    condition: state.condition,
                    installer_skill: state.installer_skill,
                    item: state.item.as_deref(),
                    container: contents[index].as_deref(),
                    mod_data: part_data[index].as_deref(),
                    door: part.door.then_some(door(state)),
                    window: part.window.then_some(window(state)),
                }
            })
            .collect();
        let mut physics = car.physics.clone();
        if physics.time == 0 {
            physics.time = now;
        }
        let body = vehicle::Full {
            physics: &physics,
            script: &script.name,
            room_position: car.position(),
            skin: saved.skin,
            engine_running: car.engine,
            durability: [
                script.durability[0],
                script.durability[1],
                saved.condition[0],
                saved.condition[1],
            ],
            loudness: self.engine_loudness(script, saved),
            quality: i32::from(saved.engine_quality),
            key_id: saved.key_id,
            key_spawned: saved.key_spawned,
            headlights: saved.headlights,
            horn: car.horn,
            reversing: car.backup_beep,
            lightbar: saved.lightbar,
            siren: saved.siren,
            siren_started: saved.siren_started.unwrap_or_default(),
            color: saved.color(),
            engine_power: saved.engine_power(script),
            mechanical_id: saved.durable,
            alarmed: saved.alarms,
            alarm_started: saved.alarm_started.unwrap_or_default(),
            alarm_sound: saved.alarm_sound(script),
            blood: saved.blood,
            ignition_key: saved.ignition.as_deref(),
            door_key: saved.door_key.as_deref(),
            hotwired: saved.hotwired,
            hotwired_broken: saved.hotwire_broken,
            parts: &parts,
            auth: self.vehicles.auth(id, now),
            passengers: &car.seats,
            towing: saved.towing.as_ref().map(|edge| vehicle::Tow {
                durable_id: edge.to,
                from_attachment: &edge.first,
                to_attachment: &edge.second,
                z_offset: 0.0,
            }),
            towed_by: car
                .towed_by
                .and_then(|from| self.vehicles.live.get(&from))
                .map(|from| from.saved.durable),
            previously_entered: saved.entered,
            previously_moved: saved.moved,
        }
        .encode();
        let lights = (!saved.active_headlights.is_empty())
            .then(|| self.vehicle_delta(id, vehicle::LIGHTS, now, None))
            .flatten();
        self.push(Target::Player(actor), PacketType::VehicleFullUpdate, body);
        // The full snapshot carries the switch, while the client's script
        // initializes individual lights. Apply active bulb state after it loads.
        if let Some(lights) = lights {
            self.push(Target::Player(actor), PacketType::VehicleUpdate, lights);
        }
    }

    fn send_towing_state(&mut self, actor: i16) {
        let pairs = self.vehicles.links(actor);
        // The full vehicle record supplies the attachment names. Restore the
        // runtime ID map so BaseVehicle.tryReconnectToTowedVehicle can check
        // the hitches. An Attach event would unconditionally force a joint.
        self.push(
            Target::Player(actor),
            PacketType::VehicleTowingState,
            vehicle::towing_state(pairs.into_iter()),
        );
    }

    pub(crate) fn vehicle_relay_is_current(&self, observer: i16, id: i16, payload: &[u8]) -> bool {
        let Some(stamp) = payload.get(2..10) else { return false };
        let owner = self.vehicles.auth(id, crate::server_nanos() / 1_000_000).1;
        owner >= 0 && owner != observer && self.vehicles.knows(observer, id)
            && self.vehicles.live.get(&id).is_some_and(|car| {
                car.last_physics.is_some_and(|last| last.to_be_bytes() == stamp)
            })
    }

    fn vehicle_targets(&self, id: i16) -> Vec<i16> {
        self.vehicles
            .known
            .iter()
            .filter_map(|(&actor, known)| known.contains(&id).then_some(actor))
            .collect()
    }

    fn vehicle_broadcast(&mut self, id: i16, exclude: Option<i16>, kind: PacketType, bytes: &[u8]) {
        for actor in self.vehicle_targets(id) {
            if Some(actor) != exclude {
                self.push(Target::Player(actor), kind, bytes.to_vec());
            }
        }
    }

    // BaseVehicle.updatePartStats replaces the initial Lua loudness when the
    // parts are installed. Missing mufflers leave the full script loudness.
    fn engine_loudness(&self, script: &Script, saved: &Saved) -> i32 {
        if !saved.parts.contains_key("Engine") {
            return 0;
        }
        let multiplier = saved.previous_attraction.unwrap_or(self.vehicles.rules.attraction);
        let base = (script.engine_loudness as f64 * multiplier / 2.) as f32;
        let Some((rating, condition)) = saved.parts.get("Muffler").and_then(|part| {
            let item = installed_item(part)?;
            let info = self.inventory.catalog().info(item.registry_id())?;
            let rating = info.script.engine_loudness;
            (rating > 0.).then_some((rating, part.condition as f32))
        }) else {
            return (base * 2.) as i32;
        };
        let adjusted = condition + 20. * (100. - condition) / 100.;
        let effective = ((rating * (adjusted / 100.)).max(10.) * 100.).round() / 100.;
        (base * (1. + (100. - effective) / 100.)) as i32
    }

    fn engine_fields(&self, out: &mut Vec<u8>, script: &Script, state: u8, saved: &Saved) {
        out.push(state);
        put_i32(out, i32::from(saved.engine_quality));
        put_i32(out, self.engine_loudness(script, saved));
        put_i32(out, saved.engine_power(script));
        match state {
            ENGINE_STARTING_FAILED => out.push(ENGINE_NO_POWER),
            ENGINE_SHUTTING_DOWN => out.push(ENGINE_TURNED_OFF),
            _ => {}
        }
    }

    fn vehicle_delta(
        &self,
        id: i16,
        requested: i16,
        now: i64,
        changed: Option<usize>,
    ) -> Option<Vec<u8>> {
        let car = self.vehicles.live.get(&id)?;
        let script = self.vehicles.content.scripts.get(&car.saved.script)?;
        let saved = &car.saved;
        let supported = vehicle::POSITION
            | vehicle::AUTHORIZATION
            | vehicle::PASSENGERS
            | vehicle::ENGINE
            | vehicle::PROPERTIES
            | vehicle::LIGHTS
            | vehicle::SOUNDS
            | vehicle::PART_CONDITION
            | vehicle::PART_DATA
            | vehicle::PART_ITEM
            | vehicle::PART_DOOR
            | vehicle::PART_WINDOW
            | vehicle::PART_MODELS;
        let mask = requested & supported;
        if mask == 0 {
            return None;
        }
        let mut sections = Vec::new();
        if mask & vehicle::POSITION != 0 {
            let mut physics = car.physics.clone();
            if physics.time == 0 {
                physics.time = now;
            }
            physics.interpolation(&mut sections);
        }
        if mask & vehicle::ENGINE != 0 {
            let state = if let Some(pending) = car.starter {
                pending.state
            } else if car.starter_failure_until.is_some() {
                ENGINE_STARTING_FAILED
            } else if car.shutdown_until.is_some() {
                ENGINE_SHUTTING_DOWN
            } else if car.engine {
                5
            } else {
                0
            };
            self.engine_fields(&mut sections, script, state, saved);
            if state == ENGINE_STARTING_FAILED {
                *sections.last_mut().unwrap() = car.failure_reason;
            }
        }
        if mask & vehicle::PROPERTIES != 0 {
            sections.extend_from_slice(&[saved.hotwired.into(), saved.hotwire_broken.into()]);
            put_f32(&mut sections, 0.0);
            sections.extend_from_slice(&[saved.entered.into(), saved.ignition.is_some().into()]);
            put_i32(&mut sections, car.ignition_ring.unwrap_or(-1));
            sections.push(saved.door_key.is_some().into());
            vehicle::sized_item(
                &mut sections,
                saved.ignition.as_deref().or(saved.door_key.as_deref()),
            );
            let [rust, h, s, v] = saved.color();
            put_f32(&mut sections, rust);
            for intensity in saved.blood {
                put_f32(&mut sections, f32::from(intensity) / 100.0);
            }
            for number in [h, s, v] {
                put_f32(&mut sections, number);
            }
            put_i32(&mut sections, saved.skin);
            sections.push(saved.alarms.into());
        }
        if mask & vehicle::LIGHTS != 0 {
            let bulbs: Vec<_> = script
                .parts
                .iter()
                .filter(|part| part.light)
                .map(|part| saved.active_headlights.contains(&part.name))
                .collect();
            vehicle::lights(&mut sections, saved.headlights, false, &bulbs);
        }
        if mask & vehicle::SOUNDS != 0 {
            // VehicleSounds puts the optional start time before the lightbar modes.
            sections.push(
                u8::from(saved.alarm_started.is_some()) * 3
                    | (u8::from(car.horn) << 2)
                    | (u8::from(car.backup_beep) << 3),
            );
            if let Some(started) = saved.alarm_started {
                sections.extend_from_slice(&started.to_be_bytes());
            }
            sections.extend_from_slice(&[saved.lightbar, saved.siren]);
        }
        part_sections(&mut sections, mask, script, saved, changed);
        if mask & vehicle::AUTHORIZATION != 0 {
            vehicle::authorization(&mut sections, self.vehicles.auth(id, now));
        }
        if mask & vehicle::PASSENGERS != 0 {
            vehicle::passengers(&mut sections, &car.seats);
        }
        Some(vehicle::delta(id, car.physics.position, mask, &sections))
    }

    fn broadcast_vehicle_delta(&mut self, id: i16, mask: i16, now: i64, changed: Option<usize>) {
        if let Some(index) =
            changed.filter(|_| mask & (vehicle::PART_ITEM | vehicle::PART_CONDITION) != 0)
        {
            let car = &self.vehicles.live[&id];
            let spec = &self.vehicles.content.scripts[&car.saved.script].parts[index];
            if let Some(capacity) = car
                .saved
                .parts
                .get(&spec.name)
                .and_then(|part| part.storage_capacity(spec))
            {
                self.inventory.set_vehicle_container_capacity(id, index, capacity);
            }
        }
        if let Some(body) = self.vehicle_delta(id, mask, now, changed) {
            self.vehicle_broadcast(id, None, PacketType::VehicleUpdate, &body);
        }
        if mask & vehicle::AUTHORIZATION == 0 {
            return;
        }
        let Some(towed) = self
            .vehicles
            .live
            .get(&id)
            .and_then(|car| car.saved.towing.as_ref())
            .and_then(|edge| self.vehicles.ids.get(&edge.to))
            .copied()
        else {
            return;
        };
        if let Some(body) = self.vehicle_delta(towed, vehicle::AUTHORIZATION, now, None) {
            self.vehicle_broadcast(towed, None, PacketType::VehicleUpdate, &body);
        }
    }

    pub fn on_vehicle_packet(&mut self, actor: i16, kind: PacketType, bytes: &[u8], now: i64) {
        if !self.positions.contains_key(&actor) || self.dead.contains(&actor) {
            return;
        }
        match kind {
            PacketType::VehicleRequest => {
                let Ok(requests) = vehicle::request(bytes) else {
                    return;
                };
                for (id, mask) in requests {
                    if !self.vehicles.live.contains_key(&id) {
                        continue;
                    }
                    if !self.relevant_vehicle(actor, id) {
                        self.push(
                            Target::Player(actor),
                            PacketType::VehicleRemove,
                            id.to_be_bytes().to_vec(),
                        );
                        continue;
                    }
                    // VehicleRequestPacket.processServer only sends a remove
                    // for an out-of-range car on this exact probe.
                    if mask == vehicle::PASSENGERS {
                        continue;
                    }
                    if mask & vehicle::FULL != 0 || !self.vehicles.knows(actor, id) {
                        self.send_vehicle_full(actor, id, now);
                        self.vehicles.known.entry(actor).or_default().insert(id);
                        self.send_towing_state(actor);
                    } else if let Some(body) = self.vehicle_delta(id, mask, now, None) {
                        self.push(Target::Player(actor), PacketType::VehicleUpdate, body);
                    }
                }
            }
            PacketType::VehicleEnter | PacketType::VehicleExit | PacketType::VehicleSwitchSeat => {
                self.vehicle_seat(actor, kind, bytes, now);
            }
            PacketType::VehicleCollide => self.vehicle_collide(actor, bytes, now),
            PacketType::VehiclePhysicsReliable | PacketType::VehiclePhysicsUnreliable => {
                self.vehicle_physics(actor, kind, bytes, now);
            }
            PacketType::VehiclePassengerPosition | PacketType::VehiclePassengerRequest => {
                self.vehicle_passenger(actor, kind, bytes);
            }
            _ => {}
        }
    }

    fn vehicle_collide(&mut self, actor: i16, bytes: &[u8], now: i64) {
        let mut r = Reader::new(bytes);
        let (Ok(id), Ok(online), Ok(collide), Ok(())) = (r.i16(), r.i16(), r.bool(), r.finish())
        else {
            return;
        };
        // Stock sends the impacted vehicle's driver on release. An empty
        // vehicle uses -1; the authenticated lease owner still has to match.
        if (online != actor && (collide || online != -1)) || !self.vehicles.knows(actor, id) {
            return;
        }
        let Some(contact) = self.vehicles.live.get(&id) else {
            return;
        };
        let position = contact.position();
        let root = contact.towed_by.unwrap_or(id);
        // Stock measures this range from the caller's owned vehicle. The
        // contact can arrive before that vehicle's next physics snapshot.
        let driver_in_range = collide && self.driver_vehicle(actor).is_some_and(|source| {
            source != root && self.vehicles.auth(source, now) == (3, actor)
                && self.vehicles.live.get(&source).is_some_and(|source| {
                    let [x, y, z] = source.position();
                    near(Some((x, y, z)), position, DRIVER_COLLIDE_RANGE)
                })
        });
        let Some(car) = self.vehicles.live.get_mut(&root) else {
            return;
        };
        if car.driver_control {
            return;
        }
        if collide && (driver_in_range || near(self.positions.get(&actor).copied(), position, 5.0)) {
            if car
                .lease
                .is_some_and(|lease| lease.owner != actor && lease.until > now)
            {
                return;
            }
            car.lease = Some(Lease {
                owner: actor,
                until: now + COLLIDE_LEASE_MS,
            });
        } else if car
            .lease
            .is_some_and(|lease| lease.owner == actor && !collide)
        {
            car.lease = None;
            self.vehicles.stop_server_pair(root);
        } else {
            return;
        }
        self.broadcast_vehicle_delta(root, vehicle::AUTHORIZATION, now, None);
    }

    fn vehicle_physics(&mut self, actor: i16, kind: PacketType, bytes: &[u8], now: i64) {
        let frame = match Physics::decode(bytes) {
            // TransmissionNumber is encoded by ordinal, reverse through Speed8.
            Ok(frame) if frame.transmission <= 9 => frame,
            _ => {
                if crate::packet_checks::physics_parse_error(bytes, |id| {
                    self.vehicles.live.contains_key(&id)
                }) {
                    self.packet_failure(actor, "PacketException", &format!("{kind:?}: exception occurred"));
                }
                return;
            }
        };
        let id = frame.id;
        if self.vehicles.auth(id, now).1 != actor
            || !self.vehicles.knows(actor, id)
            || now.abs_diff(frame.time) >= 1_000
        {
            return;
        }
        let Some(car) = self.vehicles.live.get(&id) else {
            return;
        };
        let Some(script) = self.vehicles.content.scripts.get(&car.saved.script) else {
            return;
        };
        let [x, y, z] = frame.position;
        let quat_len: f32 = frame.quaternion.iter().map(|value| value * value).sum();
        let dt = car.last_physics.map_or(0.25, |last| {
            ((frame.time - last) as f32 / 1_000.0).clamp(0.0, 1.0)
        });
        let last = car.position();
        let max_speed = script.speed + 45.0;
        if car.last_physics.is_some_and(|last| frame.time <= last)
            || frame.wheels.len() != script.wheels
            || !(0.75..=1.25).contains(&quat_len)
            || frame.speed_kmh.abs() > max_speed
            || frame.engine_speed.abs() > 15_000.0
            || frame.throttle.abs() > 1.1
            || frame.force.abs() > 150_000.0
            || frame.velocity.iter().any(|value| value.abs() > 250.0)
            || frame
                .wheels
                .iter()
                .flatten()
                .any(|value| value.abs() > 100_000.0)
            || !(-1.0..=16.0).contains(&z)
            || x.abs() > 100_000.0
            || y.abs() > 100_000.0
            || (x - last[0]).hypot(y - last[1]) > 2.5 + max_speed / 3.6 * dt
            || (z - car.physics.position[2]).abs() > 6.0
        {
            return;
        }
        let clock = self.now_ms();
        let seats = car.seats.len();
        for seat in 0..seats {
            let occupant = self.vehicles.live[&id].seats[seat];
            if occupant >= 0 && self.speed_limit_exceeded(actor, occupant, clock, [x, y], true, None) {
                return;
            }
        }
        let car = &self.vehicles.live[&id];
        let room_z = if z < 1.5 { 0.0 } else { last[2] };
        let mut saved = car.saved.clone();
        saved.position = [x, y, room_z];
        saved.physics_height = Some(z);
        saved.wheel_suspension = frame.wheels.iter().map(|wheel| wheel[3]).collect();
        saved.quaternion = frame.quaternion;
        let distance = (x - last[0]).hypot(y - last[1]);
        let contact_root = car.towed_by.unwrap_or(id);
        let contact_moved = self.vehicles.live.get(&contact_root).is_some_and(|root| {
            if !root.lease.is_some_and(|lease| lease.owner == actor) {
                return false;
            }
            if root.saved.towing.is_some() {
                // Bullet samples both ends of a constraint every frame. Small
                // opposing corrections can cancel in the summed wire hash
                // while the client is still aligning the hitch. Keep the pair
                // together until native release or a full idle interval.
                car.physics.position != frame.position || car.physics.quaternion != frame.quaternion
            } else {
                collision_motion_hash(&car.physics) != collision_motion_hash(&frame)
            }
        });
        saved.moved |= distance > 0.01;
        let Ok(write) = saved.write() else { return };
        if self.inventory.store_mut().commit(&[write]).is_err() {
            return;
        }
        let contact_at = self.now_ms();
        let driver = self.vehicles.contact_driver(id);
        self.received_movement(actor, self.now_ms());
        let car = self.vehicles.live.get_mut(&id).expect("validated vehicle");
        car.saved = saved;
        car.last_physics = Some(frame.time);
        if driver == Some(actor) && distance >= 0.02 && frame.speed_kmh.abs() >= 3.0 {
            car.last_impact_motion = Some((actor, contact_at, frame.speed_kmh.abs()));
        }
        if car.driver() == Some(actor) {
            car.crash
                .note_motion(actor, &car.physics, &frame, distance, now);
        }
        car.physics = frame;
        self.inventory.move_vehicle(id, car.tile());
        for player in car.seats.iter().copied().filter(|player| *player >= 0) {
            self.positions.insert(player, (x, y, room_z));
        }
        if contact_moved {
            if let Some(lease) = self.vehicles.live.get_mut(&contact_root).and_then(|root| root.lease.as_mut()) {
                lease.until = now + COLLIDE_LEASE_MS;
            }
        }
        self.vehicle_broadcast(id, Some(actor), kind, bytes);
        self.try_vehicle_crash(actor, id, now);
    }
    fn vehicle_seat(&mut self, actor: i16, kind: PacketType, bytes: &[u8], now: i64) {
        let mut r = Reader::new(bytes);
        let (Ok(id), Ok(slot), Ok(from)) = (r.i16(), r.i16(), r.i32()) else {
            return;
        };
        let to = if kind == PacketType::VehicleSwitchSeat {
            let Ok(to) = r.i32() else { return };
            Some(to)
        } else {
            None
        };
        if r.finish().is_err()
            || self.slots.get(&actor).copied() != Some(slot)
            || !self.vehicles.knows(actor, id)
        {
            return;
        }
        let Some(car) = self.vehicles.live.get(&id) else {
            return;
        };
        let Some(seat) = usize::try_from(from)
            .ok()
            .filter(|seat| *seat < car.seats.len())
        else {
            return;
        };
        let current = car.seat(actor);
        if kind == PacketType::VehicleEnter && current.is_none() && car.seats[seat] < 0 {
            if let (Some(script), Some(&position)) = (
                self.vehicles.content.scripts.get(&car.saved.script), self.positions.get(&actor),
            ) {
                let distance = car.entry_distance(script, seat, position);
                if distance > 7.0 && self.player_validation_enabled() {
                    self.reject_vehicle_enter(actor, id, from, now);
                    self.invalid_player_action(actor, "VehicleEnter",
                        &format!("VehicleEnterPacket: distance={distance:.6} > max=7.000000"));
                    return;
                }
            }
        }
        let mut exit = None;
        let mut destination = None;
        if !car.still() {
            if kind == PacketType::VehicleEnter && current.is_none() {
                self.reject_vehicle_enter(actor, id, from, now);
            }
            return;
        }
        if kind == PacketType::VehicleEnter {
            if current == Some(seat) {
                return;
            }
            if car.seats[seat] >= 0
                || self
                    .vehicles
                    .live
                    .values()
                    .any(|other| other.seat(actor).is_some())
                || !near(self.positions.get(&actor).copied(), car.position(), 4.5)
                || (seat == 0 && car.towed_by.is_some())
            {
                self.reject_vehicle_enter(actor, id, from, now);
                return;
            }
            let Some(script) = self.vehicles.content.scripts.get(&car.saved.script) else {
                return;
            };
            let door = format!("Door{}", script.passengers[seat]);
            if car
                .saved
                .parts
                .get(&door)
                .is_some_and(|p| p.door_locked && !p.lock_broken && !p.door_open)
            {
                self.reject_vehicle_enter(actor, id, from, now);
                return;
            }
            destination = Some(seat);
        } else if current != Some(seat) {
            return;
        } else if let Some(to) = to {
            let Some(dest) = usize::try_from(to)
                .ok()
                .filter(|&index| car.seats.get(index) == Some(&-1))
            else {
                return;
            };
            if dest == 0 && car.towed_by.is_some() {
                return;
            }
            destination = Some(dest);
        } else {
            let Some(safe) = self.vehicle_exit_position(car.position(), car.physics.quaternion)
            else {
                return;
            };
            exit = Some(safe);
        }
        if !self.settle_player_fire(actor)
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
        {
            if kind == PacketType::VehicleEnter && current.is_none() {
                self.reject_vehicle_enter(actor, id, from, now);
            }
            return;
        }
        let car = self.vehicles.live.get_mut(&id).expect("validated vehicle");
        if let Some(current) = current {
            car.seats[current] = -1;
        }
        if let Some(destination) = destination {
            car.seats[destination] = actor;
            self.positions.insert(
                actor,
                (
                    car.saved.position[0],
                    car.saved.position[1],
                    car.saved.position[2],
                ),
            );
        }
        if seat == 0 || destination == Some(0) {
            car.lease = None;
            car.crash = crash::CrashPair::default();
            car.last_impact_motion = None;
            car.pedestrian_contacts = [None; 2];
            car.driver_control = destination == Some(0) && car.engine;
        }
        if let Some(safe) = exit {
            self.positions.insert(actor, safe);
            self.save_profile(actor);
        }
        let body = vehicle::seat_change(id, actor, from, to);
        for viewer in self.vehicle_targets(id) {
            if viewer != actor && !self.ensure_remote_player(viewer, actor) {
                continue;
            }
            self.push(Target::Player(viewer), kind, body.clone());
        }
        self.broadcast_vehicle_delta(id, vehicle::AUTHORIZATION | vehicle::PASSENGERS, now, None);
    }

    fn reject_vehicle_enter(&mut self, actor: i16, id: i16, seat: i32, now: i64) {
        let target = Target::Player(actor);
        // Stock enters locally first. Its server cancels a denied entry with VehicleExit.
        self.push(
            target,
            PacketType::VehicleExit,
            vehicle::seat_change(id, actor, seat, None),
        );
        if let Some(body) =
            self.vehicle_delta(id, vehicle::AUTHORIZATION | vehicle::PASSENGERS, now, None)
        {
            self.push(target, PacketType::VehicleUpdate, body);
        }
    }

    pub(super) fn resend_vehicle_passenger(&mut self, viewer: i16, occupant: i16) {
        let id = self.vehicles.live.iter().find_map(|(&id, car)| {
            (car.seat(occupant).is_some() && self.vehicles.knows(viewer, id)).then_some(id)
        });
        let now = crate::server_nanos() / 1_000_000;
        if let Some(body) = id.and_then(|id| self.vehicle_delta(id, vehicle::PASSENGERS, now, None))
        {
            self.push(Target::Player(viewer), PacketType::VehicleUpdate, body);
        }
    }

    fn vehicle_exit_position(&self, at: [f32; 3], quat: [f32; 4]) -> Option<(f32, f32, f32)> {
        let yaw = 2.0 * quat[1].atan2(quat[3]);
        let (sin, cos) = yaw.sin_cos();
        for (dx, dy) in [
            (cos * 1.65, sin * 1.65),
            (-cos * 1.65, -sin * 1.65),
            (-sin * 2.8, cos * 2.8),
        ] {
            let x = at[0] + dx;
            let y = at[1] + dy;
            let tx = x.floor() as i32;
            let ty = y.floor() as i32;
            if self.map.as_ref().is_none_or(|map| {
                map.chunk(tx.div_euclid(8), ty.div_euclid(8))
                    .is_some_and(|chunk| {
                        chunk.squares.iter().any(|square| {
                            i32::from(square.x) == tx.rem_euclid(8)
                                && i32::from(square.y) == ty.rem_euclid(8)
                                && i32::from(square.z) == at[2] as i32
                        })
                    })
            }) {
                return Some((x, y, at[2]));
            }
        }
        None
    }

    fn vehicle_passenger(&mut self, actor: i16, kind: PacketType, bytes: &[u8]) {
        let mut r = Reader::new(bytes);
        if kind == PacketType::VehiclePassengerPosition {
            let (Ok(id), Ok(seat), Ok(name), Ok(())) = (r.i16(), r.i32(), r.utf(), r.finish())
            else {
                return;
            };
            if self.vehicles.live.get(&id).and_then(|car| car.seat(actor))
                == usize::try_from(seat).ok()
                && seat >= 0
                && matches!(
                    name.as_str(),
                    "inside" | "outside" | "outside2" | "inside2" | "switch"
                )
            {
                self.vehicle_broadcast(id, Some(actor), kind, bytes);
            }
        } else {
            let (Ok(slot), Ok(wx), Ok(wy), Ok(loaded), Ok(())) =
                (r.i32(), r.i32(), r.i32(), r.i64(), r.finish())
            else {
                return;
            };
            if self.slots.get(&actor).copied().map(i32::from) != Some(slot) {
                return;
            }
            let Some((&id, car)) = self
                .vehicles
                .live
                .iter()
                .find(|(_, car)| car.seat(actor).is_some())
            else {
                return;
            };
            let Some(driver) = car.driver().filter(|&driver| driver != actor) else {
                return;
            };
            let Some(seat) = car.seat(actor) else { return };
            let (cx, cy) = car.chunk();
            if cx.abs_diff(wx) > 32 || cy.abs_diff(wy) > 32 {
                return;
            }
            let mut out = id.to_be_bytes().to_vec();
            put_i32(&mut out, seat as i32);
            put_i32(&mut out, wx);
            put_i32(&mut out, wy);
            put_i64(&mut out, loaded);
            self.push(
                Target::Player(driver),
                PacketType::VehiclePassengerResponse,
                out,
            );
        }
    }

    pub(super) fn leave_vehicles(&mut self, actor: i16) {
        self.clear_body_turn(actor);
        let pumps: Vec<_> = self
            .timed
            .extract_if(.., |action| {
                action.online_id == actor
                    && matches!(
                        &action.effect,
                        Effect::Vehicle(Job {
                            operation: Operation::Pump(_) | Operation::Tire(_),
                            ..
                        })
                    )
            })
            .collect();
        for action in pumps {
            if let Effect::Vehicle(job) = action.effect {
                self.stop_vehicle_action(actor, job, action.due_ms);
            }
        }
        let now = crate::server_nanos() / 1_000_000;
        self.vehicles.loaded.remove(&actor);
        self.vehicles.known.remove(&actor);
        self.vehicles
            .sound_known
            .retain(|(player, _), _| *player != actor);
        let mut changed = Vec::new();
        for (&id, car) in &mut self.vehicles.live {
            let seat = car.seat(actor);
            let lease = car.lease.is_some_and(|lease| lease.owner == actor);
            if let Some(seat) = seat {
                car.seats[seat] = -1;
            }
            let lost_control = lease || seat == Some(0);
            if lost_control {
                car.lease = None;
                car.crash = crash::CrashPair::default();
                car.last_impact_motion = None;
                car.pedestrian_contacts = [None; 2];
                car.driver_control = false;
            }
            if lease || seat.is_some() {
                changed.push((id, seat, lost_control, car.position(), car.physics.quaternion));
            }
        }
        for (id, seat, lost_control, position, quat) in changed {
            if lost_control {
                self.vehicles.stop_server_pair(id);
            }
            if let Some(seat) = seat {
                if let Some(safe) = self.vehicle_exit_position(position, quat) {
                    self.positions.insert(actor, safe);
                }
                self.vehicle_broadcast(
                    id,
                    None,
                    PacketType::VehicleExit,
                    &vehicle::seat_change(id, actor, seat as i32, None),
                );
            }
            self.broadcast_vehicle_delta(
                id,
                vehicle::AUTHORIZATION | vehicle::PASSENGERS,
                now,
                None,
            );
        }
    }

    pub(super) fn on_vehicle_command(&mut self, actor: i16, command: &Command, now: i64) {
        let id = |name| i16::try_from(command.integer(name)?).ok();
        if editor::handles(&command.verb) {
            if let Some(id) = id("vehicle") {
                self.edit_vehicle(actor, id, command, now);
            }
        } else if command.verb == "attachTrailer" {
            let (Some(from), Some(to), Some(first), Some(second)) = (
                id("vehicleA"),
                id("vehicleB"),
                command.text("attachmentA"),
                command.text("attachmentB"),
            ) else {
                return;
            };
            self.vehicle_tow(actor, from, Some((to, first, second)), false, now);
        } else if matches!(
            command.verb.as_str(),
            "detachTrailer" | "detachTrailerSpontaneous"
        ) {
            let Some(id) = id("vehicle") else { return };
            let from = self
                .vehicles
                .live
                .get(&id)
                .and_then(|car| car.towed_by)
                .unwrap_or(id);
            self.vehicle_tow(
                actor, from, None, command.verb == "detachTrailerSpontaneous", now,
            );
        } else if command.verb == "crash" {
            if let Some(id) = id("vehicle") {
                self.vehicle_crash(actor, id, command, now);
            }
        } else if command.verb == "damageFromHitChr" {
            if let (Some(id), Some(front), Some(rear)) = (
                id("vehicle"),
                command.integer("dmgFront"),
                command.integer("dmgBack"),
            ) {
                self.vehicle_pedestrian_damage(actor, id, [front, rear], now);
            }
        } else if matches!(command.verb.as_str(), "putKeyOnDoor" | "removeKeyFromDoor") {
            if let Some(id) = id("vehicle") {
                self.vehicle_door_key(actor, id, command, now);
            }
        } else if matches!(command.verb.as_str(), "setLightbarLightsMode" | "setLightbarSirenMode") {
            self.vehicle_lightbar_command(actor, command, now);
        } else if command.verb == "toggleHeater" {
            self.vehicle_heater_command(actor, command, now);
        } else if command.verb == "setHeadlightsOn" {
            let Some(Value::Bool(on)) = Value::get(&command.args, "on") else { return };
            let Some((&id, car)) = self.vehicles.live.iter()
                .find(|(_, car)| car.seat(actor).is_some())
            else { return };
            if car.saved.headlights == *on || !self.vehicle_access(actor, id, false) {
                return;
            }
            let mut saved = car.saved.clone();
            saved.headlights = *on;
            let Ok(write) = saved.write() else { return };
            if self.inventory.store_mut().commit(&[write]).is_ok() {
                self.vehicles.live.get_mut(&id).expect("occupied vehicle").saved = saved;
                self.broadcast_vehicle_delta(id, vehicle::LIGHTS, now, None);
            }
        } else {
            self.vehicle_driver_command(actor, command, now);
        }
    }

    // A seated owner sends player.onVehicleSleep instead of on-foot motion.
    // The outer command slot is local, but args.id is the online player ID.
    pub(super) fn on_vehicle_sleep(&mut self, actor: i16, command: &Command) {
        if command.integer("id") != Some(i32::from(actor))
            || self.pending_player_deaths.contains_key(&actor)
            || self.seated_position(actor).is_none()
        {
            return;
        }
        match Value::get(&command.args, "isAsleep") {
            Some(Value::Bool(true)) if self.health_rules.sleep_allowed => {
                if let Some(body) = self.bodies.get_mut(&actor) {
                    body.condition.asleep = true;
                }
            }
            Some(Value::Bool(false)) => self.wake_player(actor, Target::OthersOfPlayer(actor)),
            _ => {}
        }
    }

    pub(super) fn near_recent_vehicle_path(&self, id: i16, at: [f32; 2]) -> bool {
        self.vehicles.live.get(&id).is_some_and(|car| {
            car.driver().is_some() && car.engine && car.path.near(at)
        })
    }

    pub(super) fn seated_position(&self, actor: i16) -> Option<[f32; 3]> {
        self.vehicles
            .live
            .values()
            .find(|vehicle| vehicle.seat(actor).is_some())
            .map(Live::position)
    }

    // ISInventoryPaneContextMenu.dropItem uses the occupied seat's primary
    // door even if it is closed. Derive the square again at completion.
    pub(super) fn passenger_drop_square(&self, actor: i16, id: i16, door: &str) -> Option<(i32, i32, i8)> {
        let car = self.vehicles.live.get(&id)?;
        let script = self.vehicles.content.scripts.get(&car.saved.script)?;
        let seat = script.passengers.get(car.seat(actor)?)?;
        if script.passenger_access.get(seat)?.door.as_deref()? != door {
            return None;
        }
        let spec = script.parts.iter().find(|p| p.name == door && p.door)?;
        let [x, y, z] = match spec.area.as_ref().and_then(|area| script.areas.get(area)) {
            Some(area) => car.area_center(*area)?,
            None => car.position(),
        };
        Some((x.floor() as i32, y.floor() as i32, z.floor() as i8))
    }

    pub(super) fn vehicle_lighter_available(&self, actor: i16) -> bool {
        self.vehicles.live.values().any(|car| {
            car.seat(actor).is_some_and(|seat| seat <= 1)
                && self.vehicles.content.scripts.get(&car.saved.script)
                    .is_some_and(|script| !script.lacks_lighter)
                && car.saved.parts.get("Battery").and_then(installed_item).is_some_and(|battery| {
                    // Stock reads the installed drainable's charge for its lighter.
                    self.inventory.catalog().info(battery.registry_id())
                        .is_some_and(|info| info.script.kind == "drainable")
                        && battery.base_fields().is_some_and(|fields| fields.uses.unwrap_or(1) > 0)
                })
        })
    }

    pub(super) fn firearm_seat_motion(&self, actor: i16) -> Option<(f32, bool, bool)> {
        self.vehicles.live.values().find_map(|car| {
            car.seat(actor)?;
            let speed = car.physics.speed_kmh.abs();
            let driver = car.driver() == Some(actor);
            let driving = driver && (speed >= 0.8 || car.physics.throttle != 0.0);
            Some((speed, driver, driving))
        })
    }

    pub(super) fn firearm_window_angle(&self, actor: i16, target: [f32; 2]) -> Option<(f32, bool)> {
        let (car, seat) = self.vehicles.live.values().find_map(|car| Some((car, car.seat(actor)?)))?;
        let script = self.vehicles.content.scripts.get(&car.saved.script)?;
        let [sx, sy, sz] = script.passenger_access.get(script.passengers.get(seat)?)?.inside_offset?;
        let [mx, my, mz] = script.model_offset;
        let [side, height, length] = [sx + mx, sy + my, sz + mz];
        let [xx, fx, zx, fy, xy, zy] = car.horizontal_axes()?;
        let [origin_x, origin_y, _] = car.position();
        let offset_x = xx * side + fx * length + xy * height;
        let offset_y = zx * side + fy * length + zy * height;
        let [dx, dy] = [target[0] - origin_x - offset_x, target[1] - origin_y - offset_y];
        let scale = dx.hypot(dy) * fx.hypot(fy);
        if scale <= f32::EPSILON {
            return None;
        }
        let cross = fx * dy - fy * dx;
        let left = fx * offset_y - fy * offset_x < 0.0;
        let facing = if left { cross } else { -cross } / scale;
        let backwards = (dx * fx + dy * fy) < 0.0;
        Some((facing, backwards))
    }

    pub(super) fn firearm_seat_weight(&mut self, actor: i16) -> f32 {
        let seat_container = self.vehicles.live.iter().find_map(|(&id, car)| {
            let script = self.vehicles.content.scripts.get(&car.saved.script)?;
            let seat = script.passengers.get(car.seat(actor)?)?;
            let index = script.parts.iter().position(|part| part.container_seat.as_ref() == Some(seat))?;
            Some((id, index))
        });
        seat_container.map_or(0.0, |(id, index)| self.inventory.vehicle_contents_weight(id, index))
    }

    pub(super) fn seat_exposure(&self, actor: i16) -> Option<SeatExposure> {
        let (car, seat) = self
            .vehicles
            .live
            .values()
            .find_map(|car| Some((car, car.seat(actor)?)))?;
        let script = self.vehicles.content.scripts.get(&car.saved.script)?;
        let has_roof = script.passengers.get(seat).is_some_and(|name| {
            script
                .passenger_access
                .get(name)
                .is_none_or(|seat| seat.has_roof)
        });
        let windshield = car
            .saved
            .parts
            .get("Windshield")
            .zip(
                script.parts.iter().find(|part| part.name == "Windshield" && part.window),
            );
        let broken_windshield_speed = windshield
            .filter(|(part, _)| part.condition == 0)
            .map(|_| car.physics.speed_kmh);
        let windshield_hittable = windshield.is_some_and(|(part, spec)| {
            part.condition > 0 && !part.window_open && (spec.items.is_empty() || part.item.is_some())
        });
        Some(SeatExposure {
            position: car.position(),
            has_roof,
            windshield_hittable,
            broken_windshield_speed,
            temperature_delta: car.saved.cabin.temperature_delta(),
        })
    }

    fn vehicle_tow(
        &mut self,
        actor: i16,
        from: i16,
        attachment: Option<(i16, &str, &str)>,
        spontaneous: bool,
        now: i64,
    ) {
        let Some(car) = self.vehicles.live.get(&from) else {
            return;
        };
        let at = self.positions.get(&actor).copied();
        let [x, y, _] = car.tile();
        if !self.vehicles.knows(actor, from) || car.towed_by.is_some() {
            return;
        }
        // Bullet can report a broken constraint before the crash command
        // in the same frame. Only the pair's simulator can report it.
        if spontaneous {
            if attachment.is_some() || self.vehicles.auth(from, now).1 != actor {
                return;
            }
        } else if !self.house_interaction_allowed(actor, x, y)
            || !car.still()
            || !near(at, car.position(), 6.0)
            || car.driver().is_some_and(|driver| driver != actor)
        {
            return;
        }
        let mut saved = car.saved.clone();
        let mut lease = None;
        let to = match attachment {
            Some((to, first, second)) => {
                let Some(target) = self.vehicles.live.get(&to) else {
                    return;
                };
                let [tx, ty, _] = target.tile();
                let [fx, fy, fz] = car.position();
                if from == to
                    || !self.towing_enabled_for(&saved.script)
                    || !self.towing_enabled_for(&target.saved.script)
                    || saved.towing.is_some()
                    || target.saved.towing.is_some()
                    || target.towed_by.is_some()
                    || target.driver().is_some()
                    || [car, target].iter().any(|vehicle| {
                        vehicle
                            .lease
                            .is_some_and(|lease| lease.owner != actor && lease.until > now)
                    })
                    || !self.vehicles.knows(actor, to)
                    || !self.house_interaction_allowed(actor, tx, ty)
                    || !target.still()
                    || !near(Some((fx, fy, fz)), target.position(), 8.0)
                    || !self.vehicles.content.scripts[&saved.script]
                        .attachments
                        .iter()
                        .any(|name| name == first)
                    || !self.vehicles.content.scripts[&target.saved.script]
                        .attachments
                        .iter()
                        .any(|name| name == second)
                {
                    return;
                }
                if car.driver().is_none() {
                    // Stock grants the player coupling two parked vehicles collision
                    // authority so Bullet can bring the two hitches together.
                    lease = Some(Lease {
                        owner: actor,
                        until: now + COLLIDE_LEASE_MS,
                    });
                }
                saved.towing = Some(Edge {
                    to: target.saved.durable,
                    first: first.to_owned(),
                    second: second.to_owned(),
                });
                to
            }
            None => {
                let Some(edge) = saved.towing.take() else {
                    return;
                };
                let Some(&to) = self.vehicles.ids.get(&edge.to) else {
                    return;
                };
                if spontaneous {
                    if !self.vehicles.knows(actor, to)
                        || self.vehicles.live.get(&to).and_then(|v| v.towed_by) != Some(from)
                    {
                        return;
                    }
                    if car.driver().is_none() {
                        lease = Some(Lease { owner: actor, until: now + COLLIDE_LEASE_MS });
                    }
                }
                to
            }
        };
        let Ok(write) = saved.write() else { return };
        if self.inventory.store_mut().commit(&[write]).is_err() {
            return;
        }
        let car = self
            .vehicles
            .live
            .get_mut(&from)
            .expect("validated towing vehicle");
        car.saved = saved;
        car.lease = lease;
        let target = self
            .vehicles
            .live
            .get_mut(&to)
            .expect("validated towed vehicle");
        target.towed_by = attachment.map(|_| from);
        // BaseVehicle.breakConstraint lets the reporting player finish
        // simulating the now independent trailer while it rolls to a stop.
        target.lease = spontaneous.then_some(Lease {
            owner: actor,
            until: now + COLLIDE_LEASE_MS,
        });
        for actor in self.vehicle_targets(from) {
            if !self.vehicles.knows(actor, to) {
                continue;
            }
            match attachment {
                Some((_, first, second)) => self.push(
                    Target::Player(actor),
                    PacketType::VehicleTowingAttach,
                    vehicle::towing_attach(from, to, first, second),
                ),
                None => {
                    let mut body = from.to_be_bytes().to_vec();
                    put_i16(&mut body, to);
                    self.push(Target::Player(actor), PacketType::VehicleTowingDetach, body);
                }
            }
        }
        self.broadcast_vehicle_delta(from, vehicle::AUTHORIZATION, now, None);
        if attachment.is_none() {
            self.broadcast_vehicle_delta(to, vehicle::AUTHORIZATION, now, None);
        }
    }
}

fn vehicle_has_battery_charge(saved: &Saved) -> bool {
    saved.parts.get("Battery").is_some_and(|part| {
        installed_item(part)
            .and_then(|item| item.base_fields())
            .is_some_and(|fields| fields.uses.unwrap_or(1) > 0)
    })
}

fn fuel_data(amount: f32) -> Vec<u8> {
    let mut out = Vec::new();
    nec_proto::table::write_save_numbers(&[("contentAmount", f64::from(amount))], &mut out);
    out
}

fn part_mod_data(spec: &Part, part: &PartState, cabin: &thermal::Cabin) -> Option<Vec<u8>> {
    if spec.air {
        return Some(fuel_data(part.pressure().map_or(0.0, |p| p.psi)));
    }
    part.fuel.map(fuel_data).or_else(|| cabin.mod_data(&spec.name))
}

fn door(part: &PartState) -> vehicle::Door {
    vehicle::Door {
        open: part.door_open,
        locked: part.door_locked,
        broken_lock: part.lock_broken,
    }
}

fn window(part: &PartState) -> vehicle::Window {
    vehicle::Window {
        condition: part.condition.clamp(0, 100) as u8,
        open: part.window_open,
    }
}

fn collision_motion_hash(physics: &Physics) -> i64 {
    // Stock refreshes its collision inactivity clock on a quantized
    // translation or rotation change. The wire position uses world coordinates.
    (physics.position.iter().chain(&physics.quaternion)
        .map(|&component| f64::from(component) * 100.0)
        .sum::<f64>()) as i64
}

fn part_sections(
    out: &mut Vec<u8>,
    mask: i16,
    script: &Script,
    saved: &Saved,
    changed: Option<usize>,
) {
    for flag in [
        vehicle::PART_CONDITION,
        vehicle::PART_DATA,
        vehicle::PART_ITEM,
        vehicle::PART_DOOR,
        vehicle::PART_WINDOW,
    ] {
        if mask & flag == 0 {
            continue;
        }
        let mut rows = Vec::new();
        let mut count = 0;
        for (index, spec) in script
            .parts
            .iter()
            .enumerate()
            .filter(|(index, _)| changed.is_none_or(|part| part == *index))
        {
            let Some(part) = saved.parts.get(&spec.name) else {
                continue;
            };
            let mut row = vec![index as u8];
            match flag {
                vehicle::PART_CONDITION => put_i32(&mut row, part.condition),
                vehicle::PART_DATA => {
                    let Some(data) = part_mod_data(spec, part, &saved.cabin) else {
                        continue;
                    };
                    put_i16(&mut row, data.len() as i16);
                    row.extend(data);
                }
                vehicle::PART_ITEM => vehicle::sized_item(&mut row, part.item.as_deref()),
                vehicle::PART_DOOR if spec.door => {
                    put_i16(&mut row, 3);
                    vehicle::write_door(&mut row, door(part));
                }
                vehicle::PART_WINDOW if spec.window => {
                    vehicle::write_window(&mut row, window(part))
                }
                _ => continue,
            }
            count += 1;
            rows.extend(row);
        }
        if matches!(
            flag,
            vehicle::PART_CONDITION | vehicle::PART_DATA | vehicle::PART_DOOR
        ) {
            out.push(count);
            put_i16(out, rows.len() as i16);
        }
        out.extend(rows);
        out.push(0xff);
    }
    if mask & vehicle::PART_MODELS != 0 {
        out.push(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::loot::LootTables;
    use nec_persist::MemoryStore;
    use nec_proto::services::put_utf;

    pub(super) fn game() -> Game {
        let inventory = Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            nec_game::fixtures::catalog(),
            LootTables::default(),
            1,
        );
        let mut game = Game::new(inventory);
        for (id, name) in [(1, "driver"), (2, "observer")] {
            game.prepare_character(id, name, 0, &[], &[], &[]).unwrap();
            game.slots.insert(id, 0);
            game.positions.insert(id, (11.0, 10.0, 0.0));
        }
        let mut content = VehicleContent::default();
        content.scripts.insert(
            "Base.CarNormal".into(),
            Script {
                name: "Base.CarNormal".into(),
                engine_loudness: 75,
                passengers: vec!["FrontLeft".into(), "FrontRight".into()],
                attachments: vec!["trailer".into()],
                parts: vec![nec_game::vehicle_content::Part {
                    name: "TruckBed".into(),
                    container: Some(("TruckBed".into(), 30)),
                    ..Default::default()
                }],
                wheels: 4,
                speed: 100.0,
                ..Default::default()
            },
        );
        content.spawns.insert(
            (1, 1),
            vec![
                Spawn {
                    key: "first-test-stall".into(),
                    script: "Base.CarNormal".into(),
                    position: [11.5, 10.5, 0.0],
                    facing_east: false,
                },
                Spawn {
                    key: "second-test-stall".into(),
                    script: "Base.CarNormal".into(),
                    position: [11.5, 15.0, 0.0],
                    facing_east: false,
                },
            ],
        );
        game.set_vehicle_content(
            Arc::new(content),
            VehicleRules {
                spawn_rate: 5,
                ..VehicleRules::default()
            },
        )
        .unwrap();
        game
    }

    #[test]
    fn parked_alarm_rules_and_first_open_use_stock_state() {
        for (index, expected) in [0, 3, 8, 15, 25, 50].into_iter().enumerate() {
            let rule = VehicleRules::default().overlay(&format!("CarAlarm = {}", index + 1));
            assert_eq!((0..100).filter(|&r| rule.armed("Base.CarNormal", r)).count(), expected);
            assert!(!rule.armed("Base.CarNormalBurnt", 0));
            assert!(!rule.armed("Base.CarNormalSmashedFront", 0));
        }
        let mut game = stock_vehicle_game();
        game.world_age = 20.0;
        let script = &game.vehicles.content.scripts["Base.CarNormal"];
        let door = script.parts.iter().position(|p| p.name == "DoorFrontLeft").unwrap();
        let open = Job { id: 1, part: Some(door), operation: Operation::Door(true), duration: 0 };
        let saved = &mut game.vehicles.live.get_mut(&1).unwrap().saved;
        saved.alarms = true;
        saved.moved = true;
        saved.parts.get_mut("DoorFrontLeft").unwrap().door_locked = false;
        let key_id = saved.key_id;
        let result = game.vehicle_action_result(1, &open, 1.0).unwrap();
        assert!(result.saved.entered);
        assert_eq!(result.saved.alarm_started, Some(20.0));
        assert_ne!(result.mask & vehicle::SOUNDS, 0);
        let key = ItemRecord::fresh_key(game.inventory.catalog().lookup("Base.CarKey").unwrap(), 302,
            nec_proto::tails::KeyTail { key_id, number_of_key: 0 });
        game.inventory.insert_item(&ContainerId::PlayerInventory { player: 1 }, key).unwrap();
        game.finish_vehicle_action(1, open).unwrap();
        let saved = &game.vehicles.live[&1].saved;
        assert!(saved.entered);
        assert!(saved.alarm_started.is_none());
        let delta = game.vehicle_delta(1, vehicle::PROPERTIES, 0, None).unwrap();
        assert_eq!(delta[24], 1);
    }

    #[test]
    fn joining_drivers_receive_the_active_vehicle_rules() {
        let mut game = game();
        assert_eq!(game.vehicle_sandbox_options()[1], ("VehicleEasyUse", "false".into()));
        assert!(game.vehicle_sandbox_options().contains(&("TrafficJam", "true".into())));
        let inline = VehicleRules::default().overlay(
            "SandboxVars = { VehicleEasyUse = true, DamageToPlayerFromHitByACar = 3, InitialGas = 6 }",
        );
        assert!(inline.easy);
        assert_eq!(inline.gas, 6);
        game.vehicles.rules = game.vehicles.rules.overlay(
            "SandboxVars = { VehicleStoryChance = 1, TrafficJam = false, CarSpawnRate = 1 }",
        );
        game.vehicles.rules = game.vehicles.rules.overlay(
            "EnableVehicles = true,\nVehicleEasyUse = true,\nCarSpawnRate = 1,\nInitialGas = 6,\nVehicleStoryChance = 7,\nLockedCar = 6,\nRecentlySurvivorVehicles = 2,",
        );
        assert_eq!(
            game.vehicle_sandbox_options(),
            [
                ("EnableVehicles", "true".into()),
                ("VehicleEasyUse", "true".into()),
                ("CarSpawnRate", "1".into()),
                ("InitialGas", "6".into()),
                ("ChanceHasGas", "2".into()),
                ("CarAlarm", "4".into()),
                ("VehicleStoryChance", "7".into()),
                ("CarGeneralCondition", "3".into()),
                ("LockedCar", "6".into()),
                ("RecentlySurvivorVehicles", "2".into()),
                ("TrafficJam", "false".into()),
                ("ZombieAttractionMultiplier", "1".into()),
                ("CarGasConsumption", "1".into()),
                ("SirenShutoffHours", "0".into()),
                ("SirenEffectsZombies", "true".into()),
            ]
        );
    }

    #[test]
    fn map_vehicle_loot_is_seeded_once_alongside_the_matching_key() {
        let mut game = stock_vehicle_game();
        let key = "m8:vehicle-container:1:GloveBox";
        let before = game.inventory.store().meta(key).unwrap();
        let data = ItemContainerData::decode(&before).unwrap();
        let saved = &game.vehicles.live[&game.vehicles.ids[&1]].saved;
        assert!(data.explored);
        assert_eq!(data.items.iter().filter_map(|i| i.key()).filter(|k| k.key_id == saved.key_id).count(), 1);
        let cargo = game.inventory.store().meta_entries("m8:vehicle-container:1:").unwrap();
        assert!(cargo.len() >= 3);
        assert!(cargo.iter().any(|(_, bytes)| ItemContainerData::decode(bytes).unwrap()
            .items.iter().any(|i| i.key().is_none())));
        game.set_vehicle_content(game.vehicles.content.clone(), game.vehicles.rules).unwrap();
        game.vehicle_chunk(1, 1, 1);
        assert_eq!(game.inventory.store().meta(key).unwrap(), before);
        assert_eq!(game.inventory.store().meta_entries("m8:vehicle-container:1:").unwrap(), cargo);
    }

    #[test]
    fn reloaded_vehicle_loot_only_changes_subsequent_cars() {
        use std::fs;
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut game = stock_vehicle_game();
        game.set_world(Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap()));
        game.vehicle_chunk(1, 1330, 1182);
        game.vehicle_chunk(1, 1329, 1182);
        // Exclude the extra glove key. Keep this fixture's unscaled loot
        // policy so a weight of 100 still guarantees exactly one pencil.
        game.vehicles.rules.easy = false;
        game.sandbox = game.sandbox.clone().overridden_by("KeyLootNew = 0,");
        let spawn = "addvehicle CarNormal 10640.9,9463.8,0";
        assert_eq!(game.console_command(spawn), "Vehicle spawned");
        let first = game.inventory.store().meta("m8:vehicle-container:2:GloveBox").unwrap();

        let dir = std::env::temp_dir().join(format!("necrod-cargo-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let folder = dir.join("lua/server/Vehicles");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("VehicleDistributions.lua"), r#"
VehicleDistributions.Test = { GloveBox = { rolls = 1, items = { "Base.Pencil", 100 } } }
local distributionTable = { CarNormal = { Normal = VehicleDistributions.Test } }
"#).unwrap();
        game.setup_m7_options("", None, Some(&dir)).unwrap();
        let result = game.console_command("reloadlua VehicleDistributions.lua");
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(result, "Lua file reloaded");
        assert_eq!(game.console_command(spawn), "Vehicle spawned");
        assert_eq!(game.inventory.store().meta("m8:vehicle-container:2:GloveBox").unwrap(), first);
        let second = game.inventory.store().meta("m8:vehicle-container:3:GloveBox").unwrap();
        let contents = ItemContainerData::decode(&second).unwrap();
        assert_eq!(contents.items.len(), 1);
        assert_eq!(contents.items[0].registry_id(), game.inventory.catalog().lookup("Base.Pencil").unwrap());
    }

    #[test]
    fn command_vehicle_validates_the_offset_and_survives_reload_with_its_key() {
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_vehicle_game_with_store(store);
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.set_world(Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap()));
        game.key_names = nec_game::building_keys::KeyNames::load(&media);
        let spawn = "addvehicle CarNormal 10640.9,9463.8,0";
        assert_eq!(game.console_command(spawn), "Invalid location 10640,9463,0");
        game.vehicle_chunk(1, 1330, 1182);
        assert!(game.console_command(spawn).contains("Invalid position"));
        game.vehicle_chunk(1, 1329, 1182);
        game.vehicle_chunk(1, 1327, 1180);
        assert!(game.console_command("addvehicle CarNormal 10621,9441,0").contains("Invalid position"));
        assert!(game.console_command("addvehicle CarNormal NaN,1,0").starts_with("Usage"));
        assert!(game.console_command("addvehicle CarNormal 10640,9463,1").starts_with("Z coordinate"));
        assert!(game.console_command("addvehicle Base.Missing").starts_with("Unknown vehicle"));
        assert_eq!(game.console_command("addvehicle CarNormal"), "Pass a username or coordinate");
        fail();
        assert_eq!(game.console_command(spawn), "Could not save vehicle.");
        assert!(game.inventory.store().meta_entries("m8:vehicle-container:2:").unwrap().is_empty());
        assert_eq!(game.vehicles.last_durable, 1);
        assert_eq!(game.vehicles.live.len(), 1);
        assert_eq!(game.console_command(spawn), "Vehicle spawned");
        assert_eq!(game.console_command(spawn), "Vehicle spawned");
        let content = game.vehicles.content.clone();
        game.set_vehicle_content(content, VehicleRules::default()).unwrap();
        assert_eq!(game.vehicles.live.len(), 3);
        for id in [2, 3] {
            let saved = &game.vehicles.live[&game.vehicles.ids[&id]].saved;
            assert_eq!(saved.position, [10639.0, 9462.9, 0.0]);
            assert_eq!(saved.engine_quality, 100);
            assert!(saved.parts.values().all(|p| p.condition == 100));
            let tank = &saved.parts["GasTank"];
            let capacity = tank_capacity(&game.inventory, tank);
            assert!(capacity > 0.0);
            assert_eq!(tank.fuel, Some(capacity));
            let key = ItemRecord::from_bytes(saved.ignition.clone().unwrap()).unwrap();
            assert_eq!(key.key().unwrap().key_id, saved.key_id);
            assert_eq!(key.saved_display_name(), Some("Vehicle Key - Chevalier Nyala"));
            assert_eq!(key.packed_rgb(), Some(editor::key_tint(saved.color())));
            let glove = game.inventory.store().meta(&format!("m8:vehicle-container:{id}:GloveBox")).unwrap();
            let contents = ItemContainerData::decode(&glove).unwrap();
            assert!(contents.explored);
            assert!(!contents.items.is_empty());
            // Easy Use gives a separate glove key before the command creates
            // the current key. Reopening the save must not add another one.
            let mut matching = Vec::new();
            for item in contents.items {
                if let Some(bag) = item.bag() {
                    matching.extend(bag.contents.items);
                }
                matching.push(item);
            }
            matching.retain(|i| i.key().is_some_and(|k| k.key_id == saved.key_id));
            assert_eq!(matching.len(), 1);
            assert_ne!(matching[0].id(), key.id());
            assert_eq!(matching[0].saved_display_name(), key.saved_display_name());
            assert!(!saved.parts["DoorFrontLeft"].door_locked);
            assert!(!saved.parts.values().any(|part| part.lock_broken));
            let tires: Vec<_> = saved.parts.iter().filter(|(k,_)| k.starts_with("Tire"))
                .filter_map(|(_,p)| installed_item(p).map(|i|i.registry_id())).collect();
            assert_eq!(tires.len(), 4);
            assert!(tires.iter().all(|t| *t == tires[0]));
        }
    }

    pub(super) fn stock_vehicle_game() -> Game {
        stock_vehicle_game_with_store(Box::new(MemoryStore::new()))
    }

    pub(super) fn stock_vehicle_game_with_store(store: Box<dyn nec_persist::Store>) -> Game {
        installed_vehicle("Base.CarNormal", store)
    }

    pub(super) fn installed_vehicle(name: &str, store: Box<dyn nec_persist::Store>) -> Game {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let inventory = Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            store,
            nec_game::inventory::ItemCatalog::from_scripts(&scripts),
            LootTables::default(),
            1,
        );
        let mut game = Game::new(inventory);
        game.prepare_character(1, "driver", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        game.positions.insert(1, (11.0, 10.0, 0.0));
        let mut content = VehicleContent::load(&media, "");
        content.spawns.insert(
            (1, 1),
            vec![Spawn {
                key: "stock-mechanics-test-stall".into(),
                script: name.into(),
                position: [11.5, 10.5, 0.0],
                facing_east: false,
            }],
        );
        game.set_vehicle_content(
            Arc::new(content),
            VehicleRules {
                spawn_rate: 5,
                easy: true,
                ..VehicleRules::default()
            },
        )
        .unwrap();
        game.vehicle_chunk(1, 1, 1);
        game.tick_vehicles();
        game
    }

    #[test]
    fn passenger_drop_rechecks_seat_door_and_square_before_removing_the_item() {
        let mut game = stock_vehicle_game();
        let source = ContainerId::PlayerInventory { player: 1 };
        let reg = game.inventory.catalog().lookup("Base.EngineParts").unwrap();
        let item = game.inventory.build_item(reg, 52013).unwrap();
        game.inventory.insert_item(&source, item.clone()).unwrap();
        let door = "DoorFrontLeft";
        assert!(game.passenger_drop_square(1, 1, door).is_none());
        game.vehicles.live.get_mut(&1).unwrap().seats[0] = 1;
        assert!(game.passenger_drop_square(1, 1, "DoorFrontRight").is_none());
        let (x, y, z) = game.passenger_drop_square(1, 1, door).unwrap();
        let args = |id, x| {
            let mut bytes = Vec::new();
            put_i32(&mut bytes, 4);
            bytes.push(1);
            put_utf(&mut bytes, "item");
            bytes.push(6);
            ContainerId::PlayerInventory { player: 0 }.write(&mut bytes);
            put_i32(&mut bytes, item.id());
            bytes.push(1);
            put_utf(&mut bytes, "vehicle");
            bytes.push(12);
            put_i16(&mut bytes, 1);
            bytes.push(1);
            put_utf(&mut bytes, "door");
            bytes.push(11);
            put_i16(&mut bytes, id);
            put_utf(&mut bytes, door);
            bytes.push(1);
            put_utf(&mut bytes, "dropSquare");
            bytes.push(13);
            put_i32(&mut bytes, x);
            put_i32(&mut bytes, y);
            bytes.push(z as u8);
            bytes
        };
        assert!(game.prepare_item_placement(1, &args(2, x), true).is_err());
        assert!(game.prepare_item_placement(1, &args(1, x + 1), true).is_err());
        let job = game.prepare_item_placement(1, &args(1, x), true).unwrap();
        assert_eq!(job.duration, 100);
        game.vehicles.live.get_mut(&1).unwrap().seats[0] = -1;
        assert!(game.finish_item_placement(1, job.clone()).is_err());
        assert_eq!(game.inventory.items_in(&source).unwrap(), [item]);
        game.vehicles.live.get_mut(&1).unwrap().seats[0] = 1;
        game.finish_item_placement(1, job.clone()).unwrap();
        assert!(game.finish_item_placement(1, job).is_err());
        assert!(game.inventory.items_in(&source).unwrap().is_empty());
        let floor = game.inventory.loaded_floor_items((x, y, i32::from(z)));
        assert_eq!(floor.len(), 1);
        assert!(floor[0].ignore_remove_sandbox);
        assert_eq!(floor[0].record.id(), 52013);
    }

    #[test]
    fn ranged_vehicle_contacts_do_not_grant_mechanics_access() {
        let mut game = stock_vehicle_game();
        let id = *game.vehicles.live.keys().next().unwrap();
        let [x, y, z] = game.vehicles.live[&id].position();
        game.positions.insert(1, (x - 4.35, y + 6.03, z));
        assert!(!game.vehicle_access(1, id, true));
        assert!(!game.can_hit_vehicle(1, id, None));
        assert!(game.can_hit_vehicle(1, id, Some(8.0)));
        assert!(!game.can_hit_vehicle(1, id, Some(f32::NAN)));
        assert!(!game.can_hit_vehicle(1, id, Some(f32::INFINITY)));
        assert!(!game.can_hit_vehicle(1, id + 1, Some(8.0)));
        game.positions.insert(1, (x, y, z + 1.0));
        assert!(!game.can_hit_vehicle(1, id, Some(8.0)));
        game.positions.insert(1, (x + 13.1, y, z));
        assert!(!game.can_hit_vehicle(1, id, Some(8.0)));
        game.positions.insert(1, (x, y, z));
        assert!(game.can_hit_vehicle(1, id, None));
        game.vehicles.live.get_mut(&id).unwrap().seats[0] = 1;
        assert!(!game.can_hit_vehicle(1, id, Some(8.0)));
    }

    #[test]
    fn unattended_engine_returns_to_script_idle_without_moving_the_car() {
        let mut game = stock_vehicle_game();
        let id = *game.vehicles.live.keys().next().unwrap();
        let car = game.vehicles.live.get_mut(&id).unwrap();
        let parked = car.physics.position;
        car.engine = true;
        car.physics.engine_speed = 3150.0;
        car.seats[0] = 1;
        game.skew_ms += 1000;
        game.tick_vehicles();
        assert_eq!(game.vehicles.live[&id].physics.engine_speed, 3150.0);
        let car = game.vehicles.live.get_mut(&id).unwrap();
        car.seats[0] = -1;
        car.seats[2] = 1;
        let before = game.vehicles.last_idle_tick.unwrap();
        game.skew_ms += 250;
        game.tick_vehicles();
        let elapsed = game.vehicles.last_idle_tick.unwrap() - before;
        assert_eq!(game.vehicles.live[&id].physics.engine_speed, (3150.0 - elapsed as f32 * 1.2).max(750.0));
        for from in [3000.0, 100.0] {
            game.vehicles.live.get_mut(&id).unwrap().physics.engine_speed = from;
            game.skew_ms += 3000;
            game.tick_vehicles();
            assert_eq!(game.vehicles.live[&id].physics.engine_speed, 750.0);
            assert_eq!(game.vehicles.live[&id].physics.position, parked);
        }
        let car = game.vehicles.live.get_mut(&id).unwrap();
        car.engine = false;
        car.physics.engine_speed = 0.0;
        game.skew_ms += 1000;
        game.tick_vehicles();
        assert_eq!(game.vehicles.live[&id].physics.engine_speed, 0.0);
    }

    #[test]
    fn vehicle_jitter_relays_only_fresh_newer_samples_to_the_observer() {
        let mut game = game();
        for player in [1, 2] {
            game.vehicle_chunk(player, 1, 1);
        }
        game.tick_vehicles();
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.on_vehicle_packet(1, PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None), 100);
        let mut frame = game.vehicles.live[&1].physics.clone();
        let start = frame.position[0];
        let mut accepted = start;
        // VehiclePhysicsPacket.processServer uses a strict 1000 ms window
        // and one monotonic clock across reliable and unreliable packets.
        for (now, sent, reliable, valid) in [
            (1000, 980, false, true),
            (1210, 1180, true, true),
            (1275, 1100, false, false),
            (1300, 1180, false, false),
            (2300, 1300, true, false),
            (2301, 1302, false, true),
            (2400, 3400, false, false),
            (2405, 2410, true, true),
        ] {
            frame.time = sent;
            frame.position[0] += 0.125;
            let kind = if reliable { PacketType::VehiclePhysicsReliable } else { PacketType::VehiclePhysicsUnreliable };
            let bytes = frame.encode();
            game.outbox.clear();
            game.on_vehicle_packet(1, kind, &bytes, now);
            let relays: Vec<_> = game.outbox.iter().filter(|m| m.kind == kind).collect();
            assert_eq!(relays.len(), usize::from(valid), "{now}");
            if valid {
                assert!(relays[0].target == Target::Player(2));
                assert_eq!(relays[0].payload, bytes);
                accepted = frame.position[0];
            }
            assert_eq!(game.vehicles.live[&1].position()[0], accepted);
        }
    }

    #[test]
    fn speed_validation_blocks_vehicle_motion_before_commit_and_relay() {
        let mut game = game();
        let login = nec_proto::Login {
            username: "driver".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(1);
        game.setup_m7_options("SpeedLimit=10", None, None).unwrap();
        game.start_validation(1, 0);
        game.vehicle_chunk(1, 1, 1);
        game.vehicle_chunk(2, 1, 1);
        game.tick_vehicles();
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.on_vehicle_packet(1, PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None), 100);
        let mut frame = game.vehicles.live[&1].physics.clone();
        let original = frame.position[0];
        let mut send = |game: &mut Game, time: i64, kind, distance| {
            game.skew_ms = time as u64;
            frame.time = time;
            frame.position[0] = original + distance;
            game.outbox.clear();
            game.on_vehicle_packet(1, kind, &frame.encode(), time);
            game.outbox.iter().any(|m| m.kind == kind)
        };
        assert!(send(&mut game, 16_000, PacketType::VehiclePhysicsReliable, 1.0));
        assert!(!send(&mut game, 17_200, PacketType::VehiclePhysicsUnreliable, 20.0));
        assert_eq!(game.vehicles.live[&1].position()[0], original + 1.0);
        game.setup_m7_options("SpeedLimit=10\nAntiCheatSpeed=4", None, None).unwrap();
        assert!(send(&mut game, 17_300, PacketType::VehiclePhysicsUnreliable, 20.0));
        assert_eq!(game.vehicles.live[&1].position()[0], original + 20.0);
    }

    #[test]
    fn speed_validation_checks_recent_fast_segments_and_discards_old_samples() {
        let mut path = VehiclePath::default();
        path.record(0, [0.0, 0.0, 0.0]);
        path.record(500, [40.0, 0.0, 0.0]);
        assert!(!path.near([1.0, 0.0]));
        path.record(1_000, [8.0, 0.0, 0.0]);
        assert!(path.near([4.0, 5.99]));
        assert!(!path.near([4.0, 6.0]));
        assert!(!path.near([14.0, 0.0]));
        for i in 2..=8 {
            path.record(i * 1_000, [8.0, 0.0, 0.0]);
        }
        assert!(!path.near([4.0, 0.0]));
    }

    #[test]
    fn player_validation_uses_authored_entry_points_and_seated_timeout() {
        let mut game = stock_vehicle_game();
        let login = nec_proto::Login {
            username: "driver".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(1);
        game.start_validation(1, 0);
        let mut script = game.vehicles.content.scripts["Base.CarNormal"].clone();
        let car = &game.vehicles.live[&1];
        let outside = script.passenger_access["FrontLeft"].outside_offsets[0].unwrap();
        assert!((outside[0] - 0.6209 * 1.82).abs() < 0.0001);
        let [x, y, _] = car.position();
        let distance = car.entry_distance(&script, 0, (x, y, 0.0));
        assert!((distance - 0.6209_f32.hypot(0.1209) * 1.82).abs() < 0.001);
        let access = script.passenger_access.get_mut("FrontLeft").unwrap();
        access.outside_offsets[1] = Some([0.0; 3]);
        assert!(car.entry_distance(&script, 0, (x, y, 0.0)) < 0.001);
        let access = script.passenger_access.get_mut("FrontLeft").unwrap();
        access.outside_offsets = [None; 2];
        access.door = None;
        assert_eq!(car.entry_distance(&script, 0, (x + 7.0, y, 0.0)), 7.0);
        let request = vehicle::seat_change(1, 0, 0, None);
        game.on_vehicle_packet(1, PacketType::VehicleEnter, &request, 0);
        assert!(game.seated_position(1).is_some());
        for time in [31_000, 61_000, 91_000, 121_000, 151_000, 181_000] {
            game.tick_validation(time);
            assert!(game.has_login(1));
        }
        game.on_vehicle_packet(1, PacketType::VehicleExit, &request, 1);
        assert!(game.seated_position(1).is_none());
        game.positions.insert(1, (x + 12.0, y, 0.0));
        game.setup_m7_options("AntiCheatPlayer=4", None, None).unwrap();
        for _ in 0..3 {
            game.on_vehicle_packet(1, PacketType::VehicleEnter, &request, 2);
            assert!(game.has_login(1));
            assert!(game.seated_position(1).is_none());
        }
        game.setup_m7_options("AntiCheatPlayer=2", None, None).unwrap();
        game.outbox.clear();
        game.on_vehicle_packet(1, PacketType::VehicleEnter, &request, 2);
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::VehicleExit));
        assert!(game.has_login(1));
        assert!(game.seated_position(1).is_none());
        game.on_vehicle_packet(1, PacketType::VehicleEnter, &request, 3);
        assert!(!game.has_login(1));
    }

    #[test]
    fn smashing_a_closed_vehicle_window_removes_its_installed_glass() {
        let mut game = stock_vehicle_game();
        let name = "WindowFrontLeft";
        let part = game.vehicles.content.scripts["Base.CarNormal"]
            .parts
            .iter()
            .position(|part| part.name == name)
            .unwrap();
        let smash = Job {
            id: 1,
            part: Some(part),
            operation: Operation::Smash,
            duration: 0,
        };
        let car = game.vehicles.live.get_mut(&1).unwrap();
        let window = car.saved.parts.get_mut(name).unwrap();
        let condition = window.condition;
        assert!(condition > 0 && window.item.is_some());
        window.window_open = true;
        assert!(game.finish_vehicle_action(1, smash.clone()).is_err());
        let car = game.vehicles.live.get_mut(&1).unwrap();
        let window = car.saved.parts.get_mut(name).unwrap();
        assert_eq!(window.condition, condition);
        window.window_open = false;
        let installed = window.item.take();
        assert!(game.finish_vehicle_action(1, smash.clone()).is_err());
        game.vehicles.live.get_mut(&1).unwrap().saved.parts.get_mut(name).unwrap().item = installed;
        let result = game.vehicle_action_result(1, &smash, 1.0).unwrap();
        assert_ne!(result.mask & vehicle::PART_ITEM, 0);
        let health = game.bodies[&1].overall();
        game.finish_vehicle_action(1, smash.clone()).unwrap();
        let window = &game.vehicles.live[&1].saved.parts[name];
        assert_eq!(window.condition, 0);
        assert!(window.item.is_none());
        assert!(game.bodies[&1].overall() < health);
        let wounded_health = game.bodies[&1].overall();
        assert!(game.finish_vehicle_action(1, smash).is_err());
        assert_eq!(game.bodies[&1].overall(), wounded_health);
    }

    #[test]
    fn armed_glass_is_quiet_until_smash_and_stops_on_time_or_loss_of_charge() {
        for charge in [0, 1, 100_000] {
            let mut game = stock_vehicle_game();
            game.world_age = 20.0;
            let script = &game.vehicles.content.scripts["Base.CarNormal"];
            let part = script.parts.iter().position(|p| p.name == "WindowFrontLeft").unwrap();
            let saved = &mut game.vehicles.live.get_mut(&1).unwrap().saved;
            saved.alarms = true;
            assert!(saved.alarm_sound(script).starts_with("VehicleAlarm"));
            let battery = saved.parts.get_mut("Battery").unwrap();
            battery.condition = 0;
            battery.item = Some(installed_item(battery).unwrap().with_uses(charge).unwrap().into_bytes());
            assert!(saved.alarm_started.is_none());
            let job = Job { id: 1, part: Some(part), operation: Operation::Smash, duration: 0 };
            game.finish_vehicle_action(1, job).unwrap();
            let saved = &game.vehicles.live[&1].saved;
            assert!(!saved.alarms);
            assert_eq!(saved.alarm_started, (charge > 0).then_some(20.0));
            if charge == 0 {
                continue;
            }
            game.world_age += 0.66 * 30.0 / game.sandbox.minutes_per_day() - 0.001;
            game.tick_vehicle_alarms(1000);
            assert_eq!(game.vehicles.live[&1].saved.alarm_started, Some(20.0));
            if charge == 1 {
                game.vehicles.live.get_mut(&1).unwrap().saved.parts.get_mut("Battery").unwrap().item = None;
            } else {
                game.world_age += 0.002;
            }
            game.tick_vehicle_alarms(2000);
            assert!(game.vehicles.live[&1].saved.alarm_started.is_none());
        }
    }

    #[test]
    fn ignition_returns_the_selected_duplicate_to_its_owned_key_ring() {
        let mut game = stock_vehicle_game();
        let top = ContainerId::PlayerInventory { player: 1 };
        let ring_id = 301;
        let ring = ContainerId::InventoryContainer { player: 1, world_item_id: ring_id };
        let registry = game.inventory.catalog().lookup("Base.KeyRing").unwrap();
        let item = game.inventory.build_item(registry, ring_id).unwrap();
        game.inventory.insert_item(&top, item).unwrap();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[0] = 1;
        let key_id = car.saved.key_id;
        let registry = game.inventory.catalog().lookup("Base.CarKey").unwrap();
        let make_key = |id| {
            ItemRecord::fresh_key(registry, id, nec_proto::tails::KeyTail {
                key_id,
                number_of_key: 0,
            })
        };
        let loose = make_key(302);
        let selected = make_key(303);
        game.inventory.insert_item(&top, loose.clone()).unwrap();
        game.inventory.insert_item(&ring, selected.clone()).unwrap();
        let command = |verb: &str, args| Command {
            slot: 0,
            module: "vehicle".into(),
            verb: verb.into(),
            args,
        };
        let insert = command("putKeyInIgnition", vec![
            (Value::Text("key".into()), Value::Item(selected)),
            (Value::Text("container".into()), Value::Number(f64::from(ring_id))),
        ]);
        let remove = command("removeKeyFromIgnition", vec![]);
        game.vehicle_driver_command(1, &insert, 100);
        let key = ItemRecord::from_bytes(game.vehicles.live[&1].saved.ignition.clone().unwrap()).unwrap();
        assert_eq!(key.id(), 303);
        // VehicleProperties.keysContainerId follows the ignition flag.
        let delta = game.vehicle_delta(1, vehicle::PROPERTIES, 100, None).unwrap();
        assert_eq!(&delta[26..30], &ring_id.to_be_bytes());
        assert_eq!(key.mod_data().unwrap().get_num("keyRing"), Some(f64::from(ring_id)));
        assert!(game.inventory.items_in(&ring).unwrap().is_empty());
        assert!(game.inventory.items_in(&top).unwrap().contains(&loose));
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.finish_vehicle_action(1, Job {
            id: 1, part: None, operation: Operation::Stop, duration: 0,
        }).unwrap();
        let delta = game.vehicle_delta(1, vehicle::ENGINE, 100, None).unwrap();
        assert_eq!((delta[18], delta[31]), (7, 6));
        assert!(game.vehicles.live[&1].saved.ignition.is_some());
        game.vehicles.live.get_mut(&1).unwrap().shutdown_until = Some(0);
        game.tick_vehicles();
        let idle = game.vehicle_delta(1, vehicle::ENGINE, 100, None).unwrap();
        assert_eq!(idle[18], 0);
        assert!(game.vehicles.live[&1].saved.ignition.is_some());
        game.vehicle_driver_command(1, &remove, 100);
        assert!(game.vehicles.live[&1].saved.ignition.is_none());
        assert_eq!(game.inventory.items_in(&ring).unwrap(), [key]);
        let delta = game.vehicle_delta(1, vehicle::PROPERTIES, 100, None).unwrap();
        assert_eq!(&delta[26..30], &(-1_i32).to_be_bytes());

        game.vehicle_driver_command(1, &insert, 100);
        game.inventory.apply_item_edits(&[ItemEdit {
            container: top.clone(),
            remove: Some(ring_id),
            insert: None,
        }], Vec::new()).unwrap();
        game.vehicle_driver_command(1, &remove, 100);
        assert!(game.vehicles.live[&1].saved.ignition.is_none());
        assert!(game.inventory.items_in(&top).unwrap().iter().any(|item| item.id() == 303));
    }

    #[test]
    fn thermal_roofed_seat_exposes_worn_clothing_through_a_broken_windshield() {
        let mut game = stock_vehicle_game();
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        game.set_world(data.world.clone());
        assert!(game.player_ready(1, (10755.5, 9413.5, 0.0)));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.position = [10755.5, 9413.5, 0.0];
        car.seats[1] = 1;
        car.physics.speed_kmh = 0.0;
        game.farm_weather_fixture(0.8, false, false);
        game.last_condition_ms = game.now_ms();
        game.advance_condition(game.last_condition_ms + 100);

        let owner = ContainerId::PlayerInventory { player: 1 };
        let id = 201;
        let registry = game
            .inventory
            .catalog()
            .lookup("Base.Tshirt_DefaultTEXTURE_TINT")
            .unwrap();
        let mut item = game.inventory.build_item(registry, id).unwrap();
        let mut clothing = item.clothing().unwrap();
        clothing.wetness = Some(25.0);
        clothing.last_wetness_update = Some(1.0);
        item.set_clothing_tail(&clothing).unwrap();
        let mut other = game.inventory.build_item(registry, id + 1).unwrap();
        other.set_clothing_tail(&clothing).unwrap();
        game.inventory.insert_item(&owner, item).unwrap();
        game.inventory.insert_item(&owner, other).unwrap();
        game.world_age = 1.0;
        game.complete_wear(1, id).unwrap();
        game.world_age = 1.5;

        let shirt_wetness = |game: &mut Game, id| {
            game.inventory
                .items_in(&owner)
                .unwrap()
                .iter()
                .find(|item| item.id() == id)
                .unwrap()
                .clothing()
                .unwrap()
                .wetness
                .unwrap_or(0.0)
        };
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.parts.get_mut("Windshield").unwrap().condition = 0;
        game.advance_condition(game.last_condition_ms + 100);
        let worn = shirt_wetness(&mut game, id);
        let carried = shirt_wetness(&mut game, id + 1);
        assert!((worn - 65.0).abs() < 2.0, "worn shirt wetness {worn}");
        assert!((carried - 15.0).abs() < 2.0, "carried shirt wetness {carried}");
    }

    #[test]
    fn thermal_seat_exposure_reads_the_occupied_seat_and_live_windshield() {
        let mut game = stock_vehicle_game();
        assert!(game.seat_exposure(1).is_none());
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[1] = 1;
        car.physics.speed_kmh = 40.0;
        let exposure = game.seat_exposure(1).unwrap();
        assert_eq!(exposure.position, [11.5, 10.5, 0.0]);
        assert!(exposure.has_roof);
        assert!(exposure.windshield_hittable);
        assert_eq!(exposure.broken_windshield_speed, None);

        let car = game.vehicles.live.get_mut(&1).unwrap();
        let windshield = car.saved.parts.get_mut("Windshield").unwrap();
        windshield.window_open = true;
        let exposure = game.seat_exposure(1).unwrap();
        assert!(!exposure.windshield_hittable);
        assert_eq!(exposure.broken_windshield_speed, None);

        let car = game.vehicles.live.get_mut(&1).unwrap();
        let windshield = car.saved.parts.get_mut("Windshield").unwrap();
        windshield.window_open = false;
        let installed = windshield.item.take();
        assert!(!game.seat_exposure(1).unwrap().windshield_hittable);

        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.parts.get_mut("Windshield").unwrap().item = installed;
        car.saved.parts.get_mut("Windshield").unwrap().condition = 0;
        let exposure = game.seat_exposure(1).unwrap();
        assert!(exposure.has_roof);
        assert!(!exposure.windshield_hittable);
        assert_eq!(exposure.broken_windshield_speed, Some(40.0));

        let script = Arc::get_mut(&mut game.vehicles.content)
            .unwrap()
            .scripts
            .get_mut("Base.CarNormal")
            .unwrap();
        script
            .passenger_access
            .get_mut("FrontRight")
            .unwrap()
            .has_roof = false;
        let exposure = game.seat_exposure(1).unwrap();
        assert!(!exposure.has_roof);
        assert_eq!(exposure.broken_windshield_speed, Some(40.0));
    }

    #[test]
    fn drive_by_window_angle_projects_seat_height_on_a_pitched_vehicle() {
        let mut game = stock_vehicle_game();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[0] = 1;
        let half_pitch = std::f32::consts::FRAC_PI_6 * 0.5;
        car.physics.quaternion = [half_pitch.sin(), 0.0, 0.0, half_pitch.cos()];
        let script = &game.vehicles.content.scripts[&car.saved.script];
        let [sx, sy, sz] = script.passenger_access[&script.passengers[0]].inside_offset.unwrap();
        let [mx, my, mz] = script.model_offset;
        let [x, y, _] = car.position();
        let height = sy + my;
        assert!(height.abs() > 0.01);
        let target = [
            x + sx + mx + 0.5,
            y + (sz + mz) * (2.0 * half_pitch).cos() + height * (2.0 * half_pitch).sin(),
        ];
        let (facing, _) = game.firearm_window_angle(1, target).unwrap();
        assert!((facing + 1.0).abs() < 1e-6);
    }

    #[test]
    fn firearm_accuracy_uses_vehicle_speed_and_restricts_moving_two_handed_drivers() {
        let mut game = stock_vehicle_game();
        game.prepare_character(2, "target", 0, &[], &[], &[]).unwrap();
        game.positions.insert(2, (14.5, 10.0, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        for (name, id) in [("Base.Pistol", 901), ("Base.AssaultRifle", 902)] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            let mut tail = item.weapon().unwrap();
            tail.hit_chance = 70;
            tail.aiming_time = 0;
            game.inventory.insert_item(&root, item.with_weapon(&tail).unwrap()).unwrap();
        }
        let baseline = game.firearm_pvp_hit_chance(1, 2, 901).unwrap();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[0] = 2;
        car.physics.speed_kmh = -10.0;
        assert_eq!(game.firearm_pvp_hit_chance(1, 2, 901), Some(baseline - 20));
        game.vehicles.live.get_mut(&1).unwrap().seats[0] = 1;
        assert_eq!(game.firearm_pvp_hit_chance(1, 2, 901), Some(baseline - 30));
        assert_eq!(game.firearm_pvp_hit_chance(1, 2, 902), Some(0));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.physics.speed_kmh = 0.0;
        assert!(game.firearm_pvp_hit_chance(1, 2, 902).unwrap() > 0);
        game.vehicles.live.get_mut(&1).unwrap().physics.throttle = 0.5;
        assert_eq!(game.firearm_pvp_hit_chance(1, 2, 902), Some(0));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.physics.throttle = 0.0;
        car.physics.speed_kmh = -10.0;
        car.seats[0] = -1;
        car.seats[1] = 1;
        assert_eq!(game.firearm_pvp_hit_chance(1, 2, 901), Some(0));
        game.positions.insert(2, (7.5, 10.0, 0.0));
        assert_eq!(game.firearm_pvp_hit_chance(1, 2, 901), Some(baseline - 20));
        let script = &game.vehicles.content.scripts["Base.CarNormal"];
        let seat = script.parts.iter().position(|part| part.name == "SeatFrontRight").unwrap();
        let container = ContainerId::Vehicle { vehicle: 1, part: seat as i16, x: 11, y: 10, z: 0 };
        let registry = game.inventory.catalog().lookup("Base.Hammer").unwrap();
        let item = game.inventory.build_item(registry, 903).unwrap();
        let before = game.firearm_seat_weight(1);
        game.inventory.insert_item(&container, item).unwrap();
        assert!(game.firearm_seat_weight(1) > before);
        assert_eq!(game.firearm_seat_weight(2), 0.0);
    }

    #[test]
    fn newly_active_car_gets_its_own_cabin_update_interval() {
        let mut game = stock_vehicle_game();
        let mut saved = game.vehicles.live[&1].saved.clone();
        saved.durable += 1;
        let second = game.vehicles.add(saved, &mut game.inventory).unwrap();
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.advance_vehicle_cabins();
        game.world_age += 0.6 / 60.0;
        let activation = game.world_age;
        game.vehicles.live.get_mut(&second).unwrap().engine = true;
        game.advance_vehicle_cabins();
        game.world_age += 0.6 / 60.0;
        let first_tick = game.world_age;
        game.advance_vehicle_cabins();
        assert_eq!(game.vehicles.live[&1].last_cabin_update, Some(first_tick));
        assert_eq!(game.vehicles.live[&second].last_cabin_update, Some(activation));
        game.world_age += 0.6 / 60.0;
        game.advance_vehicle_cabins();
        assert_eq!(game.vehicles.live[&1].last_cabin_update, Some(first_tick));
        assert_eq!(game.vehicles.live[&second].last_cabin_update, Some(game.world_age));
    }

    #[test]
    fn parked_headlights_do_not_start_the_engine_heat_clock() {
        let mut game = stock_vehicle_game();
        let start = game.world_age;
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.headlights = true;
        let part = game.vehicles.content.scripts[&car.saved.script].parts.iter()
            .find(|part| matches!(
                part.thermal_update, Some(nec_game::vehicle_content::ThermalUpdate::Headlight)
            ) && car.saved.parts[&part.name].item.is_some())
            .unwrap();
        car.saved.active_headlights.insert(part.name.clone());
        game.advance_vehicle_cabins();
        let parked = &game.vehicles.live[&1];
        assert!(!parked.saved.thermal_part_updates.contains_key("Engine"));
        assert!(!parked.saved.thermal_part_updates.is_empty());

        game.world_age = start + 0.6 / 60.0;
        let activation = game.world_age;
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.advance_vehicle_cabins();
        assert_eq!(game.vehicles.live[&1].saved.thermal_part_updates["Engine"], activation);

        game.world_age = start + 1.2 / 60.0;
        game.advance_vehicle_cabins();
        let car = &game.vehicles.live[&1];
        assert_eq!(car.saved.thermal_part_updates["Engine"], activation);
        assert_eq!(car.saved.cabin, thermal::Cabin::default());
        assert!(car.saved.thermal_part_updates.values().any(|&hour| hour == game.world_age));

        game.world_age = start + 1.8 / 60.0;
        game.advance_vehicle_cabins();
        let car = &game.vehicles.live[&1];
        assert_eq!(car.saved.thermal_part_updates["Engine"], game.world_age);
        assert_ne!(car.saved.cabin, thermal::Cabin::default());
    }

    #[test]
    fn parked_headlights_drain_the_battery_per_installed_bulb() {
        let mut game = stock_vehicle_game();
        let car = &game.vehicles.live[&1];
        let script = &game.vehicles.content.scripts[&car.saved.script];
        let headlights: Vec<_> = script.parts.iter()
            .filter(|part| matches!(part.thermal_update, Some(nec_game::vehicle_content::ThermalUpdate::Headlight)))
            .filter(|part| car.saved.parts[&part.name].item.is_some())
            .map(|part| part.name.clone())
            .collect();
        assert!(headlights.len() >= 2);
        let command = Command {
            slot: 0,
            module: "vehicle".into(),
            verb: "setHeadlightsOn".into(),
            args: vec![(Value::Text("on".into()), Value::Bool(true))],
        };
        game.vehicles.known.entry(1).or_default().insert(1);
        game.outbox.clear();
        game.on_vehicle_command(1, &command, 0);
        assert!(!game.vehicles.live[&1].saved.headlights);
        assert!(game.outbox.is_empty());
        game.vehicles.live.get_mut(&1).unwrap().seats[1] = 1;
        game.on_vehicle_command(1, &command, 0);
        assert!(game.vehicles.live[&1].saved.headlights);
        let packet = game.outbox.iter().find(|msg| msg.kind == PacketType::VehicleUpdate).unwrap();
        let mut reader = Reader::new(&packet.payload[14..]);
        assert_eq!(reader.i16().unwrap(), vehicle::LIGHTS);
        reader.i16().unwrap(); // section length
        assert_eq!(reader.u8().unwrap(), 1); // switch requested on
        assert_eq!(reader.u8().unwrap(), 0); // brake lights
        let count = usize::from(reader.u8().unwrap());
        assert!(reader.take(count).unwrap().iter().all(|&active| active == 0));
        game.vehicles.live.get_mut(&1).unwrap().seats[1] = -1;
        game.advance_vehicle_cabins();
        let charge = |game: &Game| {
            installed_item(&game.vehicles.live[&1].saved.parts["Battery"])
                .unwrap().base_fields().unwrap().uses.unwrap()
        };
        let tick = |game: &mut Game| {
            game.world_age += 1.01 / 60.0;
            game.advance_vehicle_cabins();
        };
        let before = charge(&game);
        tick(&mut game);
        assert_eq!(charge(&game), before);
        assert!(game.vehicles.live[&1].saved.thermal_part_updates.is_empty());

        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.advance_vehicle_cabins();
        assert_eq!(game.vehicles.live[&1].saved.active_headlights.len(), headlights.len());
        game.vehicles.live.get_mut(&1).unwrap().engine = false;
        tick(&mut game);
        let after = charge(&game);
        assert_eq!(before - after, 5 * headlights.len() as i32);

        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.parts.get_mut(&headlights[0]).unwrap().item = None;
        tick(&mut game);
        assert_eq!(after - charge(&game), 5 * (headlights.len() as i32 - 1));
        assert_eq!(game.vehicles.live[&1].saved.cabin.temperature_delta(), 0.0);
    }

    #[test]
    fn thermal_cabin_charges_the_battery_and_accounts_for_heater_draw() {
        let run = |heater_on, initial| {
            let mut game = stock_vehicle_game();
            let battery = &mut game.vehicles.live.get_mut(&1).unwrap().saved.parts
                .get_mut("Battery").unwrap();
            let item = installed_item(battery).unwrap();
            battery.item = Some(game.inventory.catalog().with_item_uses(&item, initial)
                .unwrap().into_bytes());
            let car = game.vehicles.live.get_mut(&1).unwrap();
            car.seats[0] = 1;
            car.engine = true;
            if heater_on {
                game.vehicle_heater_command(1, &Command {
                    slot: 0,
                    module: "vehicle".into(),
                    verb: "toggleHeater".into(),
                    args: vec![
                        (Value::Text("on".into()), Value::Bool(true)),
                        (Value::Text("temp".into()), Value::Number(15.0)),
                    ],
                }, 1);
            }
            game.vehicles.known.entry(1).or_default().insert(1);
            game.outbox.clear();
            game.advance_vehicle_cabins();
            game.world_age += 1.01 / 60.0;
            game.advance_vehicle_cabins();
            let car = &game.vehicles.live[&1];
            let index = game.vehicles.content.scripts[&car.saved.script]
                .parts.iter().position(|part| part.name == "Battery").unwrap();
            let uses = installed_item(&car.saved.parts["Battery"])
                .unwrap().base_fields().unwrap().uses.unwrap();
            let packet = game.outbox.iter().find(|packet| packet.kind == PacketType::VehicleUpdate)
                .unwrap();
            let mut reader = Reader::new(&packet.payload[14..]);
            assert_eq!(reader.i16().unwrap(), vehicle::PART_USED_DELTA);
            assert_eq!(reader.i16().unwrap(), 9);
            assert_eq!(reader.u8().unwrap(), 1);
            assert_eq!(reader.i16().unwrap(), 5);
            assert_eq!(reader.u8().unwrap(), index as u8);
            assert_eq!(reader.f32().unwrap(), uses as f32 * 0.00001);
            assert_eq!(reader.u8().unwrap(), 0xff);
            assert_eq!(reader.u8().unwrap(), 0xff);
            reader.finish().unwrap();
            uses
        };
        assert_eq!(run(false, 50_499), 50_600);
        assert_eq!(run(true, 50_499), 50_593);
        // The Battery callback reaches 1.0 before the Heater callback.
        // Both endpoints round to 1.00 but stock still sends the final value.
        assert_eq!(run(true, 99_950), 99_993);
    }

    #[test]
    fn thermal_cabin_uses_stock_controls_vents_and_persists_part_data() {
        use nec_game::fixtures::store_with_failure_injection;
        use nec_proto::table;

        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_vehicle_game_with_store(store);
        let command = |target| Command {
            slot: 0,
            module: "vehicle".into(),
            verb: "toggleHeater".into(),
            args: vec![
                (Value::Text("on".into()), Value::Bool(true)),
                (Value::Text("temp".into()), Value::Number(target)),
            ],
        };
        game.outbox.clear();
        game.on_vehicle_command(1, &command(15.0), 1);
        assert!(game.outbox.is_empty()); // Near the car, outside every seat.
        game.vehicles.live.get_mut(&1).unwrap().seats[1] = 1;
        fail_next();
        game.on_vehicle_command(1, &command(15.0), 1);
        assert!(game.outbox.is_empty());
        game.on_vehicle_command(1, &command(15.0), 1);
        let out = game.outbox.last().unwrap();
        assert_eq!(out.kind, PacketType::VehicleUpdate);
        let cabin = game.vehicles.live[&1].saved.cabin;
        let heater = cabin.mod_data("Heater").unwrap();
        assert!(out
            .payload
            .windows(heater.len())
            .any(|window| window == heater));
        let heater = table::read(&mut Reader::new(&heater)).unwrap();
        assert_eq!(Value::get(&heater, "active"), Some(&Value::Bool(true)));
        assert_eq!(
            Value::get(&heater, "temperature"),
            Some(&Value::Number(15.0))
        );

        let tick = |game: &mut Game| {
            game.world_age += 1.01 / 60.0;
            game.advance_vehicle_cabins();
        };
        game.advance_vehicle_cabins();
        tick(&mut game);
        assert_eq!(game.seat_exposure(1).unwrap().temperature_delta, 0.0);
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        for _ in 0..100 {
            tick(&mut game);
        }
        assert_eq!(game.seat_exposure(1).unwrap().temperature_delta, 15.0);
        let window = game.vehicles.content.scripts["Base.CarNormal"]
            .parts
            .iter()
            .position(|part| part.name == "WindowFrontRight")
            .unwrap();
        let window_job = |open| Job {
            id: 1,
            part: Some(window),
            operation: Operation::Window(open),
            duration: 0,
        };
        game.finish_vehicle_action(1, window_job(true)).unwrap();
        tick(&mut game);
        assert!(game.seat_exposure(1).unwrap().temperature_delta < 15.0);
        game.on_vehicle_command(1, &command(-25.0), 1);
        for _ in 0..60 {
            tick(&mut game);
        }
        assert_eq!(game.seat_exposure(1).unwrap().temperature_delta, -5.0);
        game.finish_vehicle_action(1, window_job(false)).unwrap();
        for _ in 0..40 {
            tick(&mut game);
        }
        assert_eq!(game.seat_exposure(1).unwrap().temperature_delta, -25.0);
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[0] = 1;
        car.seats[1] = -1;
        let stop = Job { id: 1, part: None, operation: Operation::Stop, duration: 0 };
        fail_next();
        assert!(game.finish_vehicle_action(1, stop.clone()).is_err());
        assert!(game.vehicles.live[&1].engine);
        game.finish_vehicle_action(1, stop).unwrap();
        let car = &game.vehicles.live[&1];
        assert!(!car.engine);
        let heater_data = car.saved.cabin.mod_data("Heater").unwrap();
        let heater = table::read(&mut Reader::new(&heater_data)).unwrap();
        assert_eq!(Value::get(&heater, "active"), Some(&Value::Bool(false)));
        assert!(game.outbox.last().unwrap().payload.windows(heater_data.len())
            .any(|window| window == heater_data));
        let saved = &game.vehicles.live[&1].saved;
        let expected = saved.cabin;
        let expected_clock = saved.cabin_updated_at;
        assert_eq!(expected_clock, Some(game.world_age));
        let data = expected.mod_data("PassengerCompartment").unwrap();
        let mut parts = Vec::new();
        let script = &game.vehicles.content.scripts[&saved.script];
        part_sections(&mut parts, vehicle::PART_DATA, script, saved, None);
        assert!(parts.windows(data.len()).any(|window| window == data));
        game.set_vehicle_content(game.vehicles.content.clone(), game.vehicles.rules)
            .unwrap();
        assert_eq!(game.vehicles.live[&1].saved.cabin, expected);
        assert!(!game.vehicles.live[&1].engine);
        assert_eq!(game.vehicles.live[&1].last_cabin_update, expected_clock);
        game.vehicles.live.get_mut(&1).unwrap().seats[0] = 1;
        game.world_age += 0.6 / 60.0;
        game.advance_vehicle_cabins();
        assert_eq!(game.vehicles.live[&1].saved.cabin_updated_at, expected_clock);
        game.world_age += 0.6 / 60.0;
        game.advance_vehicle_cabins();
        assert_eq!(game.vehicles.live[&1].saved.cabin_updated_at, Some(game.world_age));
    }

    #[test]
    fn stock_pump_stop_keeps_only_earned_litres_and_rejects_a_stale_plan() {
        let mut game = stock_vehicle_game();
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let map = Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap());
        let pump = (10_638_i32..10_688)
            .flat_map(|x| (10_610_i32..10_648).map(move |y| (x, y)))
            .find_map(|(x, y)| {
                let chunk = map.chunk(x.div_euclid(8), y.div_euclid(8))?;
                let square = chunk.squares.iter().find(|square| {
                    i32::from(square.x) == x.rem_euclid(8)
                        && i32::from(square.y) == y.rem_euclid(8)
                        && square.z == 0
                })?;
                let index = square
                    .sprites
                    .iter()
                    .position(|&sprite| map.tiles().fuel_source(sprite).is_some())?;
                Some(ObjectRef {
                    x,
                    y,
                    z: 0,
                    index: index as i16,
                })
            })
            .expect("Gas2Go has a stock gas pump");
        game.set_world(map);
        let script = &game.vehicles.content.scripts["Base.CarNormal"];
        let [area_x, area_z, _, _] = script.areas["GasTank"];
        let standing = (pump.x as f32 + 0.5, pump.y as f32 + 0.5, 0.0);
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.position = [standing.0 - area_x, standing.1 - area_z, 0.0];
        car.saved.parts.get_mut("GasTank").unwrap().set_fuel(16.25);
        let (chunk_x, chunk_y) = car.chunk();
        game.positions.insert(1, standing);
        game.vehicle_chunk(1, chunk_x, chunk_y);
        game.tick_vehicles();
        game.sandbox.pump.minimum = 0.2;
        game.sandbox.pump.maximum = 0.2;
        game.sandbox.pump.empty_chance = 0;
        let supply = game.pump_source(pump, true).unwrap().supply.amount();
        let request = |id| {
            let mut bytes = vec![id, 1, 0, 0];
            put_utf(&mut bytes, "ISRefuelFromGasPump");
            put_utf(&mut bytes, "");
            put_i32(&mut bytes, 2);
            bytes.push(1);
            put_utf(&mut bytes, "part");
            bytes.push(11);
            put_i16(&mut bytes, 1);
            put_utf(&mut bytes, "GasTank");
            bytes.push(1);
            put_utf(&mut bytes, "fuelStation");
            bytes.extend([7, 1]);
            put_i16(&mut bytes, pump.index);
            put_i32(&mut bytes, pump.x);
            put_i32(&mut bytes, pump.y);
            bytes.push(pump.z as u8);
            bytes
        };
        let peer = "127.0.0.1:13829".parse().unwrap();
        let accept = |game: &mut Game, id| {
            game.on_net_timed_action(peer, 1, &request(id));
            assert_eq!(game.outbox.last().unwrap().payload[1], 2);
        };
        accept(&mut game, 7);
        game.on_general_action(1, &[7, 0, 0, 0]);
        assert_eq!(
            game.vehicles.live[&1].saved.parts["GasTank"].fuel,
            Some(16.25)
        );
        assert_eq!(
            game.pump_source(pump, false).unwrap().supply.amount(),
            supply
        );

        // Two independent players can plan against the same initial
        // tank. A second request by player 1 would stop action 8.
        game.prepare_character(2, "other", 0, &[], &[], &[]).unwrap();
        game.slots.insert(2, 0);
        game.positions.insert(2, standing);
        game.vehicle_chunk(2, chunk_x, chunk_y);
        game.tick_vehicles();
        accept(&mut game, 8);
        game.on_net_timed_action("127.0.0.1:13830".parse().unwrap(), 2, &request(9));
        assert_eq!(game.outbox.last().unwrap().payload[1], 2);
        assert!(game.timed.iter().any(|a| a.online_id == 2 && a.id == 9));
        game.skew_ms = 11_375;
        game.on_general_action(1, &[8, 0, 0, 0]);
        assert_eq!(
            game.vehicles.live[&1].saved.parts["GasTank"].fuel,
            Some(27.0)
        );
        let remaining = supply - 10.75 / LITRES_PER_PUMP_UNIT;
        assert_eq!(
            game.pump_source(pump, false).unwrap().supply.amount(),
            remaining
        );
        game.skew_ms = game.timed.iter().find(|a| a.online_id == 2 && a.id == 9).unwrap().due_ms;
        game.outbox.clear();
        game.tick();
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::NetTimedAction
                && message.target == Target::Player(2)
                && message.payload == nec_proto::timed_action::NetTimedAction::reject(9, 2).encode()
        }));
        assert_eq!(
            game.pump_source(pump, false).unwrap().supply.amount(),
            remaining
        );
        let bytes = game
            .inventory
            .store()
            .get(&Key::Meta(format!("{RECORD_PREFIX}1")))
            .unwrap();
        let durable: Saved = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(durable.parts["GasTank"].fuel, Some(27.0));

        let before = game.inventory.store().get(&pump::pump_key(pump)).unwrap();
        game.sandbox.pump.infinite = true;
        accept(&mut game, 10);
        game.skew_ms += 10_000;
        game.on_general_action(1, &[10, 0, 0, 0]);
        assert!(game.vehicles.live[&1].saved.parts["GasTank"].fuel.unwrap() > 27.0);
        assert_eq!(
            game.pump_source(pump, false).unwrap().supply,
            PumpSupply::Infinite
        );
        assert_eq!(
            game.inventory.store().get(&pump::pump_key(pump)).unwrap(),
            before
        );
        game.sandbox.pump.electricity_shut = -1;
        game.on_net_timed_action(peer, 1, &request(11));
        assert_eq!(game.outbox.last().unwrap().payload[1], 0);
        assert_eq!(
            game.inventory.store().get(&pump::pump_key(pump)).unwrap(),
            before
        );
    }

    #[test]
    fn stock_engine_repair_uses_skill_nested_parts_and_durable_xp_stamps() {
        let mut game = stock_vehicle_game();
        let script = &game.vehicles.content.scripts["Base.CarNormal"];
        assert_eq!(script.engine_repair_level, 4);
        let [x, z, _, _] = script.areas["Engine"];
        game.positions.insert(1, (11.5 + x, 10.5 + z, 0.0));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.parts.get_mut("EngineDoor").unwrap().door_open = true;
        car.saved.parts.get_mut("Engine").unwrap().condition = 95;
        let make = |name, id| {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            game.inventory.build_item(registry, id).unwrap()
        };
        let wrench = make("Base.Wrench", 205_001);
        let bag = make("Base.Bag_Schoolbag", 205_002);
        let mut nested = bag.bag().unwrap();
        nested.contents.items = (205_003..=205_006)
            .map(|id| make("Base.EngineParts", id))
            .collect();
        let bag = bag.with_bag(&nested).unwrap();
        let pack = ContainerId::PlayerInventory { player: 1 };
        let inner = ContainerId::InventoryContainer {
            player: 1,
            world_item_id: bag.id(),
        };
        for item in [&wrench, &bag] {
            game.inventory.insert_item(&pack, item.clone()).unwrap();
        }
        let request = |id| {
            let mut bytes = vec![id, 1, 0, 0];
            put_utf(&mut bytes, "ISRepairEngine");
            put_utf(&mut bytes, "");
            put_i32(&mut bytes, 2);
            bytes.push(1);
            put_utf(&mut bytes, "part");
            bytes.push(11);
            put_i16(&mut bytes, 1);
            put_utf(&mut bytes, "Engine");
            bytes.push(1);
            put_utf(&mut bytes, "item");
            bytes.push(6);
            ContainerId::PlayerInventory { player: 0 }.write(&mut bytes);
            put_i32(&mut bytes, wrench.id());
            bytes
        };
        let peer = "127.0.0.1:13829".parse().unwrap();
        game.on_net_timed_action(peer, 1, &request(1));
        assert_eq!(game.outbox.last().unwrap().payload[1], 0);
        game.bodies.get_mut(&1).unwrap().condition.mechanics_xp = 5_775.0;
        for id in [2, 3] {
            game.on_net_timed_action(peer, 1, &request(id));
            assert_eq!(game.outbox.last().unwrap().payload[1], 2);
        }
        game.skew_ms = 5_000;
        game.tick();
        assert_eq!(game.vehicles.live[&1].saved.parts["Engine"].condition, 95);
        game.skew_ms = 6_100;
        game.tick();
        assert_eq!(game.vehicles.live[&1].saved.parts["Engine"].condition, 100);
        assert_eq!(game.inventory.items_in(&inner).unwrap().len(), 1);
        assert!(game.inventory.items_in(&pack).unwrap().contains(&wrench));
        assert_eq!(game.bodies[&1].condition.mechanics_xp, 5_776.25);
        let profile = game.inventory.loaded_player_profile_key(1).unwrap();
        let saved =
            nec_proto::health::SavedProfile::decode(&game.inventory.store().get(&profile).unwrap())
                .unwrap();
        assert_eq!(saved.condition.mechanics_xp, 5_776.25);
        game.vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("Engine")
            .unwrap()
            .condition = 98;
        game.on_net_timed_action(peer, 1, &request(4));
        game.skew_ms = 12_200;
        game.tick();
        assert_eq!(game.vehicles.live[&1].saved.parts["Engine"].condition, 100);
        assert!(game.inventory.items_in(&inner).unwrap().is_empty());
        assert_eq!(game.bodies[&1].condition.mechanics_xp, 5_776.25);
    }

    #[test]
    fn corpse_round_trips_through_a_vehicle_seat_and_trunk() {
        use crate::game::corpse_drag::Job;
        use nec_proto::lifecycle::{DeadBody, default_visual};
        use nec_proto::table::{Command, Value};

        let mut game = stock_vehicle_game();
        let script = &game.vehicles.content.scripts["Base.CarNormal"];
        let container = |name| ContainerId::Vehicle {
            vehicle: 1,
            part: script.parts.iter().position(|part| part.name == name).unwrap() as i16,
            x: 11,
            y: 10,
            z: 0,
        };
        let seat = container("SeatFrontRight");
        let trunk = container("TruckBed");
        let [seat_x, seat_z, _, _] = script.areas["SeatFrontRight"];
        let [trunk_x, trunk_z, _, _] = script.areas["TruckBed"];
        let seat_pos = [11.5 + seat_z, 10.5 - seat_x, 0.0];
        let trunk_pos = [11.5 + trunk_z, 10.5 - trunk_x, 0.0];
        let car = game.vehicles.live.get_mut(&1).unwrap();
        let half = std::f32::consts::FRAC_1_SQRT_2;
        car.physics.quaternion = [0.0, half, 0.0, half];
        car.saved.parts.get_mut("DoorFrontRight").unwrap().door_open = true;
        car.saved.parts.get_mut("TrunkDoor").unwrap().door_open = true;
        game.positions.insert(1, seat_pos.into());

        let (square, identity) = game.next_corpse(seat_pos).unwrap();
        let mut contents = nec_proto::item::ItemContainerData::new("inventorymale", 8);
        let bandage = game.inventory.catalog().lookup("Base.Bandage").unwrap();
        contents.items.push(nec_proto::item::ItemRecord::fresh(bandage, 987654));
        let body = DeadBody {
            position: seat_pos, female: false, descriptor: None, was_zombie: true,
            persistent_outfit_id: 0, visual: &default_visual(), object_id: identity,
            container_id: 100, inventory: &contents, worn: &[], attached: &[],
            fall_on_front: false, angle: 0.0, death_time: 0.0, reanimate_time: -1.0,
        };
        game.inventory.add_corpse(square, &body, None).unwrap();
        game.finish_corpse_drag(1, Job::Grab(identity)).unwrap();
        let corpse_registry = game.inventory.catalog().lookup("Base.CorpseMale").unwrap();
        let occupied = nec_proto::item::ItemRecord::fresh(corpse_registry, 987655)
            .with_custom_weight(1.0).unwrap();
        game.inventory.insert_item(&seat, occupied).unwrap();
        assert!(game.finish_corpse_drag(1, Job::Store(seat.clone())).is_err());
        game.inventory.remove_item(&seat, 987655).unwrap();
        game.vehicles.live.get_mut(&1).unwrap().saved.parts
            .get_mut("DoorFrontRight").unwrap().door_open = false;
        assert!(game.finish_corpse_drag(1, Job::Store(seat.clone())).is_err());
        game.vehicles.live.get_mut(&1).unwrap().saved.parts
            .get_mut("DoorFrontRight").unwrap().door_open = true;
        let deposit = Command {
            slot: 0, module: "deadBody".into(), verb: "addBody".into(),
            args: vec![(Value::Text("id".into()), Value::Number(1.0))],
        };
        for (container, position) in [(seat, seat_pos), (trunk, trunk_pos)] {
            game.positions.insert(1, position.into());
            game.finish_corpse_drag(1, Job::Store(container.clone())).unwrap();
            game.positions.insert(1, (position[0], position[1] + 0.65, position[2]));
            game.on_corpse_deposit(1, &deposit);
            assert!(game.corpse_drags.is_empty());
            let items = game.inventory.items_in(&container).unwrap();
            let stored = items.iter().find(|item| item.byte_data().is_some()).unwrap();
            let (_, restored) = DeadBody::from_human_corpse_item(stored).unwrap();
            assert_eq!(restored.items[0].id(), 987654);
            game.positions.insert(1, position.into());
            game.finish_corpse_drag(1, Job::Retrieve(container.clone(), stored.id())).unwrap();
            assert!(game.inventory.items_in(&container).unwrap().iter().all(|item| item.id() != stored.id()));
        }
        game.finish_corpse_drag(1, Job::Drop).unwrap();
        assert!(game.corpse_drags.contains_key(&1));
        // A missing landing update must leave the body at the release site.
        game.positions.insert(1, (trunk_pos[0] + 8.0, trunk_pos[1], trunk_pos[2]));
        game.tick_corpse_throws(u64::MAX);
        assert!(game.corpse_drags.is_empty());
        let [x, y, z] = trunk_pos.map(|coordinate| coordinate.floor() as i32);
        assert_eq!(game.inventory.corpses_on(x, y, z), 1);
    }

    #[test]
    fn vehicle_storage_checks_script_seat_door_and_rotated_area_at_commit() {
        use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};

        let mut game = stock_vehicle_game();
        let script = &game.vehicles.content.scripts["Base.CarNormal"];
        let container = |name| ContainerId::Vehicle {
            vehicle: 1,
            part: script
                .parts
                .iter()
                .position(|part| part.name == name)
                .unwrap() as i16,
            x: 11,
            y: 10,
            z: 0,
        };
        let glove = container("GloveBox");
        let trunk = container("TruckBed");
        let seat = container("SeatFrontRight");
        let [glove_x, glove_z, _, _] = script.areas["SeatFrontRight"];
        let [trunk_x, trunk_z, _, _] = script.areas["TruckBed"];
        let at_glove = (11.5 + glove_z, 10.5 - glove_x, 0.0);
        let at_trunk = (11.5 + trunk_z, 10.5 - trunk_x, 0.0);
        let allow = |game: &Game, at, container| game.vehicles.container_allowed(1, at, container);

        for (container, at, other_area) in [
            (&trunk, at_trunk, at_glove),
            (&seat, at_glove, at_trunk),
        ] {
            let car = game.vehicles.live.get_mut(&1).unwrap();
            let half = std::f32::consts::FRAC_1_SQRT_2;
            car.physics.quaternion = [0.0, half, 0.0, half];
            for name in ["TrunkDoor", "DoorFrontRight"] {
                let door = car.saved.parts.get_mut(name).unwrap();
                assert!(door.item.is_some());
                door.door_open = false;
            }
            assert!(!allow(&game, Some(at), container));
            assert!(game.vehicles.pickup_still_allowed(1, Some(at), container));
            assert!(!game.vehicles.pickup_still_allowed(1, Some(other_area), container));
            assert!(!game.vehicles.pickup_still_allowed(1, None, container));
        }

        game.vehicles.live.get_mut(&1).unwrap().seats[0] = 1;
        assert!(allow(&game, None, &glove));
        assert!(allow(&game, None, &seat));
        assert!(!allow(&game, None, &trunk));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[0] = -1;
        car.seats[2] = 1;
        assert!(!allow(&game, None, &glove));

        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[2] = -1;
        let right = car.saved.parts.get_mut("DoorFrontRight").unwrap();
        assert!(right.item.is_some());
        right.door_open = true;
        let half = std::f32::consts::FRAC_1_SQRT_2;
        car.physics.quaternion = [0.0, half, 0.0, half];
        assert!(allow(&game, Some(at_glove), &glove));
        assert!(allow(&game, Some(at_glove), &seat));
        assert!(!allow(
            &game,
            Some((11.5 + glove_x, 10.5 + glove_z, 0.0)),
            &glove
        ));
        assert!(!allow(&game, Some(at_trunk), &trunk));
        game.vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("TrunkDoor")
            .unwrap()
            .door_open = true;
        assert!(allow(&game, Some(at_trunk), &trunk));
        let trunk_part = game
            .vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("TrunkDoor")
            .unwrap();
        trunk_part.door_open = false;
        trunk_part.item = None;
        assert!(allow(&game, Some(at_trunk), &trunk));

        let registry = game.inventory.catalog().lookup("Base.Bandage").unwrap();
        let item = game.inventory.build_item(registry, 210_001).unwrap();
        game.inventory.insert_item(&glove, item.clone()).unwrap();
        let previous = game.inventory.items_in(&glove).unwrap();
        game.positions.insert(1, at_glove);
        let bag = ContainerId::PlayerInventory { player: 1 };
        let request = ItemTransaction {
            id: 8,
            state: TransactionState::Request,
            player: 1,
            entries: vec![TransactionEntry {
                item_id: item.id(),
                source: glove.clone(),
                destination: bag.clone(),
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        game.outbox.clear();
        game.on_item_transaction("127.0.0.1:62210".parse().unwrap(), 1, &request.encode());
        assert!(game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::ItemTransaction
                && ItemTransaction::decode(&message.payload).unwrap().state
                    == TransactionState::Accept));
        game.vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("DoorFrontRight")
            .unwrap()
            .door_open = false;
        game.skew_ms = 20_000;
        game.tick();
        assert_eq!(game.inventory.items_in(&glove).unwrap(), previous);
        assert!(game.inventory.items_in(&bag).unwrap().is_empty());
    }

    #[test]
    fn storage_uses_authored_capacity_then_item_default_and_preserves_saved_overrides() {
        let mut game = stock_vehicle_game();
        let script = &game.vehicles.content.scripts["Base.CarNormal"];
        for (name, expected) in [("SeatFrontLeft", 20), ("GloveBox", 5)] {
            let index = script
                .parts
                .iter()
                .position(|part| part.name == name)
                .unwrap();
            let spec = &script.parts[index];
            assert!(!spec.container_condition_affects_capacity);
            let state = game
                .vehicles
                .live
                .get_mut(&1)
                .unwrap()
                .saved
                .parts
                .get_mut(name)
                .unwrap();
            let mut item = installed_item(state).unwrap();
            assert_eq!(item.base_fields().unwrap().max_capacity, Some(expected));
            item.set_max_capacity(7).unwrap();
            state.item = Some(item.into_bytes());
            state.initialize_storage(&game.inventory, spec);
            assert_eq!(state.storage_capacity(spec), Some(7));
            let mut item = installed_item(state).unwrap();
            item.set_max_capacity(-1).unwrap();
            state.item = Some(item.into_bytes());
            state.condition = 25;
            state.initialize_storage(&game.inventory, spec);
            assert_eq!(
                installed_item(state)
                    .unwrap()
                    .base_fields()
                    .unwrap()
                    .max_capacity,
                Some(expected)
            );
            assert_eq!(state.storage_capacity(spec), Some(expected));
            assert_eq!(
                game.inventory.vehicle_contents(1, index).unwrap().capacity,
                expected
            );
        }
    }

    #[test]
    fn trunk_capacity_is_sent_to_the_client_and_restored_for_saved_loot() {
        let original = stock_vehicle_game();
        let mut saved = original.vehicles.live[&1].saved.clone();
        let part = saved.parts.get_mut("TruckBed").unwrap();
        let mut item = installed_item(part).unwrap();
        item.set_max_capacity(-1).unwrap();
        part.item = Some(item.into_bytes());
        let mut legacy = ItemContainerData::new("TruckBed", 0);
        let registry = original.inventory.catalog().lookup("Base.Jack").unwrap();
        legacy
            .items
            .push(original.inventory.build_item(registry, 9_300_112).unwrap());
        let mut store = MemoryStore::new();
        nec_persist::Store::commit(
            &mut store,
            &[
                saved.write().unwrap(),
                StoreWrite::put(
                    Key::Meta(format!("m8:vehicle-container:{}:TruckBed", saved.durable)),
                    legacy.encode(),
                ),
            ],
        )
        .unwrap();
        let mut game = stock_vehicle_game_with_store(Box::new(store));
        let script = &game.vehicles.content.scripts["Base.CarNormal"];
        let trunk = script
            .parts
            .iter()
            .position(|part| part.name == "TruckBed")
            .unwrap();
        let full = game
            .outbox
            .iter()
            .find(|message| message.kind == PacketType::VehicleFullUpdate)
            .unwrap();
        let mut name = Vec::new();
        put_utf(&mut name, "TruckBed");
        let start = full
            .payload
            .windows(name.len())
            .position(|bytes| bytes == name)
            .unwrap();
        let mut wire = Reader::new(&full.payload[start..]);
        assert_eq!(wire.utf().unwrap(), "TruckBed");
        assert!(wire.bool().unwrap());
        wire.f32().unwrap(); // last update
        assert!(wire.bool().unwrap());
        let size = wire.i32().unwrap() as usize;
        let item = ItemRecord::from_bytes(wire.take(size).unwrap().to_vec()).unwrap();
        assert_eq!(item.base_fields().unwrap().max_capacity, Some(55));

        let loaded = game.inventory.vehicle_contents(1, trunk).unwrap();
        assert_eq!(loaded.capacity, 55);
        assert_eq!(loaded.items, legacy.items);

        game.vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("TruckBed")
            .unwrap()
            .condition = 50;
        game.broadcast_vehicle_delta(
            1,
            vehicle::PART_ITEM | vehicle::PART_CONDITION,
            0,
            Some(trunk),
        );
        assert_eq!(
            game.inventory.vehicle_contents(1, trunk).unwrap().capacity,
            33
        );
    }

    #[test]
    fn smoking_in_a_vehicle_needs_a_front_seat_lighter_and_charge() {
        let mut game = stock_vehicle_game();
        assert!(!game.vehicle_lighter_available(1));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[0] = 1;
        assert!(game.vehicle_lighter_available(1));

        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[0] = -1;
        car.seats[2] = 1;
        assert!(!game.vehicle_lighter_available(1));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[2] = -1;
        car.seats[1] = 1;
        assert!(game.vehicle_lighter_available(1));
        let set_lighter = |game: &mut Game, available: bool| {
            std::sync::Arc::get_mut(&mut game.vehicles.content)
                .unwrap().scripts.get_mut("Base.CarNormal").unwrap().lacks_lighter = !available;
        };
        set_lighter(&mut game, false);
        assert!(!game.vehicle_lighter_available(1));
        set_lighter(&mut game, true);
        fn battery(game: &mut Game) -> &mut PartState {
            game.vehicles.live.get_mut(&1).unwrap().saved.parts.get_mut("Battery").unwrap()
        }
        battery(&mut game).condition = 0;
        assert!(game.vehicle_lighter_available(1));
        let flat = installed_item(battery(&mut game)).unwrap().with_uses(0).unwrap();
        battery(&mut game).item = Some(flat.into_bytes());
        assert!(!game.vehicle_lighter_available(1));
        battery(&mut game).item = None;
        assert!(!game.vehicle_lighter_available(1));
    }

    #[test]
    fn temporary_owner_logout_allows_the_next_driver_to_start_and_move() {
        let mut game = stock_vehicle_game();
        game.prepare_character(2, "observer", 0, &[], &[], &[]).unwrap();
        game.slots.insert(2, 0);
        game.positions.insert(2, (11.0, 10.0, 0.0));
        game.vehicle_chunk(2, 1, 1);
        game.tick_vehicles();
        game.on_vehicle_packet(1, PacketType::VehicleCollide, &[0, 1, 0, 1, 1], 100);
        assert_eq!(game.vehicles.auth(1, 100), (1, 1));
        game.leave_vehicles(1);
        assert_eq!(game.vehicles.auth(1, 101), (0, -1));
        game.on_vehicle_packet(
            2, PacketType::VehicleEnter, &vehicle::seat_change(1, 0, 0, None), 102,
        );
        assert_eq!(game.vehicles.live[&1].driver(), Some(2));
        assert_eq!(game.vehicles.auth(1, 102), (0, -1));
        game.on_vehicle_command(
            2,
            &Command {
                slot: 0,
                module: "vehicle".into(),
                verb: "startEngine".into(),
                args: Vec::new(),
            },
            103,
        );
        assert!(game.vehicles.live[&1].starter.is_some());
        resolve_starter(&mut game);
        assert_eq!(game.vehicles.auth(1, 103), (3, 2));
        let mut frame = game.vehicles.live[&1].physics.clone();
        frame.position[1] += 0.45;
        frame.time = 303;
        game.on_vehicle_packet(2, PacketType::VehiclePhysicsReliable, &frame.encode(), 303);
        assert_eq!(game.vehicles.live[&1].position()[1], frame.position[1]);
    }

    #[test]
    fn stock_release_burst_and_late_physics_leave_parked_car_at_rest() {
        let mut game = game();
        for player in [1, 2] {
            game.player_ready(player, (11.5, 10.5, 0.0));
            game.vehicle_chunk(player, 1, 1);
        }
        game.tick_vehicles();
        let driver = game.vehicles.live.get_mut(&1).unwrap();
        driver.seats[0] = 1;
        driver.engine = true;
        driver.driver_control = true;

        // Stock capture 171210, frames 309, 345 and 484Ă˘â‚¬â€ś506, rebased to
        // vehicle 2 and driver 1. The client repeats release until it sees
        // the authority update. Frame 488 was already in flight.
        game.on_vehicle_packet(1, PacketType::VehicleCollide, &[0, 2, 0, 1, 1], 100);
        let mut frame = game.vehicles.live[&2].physics.clone();
        frame.time = 410;
        frame.position[1] += 0.12;
        frame.velocity = [0.0, 0.0, 0.4];
        frame.speed_kmh = 1.44;
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &frame.encode(), 410);
        assert_eq!(game.vehicles.auth(2, 1699), (1, 1));
        let settled = game.vehicles.live[&2].position();
        assert_eq!(settled[1], frame.position[1]);
        game.outbox.clear();
        let release = [0, 2, 255, 255, 0];
        game.on_vehicle_packet(1, PacketType::VehicleCollide, &release, 1699);
        let reset = game.vehicle_delta(2, vehicle::AUTHORIZATION, 1699, None).unwrap();
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::VehicleUpdate && m.payload == reset));
        game.outbox.clear();
        for now in [1709, 1719, 1729, 1739, 1750, 1760, 1771, 1781, 1792] {
            game.on_vehicle_packet(1, PacketType::VehicleCollide, &release, now);
            if now == 1719 {
                frame.time = now;
                frame.position[1] += 0.01;
                game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &frame.encode(), now);
            }
            assert_eq!(game.vehicles.auth(2, now), (0, -1));
            assert_eq!(game.vehicles.live[&2].position(), settled);
            assert!(game.vehicles.live[&2].still());
        }
        assert!(game.outbox.is_empty());
        assert_eq!(game.vehicles.auth(1, 1792), (3, 1));
    }

    #[test]
    fn driver_contact_can_arrive_before_the_physics_frame_crosses_five_tiles() {
        let mut game = game();
        game.vehicle_chunk(1, 1, 1);
        game.vehicle_chunk(2, 1, 1);
        game.tick_vehicles();
        let source = game.vehicles.live.get_mut(&1).unwrap();
        source.saved.position[1] = 9.98;
        source.physics.position[1] = 9.98;
        game.positions.insert(1, (11.5, 9.98, 0.0));
        let packet = [0, 2, 0, 1, 1];
        game.on_vehicle_packet(1, PacketType::VehicleCollide, &packet, 100);
        assert_eq!(game.vehicles.auth(2, 100), (0, -1));
        let source = game.vehicles.live.get_mut(&1).unwrap();
        source.seats[0] = 1;
        source.engine = true;
        source.driver_control = true;
        game.on_vehicle_packet(1, PacketType::VehicleCollide, &packet, 100);
        assert_eq!(game.vehicles.auth(2, 100), (1, 1));
        assert_eq!(game.vehicles.auth(1, 100), (3, 1));
    }

    #[test]
    fn livestock_trailer_uses_local_entry_distance_and_lead_allowance() {
        let mut game = stock_vehicle_game();
        assert!(!game.trailer_reaches_animal(1, (11, 10, 0), true));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.script = "Base.Trailer_Livestock".into();
        car.saved.position = [10642., 9458., 0.];
        car.physics.quaternion = [0., 0., 0., 1.];
        // Stock getAreaDist readings at the gate and on the approach.
        assert!(game.trailer_reaches_animal(1, (10642, 9455, 0), false)); // 0.89
        assert!(!game.trailer_reaches_animal(1, (10640, 9457, 0), false)); // 3.11
        assert!(game.trailer_reaches_animal(1, (10640, 9457, 0), true));
        assert!(!game.trailer_reaches_animal(1, (10640, 9459, 0), true)); // 5.11
        assert!(!game.trailer_reaches_animal(1, (10642, 9455, 1), true));
        game.vehicles.live.get_mut(&1).unwrap().physics.quaternion = [0., 1., 0., 0.];
        assert!(!game.trailer_reaches_animal(1, (10642, 9455, 0), true));
        assert!(game.trailer_reaches_animal(1, (10642, 9461, 0), false));
    }

    #[test]
    fn instant_vehicle_wash_consumes_only_this_side_and_rechecks_authorization() {
        let mut game = stock_vehicle_game();
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        let login = nec_proto::Login {
            username: "driver".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(1);
        game.console_command("setrole driver admin");
        game.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 13]);
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.blood = [12, 0, 7, 0];
        let area = game.vehicles.content.scripts["Base.CarNormal"].areas["Engine"];
        game.positions.insert(1, car.area_center(area).unwrap().into());
        let top = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        for id in 42..=45 {
            let bottle = game.inventory.build_item(registry, id).unwrap();
            let water = nec_proto::fluid::FluidContainer::filled(1.0, "BottlePlastic", "Water", 1.0).unwrap();
            game.inventory.insert_item(&top, water.write_item(&bottle).unwrap()).unwrap();
        }
        let args = vec![
            (Argument::Text("vehicle".into()), Argument::Vehicle(1)),
            (Argument::Text("id".into()), Argument::Text("Front".into())),
            (Argument::Text("area".into()), Argument::Text("Engine".into())),
        ];
        let mut job = game.prepare_vehicle_wash(1, &args).unwrap();
        job.duration = 20;
        game.on_role_packet(1, PacketType::Cheats, &[0; 6]);
        assert_eq!(game.advance_vehicle_wash(1, &job).unwrap(), Some(600));
        assert_eq!(game.vehicles.live[&1].saved.blood[0], 7);
        game.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 13]);
        assert_eq!(game.advance_vehicle_wash(1, &job).unwrap(), None);
        assert_eq!(game.vehicles.live[&1].saved.blood, [0, 0, 7, 0]);
        assert_eq!(game.advance_vehicle_wash(1, &job).unwrap(), None);
        let items = game.inventory.items_in(&top).unwrap();
        assert_eq!(items.iter().map(|item| game.inventory_fluid(item).unwrap().amount()).sum::<f32>(), 1.0);
    }

    #[test]
    fn native_vehicle_wash_spends_water_one_litre_at_a_time() {
        let mut game = stock_vehicle_game();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.blood = [10, 0, 0, 0];
        let area = game.vehicles.content.scripts["Base.CarNormal"].areas["Engine"];
        let [x, y, z] = car.area_center(area).unwrap();
        game.positions.insert(1, (x, y, z));
        let top = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        for id in [42, 43] {
            let bottle = game.inventory.build_item(registry, id).unwrap();
            let water = nec_proto::fluid::FluidContainer::filled(1.0, "BottlePlastic", "Water", 1.0).unwrap();
            game.inventory.insert_item(&top, water.write_item(&bottle).unwrap()).unwrap();
        }
        let args = vec![
            (Argument::Text("vehicle".into()), Argument::Vehicle(1)),
            (Argument::Text("id".into()), Argument::Text("Front".into())),
            (Argument::Text("area".into()), Argument::Text("Engine".into())),
        ];
        let job = game.prepare_vehicle_wash(1, &args).unwrap();
        assert_eq!(job.duration, -1);
        assert_eq!(game.advance_vehicle_wash(1, &job).unwrap(), Some(600));
        assert_eq!(game.vehicles.live[&1].saved.blood[0], 5);
        let items = game.inventory.items_in(&top).unwrap();
        for (id, amount) in [(42, 0.0), (43, 1.0)] {
            let item = items.iter().find(|item| item.id() == id).unwrap();
            assert_eq!(game.inventory_fluid(item).unwrap().amount(), amount);
        }
        assert_eq!(game.advance_vehicle_wash(1, &job).unwrap(), None);
        assert_eq!(game.vehicles.live[&1].saved.blood[0], 0);
        let items = game.inventory.items_in(&top).unwrap();
        assert!(items.iter().all(|item| game.inventory_fluid(item).unwrap().amount() == 0.0));
    }

    #[test]
    fn wash_combines_carried_and_nested_water_but_leaves_subminimum_bottles() {
        let mut game = stock_vehicle_game();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.blood = [10, 0, 0, 0];
        let area = game.vehicles.content.scripts["Base.CarNormal"].areas["Engine"];
        game.positions.insert(1, car.area_center(area).unwrap().into());
        let root = ContainerId::PlayerInventory { player: 1 };
        let bag = ContainerId::InventoryContainer { player: 1, world_item_id: 50 };
        let pack = game.inventory.catalog().lookup("Base.Bag_Schoolbag").unwrap();
        let pack = game.inventory.build_item(pack, 50).unwrap();
        game.inventory.insert_item(&root, pack).unwrap();
        let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        for (container, id, kind, amount) in [
            (&root, 51, "Water", 0.4), (&bag, 52, "TaintedWater", 0.6),
            (&bag, 53, "Water", 0.09),
        ] {
            let item = game.inventory.build_item(registry, id).unwrap();
            let fluid = nec_proto::fluid::FluidContainer::filled(1.0, "BottlePlastic", kind, amount).unwrap();
            game.inventory.insert_item(container, fluid.write_item(&item).unwrap()).unwrap();
        }
        let args = vec![
            (Argument::Text("vehicle".into()), Argument::Vehicle(1)),
            (Argument::Text("id".into()), Argument::Text("Front".into())),
            (Argument::Text("area".into()), Argument::Text("Engine".into())),
        ];
        let wash = game.prepare_vehicle_wash(1, &args).unwrap();
        assert_eq!(game.advance_vehicle_wash(1, &wash).unwrap(), None);
        assert!(game.prepare_vehicle_wash(1, &args).is_err());
        assert_eq!(game.vehicles.live[&1].saved.blood[0], 5);
        for (container, id, expected) in [(&root, 51, 0.0), (&bag, 52, 0.0), (&bag, 53, 0.09)] {
            let items = game.inventory.items_in(container).unwrap();
            let item = items.iter().find(|it| it.id() == id).unwrap();
            assert!((game.inventory_fluid(item).unwrap().amount() - expected).abs() < 0.00001);
        }
    }

    #[test]
    fn vehicle_blood_survives_reload_and_is_sent_in_full_and_property_updates() {
        let mut game = stock_vehicle_game();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.blood = [10, 0, 25, 0];
        let write = car.saved.write().unwrap();
        game.inventory.store_mut().commit(&[write]).unwrap();
        let content = game.vehicles.content.clone();
        game.set_vehicle_content(content, VehicleRules::default()).unwrap();
        game.vehicles.loaded.clear();
        game.vehicles.known.clear();
        game.outbox.clear();
        game.vehicle_chunk(1, 1, 1);
        game.tick_vehicles();
        let car = &game.vehicles.live[&1];
        assert_eq!(car.saved.blood, [10, 0, 25, 0]);
        let blood_entries = b"\x02\x00\x05Front\x0a\x00\x04Left\x19";
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::VehicleFullUpdate
                && message.payload.windows(blood_entries.len()).any(|row| row == blood_entries)
        }));
        let mut intensities = Vec::new();
        for value in [0.1, 0.0, 0.25, 0.0] {
            put_f32(&mut intensities, value);
        }
        let delta = game.vehicle_delta(1, vehicle::PROPERTIES, 0, None).unwrap();
        assert!(delta.windows(intensities.len()).any(|row| row == intensities));
    }

    #[test]
    fn outside_unlock_without_a_key_requires_access_through_that_doors_window() {
        let mut game = stock_vehicle_game();
        let part = game.vehicles.content.scripts["Base.CarNormal"].parts.iter()
            .position(|part| part.name == "DoorFrontLeft").unwrap();
        let unlock = Job { id: 1, part: Some(part), operation: Operation::Lock(false), duration: 20 };
        let parts = &mut game.vehicles.live.get_mut(&1).unwrap().saved.parts;
        parts.get_mut("DoorFrontLeft").unwrap().door_locked = true;
        parts.get_mut("WindowFrontRight").unwrap().window_open = true;
        assert!(game.finish_vehicle_action(1, unlock.clone()).is_err());
        game.vehicles.live.get_mut(&1).unwrap().saved.parts.get_mut("WindowFrontLeft")
            .unwrap().window_open = true;
        game.finish_vehicle_action(1, unlock).unwrap();
        assert!(!game.vehicles.live[&1].saved.parts["DoorFrontLeft"].door_locked);
    }

    #[test]
    fn dashboard_lock_updates_passenger_doors_and_preserves_a_broken_lock() {
        let mut game = stock_vehicle_game();
        let request = |locked: bool| {
            let mut arguments = Vec::new();
            put_i32(&mut arguments, 2);
            arguments.push(1);
            put_utf(&mut arguments, "vehicle");
            arguments.push(12);
            put_i16(&mut arguments, 1);
            arguments.push(1);
            put_utf(&mut arguments, "locked");
            arguments.extend([5, u8::from(locked)]);
            TimedRequest {
                kind: "ISLockDoors".into(),
                name: String::new(),
                object: None,
                equip: None,
                wear_item: None,
                lock: None,
                health: None,
                arguments,
            }
        };
        assert!(game.prepare_vehicle_action(1, &request(true)).is_err());
        game.on_vehicle_packet(
            1,
            PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None),
            100,
        );
        let right = game.vehicles.live.get_mut(&1).unwrap()
            .saved.parts.get_mut("DoorFrontRight").unwrap();
        right.lock_broken = true;
        right.door_locked = false;
        for locked in [true, false] {
            let job = game.prepare_vehicle_action(1, &request(locked)).unwrap();
            assert_eq!(job.duration, 200);
            game.finish_vehicle_action(1, job).unwrap();
            let parts = &game.vehicles.live[&1].saved.parts;
            assert_eq!(parts["DoorFrontLeft"].door_locked, locked);
            assert!(!parts["DoorFrontRight"].door_locked);
        }
    }

    fn resolve_starter(game: &mut Game) {
        for _ in 0..20 {
            let Some(s) = game.vehicles.live[&1].starter else { return };
            game.advance_starters(s.until);
            let car = &game.vehicles.live[&1];
            assert!(!car.engine && !car.driver_control);
            assert_eq!(car.starter.unwrap().state, s.state);
            game.advance_starters(s.until + 1);
            if let Some(next) = game.vehicles.live[&1].starter {
                let delay = match next.state {
                    ENGINE_RETRY => 2000,
                    ENGINE_STARTING_SUCCESS => 1500,
                    ENGINE_STARTING => 100,
                    _ => unreachable!(),
                };
                assert_eq!(next.until - s.until - 1, delay);
            }
        }
        panic!("engine stuck starting");
    }

    #[test]
    fn starter_debits_once_and_checks_charge_again_after_cranking() {
        let mut game = stock_vehicle_game();
        game.on_vehicle_packet(
            1,
            PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None),
            100,
        );
        let start = Job { id: 1, part: None, operation: Operation::Start, duration: 0 };
        let battery = game.vehicles.live.get_mut(&1).unwrap().saved.parts.get_mut("Battery").unwrap();
        let installed = battery.item.take();
        assert!(game.finish_vehicle_action(1, start.clone()).is_err());
        let car = game.vehicles.live.get_mut(&1).unwrap();
        assert!(!car.engine && car.starter_failure_until.is_none());
        car.saved.parts.get_mut("Battery").unwrap().item = installed;
        for (before, remaining, runs) in [
            (0, 0, false), (1, 0, false), (2_499, 0, false), (2_500, 0, false),
            (2_501, 1, false), (9_999, 7_499, false), (10_000, 7_500, false),
            (10_001, 7_501, false), (12_499, 9_999, false), (12_501, 10_001, true),
        ] {
            let battery = game.vehicles.live.get_mut(&1).unwrap()
                .saved.parts.get_mut("Battery").unwrap();
            battery.condition = 0;
            let item = installed_item(battery).unwrap().with_uses(before).unwrap();
            battery.item = Some(item.into_bytes());
            game.vehicles.known.entry(1).or_default().insert(1);
            game.outbox.clear();
            if runs {
                game.vehicles.live.get_mut(&1).unwrap().saved.engine_quality = 1;
                game.vehicles.rules.easy = true;
            }
            game.finish_vehicle_action(1, start.clone()).unwrap();
            if before > 10_000 {
                assert!(game.finish_vehicle_action(1, start.clone()).is_err());
                if runs {
                    let until = game.vehicles.live[&1].starter.unwrap().until;
                    game.advance_starters(until + 1);
                    let retry = game.vehicles.live[&1].starter.unwrap();
                    assert_eq!((retry.state, retry.until), (ENGINE_RETRY, until + 2001));
                    game.vehicles.live.get_mut(&1).unwrap().saved.engine_quality = 100;
                }
                resolve_starter(&mut game);
            }
            let states: Vec<_> = game.outbox.iter()
                .filter(|m| m.kind == PacketType::VehicleUpdate)
                .filter(|m| Reader::new(&m.payload[14..]).i16().unwrap() & vehicle::ENGINE != 0)
                .map(|m| m.payload[18])
                .collect();
            if runs {
                assert!(states.starts_with(&[1, 2, 1]) && states.ends_with(&[3, 5]));
            } else if before > 10_000 {
                assert_eq!(states, [1, ENGINE_STARTING_FAILED]);
            } else {
                assert_eq!(states, [ENGINE_STARTING_FAILED]);
            }
            let car = &game.vehicles.live[&1];
            assert_eq!(car.engine, runs);
            assert_eq!(
                installed_item(&car.saved.parts["Battery"]).unwrap()
                    .base_fields().unwrap().uses.unwrap_or(1),
                remaining,
            );
            assert_eq!(car.driver_control, runs);
            assert_eq!(car.starter_failure_until.is_some(), !runs);
            if !runs {
                let delta = game.vehicle_delta(1, vehicle::ENGINE, 0, None).unwrap();
                assert_eq!(delta[18], ENGINE_STARTING_FAILED);
                assert_eq!(delta[31], ENGINE_NO_POWER);
                assert!(game.finish_vehicle_action(1, start.clone()).is_err());
                game.vehicles.live.get_mut(&1).unwrap().starter_failure_until = Some(0);
                game.tick_vehicles();
                assert!(game.vehicles.live[&1].starter_failure_until.is_none());
            }
        }
    }

    #[test]
    fn installed_car_uses_its_battery_and_tank_and_consumes_fuel_on_part_updates() {
        let mut game = stock_vehicle_game();
        let car_script = &game.vehicles.content.scripts["Base.CarNormal"];
        assert_eq!(car_script.parts.iter().filter(|part| part.light).count(), 4);
        let battery = car_script
            .parts
            .iter()
            .find(|part| part.name == "Battery")
            .unwrap();
        assert_eq!(battery.items, ["Base.CarBattery1"]);
        assert_eq!(
            battery.install.as_ref().unwrap().tools[0].tag.as_deref(),
            Some("base:screwdriver")
        );
        assert_eq!(
            game.vehicles.content.scripts["Base.Trailer_Livestock"].animal_capacity,
            500.0
        );
        let car = &game.vehicles.live[&1];
        assert_eq!(car.saved.position[2], 0.0);
        assert!((car.physics.position[2] - 0.33306).abs() < 0.00001);
        assert!(car
            .physics
            .wheels
            .iter()
            .all(|wheel| (wheel[3] - 0.364).abs() < 0.00001));
        let battery_uses = |game: &Game| {
            installed_item(&game.vehicles.live[&1].saved.parts["Battery"])
                .unwrap()
                .base_fields()
                .unwrap()
                .uses
                .unwrap()
        };
        let before = battery_uses(&game);
        assert!(game.vehicles.live[&1].saved.parts["Engine"].item.is_none());
        let fuel_before = game.vehicles.live[&1].saved.parts["GasTank"].fuel.unwrap();
        assert!(fuel_before > 30.0);
        let full = game
            .outbox
            .iter()
            .find(|message| message.kind == PacketType::VehicleFullUpdate)
            .unwrap();
        let height = f32::from_be_bytes(full.payload[10..14].try_into().unwrap());
        assert!((height - 0.33306).abs() < 0.00001);
        let mut tank_name = Vec::new();
        put_utf(&mut tank_name, "GasTank");
        let tank_start = full
            .payload
            .windows(tank_name.len())
            .position(|bytes| bytes == tank_name)
            .unwrap();
        let mut stock = Reader::new(&full.payload[tank_start..]);
        assert_eq!(stock.utf().unwrap(), "GasTank");
        assert!(stock.bool().unwrap());
        stock.f32().unwrap(); // last update
        assert!(stock.bool().unwrap());
        let item_size = stock.i32().unwrap() as usize;
        let tank_item = ItemRecord::from_bytes(stock.take(item_size).unwrap().to_vec()).unwrap();
        let capacity = tank_item.base_fields().unwrap();
        assert_eq!(capacity.item_capacity, Some(fuel_before));
        assert_eq!(capacity.max_capacity, Some(39));
        assert!(!stock.bool().unwrap()); // no inventory container
        assert!(stock.bool().unwrap()); // fuel mod data
        assert_eq!(stock.i32().unwrap(), 1);
        assert_eq!(stock.u8().unwrap(), 0);
        assert_eq!(stock.utf().unwrap(), "contentAmount");
        assert_eq!(stock.u8().unwrap(), 1);
        assert_eq!(stock.f64().unwrap(), f64::from(fuel_before));
        game.on_vehicle_packet(
            1,
            PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None),
            100,
        );
        assert_eq!(game.vehicles.auth(1, 100), (0, -1));
        game.on_vehicle_command(
            1,
            &Command {
                slot: 0,
                module: "vehicle".into(),
                verb: "startEngine".into(),
                args: Vec::new(),
            },
            100,
        );
        assert!(game.vehicles.live[&1].starter.is_some());
        resolve_starter(&mut game);
        assert!(game.vehicles.live[&1].engine);
        assert_eq!(game.vehicles.auth(1, 100), (3, 1));
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::VehicleUpdate
                && i16::from_be_bytes(message.payload[14..16].try_into().unwrap())
                    & (vehicle::ENGINE | vehicle::AUTHORIZATION)
                    == (vehicle::ENGINE | vehicle::AUTHORIZATION)
        }));
        assert!(battery_uses(&game) < before);
        game.outbox.clear();
        game.on_vehicle_command(
            1,
            &Command {
                slot: 0,
                module: "vehicle".into(),
                verb: "setHeadlightsOn".into(),
                args: vec![(Value::Text("on".into()), Value::Bool(true))],
            },
            110,
        );
        let light_delta = game
            .outbox
            .iter()
            .find(|message| {
                message.kind == PacketType::VehicleUpdate
                    && i16::from_be_bytes(message.payload[14..16].try_into().unwrap())
                        == vehicle::LIGHTS
            })
            .expect("a successful headlight action writes a native light section");
        assert_eq!(&light_delta.payload[18..21], &[1, 0, 4]);
        assert_eq!(light_delta.payload.len(), 26);
        assert_eq!(&light_delta.payload[21..25], &[0, 0, 0, 0]);
        game.outbox.clear();
        game.advance_vehicle_cabins();
        let light_delta = game.outbox.iter()
            .find(|message| message.kind == PacketType::VehicleUpdate
                && i16::from_be_bytes(message.payload[14..16].try_into().unwrap()) == vehicle::LIGHTS)
            .expect("the running car activates its bulbs in the part update");
        assert_eq!(&light_delta.payload[21..25], &[1, 1, 1, 1]);
        game.outbox.clear();
        game.send_vehicle_full(1, 1, 110);
        let mut updates = game.outbox.iter();
        assert_eq!(updates.next().unwrap().kind, PacketType::VehicleFullUpdate);
        let light_snapshot = updates.next().unwrap();
        assert_eq!(light_snapshot.kind, PacketType::VehicleUpdate);
        assert_eq!(&light_snapshot.payload[18..25], &[1, 0, 4, 1, 1, 1, 1]);
        game.tick_vehicle_audio(1_000);
        let audio = game
            .outbox
            .iter()
            .find(|message| message.kind == PacketType::VehicleSoundAddVehicle)
            .unwrap();
        let mut stock = Reader::new(&audio.payload);
        assert_eq!(stock.i16().unwrap(), 1);
        assert_eq!(stock.utf().unwrap(), "Base.CarNormal");
        let mut motion = game.vehicles.live[&1].physics.clone();
        motion.time = 120;
        motion.position[0] += 1.0;
        motion.engine_speed = 2_500.0;
        motion.transmission = 2;
        motion.speed_kmh = 20.0;
        let settled_height = 0.3015289;
        let settled_suspension = [0.33533224, 0.33533224, 0.3304191, 0.3304191];
        motion.position[2] = settled_height;
        for (wheel, suspension) in motion.wheels.iter_mut().zip(settled_suspension) {
            wheel[3] = suspension;
        }
        game.on_vehicle_packet(
            1,
            PacketType::VehiclePhysicsUnreliable,
            &motion.encode(),
            120,
        );
        assert_eq!(game.vehicles.live[&1].saved.parts["GasTank"].fuel, Some(fuel_before));
        game.world_age += 1.01 / 60.0;
        game.advance_vehicle_cabins();
        assert!(game.vehicles.live[&1].saved.parts["GasTank"].fuel.unwrap() < fuel_before);
        // Park before switching off and repairing the hood.
        motion.time = 240;
        motion.speed_kmh = 0.0;
        motion.transmission = 1;
        motion.engine_speed = 750.0;
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &motion.encode(), 240);
        assert!(game.vehicles.live[&1].still());
        let durable: Saved = serde_json::from_slice(
            &game
                .inventory
                .store()
                .get(&Key::Meta(format!("{RECORD_PREFIX}1")))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            durable.parts["GasTank"].fuel,
            game.vehicles.live[&1].saved.parts["GasTank"].fuel
        );
        assert_eq!(durable.position[2], 0.0);
        assert_eq!(durable.physics_height, Some(settled_height));
        assert_eq!(durable.wheel_suspension, settled_suspension);
        assert_eq!(
            installed_item(&durable.parts["GasTank"])
                .unwrap()
                .base_fields()
                .unwrap()
                .item_capacity,
            durable.parts["GasTank"].fuel,
        );
        game.finish_vehicle_action(
            1,
            Job {
                id: 1,
                part: None,
                operation: Operation::Stop,
                duration: 0,
            },
        )
        .unwrap();
        let script = &game.vehicles.content.scripts["Base.CarNormal"];
        let hood = script
            .parts
            .iter()
            .position(|part| part.name == "EngineDoor")
            .unwrap();
        game.vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("EngineDoor")
            .unwrap()
            .condition = 50;
        let repair = Job {
            id: 1,
            part: Some(hood),
            operation: Operation::Fix(1, 0),
            duration: 1_200,
        };
        assert!(game.finish_vehicle_action(1, repair.clone()).is_err());
        let possessions = ContainerId::PlayerInventory { player: 1 };
        for (name, count) in [("Base.SheetMetal", 1), ("Base.Screws", 8)] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            for _ in 0..count {
                let id = game.inventory.allocate_container_id();
                let item = game.inventory.build_item(registry, id).unwrap();
                game.inventory.insert_item(&possessions, item).unwrap();
            }
        }
        // One level above the requirement gives zero failure risk on
        // the first repair and restores 27.5% of the missing condition.
        game.bodies.get_mut(&1).unwrap().condition.set_skill_level("Mechanics", 3);
        game.finish_vehicle_action(1, repair).unwrap();
        let hood = &game.vehicles.live[&1].saved.parts["EngineDoor"];
        assert_eq!(hood.condition, 64);
        assert_eq!(installed_item(hood).unwrap().repairs(), Some(1));
        assert!(game.inventory.items_in(&possessions).unwrap().is_empty());

        let tank = game.vehicles.content.scripts["Base.CarNormal"]
            .parts
            .iter()
            .position(|part| part.name == "GasTank")
            .unwrap();
        game.vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("GasTank")
            .unwrap()
            .set_fuel(36.0);
        let can_id = game.inventory.allocate_container_id();
        let can = game.inventory.catalog().lookup("Base.PetrolCan").unwrap();
        let can = game.inventory.build_item(can, can_id).unwrap();
        assert!(nec_proto::fluid::FluidContainer::from_item(&can).is_none());
        game.inventory.insert_item(&possessions, can).unwrap();
        let move_fuel = |fill| Job {
            id: 1,
            part: Some(tank),
            operation: Operation::Fuel {
                item: (possessions.clone(), can_id),
                fill,
                litres: 1.0,
            },
            duration: 500,
        };
        game.outbox.clear();
        game.finish_vehicle_action(1, move_fuel(true)).unwrap();
        let can = game.own_inventory_item(1, &possessions, can_id).unwrap();
        assert_eq!(game.inventory_fluid(&can).unwrap().amount(), 9.0);
        assert_eq!(
            game.vehicles.live[&1].saved.parts["GasTank"].fuel,
            Some(37.0)
        );
        game.finish_vehicle_action(1, move_fuel(false)).unwrap();
        assert_eq!(game.outbox.iter().filter(|m| m.target == Target::Player(1)
            && m.kind == PacketType::SyncItemFields).count(), 2);
        assert!(!game.outbox.iter().any(|m| m.kind == PacketType::ReplaceInventoryItemInContainer));
        let can = game.own_inventory_item(1, &possessions, can_id).unwrap();
        assert_eq!(game.inventory_fluid(&can).unwrap().amount(), 10.0);
        assert_eq!(
            game.vehicles.live[&1].saved.parts["GasTank"].fuel,
            Some(36.0)
        );

        let mut legacy = game.vehicles.live[&1].saved.clone();
        let legacy_tank = legacy.parts.get_mut("GasTank").unwrap();
        let saved_fuel = legacy_tank.fuel;
        let mut legacy_item = installed_item(legacy_tank).unwrap();
        legacy_item.set_max_capacity(-1).unwrap();
        legacy_item.set_item_capacity(-1.0).unwrap();
        legacy_tank.item = Some(legacy_item.into_bytes());
        game.inventory
            .store_mut()
            .commit(&[legacy.write().unwrap()])
            .unwrap();
        let content = game.vehicles.content.clone();
        game.set_vehicle_content(content, VehicleRules::default())
            .unwrap();
        let reloaded = installed_item(&game.vehicles.live[&1].saved.parts["GasTank"]).unwrap();
        let physics = &game.vehicles.live[&1].physics;
        assert_eq!(physics.position[2], settled_height);
        assert!(physics
            .wheels
            .iter()
            .zip(settled_suspension)
            .all(|(wheel, suspension)| wheel[3] == suspension));
        let capacity = reloaded.base_fields().unwrap();
        assert_eq!(capacity.max_capacity, Some(39));
        assert_eq!(capacity.item_capacity, saved_fuel);
    }

    #[test]
    fn late_network_cycle_sheds_only_queued_physics_and_next_cycle_relays_fresh_motion() {
        let mut game = game();
        game.vehicle_chunk(1, 1, 1);
        game.vehicle_chunk(2, 1, 1);
        game.tick_vehicles();
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.on_vehicle_packet(1, PacketType::VehicleEnter, &vehicle::seat_change(1, 0, 0, None), 0);
        game.outbox.clear();
        let mut motion = game.vehicles.live[&1].physics.clone();
        // drain_physics validates freshness against the process clock even in tests.
        motion.time = crate::server_nanos() / 1_000_000;
        motion.position[0] += 2.;
        game.queue_physics(1, PacketType::VehiclePhysicsReliable, &motion.encode());
        game.drain_physics(|| std::time::Duration::from_millis(71));
        assert_eq!(game.vehicles.live[&1].position()[0], 11.5);
        assert_eq!(game.vehicles.live[&1].seats, [1, -1]);
        motion.time = crate::server_nanos() / 1_000_000;
        motion.position[0] += 1.;
        game.queue_physics(1, PacketType::VehiclePhysicsUnreliable, &motion.encode());
        game.drain_physics(|| std::time::Duration::from_millis(70));
        assert_eq!(game.vehicles.live[&1].position()[0], 14.5);
        let relays: Vec<_> = game.outbox.iter().filter(|row| matches!(row.kind,
            PacketType::VehiclePhysicsReliable | PacketType::VehiclePhysicsUnreliable)).collect();
        assert_eq!(relays.len(), 1);
        assert_eq!(relays[0].target, Target::Player(2));
        assert_eq!(relays[0].kind, PacketType::VehiclePhysicsUnreliable);
    }

    #[test]
    fn vehicle_audio_follows_stock_xy_ranges_and_forgets_inactive_sources() {
        let mut game = installed_vehicle("Base.CarLightsPolice", Box::new(MemoryStore::new()));
        assert!(vehicle_has_battery_charge(&game.vehicles.live[&1].saved));
        let [x, y, _] = game.vehicles.live[&1].position();
        let mut now = 0;
        for (case, radius) in [
            ("backup", 150.0), ("engine", 200.0), ("starter", 200.0),
            ("horn", 500.0), ("siren", 500.0), ("alarm", 500.0),
        ] {
            let car = game.vehicles.live.get_mut(&1).unwrap();
            car.backup_beep = case == "backup";
            car.engine = matches!(case, "engine" | "horn");
            car.starter_failure_until = (case == "starter").then_some(i64::MAX);
            car.horn = case == "horn";
            car.saved.siren = u8::from(case == "siren");
            car.saved.alarm_started = (case == "alarm").then_some(game.world_age);
            for (dx, dy, kind) in [
                (radius, -radius, PacketType::VehicleSoundAddVehicle),
                (radius + 0.25, 0.0, PacketType::VehicleSoundRemoveVehicle),
                (-radius, radius, PacketType::VehicleSoundAddVehicle),
                (0.0, -radius - 0.25, PacketType::VehicleSoundRemoveVehicle),
            ] {
                game.positions.insert(2, (x + dx, y + dy, 4.0));
                game.outbox.clear();
                now += 400;
                game.tick_vehicle_audio(now);
                assert!(game.outbox.iter().any(|m| m.target == Target::Player(2)
                    && m.kind == kind && m.payload.starts_with(&1_i16.to_be_bytes())),
                    "{case} {dx} {dy} {kind:?}");
            }
        }
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.alarm_started = None;
        game.outbox.clear();
        game.tick_vehicle_audio(now + 400);
        assert!(game.outbox.iter().any(|m| m.target == Target::Player(1)
            && m.kind == PacketType::VehicleSoundRemoveVehicle));
    }

    #[test]
    fn running_vehicle_door_warning_requires_an_installed_open_passenger_door() {
        let mut game = stock_vehicle_game();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.engine = true;
        car.saved.parts.get_mut("TrunkDoor").unwrap().door_open = true;
        for (now, open, installed, expected) in [
            (400, false, true, false), (800, true, true, true), (1200, true, false, false),
        ] {
            let door = game.vehicles.live.get_mut(&1).unwrap().saved.parts.get_mut("DoorFrontLeft").unwrap();
            door.door_open = open;
            if !installed {
                door.item = None;
            }
            game.outbox.clear();
            game.tick_vehicle_audio(now);
            let msg = game.outbox.iter().find(|m| matches!(m.kind,
                PacketType::VehicleSoundAddVehicle | PacketType::VehicleSoundUpdateVehicle)).unwrap();
            let mut reader = Reader::new(&msg.payload);
            assert_eq!(reader.i16().unwrap(), 1);
            if msg.kind == PacketType::VehicleSoundAddVehicle {
                reader.utf().unwrap();
            } else {
                reader.i16().unwrap();
            }
            reader.take(13).unwrap();
            assert_eq!(reader.i16().unwrap() & 8 != 0, expected);
        }
    }

    #[test]
    fn horn_start_sends_one_native_noise_per_nearby_listener() {
        let mut game = stock_vehicle_game();
        game.on_vehicle_packet(1, PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None), 100);
        game.positions.insert(2, (11.0, 21.0, 0.0));
        game.positions.insert(3, (11.0, 170.0, 0.0));
        for (actor, state, expected) in [(2, "start", 0), (1, "start", 2), (1, "stop", 0),
                                          (1, "start", 2), (1, "unknown", 0)] {
            game.outbox.clear();
            let cmd = Command {
                slot: 0,
                module: "vehicle".into(),
                verb: "onHorn".into(),
                args: vec![(Value::Text("state".into()), Value::Text(state.into()))],
            };
            game.on_vehicle_command(actor, &cmd, 200);
            let events: Vec<_> = game.outbox.iter()
                .filter(|m| m.kind == PacketType::WorldSoundPacket).collect();
            assert_eq!(events.len(), expected);
            if expected > 0 {
                for id in [1, 2] {
                    let event = events.iter().find(|m| m.target == Target::Player(id)).unwrap();
                    let b = &event.payload;
                    assert_eq!(&b[..12], &[0,0,0,11, 0,0,0,10, 0,0,0,0]);
                    assert_eq!(&b[12..20], &[0,0,0,150, 0,0,0,150]);
                    assert_eq!(&b[20..], &[0, 0,0,0,0, 63,128,0,0, 0,0,1,1, 255,255,0]);
                }
            }
        }
    }

    #[test]
    fn native_vehicle_signal_commands_accept_start_and_stop_text() {
        let mut game = stock_vehicle_game();
        game.on_vehicle_packet(1, PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None), 100);
        for verb in ["onHorn", "onBackSignal"] {
            for (state, expected) in [("start", true), ("unknown", true), ("stop", false)] {
                let cmd = Command {
                    slot: 0,
                    module: "vehicle".into(),
                    verb: verb.into(),
                    args: vec![(Value::Text("state".into()), Value::Text(state.into()))],
                };
                game.on_vehicle_command(1, &cmd, 200);
                let car = &game.vehicles.live[&1];
                assert_eq!(car.horn, expected && verb == "onHorn");
                assert_eq!(car.backup_beep, expected && verb == "onBackSignal");
            }
        }
    }

    #[test]
    fn vehicle_physics_ordinals_become_signed_sound_gears() {
        let mut game = game();
        game.vehicle_chunk(1, 1, 1);
        game.vehicle_chunk(2, 1, 1);
        game.tick_vehicles();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.engine = true;
        let mut motion = car.physics.clone();
        assert_eq!(motion.transmission, 1);
        game.on_vehicle_packet(1, PacketType::VehicleEnter, &vehicle::seat_change(1, 0, 0, None), 100);
        for (now, ordinal, gear) in [(1000, 1, 0), (1500, 0, 255), (2000, 2, 1), (2500, 9, 8)] {
            game.outbox.clear();
            motion.time = now;
            motion.transmission = ordinal;
            game.on_vehicle_packet(1, PacketType::VehiclePhysicsReliable, &motion.encode(), now);
            let relay = game.outbox.iter().find(|msg| msg.target == Target::Player(2)
                && msg.kind == PacketType::VehiclePhysicsReliable).unwrap();
            assert_eq!(relay.payload[62], ordinal);
            game.tick_vehicle_audio(now as u64);
            let sound = game.outbox.iter().find(|msg| msg.target == Target::Player(2)
                && matches!(msg.kind, PacketType::VehicleSoundAddVehicle | PacketType::VehicleSoundUpdateVehicle)).unwrap();
            let mut reader = Reader::new(&sound.payload);
            assert_eq!(reader.i16().unwrap(), 1);
            if sound.kind == PacketType::VehicleSoundAddVehicle {
                reader.utf().unwrap();
            } else {
                reader.i16().unwrap();
            }
            reader.take(18).unwrap();
            assert_eq!(reader.u8().unwrap(), gear);
        }
    }

    #[test]
    fn vehicle_relevance_probe_only_removes_distant_cars() {
        let mut game = game();
        game.vehicle_chunk(1, 1, 1);
        game.tick_vehicles();
        game.vehicles.known.remove(&1);
        game.outbox.clear();
        let kind = PacketType::VehicleRequest;
        let probe = [0, 1, 0, 1, 64, 0];
        game.on_vehicle_packet(1, kind, &probe, 100);
        assert!(game.outbox.is_empty());
        assert!(!game.vehicles.knows(1, 1));
        game.on_vehicle_packet(1, kind, &[0, 1, 0, 1, 64, 1], 101);
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::VehicleFullUpdate));
        assert!(game.vehicles.knows(1, 1));
        game.outbox.clear();
        game.positions.insert(1, (500.0, 500.0, 0.0));
        game.on_vehicle_packet(1, kind, &probe, 102);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Player(1));
        assert_eq!(game.outbox[0].kind, PacketType::VehicleRemove);
        assert_eq!(game.outbox[0].payload, 1i16.to_be_bytes());
    }

    #[test]
    fn stock_vehicle_ingress_seats_authorizes_and_persists_only_owner_physics() {
        let mut game = game();
        game.vehicle_chunk(1, 1, 1);
        game.vehicle_chunk(2, 1, 1);
        game.tick_vehicles();
        assert_eq!(
            game.outbox
                .iter()
                .filter(|packet| packet.kind == PacketType::VehicleFullUpdate)
                .count(),
            4
        );
        assert!(game
            .outbox
            .iter()
            .filter(|packet| packet.kind == PacketType::VehicleFullUpdate)
            .all(|packet| &packet.payload[14..16] == [1, 33]));
        game.outbox.clear();
        let car = game.vehicles.live.get(&1).unwrap();
        let mut motion = car.physics.clone();
        motion.time = 100;
        motion.position[0] += 2.0;
        let drive = vehicle::seat_change(1, 0, 0, None);
        game.on_vehicle_packet(1, PacketType::VehicleEnter, &drive, 100);
        game.on_vehicle_packet(2, PacketType::VehicleEnter, &drive, 100);
        assert_eq!(game.vehicles.live.get(&1).unwrap().seats, [1, -1]);
        assert_eq!(game.vehicles.auth(1, 100), (0, -1));
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &motion.encode(), 100);
        assert_eq!(game.vehicles.live[&1].position()[0], 11.5);
        game.on_vehicle_packet(1, PacketType::VehicleExit, &drive, 100);
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.on_vehicle_packet(1, PacketType::VehicleEnter, &drive, 100);
        assert_eq!(game.vehicles.auth(1, 100), (3, 1));
        game.on_vehicle_packet(
            2,
            PacketType::VehiclePhysicsUnreliable,
            &motion.encode(),
            100,
        );
        assert_eq!(game.vehicles.live.get(&1).unwrap().position()[0], 11.5);
        game.on_vehicle_packet(
            1,
            PacketType::VehiclePhysicsUnreliable,
            &motion.encode(),
            100,
        );
        assert_eq!(game.vehicles.live.get(&1).unwrap().position()[0], 13.5);
        assert!(game.outbox.iter().any(|packet| {
            packet.kind == PacketType::VehiclePhysicsUnreliable
                && packet.target == Target::Player(2)
        }));
        let mut stale = motion.clone();
        stale.position[0] += 1.0;
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsReliable, &stale.encode(), 101);
        assert_eq!(game.vehicles.live.get(&1).unwrap().position()[0], 13.5);
        let content = game.vehicles.content.clone();
        game.set_vehicle_content(content, VehicleRules::default())
            .unwrap();
        let car = game.vehicles.live.get(&1).unwrap();
        assert_eq!(car.seats, [-1, -1]);
        assert_eq!(car.position()[0], 13.5);
        assert_eq!(game.vehicles.live.len(), 2);
    }

    #[test]
    fn late_vehicle_observer_gets_the_driver_profile_and_denied_entry_rolls_back_locally() {
        let mut game = game();
        game.vehicle_chunk(1, 1, 1);
        game.tick_vehicles();
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.on_vehicle_packet(
            1,
            PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None),
            100,
        );
        game.outbox.clear();

        game.vehicle_chunk(2, 1, 1);
        game.tick_vehicles();
        let messages: Vec<_> = game
            .outbox
            .iter()
            .filter(|packet| packet.target == Target::Player(2))
            .collect();
        let profile = messages
            .iter()
            .position(|packet| packet.kind == PacketType::ConnectedPlayer)
            .unwrap();
        let baseline = messages
            .iter()
            .position(|packet| packet.kind == PacketType::VehicleFullUpdate)
            .unwrap();
        assert!(profile < baseline);
        assert_eq!(&messages[profile].payload[..2], &1i16.to_be_bytes());
        assert!(messages[baseline].payload.ends_with(&[0, 1, 0xff, 0xff]));

        game.outbox.clear();
        game.on_vehicle_packet(
            2,
            PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None),
            100,
        );
        assert_eq!(game.vehicles.live[&1].seats, [1, -1]);
        assert_eq!(game.vehicles.auth(1, 100), (3, 1));
        assert_eq!(game.outbox.len(), 2);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        assert_eq!(game.outbox[0].kind, PacketType::VehicleExit);
        assert_eq!(game.outbox[0].payload, vehicle::seat_change(1, 2, 0, None));
        assert_eq!(game.outbox[1].target, Target::Player(2));
        assert_eq!(game.outbox[1].kind, PacketType::VehicleUpdate);
        assert!(game.outbox[1].payload.ends_with(&[0, 1, 0xff, 0xff, 0xff]));

        game.outbox.clear();
        game.vehicles.next_passenger_update_ms = 1_000;
        game.refresh_vehicle_passengers(999);
        assert!(game.outbox.is_empty());
        game.refresh_vehicle_passengers(1_000);
        assert_eq!(game.vehicles.next_passenger_update_ms, 2_000);
        let update = game
            .outbox
            .iter()
            .find(|packet| packet.target == Target::Player(2))
            .unwrap();
        assert_eq!(update.kind, PacketType::VehicleUpdate);
        assert_eq!(&update.payload[14..16], &vehicle::PASSENGERS.to_be_bytes());
        assert_eq!(&update.payload[18..], &[0, 1, 0xff, 0xff, 0xff]);
    }

    fn crash_report(slot: u8, front: bool) -> Vec<u8> {
        let mut payload = vec![slot];
        payload.extend(
            Command {
                slot,
                module: "vehicle".into(),
                verb: "crash".into(),
                args: vec![
                    (Value::Text("vehicle".into()), Value::Number(1.0)),
                    (Value::Text("amount".into()), Value::Number(5.5144444)),
                    (Value::Text("front".into()), Value::Bool(front)),
                ],
            }
            .encode_server(),
        );
        payload
    }

    #[test]
    fn vehicle_sleep_requires_the_owners_seat_and_recovers_until_wake() {
        use nec_proto::health::FATIGUE;
        let mut game = crash_fixture(Box::new(MemoryStore::new()));
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.health_rules = nec_game::condition::Rules::load(&media);
        game.vehicles.live.get_mut(&1).unwrap().engine = false;
        let command = |slot, id, asleep| {
            let mut wire = vec![slot];
            wire.extend(Command {
                slot,
                module: "player".into(),
                verb: "onVehicleSleep".into(),
                args: vec![
                    (Value::Text("id".into()), Value::Number(id)),
                    (Value::Text("isAsleep".into()), asleep),
                ],
            }.encode_server());
            wire
        };
        let sleep = command(0, 2.0, Value::Bool(true));
        game.health_rules.sleep_allowed = false;
        game.on_client_command(2, &sleep);
        assert!(!game.bodies[&2].condition.asleep);
        game.health_rules.sleep_allowed = true;
        game.health_rules.sleep_needed = true;
        game.on_client_command(1, &sleep);
        game.on_client_command(2, &command(1, 2.0, Value::Bool(true)));
        game.on_client_command(2, &command(0, 2.0, Value::Number(1.0)));
        assert!(!game.bodies[&1].condition.asleep && !game.bodies[&2].condition.asleep);
        game.bodies.get_mut(&2).unwrap().condition.stats[FATIGUE] = 0.18;
        game.advance_condition(1_000);
        let fatigue = |g: &Game| g.bodies[&2].condition.stats[FATIGUE];
        let before = fatigue(&game);
        game.on_client_command(2, &sleep);
        assert!(game.bodies[&2].condition.asleep);
        game.advance_condition(21_000);
        let after = fatigue(&game);
        assert!((before - after - 20.0 * 24.0 / 5400.0 * (0.30 / 7.0)).abs() < 1e-6);
        game.on_wake_up_player(2, &0i16.to_be_bytes());
        game.advance_condition(24_000);
        assert!(!game.bodies[&2].condition.asleep && fatigue(&game) > after);
        game.on_client_command(2, &sleep);
        assert!(game.bodies[&2].condition.asleep);
        game.health_rules.sleep_allowed = false;
        game.on_client_command(2, &command(0, 2.0, Value::Bool(false)));
        assert!(!game.bodies[&2].condition.asleep);
        game.health_rules.sleep_allowed = true;
        game.on_vehicle_packet(2, PacketType::VehicleExit, &vehicle::seat_change(1, 0, 1, None),
            crate::server_nanos() / 1_000_000);
        assert!(game.seated_position(2).is_none());
        game.on_client_command(2, &sleep);
        assert!(!game.bodies[&2].condition.asleep);
    }

    #[test]
    fn heavy_load_discomfort_follows_the_accepted_vehicle_seat_and_syncs_to_the_owner() {
        use nec_proto::health::DISCOMFORT;
        use nec_proto::inventory::ContainerId;

        let mut game = crash_fixture(Box::new(MemoryStore::new()));
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.health_rules = nec_game::condition::Rules::load(&media);
        let registry = game.inventory.catalog().lookup("Base.Log").unwrap();
        let container = ContainerId::PlayerInventory { player: 2 };
        for id in 100..105 {
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&container, item).unwrap();
        }
        assert_eq!(game.vehicles.live[&1].seat(2), Some(1));
        game.advance_condition(1_000);
        let seated = game.bodies[&2].condition.stats[DISCOMFORT];
        assert!((seated - 0.5984).abs() < 0.0001);
        assert_eq!(game.bodies[&1].condition.stats[DISCOMFORT], 0.0);
        game.outbox.clear();
        game.tick_condition_sync(game.health_sync[&2][1]);
        let expected = game.bodies[&2].condition.player_stats(2);
        assert!(game.outbox.iter().any(|packet| {
            packet.kind == PacketType::PlayerStats
                && packet.target == Target::Player(2)
                && packet.payload == expected
        }));

        // Unloading while still seated removes only the load contribution.
        let mut cargo = Vec::new();
        for id in 100..105 {
            cargo.push(game.inventory.remove_item(&container, id).unwrap());
        }
        game.advance_condition(2_000);
        let unloaded = game.bodies[&2].condition.stats[DISCOMFORT];
        assert!(unloaded < seated);
        assert_eq!(game.vehicles.live[&1].seat(2), Some(1));
        for item in cargo {
            game.inventory.insert_item(&container, item).unwrap();
        }
        game.advance_condition(3_000);
        let loaded_again = game.bodies[&2].condition.stats[DISCOMFORT];
        assert!(loaded_again > unloaded);

        game.on_vehicle_packet(
            2,
            PacketType::VehicleExit,
            &vehicle::seat_change(1, 0, 1, None),
            crate::server_nanos() / 1_000_000,
        );
        assert_eq!(game.vehicles.live[&1].seat(2), None);
        game.advance_condition(4_000);
        assert!(game.bodies[&2].condition.stats[DISCOMFORT] < loaded_again);
    }

    fn crash_fixture(store: Box<dyn nec_persist::Store>) -> Game {
        let mut game = stock_vehicle_game_with_store(store);
        for (id, name, pos) in [
            (2, "passenger", (11.0, 10.0, 0.0)),
            (3, "bystander", (12.0, 10.0, 0.0)),
        ] {
            game.prepare_character(id, name, 0, &[], &[], &[]).unwrap();
            game.slots.insert(id, 0);
            game.player_ready(id, pos);
            game.vehicle_chunk(id, 1, 1);
        }
        game.player_ready(1, (11.0, 10.0, 0.0));
        game.tick_vehicles();
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        for (player, seat) in [(1, 0), (2, 1)] {
            game.on_vehicle_packet(
                player,
                PacketType::VehicleEnter,
                &vehicle::seat_change(1, 0, seat, None),
                crate::server_nanos() / 1_000_000,
            );
        }
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.condition = [150, 150];
        assert_eq!(car.driver(), Some(1));
        assert_eq!(car.seat(2), Some(1));
        game
    }

    fn crash_motion(game: &mut Game, now: i64, front: bool) -> (Physics, Physics) {
        let mut before = game.vehicles.live[&1].physics.clone();
        let half_turn = std::f32::consts::FRAC_1_SQRT_2;
        before.quaternion = [0.0, half_turn, 0.0, half_turn];
        let direction = if front { 1.0 } else { -1.0 };
        before.time = now - 69;
        before.speed_kmh = direction * 20.751;
        before.velocity = [before.speed_kmh / 3.6, 0.0, 0.0];
        // The gear can still be opposite the true direction while coasting.
        before.transmission = if front { 0 } else { 2 };
        let mut after = before.clone();
        after.time = now;
        after.position[0] += direction * 0.34;
        after.speed_kmh = direction * 2.078;
        after.velocity = [after.speed_kmh / 3.6, 0.0, 0.0];
        (before, after)
    }

    fn admitted_motion(game: &mut Game, frame: &Physics) {
        let payload = frame.encode();
        // Keep the receipt clock aligned with on_client_command. The wire
        // sample's time measures the motion, not when the server receives it.
        let now = crate::server_nanos() / 1_000_000;
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &payload, now);
    }

    #[test]
    fn native_crash_accepts_both_arrival_orders_and_commits_stock_body_and_parts_once() {
        for command_first in [false, true] {
            let mut game = crash_fixture(Box::new(MemoryStore::new()));
            let original = game.vehicles.live[&1].saved.clone();
            let now = crate::server_nanos() / 1_000_000;
            let (before, after) = crash_motion(&mut game, now, true);
            let command = crash_report(u8::MAX, true);
            admitted_motion(&mut game, &before);
            game.on_client_command(2, &command);
            game.on_client_command(1, &crash_report(1, true));
            if command_first {
                game.on_client_command(1, &command);
            }
            assert_eq!(game.vehicles.live[&1].saved.condition, [150, 150]);
            admitted_motion(&mut game, &after);
            if !command_first {
                assert_eq!(game.vehicles.live[&1].saved.condition, [150, 150]);
                game.on_client_command(1, &crash_report(u8::MAX, false));
                assert_eq!(game.vehicles.live[&1].saved.condition, [150, 150]);
                game.on_client_command(1, &command);
            }
            let car = &game.vehicles.live[&1].saved;
            assert_eq!(car.condition, [146, 150]);
            for part in ["EngineDoor", "Windshield"] {
                let loss = original.parts[part].condition - car.parts[part].condition;
                assert!((1..9).contains(&loss), "{part}: {loss}");
            }
            assert_eq!(
                car.parts["Engine"].condition,
                original.parts["Engine"].condition
            );
            let key = Key::Meta(format!("{RECORD_PREFIX}{}", car.durable));
            let durable: Saved =
                serde_json::from_slice(&game.inventory.store().get(&key).unwrap()).unwrap();
            assert_eq!(durable.condition, [146, 150]);
            for (occupant, name) in [(1, "driver"), (2, "passenger")] {
                let body = &game.bodies[&occupant].condition.body;
                let changed: Vec<_> = body
                    .parts
                    .iter()
                    .filter(|part| part.health < 100.0)
                    .collect();
                assert_eq!(changed.len(), 1);
                assert!((95.0..=95.5).contains(&changed[0].health));
                let saved = nec_proto::health::SavedProfile::decode(
                    &game
                        .inventory
                        .store()
                        .get(&Inventory::player_profile_key(name, 0))
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(&saved.condition.body.parts, &body.parts);
            }
            assert_eq!(game.bodies[&3].overall(), 100.0);
            assert!(game.outbox.iter().any(|packet| {
                packet.target == Target::Player(3) && packet.kind == PacketType::VehicleUpdate
            }));
            let passenger_health = game.bodies[&2].overall();
            game.on_client_command(1, &command);
            assert_eq!(game.bodies[&2].overall(), passenger_health);
            assert_eq!(game.vehicles.live[&1].saved.condition, [146, 150]);
        }
    }

    #[test]
    fn crash_ignores_stale_or_invalidated_pairs_and_retries_a_failed_rear_write() {
        let (store, fail) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = crash_fixture(store);
        game.sandbox.player_damage_from_crash = false;
        let now = crate::server_nanos() / 1_000_000;
        let (before, after) = crash_motion(&mut game, now, false);
        let command = crash_report(0, false);
        let decoded = Command::decode(&command).unwrap();
        admitted_motion(&mut game, &before);
        game.on_vehicle_command(1, &decoded, now - 900);
        admitted_motion(&mut game, &after);
        assert_eq!(game.vehicles.live[&1].saved.condition, [150, 150]);
        game.invalidate_vehicle_crash(1);
        game.on_client_command(1, &command);
        assert_eq!(game.vehicles.live[&1].saved.condition, [150, 150]);
        // End the unmatched-intent scenario before starting the independent retry.
        game.invalidate_vehicle_crash(1);
        let (before, after) = crash_motion(&mut game, now + 70, false);
        admitted_motion(&mut game, &before);
        admitted_motion(&mut game, &after);
        game.outbox.clear();
        fail();
        game.on_client_command(1, &command);
        assert_eq!(game.vehicles.live[&1].saved.condition, [150, 150]);
        assert!(game.outbox.is_empty());
        game.on_client_command(1, &command);
        let car = &game.vehicles.live[&1].saved;
        assert_eq!(car.condition, [150, 147]);
        assert_eq!(game.bodies[&1].overall(), 100.0);
        assert_eq!(car.parts["WindshieldRear"].condition, 97);
    }

    #[test]
    // The following 42.22 contact fixtures include 42.23 isMiss and float Z.
    fn captured_stock_player_impact_requires_driver_motion_and_respects_protection() {
        let hex = concat!(
            "0000010000000000000000000000000000000000003f80000009000000000000",
            "00000000000000000000040001010000000b4869745265616374696f6e000000",
            "00000000000000000000003f800000090000000000000000000000000000003f",
            "714569bfa0ab2bbd729f9f000000000000000000000000000000000000000000",
            "00000000000000",
        );
        let mut payload: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        let kind = PacketType::VehicleHitPlayer;
        let decoded = vehicle::impact(kind, &payload).unwrap();
        assert_eq!((decoded.driver, decoded.vehicle, decoded.victim), (0, 4, 1));
        assert!(vehicle::impact(kind, &payload[..134]).is_err());
        payload[..2].copy_from_slice(&1_i16.to_be_bytes());
        payload[41..43].copy_from_slice(&1_i16.to_be_bytes());
        payload[43..45].copy_from_slice(&2_i16.to_be_bytes());
        payload[112..116].copy_from_slice(&50_000_f32.to_be_bytes());

        let mut game = game();
        game.setup_m7_options("AntiCheatSafety=3", None, None).unwrap();
        for (id, name) in [(1, "driver"), (2, "observer")] {
            let login = nec_proto::Login {
                username: name.into(),
                password: crate::game::services::FIXTURE_VERIFIER.into(),
                client_version: "42.23.0".into(),
                auth_type: 1,
            };
            game.login_account(id, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
            game.mark_services_joined(id);
        }
        for actor in [1, 2] {
            game.player_ready(actor, (11.0, 10.0, 0.0));
            game.vehicle_chunk(actor, 1, 1);
        }
        game.tick_vehicles();
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.on_vehicle_packet(
            1,
            PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None),
            100,
        );
        let hp = |game: &Game| game.bodies[&2].part(nec_game::body_damage::Part::TorsoLower);
        game.health_rules.pvp = true;
        game.health_rules.safety = false;
        game.on_vehicle_impact(1, kind, &payload);
        assert_eq!(hp(&game), 100.0);

        let mut motion = game.vehicles.live[&1].physics.clone();
        motion.time = 150;
        motion.position[0] -= 0.5;
        motion.speed_kmh = -20.0;
        motion.velocity[0] = 5.0;
        game.on_vehicle_packet(
            1,
            PacketType::VehiclePhysicsUnreliable,
            &motion.encode(),
            150,
        );
        motion.time = 151;
        motion.speed_kmh = 0.0;
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &motion.encode(), 151);
        for (from, to) in [(0, 1), (1, 0)] {
            game.on_vehicle_packet(
                1,
                PacketType::VehicleSwitchSeat,
                &vehicle::seat_change(1, 0, from, Some(to)),
                152,
            );
            assert_eq!(game.vehicles.live[&1].seat(1), Some(to as usize));
        }
        assert_eq!(game.vehicles.live[&1].driver(), Some(1));
        motion.time = 153;
        motion.speed_kmh = -20.0;
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &motion.encode(), 153);
        game.on_vehicle_impact(1, kind, &payload);
        assert_eq!(hp(&game), 100.0);
        motion.time = 160;
        motion.position[0] -= 0.25;
        game.on_vehicle_packet(
            1,
            PacketType::VehiclePhysicsUnreliable,
            &motion.encode(),
            160,
        );
        game.outbox.clear();
        game.on_vehicle_impact(2, kind, &payload); // authenticated non-driver
        game.health_rules.pvp = false;
        game.on_vehicle_impact(1, kind, &payload);
        let accounts = game.inventory.store().meta("m7:accounts:v1").unwrap();
        let data: serde_json::Value = serde_json::from_slice(&accounts).unwrap();
        assert!(data["logs"]["driver"].to_string().contains("VehicleHitPlayerPacket: server pvp is disabled"));
        assert!(game.has_login(1));
        game.health_rules.pvp = true;
        game.health_rules.safety = true;
        game.on_vehicle_impact(1, kind, &payload);
        game.health_rules.safety = false;
        let zone = br#"{"factions":{},"houses":{},"zones":{"test":{"x":10,"y":9,"w":3,"h":4}}}"#;
        game.inventory
            .store_mut()
            .set_meta("m7:groups:v1", zone)
            .unwrap();
        game.load_services().unwrap();
        game.on_vehicle_impact(1, kind, &payload);
        assert_eq!(hp(&game), 100.0);
        assert!(!game.outbox.iter().any(|message| message.kind == kind));
        assert!(game.vehicles.impacts.is_empty());

        let clear = br#"{"factions":{},"houses":{},"zones":{}}"#;
        game.inventory
            .store_mut()
            .set_meta("m7:groups:v1", clear)
            .unwrap();
        game.load_services().unwrap();
        assert_eq!(game.console_command("setaccesslevel observer admin"), "User observer is now admin");
        game.slots.insert(2, 0);
        let extra = [0, 0, 0, 0, 0, 1, 0];
        game.on_role_packet(2, PacketType::Cheats, &extra);
        assert!(game.player_god_mode(2));
        game.outbox.clear();
        game.on_vehicle_impact(1, kind, &payload);
        assert!(game.vehicles.impacts.is_empty());
        assert!(!game.outbox.iter().any(|message| message.kind == kind));
        let extra = [0; 6];
        game.on_role_packet(2, PacketType::Cheats, &extra);
        assert!(!game.player_god_mode(2));
        game.outbox.clear();
        let faction = br#"{"factions":{"oak":{"roster":{"title":"Oak","owner":"driver","members":{"observer":"observer"}},"tag":null}},"houses":{},"zones":{}}"#;
        game.inventory.store_mut().set_meta("m7:groups:v1", faction).unwrap();
        game.load_services().unwrap();
        assert!(!game.group_pvp_allowed(1, 2, false));
        game.on_group_packet(1, PacketType::FactionStats, &[0, 1, 0, 1]);
        assert!(game.group_pvp_allowed(1, 2, false));
        game.outbox.clear();
        game.on_vehicle_impact(1, kind, &payload);
        assert!(game.vehicles.impacts.is_empty());
        assert!(!game.outbox.iter().any(|message| message.kind == kind));
        game.inventory.store_mut().set_meta("m7:groups:v1", clear).unwrap();
        game.load_services().unwrap();
        game.on_vehicle_impact(1, kind, &payload);
        // A high-speed contact with stock default damage NONE still sends
        // a reaction but must not kill the player through a hidden HP pool.
        game.skew_ms += 1_000;
        motion.time += 1_000;
        motion.position[0] -= 0.3;
        motion.speed_kmh = -54.0;
        motion.velocity[0] = 15.0;
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &motion.encode(), 1160);
        game.outbox.clear();
        game.on_vehicle_impact(1, kind, &payload);
        assert!(game.outbox.iter().any(|message| message.kind == kind));
        assert!(!game.dead.contains(&2) && !game.pending_player_deaths.contains_key(&2));
        assert_eq!(game.bodies[&2].overall(), 100.0);
        let notices: Vec<_> = game
            .outbox
            .iter()
            .filter(|message| message.kind == kind)
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].target, Target::Player(2));
        let visual = vehicle::impact(kind, &notices[0].payload).unwrap();
        assert_eq!((visual.driver, visual.vehicle, visual.victim), (1, 1, 2));
        let end = notices[0].payload.len();
        // Stock 165 frames 552/557 have neutral hit flags and no fall.
        assert_eq!(&notices[0].payload[end - 24..], &[0; 24]);
        game.sandbox.pedestrian_damage = 3;
        game.on_vehicle_impact(1, kind, &payload); // same contact cannot apply a second outcome
        game.skew_ms += 1_000;
        game.on_vehicle_impact(1, kind, &payload); // stale motion cannot be replayed later
        assert_eq!(game.bodies[&2].overall(), 100.0);

        // A distinct fresh hit with STANDARD enabled debits two body parts.
        motion.time += 1_000;
        motion.position[0] -= 0.3;
        motion.speed_kmh = -20.0;
        motion.velocity[0] = 5.0;
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &motion.encode(), 2160);
        game.on_vehicle_impact(1, kind, &payload);
        let parts = &game.bodies[&2].condition.body.parts;
        let loss: f32 = parts.iter().map(|p| 100.0 - p.health).sum();
        assert_eq!(loss, 9.0);
        let key = Inventory::player_profile_key("observer", 0);
        let saved = nec_proto::health::SavedProfile::decode(
            &game.inventory.store().get(&key).unwrap(),
        ).unwrap();
        assert_eq!(&saved.condition.body.parts, parts);
    }

    #[test]
    fn bodywork_limits_follow_stock_weight_and_speed_rounding() {
        assert_eq!(bodywork_damage(5.0, None), 0);
        assert_eq!(bodywork_damage(55.0, None), 6);
        assert_eq!(bodywork_damage(55.0, Some(2.0)), 0);
        assert_eq!(bodywork_damage(55.0, Some(25.0)), 3);
        assert_eq!(bodywork_damage(55.0, Some(50.0)), 6);
        assert_eq!(bodywork_damage(55.0, Some(100.0)), 9);
        assert_eq!(bodywork_damage(200.0, Some(100.0)), 90);
    }

    #[test]
    fn bodywork_minor_contact_skips_only_the_stock_one_in_seven_roll() {
        let mut game = game();
        game.vehicle_chunk(1, 1, 1);
        game.tick_vehicles();
        game.vehicles.live.get_mut(&1).unwrap().seats[0] = 1;
        for end in 0..2 {
            for damage in 1..=4 {
                let mut covered = [false; 7];
                for tick in 1..=80 {
                    let roll = nec_game::loot::Rng::new(tick as u64 ^ 1).below(7) as usize;
                    if covered[roll] {
                        continue;
                    }
                    covered[roll] = true;
                    let received = game.now_ms();
                    let car = game.vehicles.live.get_mut(&1).unwrap();
                    car.saved.blood = [0; 4];
                    car.pedestrian_contacts[end] = Some((1, received, damage));
                    let mut report = [0; 2];
                    report[end] = damage;
                    game.vehicle_pedestrian_damage(1, 1, report, tick);
                    let car = &game.vehicles.live[&1];
                    assert_eq!(car.saved.blood[end], u8::from(damage >= 4 || roll != 0),
                        "end={end} damage={damage} roll={roll}");
                    assert!(car.pedestrian_contacts[end].is_none());
                }
                assert!(covered.into_iter().all(|seen| seen));
            }
        }
    }

    #[test]
    fn rear_contact_rolls_match_stock_part_ranges_and_exclude_the_front() {
        let game = stock_vehicle_game();
        let initial = &game.vehicles.live[&1].saved;
        let script = &game.vehicles.content.scripts[&initial.script];
        // BaseVehicle.addDamageRearHitAChr, after the minor-wear gate.
        // Stock rear-contact frame 570 reported dmgBack=1, dmgFront=0.
        let mut outcomes = BTreeMap::new();
        for seed in 0..512 {
            let mut saved = initial.clone();
            let mut changed = BTreeMap::new();
            let mut rng = nec_game::loot::Rng::new(seed);
            crash::pedestrian_bodywork(&mut saved, script, &mut changed, 1, 1, &mut rng);
            let loss = |name: &str| initial.parts[name].condition - saved.parts[name].condition;
            assert_eq!(loss("EngineDoor"), 0);
            assert_eq!(loss("WindshieldRear"), 0);
            assert!(loss("TireRearLeft") == 0 || loss("TireRearRight") == 0);
            for name in [
                "TruckBed", "TrunkDoor", "TireRearLeft", "TireRearRight",
                "HeadlightRearLeft", "HeadlightRearRight", "GasTank",
            ] {
                outcomes.entry(name).or_insert_with(BTreeSet::new).insert(loss(name));
            }
        }
        for (name, losses) in outcomes {
            let range = match name {
                "TruckBed" | "TrunkDoor" => 1..=3,
                "HeadlightRearLeft" | "HeadlightRearRight" => 0..=3,
                _ => 0..=2,
            };
            assert_eq!(losses, range.collect(), "{name}");
        }
    }

    #[test]
    fn bodywork_god_mode_consumes_both_contacts_without_wear() {
        let mut game = stock_vehicle_game();
        let login = nec_proto::Login {
            username: "driver".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        assert_eq!(game.console_command("setaccesslevel driver admin"), "User driver is now admin");
        game.slots.insert(1, 0);
        let extra = [0, 0, 0, 0, 0, 1, 0];
        game.on_role_packet(1, PacketType::Cheats, &extra);
        assert!(game.player_god_mode(1));
        let received = game.now_ms();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[0] = 1;
        car.pedestrian_contacts = [Some((1, received, 6)); 2];
        let before = serde_json::to_vec(&car.saved).unwrap();
        game.vehicle_pedestrian_damage(1, 1, [6, 6], 100);
        let car = &game.vehicles.live[&1];
        assert_eq!(car.saved.blood, [0; 4]);
        assert_eq!(car.pedestrian_contacts, [None; 2]);
        assert_eq!(serde_json::to_vec(&car.saved).unwrap(), before);
    }

    #[test]
    fn bodywork_combined_report_updates_both_ends_and_trunk_capacity_once() {
        let mut game = stock_vehicle_game();
        let received = game.now_ms();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats[0] = 1;
        car.note_bodywork(1, 0, received, 6);
        car.note_bodywork(1, 0, received, 6);
        car.note_bodywork(1, 1, received, 13);
        let before = car.saved.clone();
        let command = Command {
            slot: 0,
            module: "vehicle".into(),
            verb: "damageFromHitChr".into(),
            args: vec![
                (Value::Text("vehicle".into()), Value::Number(1.0)),
                (Value::Text("dmgFront".into()), Value::Number(12.0)),
                (Value::Text("dmgBack".into()), Value::Number(13.0)),
            ],
        };
        game.outbox.clear();
        game.on_vehicle_command(1, &command, 100);
        let saved = &game.vehicles.live[&1].saved;
        assert_eq!(saved.blood, [1, 1, 0, 0]);
        let loss = |name: &str| before.parts[name].condition - saved.parts[name].condition;
        assert!((2..=14).contains(&loss("EngineDoor")));
        assert!((3..=15).contains(&loss("TruckBed")));
        assert!((3..=15).contains(&loss("TrunkDoor")));
        assert_eq!(loss("Windshield"), 0);
        assert_eq!(loss("WindshieldRear"), 13);
        assert!((1..=2).contains(&loss("GasTank")));
        for end in ["Front", "Rear"] {
            let left = loss(&format!("Tire{end}Left"));
            let right = loss(&format!("Tire{end}Right"));
            assert!(left == 0 || right == 0);
            assert!((1..=2).contains(&(left + right)));
        }
        for light in ["HeadlightLeft", "HeadlightRight", "HeadlightRearLeft", "HeadlightRearRight"] {
            assert!((1..=3).contains(&loss(light)), "{light}");
        }
        let script = &game.vehicles.content.scripts["Base.CarNormal"];
        let trunk = script.parts.iter().position(|p| p.name == "TruckBed").unwrap();
        let bed = &saved.parts["TruckBed"];
        assert_eq!(installed_item(bed).unwrap().condition(), Some(bed.condition as u8));
        let capacity = game.inventory.vehicle_contents(1, trunk).unwrap().capacity;
        assert_eq!(capacity, 55 * (100 + 4 * bed.condition) / 500);
        let mask = vehicle::PART_CONDITION | vehicle::PART_ITEM;
        let delta = game.vehicle_delta(1, mask, 100, Some(trunk)).unwrap();
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::VehicleUpdate && m.payload == delta));
        let expected = serde_json::to_vec(saved).unwrap();
        let key = format!("m8:vehicle:{}", saved.durable);
        assert_eq!(game.inventory.store().meta(&key).unwrap(), expected);
        game.outbox.clear();
        game.on_vehicle_command(1, &command, 101);
        assert!(game.outbox.is_empty());
        assert_eq!(serde_json::to_vec(&game.vehicles.live[&1].saved).unwrap(), expected);
    }

    #[test]
    fn bodywork_window_break_commits_glass_and_publishes_once() {
        let (store, fail) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_vehicle_game_with_store(store);
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.set_world(Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap()));
        game.load_topology(Some(&media)).unwrap();
        let at = (10784, 9441, 0);
        assert!(game.broken_glass_at(at).is_some());
        game.positions.insert(1, (10784.5, 9441.5, 0.0));
        let received = game.now_ms();
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.position = [10784.5, 9441.5, 0.0];
        car.seats[0] = 1;
        car.pedestrian_contacts[1] = Some((1, received, 13));
        car.saved.parts.get_mut("WindshieldRear").unwrap().condition = 8;
        game.outbox.clear();
        fail();
        game.vehicle_pedestrian_damage(1, 1, [0, 13], 100);
        assert!(game.outbox.is_empty());
        assert!(game.broken_glass_at(at).is_some());
        assert_eq!(game.vehicles.live[&1].saved.parts["WindshieldRear"].condition, 8);
        game.vehicle_pedestrian_damage(1, 1, [0, 13], 101);
        let rear = &game.vehicles.live[&1].saved.parts["WindshieldRear"];
        assert_eq!(rear.condition, 0);
        assert!(rear.item.is_none());
        assert!(game.broken_glass_at(at).is_none());
        game.vehicle_pedestrian_damage(1, 1, [0, 13], 102);
        assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::AddBrokenGlass).count(), 1);
        assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::PlayWorldSound
            && p.payload.windows(b"VehicleWindowSmash".len()).any(|w| w == b"VehicleWindowSmash")).count(), 1);
    }

    #[test]
    fn linked_crash_injures_only_cargo_in_the_matching_trailer_once() {
        let (store, fail) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = crash_fixture(store);
        let mut trailer = game.vehicles.live[&1].saved.clone();
        trailer.script = "Base.Trailer_Livestock".into();
        trailer.parts.clear();
        trailer.durable = 42;
        assert_eq!(game.vehicles.add(trailer, &mut game.inventory), Some(2));
        game.vehicles.live.get_mut(&2).unwrap().towed_by = Some(1);
        let animals: Vec<_> = [(1, 42, 1.0), (2, 42, 0.02), (3, 43, 1.0)]
            .into_iter().map(|(id, durable, health)| {
                let row = serde_json::json!({
                    "id": id, "spawn": "", "kind": "hen", "position": [11.5, 10.5, 0.0],
                    "origin": [11, 10, 0], "wander": 0, "direction": 0, "place": {"Trailer": durable},
                    "name": "", "health": health, "hunger": 0.1, "thirst": 0.1, "stress": 0.0,
                    "born": 0.0, "updated": 0.0, "milk": 0.0, "wool": 0.0, "eggs": 0,
                    "yield_at": 24.0, "tied": null
                });
                nec_persist::StoreWrite::put(
                    nec_persist::Key::Meta(format!("m8:animal:{id}")),
                    serde_json::to_vec(&row).unwrap(),
                )
            }).collect();
        game.inventory.store_mut().commit(&animals).unwrap();
        let media = nec_game::find_media_dir().unwrap();
        game.load_animals(Some(&media), "", Default::default()).unwrap();
        let now = 1236;
        let (before, after) = crash_motion(&mut game, now, true);
        let lead = game.vehicles.live.get_mut(&1).unwrap();
        lead.saved.towing = Some(Edge {
            to: 42, first: "trailer".into(), second: "trailer".into(),
        });
        lead.crash.note_motion(1, &before, &before, 0.0, now - 69);
        lead.crash.note_motion(1, &before, &after, 0.34, now);
        let command = Command {
            slot: u8::MAX,
            module: "vehicle".into(),
            verb: "crash".into(),
            args: vec![
                (Value::Text("vehicle".into()), Value::Number(1.0)),
                (Value::Text("amount".into()), Value::Number(13.3)),
                (Value::Text("front".into()), Value::Bool(true)),
            ],
        };
        game.outbox.clear();
        fail();
        game.vehicle_crash(1, 1, &command, now);
        assert!(game.outbox.is_empty());
        assert_eq!(game.animal_health(1), Some(1.0));
        assert_eq!(game.animal_health(2), Some(0.02));
        game.vehicle_crash(1, 1, &command, now + 1);
        // No resistance gene in these records. Stock returns the undivided base.
        let expected = 1.0 - 13.3_f32 / 1.3 / 1.3 * 0.1;
        assert!((game.animal_health(1).unwrap() - expected).abs() < 1e-6);
        assert!(game.animal_health(2).unwrap() <= 0.0);
        assert_eq!(game.animal_health(3), Some(1.0));
        let saved = game.inventory.store().meta("m8:animal:2").unwrap();
        let dead: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(dead["place"]["Trailer"], 42);
        assert!(dead["health"].as_f64().unwrap() <= 0.0);
        game.outbox.clear();
        game.vehicle_crash(1, 1, &command, now + 2);
        assert!(game.outbox.is_empty());
        assert!((game.animal_health(1).unwrap() - expected).abs() < 1e-6);
    }

    #[test]
    fn linked_crash_applies_the_stock_divisor_again_and_commits_both_or_neither() {
        for front in [true, false] {
            let (store, fail) =
                nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
            let mut game = crash_fixture(store);
            let media = nec_game::find_media_dir().unwrap();
            game.set_world(Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap()));
            game.load_topology(Some(&media)).unwrap();
            let squares = [(10642, 9463, 0), (10642, 9458, 0)];
            assert!(squares.iter().all(|&at| game.broken_glass_at(at).is_some()));
            game.vehicles.live.get_mut(&1).unwrap().saved.position = [10642.0, 9463.0, 0.0];
            let mut second = game.vehicles.live[&1].saved.clone();
            second.durable = 42; // Deliberately different from the runtime id.
            second.position[1] -= 5.0;
            let glass = if front { "Windshield" } else { "WindshieldRear" };
            second.parts.get_mut(glass).unwrap().condition = 1;
            assert_eq!(game.vehicles.add(second, &mut game.inventory), Some(2));
            let rear = game.vehicles.live.get_mut(&2).unwrap();
            rear.towed_by = Some(1);
            rear.seats[1] = 2;
            game.vehicles.known.get_mut(&1).unwrap().insert(2);
            let now = 1236;
            let (before, after) = crash_motion(&mut game, now, front);
            let lead = game.vehicles.live.get_mut(&1).unwrap();
            lead.seats[1] = -1;
            lead.saved.parts.get_mut(glass).unwrap().condition = 1;
            lead.saved.towing = Some(Edge {
                to: 42, first: "trailer".into(), second: "trailer".into(),
            });
            lead.crash.note_motion(1, &before, &before, 0.0, now - 69);
            lead.crash.note_motion(1, &before, &after, 0.34, now);
            let command = Command {
                slot: u8::MAX,
                module: "vehicle".into(),
                verb: "crash".into(),
                args: vec![
                    (Value::Text("vehicle".into()), Value::Number(1.0)),
                    (Value::Text("amount".into()), Value::Number(18.0)),
                    (Value::Text("front".into()), Value::Bool(front)),
                ],
            };
            game.outbox.clear();
            fail();
            game.vehicle_crash(1, 1, &command, now);
            assert!(game.outbox.is_empty());
            for id in [1, 2] {
                assert_eq!(game.vehicles.live[&id].saved.condition, [150; 2]);
                assert_eq!(game.bodies[&id].overall(), 100.0);
            }
            assert!(squares.iter().all(|&at| game.broken_glass_at(at).is_some()));
            game.vehicle_crash(1, 1, &command, now + 1);
            let [first, second] = squares.map(|at| {
                assert!(game.broken_glass_at(at).is_none());
                game.objects_on_site(at).last().unwrap().id
            });
            assert_ne!(first, second);
            for (id, damage) in [(1, if front { 13 } else { 10 }), (2, if front { 10 } else { 8 })] {
                let saved = &game.vehicles.live[&id].saved;
                assert_eq!(saved.condition[usize::from(!front)], 150 - damage, "car {id}");
                assert_eq!(saved.condition[usize::from(front)], 150);
                assert_eq!(saved.parts[glass].condition, 0);
                assert!(game.bodies[&id].overall() < 100.0);
                let key = format!("m8:vehicle:{}", saved.durable);
                assert_eq!(game.inventory.store().meta(&key).unwrap(), serde_json::to_vec(saved).unwrap());
            }
            assert_eq!(game.bodies[&3].overall(), 100.0);
            game.outbox.clear();
            game.vehicle_crash(1, 1, &command, now + 2);
            assert!(game.outbox.is_empty());
        }
    }

    #[test]
    fn sandbox_edits_control_vehicle_occupant_and_pedestrian_damage_independently() {
        // Stock BaseVehicle.crash(85, true), truncated after division.
        for (level, loss) in [(1, 44), (2, 53), (3, 65), (4, 77), (5, 94)] {
            let mut game = crash_fixture(Box::new(MemoryStore::new()));
            game.setup_m7_options("", None, None).unwrap();
            game.load_services().unwrap();
            game.login_account(3, std::net::Ipv4Addr::LOCALHOST.into(), &nec_proto::Login {
                username: "bystander".into(),
                password: crate::game::services::FIXTURE_VERIFIER.into(),
                client_version: "42.23.0".into(),
                auth_type: 1,
            }).unwrap();
            game.mark_services_joined(3);
            let injuries = level % 2 == 0;
            let mut packet = vec![];
            let value = level.to_string();
            nec_proto::connection::write_sandbox_options(&mut packet, &[
                ("CarDamageOnImpact", value.as_str()),
                ("PlayerDamageFromCrash", if injuries { "true" } else { "false" }),
                ("DamageToPlayerFromHitByACar", value.as_str()),
            ], "Apocalypse");
            assert!(game.on_sandbox_options(3, &packet).is_none());
            game.console_command("setrole bystander admin");
            game.on_sandbox_options(3, &packet).unwrap();
            game.console_command("setrole bystander user");
            assert!(game.on_sandbox_options(3, &packet).is_none());
            assert_eq!(game.sandbox.pedestrian_damage, level);
            let now = 1236;
            let (mut before, mut after) = crash_motion(&mut game, now, true);
            before.speed_kmh = 85.0;
            before.velocity = [85.0 / 3.6, 0.0, 0.0];
            after.speed_kmh = 0.0;
            after.velocity = [0.0; 3];
            let car = game.vehicles.live.get_mut(&1).unwrap();
            car.crash.note_motion(1, &before, &before, 0.0, now - 69);
            car.crash.note_motion(1, &before, &after, 0.34, now);
            game.vehicle_crash(1, 1, &Command {
                slot: u8::MAX,
                module: "vehicle".into(),
                verb: "crash".into(),
                args: vec![
                    (Value::Text("vehicle".into()), Value::Number(1.0)),
                    (Value::Text("amount".into()), Value::Number(85.0)),
                    (Value::Text("front".into()), Value::Bool(true)),
                ],
            }, now + 1);
            assert_eq!(game.vehicles.live[&1].saved.condition, [150 - loss, 150]);
            let injured = |g: &Game, id| {
                g.bodies[&id].condition.body.parts.iter().any(|p| p.health < 100.0)
            };
            for id in [1, 2] {
                assert_eq!(injured(&game, id), injuries, "level {level}, occupant {id}");
            }
            assert!(!injured(&game, 3));
            assert!(game.pedestrian_hit(3, 1, 30.0, 9.0, 1000));
            assert_eq!(injured(&game, 3), level != 1, "level {level}");
        }
    }

    #[test]
    fn severe_crash_persists_occupant_injuries_only_after_commit() {
        let (store, fail) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = crash_fixture(store);
        // Receipt time seeds the vehicle and injury rolls, including a fracture.
        let now = 1236;
        let (mut before, mut after) = crash_motion(&mut game, now, true);
        before.speed_kmh = 85.0;
        before.velocity = [85.0 / 3.6, 0.0, 0.0];
        after.speed_kmh = 0.0;
        after.velocity = [0.0; 3];
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.crash.note_motion(1, &before, &before, 0.0, now - 69);
        car.crash.note_motion(1, &before, &after, 0.34, now);
        let command = Command {
            slot: u8::MAX,
            module: "vehicle".into(),
            verb: "crash".into(),
            args: vec![
                (Value::Text("vehicle".into()), Value::Number(1.0)),
                (Value::Text("amount".into()), Value::Number(85.0)),
                (Value::Text("front".into()), Value::Bool(true)),
            ],
        };
        game.outbox.clear();
        let descriptor = game.descriptors.remove(&2).unwrap();
        game.vehicle_crash(1, 1, &command, now);
        assert!(game.outbox.is_empty());
        assert_eq!(game.vehicles.live[&1].saved.condition, [150, 150]);
        game.descriptors.insert(2, descriptor);
        fail();
        game.vehicle_crash(1, 1, &command, now);
        assert!(game.outbox.is_empty());
        assert_eq!(game.vehicles.live[&1].saved.condition, [150, 150]);
        for id in [1, 2] {
            assert_eq!(game.bodies[&id].overall(), 100.0);
        }
        game.vehicle_crash(1, 1, &command, now + 1);
        let mut fractures = 0;
        for (id, name) in [(1, "driver"), (2, "passenger")] {
            let parts = &game.bodies[&id].condition.body.parts;
            assert!(parts.iter().any(|p| p.health < 100.0));
            fractures += parts.iter().filter(|p| p.fracture_time > 0.0).count();
            let key = Inventory::player_profile_key(name, 0);
            let saved = nec_proto::health::SavedProfile::decode(
                &game.inventory.store().get(&key).unwrap(),
            ).unwrap();
            assert_eq!(&saved.condition.body.parts, parts);
        }
        assert!(fractures > 0);
        assert!(game.outbox.iter().any(|p| p.kind == PacketType::PlaySound
            && p.payload.windows(16).any(|s| s == b"FirstAidFracture")));
        assert_eq!(game.bodies[&3].overall(), 100.0);
        game.outbox.clear();
        game.vehicle_crash(1, 1, &command, now + 2);
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn vehicle_death_trails_expire_and_use_small_floor_marks() {
        for (level, radial) in [(1, false), (2, true), (3, false), (4, false), (5, false)] {
            let mut game = crash_fixture(Box::new(MemoryStore::new()));
            game.sandbox.blood_level = level;
            game.outbox.clear();
            game.vehicle_death_effects(3, [12.0, 10.0, 0.0], (0.0, 3.0), radial, 0);
            let initial = usize::from(level > 1);
            assert_eq!(game.floor_blood_splats(1, 1).len(), initial);
            game.outbox.clear();
            game.tick_vehicle_trails(99);
            assert!(game.outbox.is_empty());
            game.positions.remove(&3);
            game.dead.insert(3);
            game.tick_vehicle_trails(3_000);
            assert!(game.vehicles.trails.is_empty());
            let marks: Vec<_> = game.outbox.iter()
                .filter(|m| m.kind == PacketType::AddBlood && m.target == Target::Player(1))
                .collect();
            assert_eq!(!marks.is_empty(), level > 1);
            let viewer_marks: Vec<_> = game.outbox.iter()
                .filter(|m| m.kind == PacketType::AddBlood && m.target == Target::Player(3))
                .map(|m| &m.payload).collect();
            assert_eq!(viewer_marks, marks.iter().map(|m| &m.payload).collect::<Vec<_>>());
            for mark in marks {
                let kind = i32::from_be_bytes(mark.payload[12..16].try_into().unwrap());
                assert!((0..8).contains(&kind));
                let y = f32::from_be_bytes(mark.payload[4..8].try_into().unwrap());
                assert!((8.0..43.0).contains(&y));
            }
        }
    }

    #[test]
    fn pedestrian_floor_mark_requires_damage_and_enabled_blood() {
        for (damage, blood, impact, expected) in [
            (1, 3, 1.0, 0), (3, 1, 1.0, 0), (3, 3, 0.0, 0),
            (3, 2, 1.0, 1), (3, 3, 1.0, 1), (3, 5, 1.0, 1),
        ] {
            let mut game = crash_fixture(Box::new(MemoryStore::new()));
            game.sandbox.pedestrian_damage = damage;
            game.sandbox.blood_level = blood;
            game.outbox.clear();
            // The stock 0..9 roll always passes at 9 m/s.
            assert!(game.pedestrian_hit(3, 1, impact, 9.0, 1000));
            assert_eq!(game.floor_blood_splats(1, 1).len(), expected);
            for player in [1, 3] {
                let sent = game.outbox.iter().filter(|m|
                    m.kind == PacketType::AddBlood && m.target == Target::Player(player)
                ).collect::<Vec<_>>();
                assert_eq!(sent.len(), expected);
                if let Some(msg) = sent.first() {
                    let kind = i32::from_be_bytes(msg.payload[12..16].try_into().unwrap());
                    assert!((0..20).contains(&kind));
                    assert_eq!(msg.payload, nec_proto::lifecycle::encode_floor_blood([12., 10., 0.], kind));
                }
            }
        }
    }

    #[test]
    fn standing_push_accepts_renewed_contact_after_remote_separation() {
        // Stock push frames 477 and 1454. Only the three impulse fields differ.
        let hex = concat!(
            "0004010000000000000000000000000000000000003f80000009000000000000",
            "00000000000000000000ff0000010000000b4869745265616374696f6e000000",
            "00000000000000000000003f800000090000000000000000000000000000003f",
            "80d4283bebfd963fabc4e9000000000000000000000000000000000000000000",
            "00000000000000",
        );
        let mut payload: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        payload[..2].copy_from_slice(&1_i16.to_be_bytes());
        payload[41..43].copy_from_slice(&1_i16.to_be_bytes());
        payload[43..45].copy_from_slice(&3_i16.to_be_bytes());

        let mut game = crash_fixture(Box::new(MemoryStore::new()));
        game.health_rules.pvp = true;
        game.health_rules.safety = false;
        game.sandbox.pedestrian_damage = 3;
        let kind = PacketType::VehicleHitPlayer;
        game.outbox.clear();
        // Translate both snapshots to the fixture's origin, keeping relative positions.
        for (now, age, dx, dy, kmh, count) in [
            (1000, 101, 0.10644531, 3.2539063, 24.147743, 1),
            (7804, 294, 0.0859375, 0.80566406, 24.168392, 2),
        ] {
            if count == 2 {
                payload[95..107].copy_from_slice(&[
                    0x3f, 0x80, 0xe5, 0xeb, 0x3c, 0x29, 0xa6, 0x6a, 0xbf, 0xab, 0xdb, 0xeb,
                ]);
            }
            let car = game.vehicles.live.get_mut(&1).unwrap();
            let [x, y, z] = car.position();
            game.positions.insert(3, (x + dx, y + dy, z));
            car.physics.speed_kmh = kmh;
            car.physics.velocity = [0.0, 0.0, kmh / 3.6];
            car.last_impact_motion = Some((1, now - age, kmh));
            game.on_vehicle_impact_at(1, kind, &payload, now);
            let loss: f32 = game.bodies[&3].condition.body.parts.iter()
                .map(|p| 100.0 - p.health).sum();
            assert_eq!(loss, 9.0 * count as f32);
            let hits: Vec<_> = game.outbox.iter()
                .filter(|m| m.kind == kind && m.target == Target::Player(3)).collect();
            assert_eq!(hits.len(), count);
            assert_eq!(&hits.last().unwrap().payload[95..107], &payload[95..107]);
        }
    }

    fn crawler_report() -> Vec<u8> {
        let hex = concat!(
            "0000010000000000000000000000000000000000003f80000009000000000000",
            "00000000000000000000ff425702002c0005466c6f6f72000000000008000000",
            "003f4e76173e910a3a3f84c76200000000000000000001000000000000000000",
            "000000000000000000",
        );
        let mut payload: Vec<_> = (0..hex.len()).step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        payload[..2].copy_from_slice(&1_i16.to_be_bytes());
        payload[41..43].copy_from_slice(&1_i16.to_be_bytes());
        payload[43..45].copy_from_slice(&7_i16.to_be_bytes());
        payload
    }

    #[test]
    fn stock_crawler_health_follows_confirmed_hits_through_owner_handoff() {
        use nec_proto::zombie::{ZombiePacket, ZombieSimulation, ZombieSynchronization};
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = crash_fixture(store);
        let mut zombie = ZombiePacket::new(7, 11.0, 10.0);
        zombie.health = 1000;
        zombie.boolean_variables = Some(0x108);
        game.zombies.insert(zombie);
        game.save_ordinary_zombie(7).unwrap();
        let connections = game.zombie_connections();
        game.zombies.tick(0, &connections[..1]);
        assert_eq!(game.zombies.owner_of(7), Some(1));
        let report = |game: &mut Game, from, health| {
            let mut packet = game.zombies.packet(7).unwrap().clone();
            packet.health = health;
            game.on_zombie_packet(PacketType::ZombieSimulationUnreliable, from,
                &ZombieSimulation(vec![packet]).encode());
        };
        let hit = |game: &mut Game, now, speed| {
            let car = game.vehicles.live.get_mut(&1).unwrap();
            car.physics.speed_kmh = 19.0;
            car.physics.velocity = [0.0, 0.0, speed];
            car.last_impact_motion = Some((1, now, 19.0));
            game.on_vehicle_impact_at(1, PacketType::VehicleHitZombie, &crawler_report(), now);
        };
        // Stock crawl 694/708, 717/731, 773/789/800.
        hit(&mut game, 1000, 5.376594);
        assert!((game.zombies.health(7).unwrap() - 0.8604898).abs() < 0.00001);
        for (from, hp) in [(2, 764), (1, 1000), (1, 0), (1, 1)] {
            report(&mut game, from, hp);
            assert_eq!(game.zombies.packet(7).unwrap().health, 860);
        }
        fail();
        report(&mut game, 1, 764);
        assert_eq!(game.zombies.packet(7).unwrap().health, 860);
        report(&mut game, 1, 764);
        assert_eq!(game.zombies.packet(7).unwrap().health, 764);
        hit(&mut game, 1108, 5.34952);
        report(&mut game, 1, 684);
        assert_eq!(game.zombies.packet(7).unwrap().health, 684);
        hit(&mut game, 1519, 5.27780);
        hit(&mut game, 1625, 5.31974);
        game.outbox.clear();
        report(&mut game, 1, 488);
        let relay = game.outbox.iter().find(|m| m.kind == PacketType::ZombieSynchronizationUnreliable).unwrap();
        assert_eq!(ZombieSynchronization::decode(&relay.payload).unwrap().zombies[0].health, 488);
        game.zombies.connection_gone(1, 2000);
        let events = game.zombies.tick(4000, &connections[1..]);
        game.outbox.clear();
        game.push_zombie_events(events);
        let sync = game.outbox.iter().find(|m| m.kind == PacketType::ZombieSynchronizationReliable).unwrap();
        assert_eq!(ZombieSynchronization::decode(&sync.payload).unwrap().zombies[0].health, 488);
        report(&mut game, 1, 900);
        report(&mut game, 2, 684);
        assert_eq!(game.zombies.health(7), Some(0.488));
        let bytes = game.inventory.store().get(&Key::Meta("zombie:ordinary:1".into())).unwrap();
        let saved = super::super::ordinary_zombies::SavedOrdinary::decode(&bytes).unwrap();
        assert_eq!(saved.health, 0.488);
        assert_eq!(ZombiePacket::decode(&saved.packet).unwrap().health, 488);
    }

    #[test]
    fn stale_vehicle_health_cannot_undo_another_hit_or_follow_a_reused_id() {
        let mut game = crash_fixture(Box::new(MemoryStore::new()));
        let connections = game.zombie_connections();
        let mut zombie = nec_proto::zombie::ZombiePacket::new(7, 11.0, 10.0);
        zombie.health = 1000;
        game.zombies.insert(zombie.clone());
        game.zombies.tick(0, &connections[..1]);
        game.zombies.take_health(7, 0.25);
        game.note_zombie_contact(7, 1.0, game.now_ms());
        game.zombies.take_health(7, 0.125);
        game.reconcile_zombie_contact(1, 7, 800);
        assert_eq!(game.zombies.health(7), Some(0.625));
        game.note_zombie_contact(7, 0.75, game.now_ms());
        game.skew_ms += 3501;
        game.reconcile_zombie_contact(1, 7, 700);
        assert_eq!(game.zombies.health(7), Some(0.625));
        game.note_zombie_contact(7, 0.75, game.now_ms());
        game.zombies.kill(7);
        zombie.health = 625;
        game.zombies.insert(zombie);
        game.zombies.tick(0, &connections[..1]);
        game.reconcile_zombie_contact(1, 7, 700);
        assert_eq!(game.zombies.health(7), Some(0.625));
    }

    #[test]
    fn crawler_wheel_reports_allow_batch_jitter_without_increasing_sustained_rate() {
        let payload = crawler_report();
        let kind = PacketType::VehicleHitZombie;
        let mut game = crash_fixture(Box::new(MemoryStore::new()));
        let mut zombie = nec_proto::zombie::ZombiePacket::new(7, 12.0, 10.0);
        zombie.health = 1000;
        zombie.boolean_variables = Some(0x108);
        game.zombies.insert(zombie);
        game.outbox.clear();
        // Stock crawl frame 694 and following. A delayed tick can leave
        // only 60 ms between processing two 100 ms driver reports.
        for (now, motion, count) in [
            (1000, 980, 1), (1001, 980, 1), (1060, 980, 1),
            (1060, 1050, 2), (1120, 1110, 2), (1205, 1200, 3),
        ] {
            let car = game.vehicles.live.get_mut(&1).unwrap();
            car.physics.speed_kmh = 19.355738;
            car.physics.velocity = [0.0, 0.0, 5.376594];
            car.last_impact_motion = Some((1, motion, car.physics.speed_kmh));
            game.on_vehicle_impact_at(1, kind, &payload, now);
            let loss = 1.0 - game.zombies.health(7).unwrap();
            assert!((loss - 0.13951021 * count as f32).abs() < 0.0001, "{now}: {loss}");
            let hits: Vec<_> = game.outbox.iter()
                .filter(|m| m.kind == kind && m.target == Target::Player(3)).collect();
            assert_eq!(hits.len(), count);
            assert_eq!(hits.last().unwrap().payload, payload);
        }
    }

    #[test]
    fn prone_player_wheel_contacts_relay_floor_and_accept_the_next_native_hit() {
        // Stock packet 165, frames 439 and 453 were 108 ms apart.
        let hex = concat!(
            "0000010000000000000000000000000000000000003f80000009000000000000",
            "00000000000000000000fe00040100200005466c6f6f72000000000000000000",
            "00000000003f800000090000000000000000000000000000003eea1c40bc5f27",
            "d8bf1c08dc000000000000000000000000000000000000000000000000000000",
            "00",
        );
        let mut payload: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        payload[..2].copy_from_slice(&1_i16.to_be_bytes());
        payload[41..43].copy_from_slice(&1_i16.to_be_bytes());
        payload[43..45].copy_from_slice(&3_i16.to_be_bytes());
        let kind = PacketType::VehicleHitPlayer;
        let mut game = crash_fixture(Box::new(MemoryStore::new()));
        game.health_rules.pvp = true;
        game.health_rules.safety = false;
        game.sandbox.pedestrian_damage = 3;
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.physics.speed_kmh = -10.87;
        car.physics.velocity = [0.0, 0.0, -3.02];
        car.last_impact_motion = Some((1, 1000, car.physics.speed_kmh.abs()));
        for (now, count) in [(1000, 1), (1001, 1), (1099, 1), (1108, 2), (1451, 2)] {
            game.on_vehicle_impact_at(1, kind, &payload, now);
            let loss: f32 = game.bodies[&3].condition.body.parts.iter()
                .map(|p| 100.0 - p.health).sum();
            assert_eq!(loss, 9.0 * count as f32, "at {now}");
            let hits: Vec<_> = game.outbox.iter()
                .filter(|m| m.kind == kind && m.target == Target::Player(3)).collect();
            assert_eq!(hits.len(), count);
            assert_eq!(&hits[0].payload[46..55], b"\x00\x20\x00\x05Floor");
        }
        // Feed actual driver snapshots across the wheel-contact threshold.
        let mut frame = game.vehicles.live[&1].physics.clone();
        let mut standing = payload.clone();
        standing[47] &= !0x20;
        for (i, (kmh, running, count)) in [
            (-2.99, true, 2),
            (-4.0, false, 2),
            (-3.0, true, 3),
            (-4.0, true, 4),
            (-5.0, true, 5),
        ].into_iter().enumerate() {
            game.skew_ms += 2_000;
            game.vehicles.live.get_mut(&1).unwrap().engine = running;
            frame.time = 2000 + i as i64 * 150;
            frame.position[1] -= 0.13;
            frame.speed_kmh = kmh;
            frame.velocity[2] = kmh / 3.6;
            game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &frame.encode(), frame.time);
            game.on_vehicle_impact(1, kind, &standing);
            assert!(!game.outbox.iter().any(|m| m.kind == kind && m.payload[47] == 0));
            game.on_vehicle_impact(1, kind, &payload);
            let hits = game.outbox.iter()
                .filter(|m| m.kind == kind && m.target == Target::Player(3)).count();
            assert_eq!(hits, count, "{kmh} km/h, engine running {running}");
        }
    }

    fn highway_contact() -> (Game, Vec<u8>) {
        // Native vehicle hit 909 in the highway baseline. Normalize runtime IDs.
        let hex = concat!(
            "0001010000000000000000000000000000000000003f80000009000000000000",
            "00000000000000000000010000010000000b4869745265616374696f6e000000",
            "00000000000000000000003f8000000900000000000000000000000000000040",
            "100000bcf78e7e403ffd82000000000000000000000000000000000000000000",
            "00000000000000",
        );
        let mut payload: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        payload[43..45].copy_from_slice(&3_i16.to_be_bytes());
        let mut game = crash_fixture(Box::new(MemoryStore::new()));
        game.health_rules.pvp = true;
        game.health_rules.safety = false;
        game.positions.insert(1, (10642.0, 9505.751, 0.0));
        game.positions.insert(3, (10641.968, 9510.0, 0.0));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.position = [10642.0, 9505.751, 0.0];
        car.physics.speed_kmh = 55.932;
        car.physics.velocity = [0.0, 0.1, 15.557];
        car.last_impact_motion = Some((1, 1000, car.physics.speed_kmh.abs()));
        game.outbox.clear();
        (game, payload)
    }

    #[test]
    fn zombie_vehicle_reaction_precedes_death_and_uses_server_outcome() {
        // Stock 42.23 frames 5518/5519. Normalize runtime IDs.
        let hex = concat!(
            "0004010000000000000000000000000000000000003f80000009000000000000",
            "00000000000000000000f22419020015000000000000000100000000400285b5",
            "3e0b1954402dcffc000000000000000000010101000000000000000000000000",
            "00000000",
        );
        let mut bytes: Vec<_> = (0..hex.len()).step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        bytes[..2].copy_from_slice(&1_i16.to_be_bytes());
        bytes[41..43].copy_from_slice(&1_i16.to_be_bytes());
        bytes[43..45].copy_from_slice(&7_i16.to_be_bytes());
        let kind = PacketType::VehicleHitZombie;
        for lethal in [false, true] {
            let (mut game, _) = highway_contact();
            let mut zombie = nec_proto::zombie::ZombiePacket::new(7, 10642., 9508.);
            zombie.health = 1000;
            game.zombies.insert(zombie);
            if !lethal {
                let car = game.vehicles.live.get_mut(&1).unwrap();
                car.physics.velocity[2] = 4.;
                car.physics.speed_kmh = 14.4;
                car.last_impact_motion = Some((1, 1000, 14.4));
            }
            game.on_vehicle_impact_at(1, kind, &bytes, 1000);
            let hits: Vec<_> = game.outbox.iter().filter(|m| m.kind == kind).collect();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].target, Target::Player(3));
            let mut expected = bytes.clone();
            if !lethal { expected[47] &= !1; }
            assert_eq!(hits[0].payload, expected);
            let packets: Vec<_> = game.outbox.iter().map(|m| m.kind).collect();
            if lethal {
                let death = packets.iter().position(|k| *k == PacketType::ZombieDeath).unwrap();
                assert!(packets.iter().position(|k| *k == kind).unwrap() < death);
                // A repeated collision report must not credit the driver twice.
                game.on_vehicle_impact_at(1, kind, &bytes, 1100);
                let key = game.inventory.loaded_player_profile_key(1).unwrap();
                let saved = nec_proto::health::SavedProfile::decode(
                    &game.inventory.store().get(&key).unwrap(),
                ).unwrap();
                assert_eq!(saved.condition.zombie_kills, 1);
            } else {
                assert!(!packets.contains(&PacketType::ZombieDeath));
                assert!(game.zombies.health(7).unwrap() > 0.);
            }
            assert_eq!(game.bodies[&1].condition.zombie_kills, i32::from(lethal));
            assert_eq!(game.bodies[&2].condition.zombie_kills, 0);
            assert_eq!(game.bodies[&3].condition.zombie_kills, 0);
        }
    }

    #[test]
    fn standing_zombie_contact_survives_queued_physics() {
        // 42.23 impact8 frame 7925. Physics 7883 was the last admitted
        // sample; 7918 was still queued. Normalize only runtime IDs.
        let hex = concat!(
            "0004010000000000000000000000000000000000003f80000009000000000000",
            "000000000000000000000d000f0200110000000000000001000000003ff735f2",
            "3efdda874021b938000000000000000000000101000000000000000000000000",
            "00000000",
        );
        let mut bytes: Vec<_> = (0..hex.len()).step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        bytes[..2].copy_from_slice(&1_i16.to_be_bytes());
        bytes[41..43].copy_from_slice(&1_i16.to_be_bytes());
        bytes[43..45].copy_from_slice(&7_i16.to_be_bytes());
        let kind = PacketType::VehicleHitZombie;
        for (age, dx, dy, vz, accepted) in [
            (338, 0.516, 6.813, 14.862015, true),
            (451, 0.516, 6.813, 14.862015, false), // stale
            (338, 0.516, 6.813, -14.862015, false), // reversing
            (338, 3.6, 6.813, 14.862015, false), // adjacent lane
            (338, 0.516, 8.1, 14.862015, false), // beyond two frames
        ] {
            let (mut game, _) = highway_contact();
            let (x, y) = (10642., 9503.893);
            game.positions.insert(1, (x, y, 0.));
            let car = game.vehicles.live.get_mut(&1).unwrap();
            car.saved.position = [x, y, 0.];
            car.physics.velocity = [0.000038776307, 0.10003665, vz];
            car.physics.speed_kmh = 53.439762;
            car.last_impact_motion = Some((1, 225699 - age, car.physics.speed_kmh));
            let mut zombie = nec_proto::zombie::ZombiePacket::new(7, x + dx, y + dy);
            zombie.health = 1000;
            game.zombies.insert(zombie);
            game.on_vehicle_impact_at(1, kind, &bytes, 225699);
            let relays = game.outbox.iter()
                .filter(|m| m.kind == kind && m.target == Target::Player(3)).count();
            assert_eq!(relays, usize::from(accepted), "age={age} dx={dx} dy={dy} vz={vz}");
            assert_eq!(game.outbox.iter().any(|m| m.kind == PacketType::ZombieDeath), accepted);
            if !accepted {
                assert_eq!(game.zombies.health(7), Some(1.0));
            }
        }
    }

    #[test]
    fn vehicle_contact_checks_registered_driver_and_distance_separately() {
        let kind = PacketType::VehicleHitPlayer;
        for (seat, far, policy, reports, connected) in [
            (-1, false, 2, 1, false),
            (2, false, 3, 1, true),
            (2, false, 4, 1, true),
            (1, true, 2, 2, false),
        ] {
            let (mut game, payload) = highway_contact();
            game.setup_m7_options(&format!("AntiCheatHit={policy}"), None, None).unwrap();
            let login = nec_proto::Login {
                username: "driver".into(),
                password: crate::game::services::FIXTURE_VERIFIER.into(),
                client_version: "42.23.0".into(),
                auth_type: 1,
            };
            game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
            game.mark_services_joined(1);
            game.health_rules.pvp = true;
            game.health_rules.safety = false;
            game.vehicles.live.get_mut(&1).unwrap().seats[0] = seat;
            if far {
                game.positions.get_mut(&3).unwrap().0 += 30.0;
            }
            game.outbox.clear();
            for _ in 0..reports {
                assert!(game.has_login(1));
                game.on_vehicle_impact_at(1, kind, &payload, 1000);
            }
            assert_eq!(game.has_login(1), connected);
            assert!(game.vehicles.impacts.is_empty());
            assert!(!game.outbox.iter().any(|m| m.kind == kind));
            let saved = game.inventory.store().meta("m7:accounts:v1").unwrap();
            let text = String::from_utf8(saved).unwrap();
            assert_eq!(text.contains("AntiCheatHit"), policy != 4);
            if policy != 4 {
                let reason = if far { "distance=" } else if seat == -1 { "driver not found" } else { "driver is not authorized" };
                assert!(text.contains(reason));
            }
        }
    }

    #[test]
    fn vehicle_contact_local_driver_belongs_to_the_connection_without_echo() {
        let (mut game, mut payload) = highway_contact();
        let kind = PacketType::VehicleHitPlayer;
        let pos = game.positions[&1];
        game.stage_local(1, 2, 1, pos);
        game.positions.insert(2, pos);
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.seats.swap(0, 1);
        car.last_impact_motion.as_mut().unwrap().0 = 2;
        // Match the native highway fixture arrival relative to its motion sample.
        game.on_vehicle_impact_at(1, kind, &payload, 1110);
        assert!(game.vehicles.impacts.is_empty(), "passenger is not the driver");
        payload[..2].copy_from_slice(&2_i16.to_be_bytes());
        game.on_vehicle_impact_at(3, kind, &payload, 1110);
        assert!(game.vehicles.impacts.is_empty(), "unrelated connection");
        game.on_vehicle_impact_at(1, kind, &payload, 1110);
        assert_eq!(game.vehicles.impacts.len(), 1);
        let peers: Vec<_> = game.outbox.iter().filter(|m| m.kind == kind)
            .map(|m| m.target).collect();
        assert_eq!(peers, [Target::Player(3)]);
    }

    #[test]
    fn vehicle_contact_uses_the_towing_driver_but_never_a_lease_holder() {
        let mut game = attached_pair();
        assert_eq!(game.vehicles.contact_driver(2), None);
        let root = game.vehicles.live.get_mut(&1).unwrap();
        root.seats[0] = 1;
        root.driver_control = true;
        root.lease = None;
        assert_eq!(game.vehicles.contact_driver(2), Some(1));
        let mut frame = game.vehicles.live[&2].physics.clone();
        frame.position[0] += 0.1;
        frame.speed_kmh = 9.0;
        frame.velocity = [2.5, 0.0, 0.0];
        frame.time = 20;
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsReliable, &frame.encode(), 20);
        assert_eq!(game.vehicles.live[&2].last_impact_motion.map(|motion| motion.0), Some(1));
        game.vehicles.live.get_mut(&1).unwrap().seats[0] = -1;
        assert_eq!(game.vehicles.contact_driver(2), None);
    }

    #[test]
    fn lethal_vehicle_contact_syncs_final_damage_before_one_attributed_death() {
        let (mut game, payload) = highway_contact();
        game.sandbox.pedestrian_damage = 3;
        let body = game.bodies.get_mut(&3).unwrap();
        body.reduce_general_health(99.5);
        assert!((body.overall() - 0.5).abs() < 0.001);
        // Stock finalhit frame 734. The death in frame 813 carries its angle.
        let motion = "000000462648fd4614971800000000bf490fdc000000000000000000400001003c23d70a00ffff";
        let mut bytes: Vec<_> = (0..motion.len()).step_by(2)
            .map(|i| u8::from_str_radix(&motion[i..i+2], 16).unwrap()).collect();
        bytes[..2].copy_from_slice(&3_i16.to_be_bytes());
        game.latest_player_motion.insert(3, bytes);
        for now in [1110, 1111] {
            game.on_vehicle_impact_at(1, PacketType::VehicleHitPlayer, &payload, now);
        }
        assert!(game.pending_player_deaths.contains_key(&3));
        assert_eq!(game.outbox.iter().filter(|out| out.kind == PacketType::BloodSplatter).count(), 1);
        assert!(!game.vehicles.trails.is_empty());
        assert_eq!(game.inventory.corpses_on(10641, 9510, 0), 0);
        assert!(game.outbox.iter().all(|out| out.kind != PacketType::PlayerDeath));
        game.skew_ms += 1_001;
        game.tick();
        assert!(game.dead.contains(&3));
        assert_eq!(game.inventory.corpses_on(10641, 9510, 0), 1);
        let deaths: Vec<_> = game.outbox.iter().enumerate()
            .filter(|(_, out)| out.kind == PacketType::PlayerDeath && out.target == Target::Player(3))
            .collect();
        assert_eq!(deaths.len(), 1);
        let (death, _) = nec_proto::lifecycle::PlayerDeath::decode_with_inventory(
            &deaths[0].1.payload,
        ).unwrap();
        assert_eq!(death.killer, (1, super::super::CHARACTER_PLAYER));
        assert_eq!(death.character, (3, super::super::CHARACTER_PLAYER));
        // The fall moves backwards once, even with a duplicate report.
        assert!((death.position[0] - 10641.77).abs() < 0.01);
        assert!((death.position[1] - 9510.21).abs() < 0.01);
        assert_eq!(death.position[2], 0.0);
        assert_eq!(death.angle.to_bits(), 0xbf490fdc);
        let updates: Vec<_> = game.outbox.iter().take(deaths[0].0)
            .filter(|out| out.target == Target::Player(3)
                && matches!(out.kind, PacketType::VehicleHitPlayer | PacketType::PlayerInjuries | PacketType::PlayerDamage))
            .map(|out| out.kind).collect();
        assert_eq!(updates, [PacketType::VehicleHitPlayer, PacketType::PlayerInjuries, PacketType::PlayerDamage]);
    }

    #[test]
    fn highway_report_after_the_last_snapshot_relays_once_without_default_injury() {
        let (mut game, payload) = highway_contact();
        let kind = PacketType::VehicleHitPlayer;
        for (now, count) in [(1000, 0), (1110, 1), (1111, 1)] {
            game.on_vehicle_impact_at(1, kind, &payload, now);
            let hits = game.outbox.iter()
                .filter(|m| m.kind == kind && m.target == Target::Player(3)).count();
            assert_eq!(hits, count, "at {now}");
            assert_eq!(game.bodies[&3].overall(), 100.0);
            assert!(!game.dead.contains(&3));
        }
    }

    #[test]
    fn pedestrian_bodywork_consumes_only_a_matching_driver_contact() {
        let mut game = game();
        for actor in [1, 2] {
            game.player_ready(actor, (11.0, 10.0, 0.0));
            game.vehicle_chunk(actor, 1, 1);
        }
        game.tick_vehicles();
        game.vehicles.live.get_mut(&1).unwrap().engine = true;
        game.on_vehicle_packet(
            1,
            PacketType::VehicleEnter,
            &vehicle::seat_change(1, 0, 0, None),
            100,
        );
        game.vehicle_pedestrian_damage(1, 1, [6, 0], 101);
        assert_eq!(game.vehicles.live[&1].saved.blood, [0; 4]);
        let now = game.now_ms();
        game.vehicles.live.get_mut(&1).unwrap().pedestrian_contacts[0] = Some((1, now, 6));
        game.vehicle_pedestrian_damage(2, 1, [6, 0], 102);
        game.vehicle_pedestrian_damage(1, 1, [7, 0], 103);
        game.vehicle_pedestrian_damage(1, 1, [0, 6], 104);
        assert_eq!(game.vehicles.live[&1].saved.blood, [0; 4]);
        game.vehicle_pedestrian_damage(1, 1, [6, 0], 105);
        game.vehicle_pedestrian_damage(1, 1, [6, 0], 106);
        assert_eq!(game.vehicles.live[&1].saved.blood, [1, 0, 0, 0]);
    }

    #[test]
    fn timed_vehicle_action_decodes_stock_part_and_publishes_after_validation() {
        let mut game = game();
        let script = Arc::get_mut(&mut game.vehicles.content)
            .unwrap()
            .scripts
            .get_mut("Base.CarNormal")
            .unwrap();
        script.parts.push(nec_game::vehicle_content::Part {
            name: "DoorFrontLeft".into(),
            door: true,
            ..Default::default()
        });
        game.vehicle_chunk(1, 1, 1);
        game.vehicle_chunk(2, 1, 1);
        game.tick_vehicles();
        game.outbox.clear();
        let mut request = vec![7, 1, 0, 0];
        nec_proto::services::put_utf(&mut request, "ISOpenVehicleDoor");
        nec_proto::services::put_utf(&mut request, "");
        put_i32(&mut request, 3);
        request.push(1);
        nec_proto::services::put_utf(&mut request, "character");
        request.extend([8, 0, 0, 0]);
        request.push(1);
        nec_proto::services::put_utf(&mut request, "vehicle");
        request.push(12);
        put_i16(&mut request, 1);
        request.push(1);
        nec_proto::services::put_utf(&mut request, "part");
        request.push(11);
        put_i16(&mut request, 1);
        nec_proto::services::put_utf(&mut request, "DoorFrontLeft");
        let peer = "127.0.0.1:13829".parse().unwrap();
        game.on_net_timed_action(peer, 1, &request);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].payload[1], 2);
        game.tick();
        let key = Key::Meta(format!("{RECORD_PREFIX}1"));
        let bytes = game.inventory.store().get(&key).unwrap();
        let saved: Saved = serde_json::from_slice(&bytes).unwrap();
        assert!(saved.parts["DoorFrontLeft"].door_open);
        let delta = game
            .outbox
            .iter()
            .find(|packet| {
                packet.kind == PacketType::VehicleUpdate && packet.target == Target::Player(2)
            })
            .unwrap();
        assert_eq!(
            i16::from_be_bytes(delta.payload[14..16].try_into().unwrap()),
            vehicle::PART_DOOR
        );
    }

    fn attached_pair() -> Game {
        let mut game = game();
        for player in [1, 2] {
            game.vehicle_chunk(player, 1, 1);
        }
        game.tick_vehicles();
        let command = Command {
            slot: 0,
            module: "vehicle".into(),
            verb: "attachTrailer".into(),
            args: vec![
                (Value::Text("vehicleA".into()), Value::Number(1.0)),
                (Value::Text("vehicleB".into()), Value::Number(2.0)),
                (
                    Value::Text("attachmentA".into()),
                    Value::Text("trailer".into()),
                ),
                (
                    Value::Text("attachmentB".into()),
                    Value::Text("trailer".into()),
                ),
            ],
        };
        game.on_vehicle_command(1, &command, 10);
        game
    }

    #[test]
    fn remove_vehicles_keeps_occupied_tow_and_does_not_reseed_the_detached_trailer() {
        let mut game = attached_pair();
        assert!(game.vehicles.live[&1].saved.towing.is_some());
        game.vehicles.live.get_mut(&1).unwrap().seats[0] = 0;
        game.remove_local_vehicles(&[(131.5, 15., 0.)], 120.).unwrap();
        assert_eq!(game.vehicles.live.len(), 2);
        game.outbox.clear();
        game.remove_local_vehicles(&[(11., 10., 0.)], 120.).unwrap();
        assert_eq!(game.vehicles.live.len(), 1);
        assert!(game.vehicles.live[&1].saved.towing.is_none());
        assert_eq!(game.vehicles.live[&1].seats[0], 0);
        for kind in [PacketType::VehicleTowingDetach, PacketType::VehicleRemove] {
            assert_eq!(game.outbox.iter().filter(|m| m.kind == kind).count(), 2);
        }
        game.set_vehicle_content(game.vehicles.content.clone(), game.vehicles.rules).unwrap();
        game.vehicle_chunk(1, 1, 1);
        assert_eq!(game.vehicles.live.len(), 1);
        assert_eq!(game.vehicles.last_durable, 2);
        assert!(game.vehicles.live[&1].saved.towing.is_none());
    }

    #[test]
    fn remove_vehicles_commits_storage_before_invalidating_observers() {
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_vehicle_game_with_store(store);
        let glove = game.vehicles.content.scripts["Base.CarNormal"].parts.iter()
            .position(|part| part.name == "GloveBox").unwrap();
        assert!(game.inventory.vehicle_contents(1, glove).is_some());
        game.outbox.clear();
        fail();
        assert!(game.remove_local_vehicles(&[(11., 10., 0.)], 120.).is_err());
        assert!(game.vehicles.knows(1, 1));
        assert!(game.outbox.is_empty());
        assert!(game.inventory.vehicle_contents(1, glove).is_some());
        game.remove_local_vehicles(&[(11., 10., 0.)], 120.).unwrap();
        assert!(game.inventory.vehicle_contents(1, glove).is_none());
        assert!(!game.vehicles.knows(1, 1));
        assert!(game.inventory.store().meta_entries("m8:vehicle-container:1:").unwrap().is_empty());
    }

    #[test]
    fn engine_noise_tracks_rpm_options_range_and_shutdown() {
        let mut game = attached_pair();
        game.positions.insert(2, (37.0, 36.0, 3.0));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.parts.entry("Engine".into()).or_default();
        car.engine = true;
        let pulses = |game: &mut Game, now| {
            game.outbox.clear();
            game.tick_vehicle_audio(now);
            game.outbox.iter().filter(|p| p.kind == PacketType::WorldSoundPacket)
                .map(|p| {
                    let b = &p.payload;
                    assert_eq!(&b[29..32], &[0, 1, 1]);
                    let radius = i32::from_be_bytes(b[12..16].try_into().unwrap());
                    let volume = i32::from_be_bytes(b[16..20].try_into().unwrap());
                    (p.target == Target::Player(2), radius, volume, b[32])
                }).collect::<Vec<_>>()
        };
        assert_eq!(game.engine_attraction_modifier(), 0.5);
        let idle = pulses(&mut game, 1000);
        assert!(idle.contains(&(false, 8, 6, 1)));
        assert!(idle.contains(&(true, 26, 6, 0)));
        assert!(!idle.iter().any(|p| p.0 && p.3 == 1));
        assert!(pulses(&mut game, 1099).is_empty());
        game.setup_m7_options("CarEngineAttractionModifier=2", None, None).unwrap();
        let louder = pulses(&mut game, 1100);
        assert!(louder.contains(&(false, 8, 14, 1)));
        assert!(louder.contains(&(false, 26, 14, 0)));
        game.vehicles.live.get_mut(&1).unwrap().physics.engine_speed = 2500.0;
        assert!(pulses(&mut game, 1200).contains(&(false, 25, 50, 1)));
        game.setup_m7_options("CarEngineAttractionModifier=0", None, None).unwrap();
        assert!(pulses(&mut game, 1300).contains(&(false, 8, 6, 1)));
        game.vehicles.live.get_mut(&1).unwrap().engine = false;
        assert!(pulses(&mut game, 1400).is_empty());
        for value in ["NaN", "-0.1", "10.1", "inf"] {
            let ini = format!("CarEngineAttractionModifier={value}");
            assert!(game.setup_m7_options(&ini, None, None).is_err());
        }
    }

    #[test]
    fn towing_options_check_both_ends_but_never_prevent_detach() {
        let mut game = attached_pair();
        let setup = "DisableVehicleTowing=true\nDisableTrailerTowing=false\nDisableBurntTowing=true";
        game.setup_m7_options(setup, None, None).unwrap();
        assert!(game.towing_enabled_for("Base.Trailer"));
        assert!(!game.towing_enabled_for("Base.TrailerBurnt"));
        game.vehicle_tow(1, 1, None, false, 20);
        assert!(game.vehicles.links(1).is_empty());
        game.outbox.clear();
        let hitch = Some((2, "trailer", "trailer"));
        game.vehicle_tow(1, 1, hitch, false, 30);
        assert!(game.vehicles.links(1).is_empty());
        assert!(game.outbox.is_empty());
        game.setup_m7_options("DisableTrailerTowing=true", None, None).unwrap();
        assert!(!game.towing_enabled_for("Base.Trailer"));
        assert!(game.towing_enabled_for("Base.TrailerBurnt"));
        // Change just one end of the pair. A disabled type at either
        // attachment must prevent creating a link or granting a lease.
        for (end, script, option) in [
            (2, "Base.Trailer", "DisableTrailerTowing=true"),
            (1, "Base.CarNormalBurnt", "DisableBurntTowing=true"),
        ] {
            game.setup_m7_options(option, None, None).unwrap();
            let original = game.vehicles.live[&end].saved.script.clone();
            let scripts = &mut Arc::get_mut(&mut game.vehicles.content).unwrap().scripts;
            scripts.insert(script.into(), scripts[&original].clone());
            game.vehicles.live.get_mut(&end).unwrap().saved.script = script.into();
            game.vehicle_tow(1, 1, hitch, false, 35);
            assert!(game.vehicles.links(1).is_empty());
            assert!(game.outbox.is_empty());
            game.vehicles.live.get_mut(&end).unwrap().saved.script = original;
        }
        game.vehicle_tow(1, 1, hitch, false, 40);
        assert_eq!(game.vehicles.links(1), [(1, 2)]);
        assert!(game.setup_m7_options("DisableBurntTowing=maybe", None, None).is_err());
    }

    #[test]
    fn spontaneous_hitch_break_requires_the_physics_owner_and_preserves_motion() {
        for (driver, reported) in [(true, 1), (false, 2)] {
            let mut game = attached_pair();
            if driver {
                let lead = game.vehicles.live.get_mut(&1).unwrap();
                lead.seats[0] = 1;
                lead.driver_control = true;
                lead.lease = None;
            }
            for car in game.vehicles.live.values_mut() {
                car.physics.speed_kmh = 35.28;
            }
            let mut command = Command {
                slot: 0,
                module: "vehicle".into(),
                verb: "detachTrailer".into(),
                args: vec![(Value::Text("vehicle".into()), Value::Number(f64::from(reported)))],
            };
            game.outbox.clear();
            game.on_vehicle_command(1, &command, 15);
            command.verb = "detachTrailerSpontaneous".into();
            game.on_vehicle_command(2, &command, 16);
            assert!(game.outbox.is_empty());
            assert_eq!(game.vehicles.live[&2].towed_by, Some(1));
            game.on_vehicle_command(1, &command, 17);
            assert!(game.vehicles.live[&1].saved.towing.is_none());
            assert_eq!(game.vehicles.live[&2].towed_by, None);
            assert_eq!(game.vehicles.auth(1, 18), (if driver { 3 } else { 1 }, 1));
            assert_eq!(game.vehicles.auth(2, 18), (1, 1));
            assert_eq!(game.vehicles.live[&2].physics.speed_kmh, 35.28);
            assert_eq!(game.vehicles.auth(2, 17 + COLLIDE_LEASE_MS), (0, -1));
            assert_eq!(game.outbox.iter().filter(|msg| msg.kind == PacketType::VehicleTowingDetach).count(), 2);
            game.outbox.clear();
            game.on_vehicle_command(1, &command, 19);
            assert!(game.outbox.is_empty());
        }
    }

    #[test]
    fn hitch_corrections_keep_both_ends_owned_until_release_or_idle() {
        for moving in [1, 2] {
            let mut game = attached_pair();
            let mut frame = game.vehicles.live[&moving].physics.clone();
            let hash = collision_motion_hash(&frame);
            // Sub-centimetre hitch corrections can be invisible to the
            // single-car motion hash. Repeating an unchanged pose must
            // still allow the fallback timer to expire.
            for now in [310, 610, 910, 1210, 1510, 1810, 2110, 2410, 2710] {
                frame.time = now;
                frame.position[0] += 0.0001;
                assert_eq!(collision_motion_hash(&frame), hash);
                game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &frame.encode(), now);
            }
            frame.time = 3010;
            game.on_vehicle_packet(1, PacketType::VehiclePhysicsUnreliable, &frame.encode(), 3010);
            for id in [1, 2] {
                assert_eq!(game.vehicles.auth(id, 2710 + COLLIDE_LEASE_MS - 1), (1, 1));
                assert_eq!(game.vehicles.auth(id, 2710 + COLLIDE_LEASE_MS), (0, -1));
            }
            game.on_vehicle_packet(1, PacketType::VehicleCollide, &[0, moving as u8, 255, 255, 0], 3110);
            for id in [1, 2] {
                assert_eq!(game.vehicles.auth(id, 3110), (0, -1));
            }
        }
    }

    #[test]
    fn returning_tow_physics_to_server_stops_both_vehicles() {
        for reason in ["release", "timeout", "disconnect", "driver logout"] {
            let mut game = attached_pair();
            if reason == "driver logout" {
                let root = game.vehicles.live.get_mut(&1).unwrap();
                root.seats[0] = 1;
                root.driver_control = true;
                root.lease = None;
            }
            for id in [1, 2] {
                let mut frame = game.vehicles.live[&id].physics.clone();
                frame.position[0] += 0.1;
                frame.speed_kmh = 9.0;
                frame.velocity = [2.5, 0.0, 0.0];
                frame.time = 20;
                game.on_vehicle_packet(1, PacketType::VehiclePhysicsReliable, &frame.encode(), 20);
                assert!(!game.vehicles.live[&id].still(), "{reason} {id} initial");
            }
            if reason == "driver logout" {
                game.vehicles.live.get_mut(&1).unwrap().seats[1] = 2;
                game.leave_vehicles(2);
                for id in [1, 2] {
                    assert_eq!(game.vehicles.auth(id, 30), (3, 1));
                    assert_eq!(game.vehicles.live[&id].physics.speed_kmh, 9.0);
                }
            }
            game.outbox.clear();
            match reason {
                "release" => game.on_vehicle_packet(
                    1, PacketType::VehicleCollide, &[0, 2, 255, 255, 0], 30,
                ),
                "timeout" => {
                    game.vehicles.live.get_mut(&1).unwrap().lease.as_mut().unwrap().until = 0;
                    game.tick_vehicles();
                }
                _ => game.leave_vehicles(1),
            }
            for id in [1, 2] {
                let car = &game.vehicles.live[&id];
                assert_eq!(game.vehicles.auth(id, 30), (0, -1), "{reason} {id}");
                assert_eq!(car.physics.speed_kmh, 0.0, "{reason} {id} speed");
                assert_eq!(car.physics.velocity, [0.0; 3], "{reason} {id} velocity");
                if reason != "driver logout" {
                    let mask = if reason == "disconnect" && id == 1 {
                        vehicle::AUTHORIZATION | vehicle::PASSENGERS
                    } else {
                        vehicle::AUTHORIZATION
                    };
                    let reset = game.vehicle_delta(id, mask, 30, None).unwrap();
                    assert!(game.outbox.iter().any(|message| {
                        message.kind == PacketType::VehicleUpdate
                            && message.target == Target::Player(2)
                            && message.payload == reset
                    }), "{reason} {id} observer");
                }
            }
        }
    }

    #[test]
    fn towing_survives_reload_and_vehicle_inventory_rejects_a_stale_square() {
        let mut game = attached_pair();
        assert_eq!(game.vehicles.links(1), [(1, 2)]);
        assert_eq!(game.vehicles.auth(1, 11), (1, 1));
        assert_eq!(game.vehicles.auth(2, 11), (1, 1));
        assert_eq!(game.vehicles.auth(2, 10 + COLLIDE_LEASE_MS), (0, -1));
        assert!(game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::VehicleTowingAttach
                && message.target == Target::Player(2)
                && message.payload == vehicle::towing_attach(1, 2, "trailer", "trailer")));
        game.outbox.clear();
        game.send_towing_state(2);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].kind, PacketType::VehicleTowingState);
        assert_eq!(game.outbox[0].target, Target::Player(2));
        assert_eq!(game.outbox[0].payload, vehicle::towing_state([(1, 2)].into_iter()));
        let old = game.vehicles.live[&2].position();
        let mut frame = game.vehicles.live[&2].physics.clone();
        frame.position[0] += 1.0;
        frame.time = 20;
        game.on_vehicle_packet(2, PacketType::VehiclePhysicsReliable, &frame.encode(), 20);
        assert_eq!(game.vehicles.live[&2].position(), old);
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsReliable, &frame.encode(), 20);
        assert_eq!(game.vehicles.live[&2].position(), frame.position);
        assert_eq!(game.vehicles.auth(2, 10 + COLLIDE_LEASE_MS), (1, 1));
        frame.time = 30;
        game.on_vehicle_packet(1, PacketType::VehiclePhysicsReliable, &frame.encode(), 30);
        let later = 20 + COLLIDE_LEASE_MS;
        assert_eq!(game.vehicles.auth(2, later), (0, -1));
        game.positions.insert(2, (12.5, 16.0, 0.0));
        let collision = |actor: i16, active| {
            let mut payload = 2_i16.to_be_bytes().to_vec();
            put_i16(&mut payload, actor);
            payload.push(u8::from(active));
            payload
        };
        game.outbox.clear();
        game.on_vehicle_packet(2, PacketType::VehicleCollide, &collision(2, true), later);
        for id in [1, 2] {
            assert_eq!(game.vehicles.auth(id, later), (1, 2));
            let update = game.vehicle_delta(id, vehicle::AUTHORIZATION, later, None).unwrap();
            assert!(game.outbox.iter().any(|message| {
                message.kind == PacketType::VehicleUpdate && message.payload == update
            }));
        }
        game.on_vehicle_packet(1, PacketType::VehicleCollide, &collision(-1, false), later);
        assert_eq!(game.vehicles.auth(2, later), (1, 2));
        game.on_vehicle_packet(2, PacketType::VehicleCollide, &collision(-1, false), later);
        assert_eq!(game.vehicles.auth(1, later), (0, -1));
        assert_eq!(game.vehicles.auth(2, later), (0, -1));
        game.on_vehicle_packet(2, PacketType::VehicleCollide, &collision(2, true), later);
        game.leave_vehicles(2);
        assert_eq!(game.vehicles.auth(1, later), (0, -1));
        assert_eq!(game.vehicles.auth(2, later), (0, -1));
        let contents = ContainerId::Vehicle {
            x: 11,
            y: 10,
            z: 0,
            vehicle: 1,
            part: 0,
        };
        let item = ItemRecord::plain(7, 4_000_000);
        game.inventory.insert_item(&contents, item.clone()).unwrap();
        let content = game.vehicles.content.clone();
        game.set_vehicle_content(content, VehicleRules::default())
            .unwrap();
        assert_eq!(game.vehicles.live.get(&2).unwrap().towed_by, Some(1));
        assert_eq!(game.inventory.items_in(&contents).unwrap(), [item]);
        game.inventory.move_vehicle(1, [12, 10, 0]);
        assert!(game.inventory.items_in(&contents).is_err());
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Operation {
    Start,
    Stop,
    Hotwire,
    Door(bool),
    Lock(bool),
    LockPassengerDoors(bool),
    Window(bool),
    Smash,
    Wash(wash::Wash),
    Dismantle { durable: i32, torch: i32 },
    Install(ContainerId, i32),
    Uninstall,
    Repair {
        tool: (ContainerId, i32),
        condition: i32,
        kind: service::Kind,
    },
    Fix(usize, usize),
    Tire(tire::Change),
    Pump(Pump),
    Fuel {
        item: (ContainerId, i32),
        fill: bool,
        litres: f32,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct Pump {
    object: ObjectRef,
    sprite: i32,
    tank_item: i32,
    fuel: f32,
    supply: PumpSupply,
    litres: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    id: i16,
    part: Option<usize>,
    operation: Operation,
    pub duration: i64,
}

impl Job {
    pub(super) fn vehicle_wash(&self) -> bool {
        matches!(self.operation, Operation::Wash(_))
    }

    pub fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISStartVehicleEngine"
                | "ISShutOffVehicleEngine"
                | "ISHotwireVehicle"
                | "ISOpenVehicleDoor"
                | "ISCloseVehicleDoor"
                | "ISLockVehicleDoor"
                | "ISUnlockVehicleDoor"
                | "ISLockDoors"
                | "ISOpenCloseVehicleWindow"
                | "ISSmashVehicleWindow"
                | "ISWashVehicle"
                | "ISRemoveBurntVehicle"
                | "ISInstallVehiclePart"
                | "ISUninstallVehiclePart"
                | "ISRepairEngine"
                | "ISTakeEngineParts"
                | "ISRepairLightbar"
                | "ISInflateTire"
                | "ISDeflateTire"
                | "ISFixVehiclePartAction"
                | "ISAddGasolineToVehicle"
                | "ISTakeGasolineFromVehicle"
                | "ISRefuelFromGasPump"
        )
    }
}

struct VehicleActionResult {
    fix: Option<fixing::Attempt>,
    sync_part: Option<usize>,
    saved: Saved,
    engine: bool,
    starter_failure: bool,
    mask: i16,
    edits: Vec<ItemEdit>,
    fuel_update: Option<(PacketType, Vec<u8>)>,
    pump_change: Option<PumpChange>,
    writes: Vec<StoreWrite>,
    body: Option<nec_game::body_damage::BodyHealth>,
}

impl Saved {
    // Vehicles.Create.Engine uses the saved quality, not engine part wear.
    fn engine_power(&self, script: &Script) -> i32 {
        if !self.parts.contains_key("Engine") {
            return 0;
        }
        let factor = (f64::from(self.engine_quality) * 1.6 / 100.).clamp(0.6, 1.);
        (f64::from(script.power) * factor) as i32
    }
}

fn installed_item(part: &PartState) -> Option<ItemRecord> {
    ItemRecord::from_bytes(part.item.clone()?).ok()
}

fn worn_capacity(capacity: f32, condition: i32) -> i32 {
    let condition = condition.clamp(0, 100) as f32;
    let factor = (condition + 20.0 * (100.0 - condition) / 100.0) / 100.0;
    ((capacity * factor).max(5.0) * 100.0).round() as i32 / 100
}

#[test]
fn story_parts_worn_capacity() {
    assert_eq!(worn_capacity(49., 17), 16);
    assert_eq!(worn_capacity(50., 0), 10);
    assert_eq!(worn_capacity(15., 0), 5);
    assert_eq!(worn_capacity(49., 100), 49);
}

fn tank_capacity(inventory: &Inventory, part: &PartState) -> f32 {
    let Some(item) = installed_item(part) else {
        return 0.0;
    };
    let Some(info) = inventory.catalog().info(item.registry_id()) else {
        return 0.0;
    };
    let capacity = info.script.max_item_capacity.max(0.0);
    if info.script.condition_affects_capacity {
        worn_capacity(capacity, part.condition as i32) as f32
    } else {
        capacity
    }
}

impl Game {
    fn pump_access(&self, actor: i16, id: i16, part: usize, object: ObjectRef) -> bool {
        let Some(car) = self.vehicles.live.get(&id) else {
            return false;
        };
        let Some(script) = self.vehicles.content.scripts.get(&car.saved.script) else {
            return false;
        };
        let Some(part) = script.parts.get(part) else {
            return false;
        };
        let at = (object.x, object.y, i32::from(object.z));
        let [x, y, z] = car.saved.position;
        part.gas_tank
            && !car.engine
            && self.vehicle_access(actor, id, true)
            && car.seat(actor).is_none()
            && part
                .area
                .as_ref()
                .and_then(|name| script.areas.get(name))
                .zip(self.positions.get(&actor))
                .is_some_and(|(&area, &position)| car.in_area(position, area))
            && self.near_site(actor, at, 3.5)
            && self.house_interaction_allowed(actor, at.0, at.1)
            && (x - at.0 as f32).hypot(y - at.1 as f32) <= 6.0
            && z.floor() as i32 == at.2
    }

    fn reconcile_pump_action(&mut self, id: i16, part: Option<usize>, object: ObjectRef) {
        if let Some(status) = self.pump_source(object, false) {
            self.publish_pump(object, status.supply.amount());
        }
        if self.vehicles.live.contains_key(&id) {
            self.broadcast_vehicle_delta(
                id,
                vehicle::PART_DATA,
                crate::server_nanos() / 1_000_000,
                part,
            );
        }
    }

    fn prepare_pump(
        &mut self,
        actor: i16,
        id: i16,
        part: usize,
        key: &str,
        object: ObjectRef,
    ) -> Result<Pump, &'static str> {
        if !self.pump_access(actor, id, part, object) {
            return Err("vehicle and player must both be near the pump");
        }
        let tank = self.vehicles.live[&id]
            .saved
            .parts
            .get(key)
            .ok_or("gas tank missing")?;
        let fuel = tank.fuel.ok_or("part is not a gas tank")?;
        let tank_item = installed_item(tank).ok_or("no tank installed")?.id();
        let room = tank_capacity(&self.inventory, tank) - fuel;
        let status = self.pump_source(object, true).ok_or("gas pump missing")?;
        if !status.powered {
            return Err("gas pump has no power");
        }
        let litres = room.min(status.supply.amount() * LITRES_PER_PUMP_UNIT);
        if litres <= 0.001 {
            return Err("there is no fuel to transfer");
        }
        Ok(Pump {
            object,
            sprite: status.sprite,
            tank_item,
            fuel,
            supply: status.supply,
            litres,
        })
    }

    fn check_vehicle_mechanics(
        &mut self,
        actor: i16,
        id: i16,
        saved: &Saved,
        part: &nec_game::vehicle_content::Part,
        recipe: &nec_game::vehicle_content::Mechanics,
        has_key: bool,
        edits: &mut Vec<ItemEdit>,
    ) -> Result<(), &'static str> {
        if self.player_mechanics_cheat(actor) {
            return Ok(());
        }
        let has_part = |name: &str| {
            saved
                .parts
                .get(name)
                .is_some_and(|part| part.item.is_some())
        };
        if recipe.installed.iter().any(|name| !has_part(name))
            || recipe.uninstalled.iter().any(|name| has_part(name))
        {
            return Err("part dependencies are unsatisfied");
        }
        if let Some(door) = &recipe.door {
            if saved
                .parts
                .get(door)
                .is_some_and(|door| door.item.is_some() && !door.door_open)
            {
                return Err("open the access door before servicing this part");
            }
        }
        if part.require_key
            && !has_key
            && !self.vehicles.rules.easy
            && !saved
                .parts
                .values()
                .any(|part| part.door_open || part.window_open)
        {
            return Err("this part requires access to the vehicle");
        }
        if recipe.empty
            && saved
                .parts
                .get(&part.name)
                .and_then(|part| part.fuel)
                .is_some_and(|fuel| fuel > 0.001)
        {
            return Err("drain the part before removing it");
        }
        if part.name.starts_with("Seat")
            && self.vehicles.live[&id]
                .seats
                .iter()
                .any(|occupant| *occupant >= 0)
        {
            return Err("empty the seat before servicing it");
        }
        let container = ContainerId::PlayerInventory { player: actor };
        let items = self
            .inventory
            .items_in(&container)
            .map_err(|_| "mechanics inventory unavailable")?;
        let mut used = HashSet::new();
        for tool in &recipe.tools {
            let matching: Vec<_> = items
                .iter()
                .filter(|item| {
                    !used.contains(&item.id())
                        && item.condition().unwrap_or(1) > 0
                        && self
                            .inventory
                            .catalog()
                            .info(item.registry_id())
                            .is_some_and(|info| {
                                tool.item
                                    .as_ref()
                                    .is_some_and(|kind| kind == &info.full_type)
                                    || tool
                                        .tag
                                        .as_ref()
                                        .is_some_and(|tag| info.script.tags.contains(tag))
                            })
                })
                .take(tool.count)
                .map(ItemRecord::id)
                .collect();
            if matching.len() != tool.count {
                return Err("mechanics tool or consumable is missing");
            }
            for id in matching {
                used.insert(id);
                if !tool.keep {
                    edits.push(ItemEdit {
                        container: container.clone(),
                        remove: Some(id),
                        insert: None,
                    });
                }
            }
        }
        Ok(())
    }

    fn consume_repair_materials(
        &mut self,
        actor: i16,
        materials: BTreeMap<String, i32>,
        edits: &mut Vec<ItemEdit>,
    ) -> Result<(), &'static str> {
        let container = ContainerId::PlayerInventory { player: actor };
        let items = self
            .inventory
            .items_in(&container)
            .map_err(|_| "mechanics inventory unavailable")?;
        for (name, mut count) in materials {
            let registry = self
                .inventory
                .catalog()
                .lookup(&name)
                .ok_or("repair material is unknown")?;
            for item in items
                .iter()
                .filter(|item| item.registry_id() == registry && item.condition().unwrap_or(1) > 0)
            {
                let uses = item
                    .base_fields()
                    .and_then(|fields| fields.uses)
                    .unwrap_or(1)
                    .max(0);
                let take = uses.min(count);
                if take == 0 {
                    continue;
                }
                let replacement = if take < uses {
                    Some(
                        self.inventory.catalog().with_item_uses(item, uses - take)
                            .ok_or("repair material has invalid uses")?,
                    )
                } else {
                    None
                };
                edits.push(ItemEdit {
                    container: container.clone(),
                    remove: Some(item.id()),
                    insert: replacement,
                });
                count -= take;
                if count == 0 {
                    break;
                }
            }
            if count > 0 {
                return Err("repair materials are missing");
            }
        }
        Ok(())
    }

    fn engine_repair_parts(
        &mut self,
        actor: i16,
        needed: usize,
    ) -> Result<Vec<ItemEdit>, &'static str> {
        let registry = self
            .inventory
            .catalog()
            .lookup("Base.EngineParts")
            .ok_or("missing engine parts registry")?;
        let mut open = vec![ContainerId::PlayerInventory { player: actor }];
        let mut seen = HashSet::new();
        let mut edits = Vec::new();
        while let Some(container) = open.pop() {
            for item in self
                .inventory
                .items_in(&container)
                .map_err(|_| "mechanic inventory unavailable")?
            {
                if item.registry_id() == registry {
                    edits.push(ItemEdit {
                        container: container.clone(),
                        remove: Some(item.id()),
                        insert: None,
                    });
                    if edits.len() == needed {
                        return Ok(edits);
                    }
                } else if item.bag().is_some() && seen.insert(item.id()) {
                    open.push(ContainerId::InventoryContainer {
                        player: actor,
                        world_item_id: item.id(),
                    });
                }
            }
        }
        if edits.is_empty() {
            Err("repairs require engine parts")
        } else {
            Ok(edits)
        }
    }

    fn vehicle_door_key(&mut self, actor: i16, id: i16, command: &Command, now: i64) {
        if !self.vehicle_access(actor, id, true) {
            return;
        }
        let mut saved = self.vehicles.live[&id].saved.clone();
        let edit = if command.verb == "putKeyOnDoor" {
            if saved.ignition.is_some() || saved.door_key.is_some() {
                return;
            }
            let Some(Value::Item(supplied)) = Value::get(&command.args, "key") else {
                return;
            };
            let Some((container, key)) = self.vehicle_key(actor, saved.key_id, Some(supplied.id())) else {
                return;
            };
            let id = key.id();
            saved.door_key = Some(key.into_bytes());
            ItemEdit {
                container,
                remove: Some(id),
                insert: None,
            }
        } else {
            let Some(key) = saved
                .door_key
                .take()
                .and_then(|bytes| ItemRecord::from_bytes(bytes).ok())
            else {
                return;
            };
            ItemEdit {
                container: ContainerId::PlayerInventory { player: actor },
                remove: None,
                insert: Some(key),
            }
        };
        let Ok(write) = saved.write() else { return };
        if self
            .inventory
            .apply_item_edits(std::slice::from_ref(&edit), vec![write])
            .is_err()
        {
            return;
        }
        self.vehicles
            .live
            .get_mut(&id)
            .expect("validated vehicle")
            .saved = saved;
        self.publish_item_edits(actor, vec![edit]);
        self.broadcast_vehicle_delta(id, vehicle::PROPERTIES, now, None);
    }

    pub(super) fn own_inventory_item(
        &mut self,
        actor: i16,
        container: &ContainerId,
        id: i32,
    ) -> Option<ItemRecord> {
        if !matches!(container, ContainerId::PlayerInventory { player } | ContainerId::InventoryContainer { player, .. } if *player == actor)
        {
            return None;
        }
        self.inventory
            .items_in(container)
            .ok()?
            .into_iter()
            .find(|item| item.id() == id)
    }

    pub(super) fn driver_vehicle(&self, actor: i16) -> Option<i16> {
        self.vehicles
            .live
            .iter()
            .find_map(|(&id, car)| (car.driver() == Some(actor)).then_some(id))
    }

    fn vehicle_key(&mut self, actor: i16, key_id: i32, item_id: Option<i32>) -> Option<(ContainerId, ItemRecord)> {
        let registry = self.inventory.catalog().lookup("Base.CarKey")?;
        let mut containers = vec![ContainerId::PlayerInventory { player: actor }];
        let mut seen = HashSet::new();
        while let Some(container) = containers.pop() {
            for item in self.inventory.items_in(&container).unwrap_or_default() {
                if item.registry_id() == registry
                    && item_id.is_none_or(|id| item.id() == id)
                    && item.key().is_some_and(|key| key.key_id == key_id)
                {
                    return Some((container, item));
                }
                if item.bag().is_some() && seen.insert(item.id()) {
                    containers.push(ContainerId::InventoryContainer {
                        player: actor,
                        world_item_id: item.id(),
                    });
                }
            }
        }
        None
    }

    fn vehicle_access(&self, actor: i16, id: i16, stationary: bool) -> bool {
        let Some(car) = self.vehicles.live.get(&id) else {
            return false;
        };
        let [x, y, _] = car.tile();
        !self.dead.contains(&actor)
            && self.vehicles.knows(actor, id)
            && (!stationary || car.still())
            && self.house_interaction_allowed(actor, x, y)
            && (car.seat(actor).is_some()
                || near(self.positions.get(&actor).copied(), car.position(), 4.5))
    }

    pub(super) fn prepare_vehicle_action(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = nec_proto::timed_action::arguments(&request.arguments)
            .map_err(|_| "invalid vehicle arguments")?;
        let named = |key| Argument::named(&args, key);
        let job = match request.kind.as_str() {
            "ISWashVehicle" => return self.prepare_vehicle_wash(actor, &args),
            "ISRemoveBurntVehicle" => return self.prepare_dismantle(actor, &args),
            "ISLockDoors" => {
                let Some(Argument::Vehicle(id)) = named("vehicle") else {
                    return Err("action names no vehicle");
                };
                let locked = named("locked")
                    .and_then(Argument::boolean)
                    .ok_or("door lock flag missing")?;
                Job {
                    id: *id,
                    part: None,
                    operation: Operation::LockPassengerDoors(locked),
                    duration: 10 * DURATION_UNIT_MS,
                }
            }
            "ISStartVehicleEngine" | "ISShutOffVehicleEngine" | "ISHotwireVehicle" => {
                let id = self
                    .driver_vehicle(actor)
                    .ok_or("actor is not the driver")?;
                let (operation, duration) = match request.kind.as_str() {
                    "ISStartVehicleEngine" => (Operation::Start, 0),
                    "ISShutOffVehicleEngine" => (Operation::Stop, 0),
                    _ => (Operation::Hotwire, 200 * DURATION_UNIT_MS),
                };
                Job {
                    id,
                    part: None,
                    operation,
                    duration,
                }
            }
            kind => {
                let Some(Argument::Part(id, key)) = named("part").or_else(|| named("vehiclePart"))
                else {
                    return Err("action names no vehicle part");
                };
                let id = *id;
                let car = self.vehicles.live.get(&id).ok_or("unknown vehicle")?;
                let script = self
                    .vehicles
                    .content
                    .scripts
                    .get(&car.saved.script)
                    .ok_or("unknown vehicle script")?;
                let part = script
                    .parts
                    .iter()
                    .position(|part| part.name == *key)
                    .ok_or("unknown part")?;
                let item = |game: &mut Game| -> Result<(ContainerId, i32), &'static str> {
                    let Some(Argument::Item(container, item)) = named("item") else {
                        return Err("action names no item");
                    };
                    let mut container = container.clone();
                    game.resolve_container_player(actor, &mut container);
                    game.own_inventory_item(actor, &container, *item)
                        .ok_or("vehicle item is not owned")?;
                    Ok((container, *item))
                };
                let (operation, units) = match kind {
                    "ISOpenVehicleDoor" => (Operation::Door(true), 0),
                    "ISCloseVehicleDoor" => (Operation::Door(false), 0),
                    "ISLockVehicleDoor" => (Operation::Lock(true), 0),
                    "ISUnlockVehicleDoor" => (Operation::Lock(false), 1),
                    "ISOpenCloseVehicleWindow" => (
                        Operation::Window(
                            named("open")
                                .and_then(Argument::boolean)
                                .ok_or("window open flag missing")?,
                        ),
                        50,
                    ),
                    "ISSmashVehicleWindow" => (Operation::Smash, 0),
                    "ISSmashWindow" => (Operation::Smash, 35),
                    "ISInstallVehiclePart" => {
                        let units = script.parts[part]
                            .install
                            .as_ref()
                            .ok_or("part is not installable")?
                            .time;
                        let (container, id) = item(self)?;
                        (Operation::Install(container, id), units)
                    }
                    "ISUninstallVehiclePart" => {
                        let units = script.parts[part]
                            .uninstall
                            .as_ref()
                            .ok_or("part is not removable")?
                            .time;
                        (Operation::Uninstall, units)
                    }
                    "ISInflateTire" | "ISDeflateTire" => {
                        let start = car.saved.parts.get(key)
                            .filter(|_| script.parts[part].air)
                            .and_then(PartState::pressure)
                            .ok_or("no installed air container")?;
                        let pump = if kind == "ISInflateTire" {
                            Some(item(self)?)
                        } else {
                            None
                        };
                        let change = tire::Change::new(start, pump, named("psiTarget").and_then(Argument::number))?;
                        let units = change.units();
                        (Operation::Tire(change), units)
                    }
                    "ISRepairEngine" | "ISTakeEngineParts" | "ISRepairLightbar" => {
                        let kind = match kind {
                            "ISTakeEngineParts" => service::Kind::Salvage,
                            "ISRepairLightbar" => service::Kind::Lightbar,
                            _ => service::Kind::Engine,
                        };
                        let condition = car
                            .saved
                            .parts
                            .get(key)
                            .ok_or("service part is missing")?
                            .condition;
                        (
                            Operation::Repair {
                                tool: item(self)?,
                                condition,
                                kind,
                            },
                            if kind == service::Kind::Lightbar { 200 } else { 300 },
                        )
                    }
                    "ISFixVehiclePartAction" => {
                        let index = |key| {
                            named(key)
                                .and_then(Argument::number)
                                .filter(|n| n.fract() == 0.0 && (0.0..=100.0).contains(n))
                                .map(|n| n as usize)
                                .ok_or("invalid repair selection")
                        };
                        (Operation::Fix(index("fixingNum")?, index("fixerNum")?), 60)
                    }
                    "ISRefuelFromGasPump" => {
                        let Some(Argument::Object(object)) = named("fuelStation") else {
                            return Err("gas pump reference missing");
                        };
                        let plan = self.prepare_pump(actor, id, part, key, *object);
                        if plan.is_err()
                            && self.near_site(actor, (object.x, object.y, i32::from(object.z)), 3.5)
                        {
                            self.reconcile_pump_action(id, Some(part), *object);
                        }
                        let pump = plan?;
                        let units = (pump.litres * 50.0).ceil() as i64;
                        (Operation::Pump(pump), units)
                    }
                    "ISAddGasolineToVehicle" | "ISTakeGasolineFromVehicle" => {
                        let tank = car.saved.parts.get(key).ok_or("gas tank missing")?;
                        let fuel = tank.fuel.ok_or("part is not a gas tank")?;
                        let capacity = tank_capacity(&self.inventory, tank);
                        let item = item(self)?;
                        let record = self
                            .own_inventory_item(actor, &item.0, item.1)
                            .ok_or("fuel item is missing")?;
                        let fluid = self
                            .inventory_fluid(&record)
                            .ok_or("item does not carry petrol")?;
                        if fluid.ingredients().any(|(name, _)| name != Some("Petrol")) {
                            return Err("item has an incompatible fluid");
                        }
                        let fill = kind == "ISAddGasolineToVehicle";
                        let litres = if fill {
                            fluid.amount().min((capacity - fuel).max(0.0))
                        } else {
                            (fluid.capacity() - fluid.amount()).min(fuel)
                        };
                        if litres <= 0.001 {
                            return Err("there is no fuel to transfer");
                        }
                        (
                            Operation::Fuel { item, fill, litres },
                            (litres * if fill { 25.0 } else { 50.0 }).ceil() as i64,
                        )
                    }
                    _ => return Err("unknown vehicle action"),
                };
                let duration = if matches!(operation, Operation::Install(..) | Operation::Uninstall) {
                    if self.player_mechanics_cheat(actor) {
                        DURATION_UNIT_MS
                    } else {
                        let level = self.bodies.get(&actor).map_or(0, |body|
                            nec_proto::health::perk_level(body.condition.mechanics_xp, false));
                        units * DURATION_UNIT_MS * (15 - i64::from(level)) / 15
                    }
                } else {
                    units * DURATION_UNIT_MS
                };
                Job {
                    id,
                    part: Some(part),
                    operation,
                    duration,
                }
            }
        };
        let result = self.vehicle_action_result(actor, &job, 1.0);
        if let (Err(_), Operation::Pump(pump)) = (&result, &job.operation) {
            self.reconcile_pump_action(job.id, job.part, pump.object);
        }
        result.map(|_| job)
    }

    fn vehicle_action_result(
        &mut self,
        actor: i16,
        job: &Job,
        progress: f32,
    ) -> Result<VehicleActionResult, &'static str> {
        let id = job.id;
        if !self.vehicle_access(actor, id, job.part.is_some()) {
            return Err("vehicle is out of reach or access");
        }
        let car = self.vehicles.live.get(&id).ok_or("unknown vehicle")?;
        let driver = car.driver() == Some(actor);
        let mut engine = car.engine;
        let starter_busy = car.starter_failure_until.is_some() || car.starter.is_some() || car.shutdown_until.is_some();
        let mut starter_failure = false;
        let mut saved = car.saved.clone();
        if let Operation::Pump(pump) = &job.operation {
            if !job
                .part
                .is_some_and(|part| self.pump_access(actor, id, part, pump.object))
            {
                return Err("vehicle and player must both be near the pump");
            }
        }
        let easy = self.vehicles.rules.easy;
        let carried_key = self.vehicle_key(actor, saved.key_id, None).is_some();
        let has_key = saved.ignition.is_some() || carried_key;
        let mut edits = Vec::new();
        let mut fuel_update = None;
        let mut pump_change = None;
        let writes = Vec::new();
        let mut fix_attempt = None;
        let mut sync_part = job.part;
        let mask = match &job.operation {
            Operation::Start if driver => {
                if starter_busy {
                    return Err("starter is busy");
                }
                if !engine {
                    let running_engine = saved
                        .parts
                        .get("Engine")
                        .is_some_and(|part| part.condition > 0);
                    let battery = saved
                        .parts
                        .get_mut("Battery")
                        .ok_or("vehicle has no battery")?;
                    let mut item =
                        installed_item(battery).ok_or("vehicle has no installed battery")?;
                    let charge = item
                        .base_fields()
                        .and_then(|fields| fields.uses)
                        .unwrap_or(1);
                    let delta = self
                        .inventory
                        .catalog()
                        .info(item.registry_id())
                        .and_then(|info| info.script.use_delta)
                        .unwrap_or(0.00001);
                    if !running_engine || saved.engine_quality == 0 {
                        return Err("engine cannot start this vehicle");
                    }
                    // Stock debits the attempt before checking the pre-attempt
                    // charge, key admission, and the later fuel check.
                    let current_charge = charge as f32 * delta;
                    starter_failure = current_charge <= 0.1;
                    let remaining_charge = (current_charge - 0.025).clamp(0.0, 1.0);
                    let remaining_uses = (remaining_charge / delta).round() as i32;
                    item = self.inventory.catalog()
                        .with_item_uses(&item, remaining_uses)
                        .ok_or("could not update battery charge")?;
                    battery.item = Some(item.into_bytes());
                    engine = !starter_failure && (has_key || easy || saved.hotwired);
                    if engine {
                        // Do not bill hours spent parked with part updates asleep.
                        saved.thermal_part_updates.insert("GasTank".into(), self.world_age);
                    }
                    sync_part = self.vehicles.content.scripts[&saved.script]
                        .parts.iter().position(|part| part.name == "Battery");
                    vehicle::ENGINE | vehicle::PART_ITEM
                } else {
                    vehicle::ENGINE
                }
            }
            Operation::Stop if driver => {
                let heater_stopped = engine && saved.cabin.shut_off_heater();
                engine = false;
                if heater_stopped {
                    sync_part = self.vehicles.content.scripts[&saved.script]
                        .parts
                        .iter()
                        .position(|part| part.name == "Heater");
                    vehicle::ENGINE | vehicle::PART_DATA
                } else {
                    vehicle::ENGINE
                }
            }
            Operation::Hotwire if driver => {
                let profession = self
                    .descriptors
                    .get(&actor)
                    .and_then(|desc| nec_proto::survivor_desc_profession(desc));
                if !self.has_capability(actor, "VehicleCheats")
                    && profession.as_deref() != Some("burglar")
                {
                    return Err("hotwiring requires a capable character");
                }
                saved.hotwired = true;
                vehicle::PROPERTIES
            }
            Operation::Start | Operation::Stop | Operation::Hotwire => {
                return Err("actor is not the driver")
            }
            Operation::LockPassengerDoors(locked) => {
                let car = &self.vehicles.live[&id];
                if car.seat(actor).is_none() {
                    return Err("actor is not in the vehicle");
                }
                let script = &self.vehicles.content.scripts[&saved.script];
                for passenger in &script.passengers {
                    let Some(name) = script.passenger_access.get(passenger)
                        .and_then(|access| access.door.as_deref()) else { continue };
                    if let Some(door) = saved.parts.get_mut(name).filter(|door| !door.lock_broken) {
                        door.door_locked = *locked;
                    }
                }
                vehicle::PART_DOOR
            }
            op => {
                let content = Arc::clone(&self.vehicles.content);
                let script = content
                    .scripts
                    .get(&saved.script)
                    .ok_or("unknown vehicle script")?;
                let spec = script
                    .parts
                    .get(job.part.ok_or("part missing")?)
                    .cloned()
                    .ok_or("part missing")?;
                if let Some(mechanics) = match op {
                    Operation::Install(..) => spec.install.as_ref(),
                    Operation::Uninstall => spec.uninstall.as_ref(),
                    _ => None,
                } {
                    self.check_vehicle_mechanics(
                        actor, id, &saved, &spec, mechanics, has_key, &mut edits,
                    )?;
                }
                let reaches_window = matches!(op, Operation::Lock(_))
                    && script.parts.iter()
                        .find(|child| child.window && child.parent.as_deref() == Some(&spec.name))
                        .and_then(|child| saved.parts.get(&child.name))
                        .is_some_and(|window| window.item.is_none() || window.window_open || window.condition <= 0);
                let part = saved.parts.get_mut(&spec.name).ok_or("part missing")?;
                match op {
                    Operation::Door(open) if spec.door => {
                        if *open && part.door_locked && !part.lock_broken && !has_key {
                            return Err("vehicle door is locked");
                        }
                        part.door_open = *open;
                        vehicle::PART_DOOR
                    }
                    Operation::Lock(locked) if spec.door => {
                        let inside = self.vehicles.live[&id].seat(actor).is_some();
                        if part.lock_broken || part.door_locked == *locked
                            || !(carried_key || inside || reaches_window)
                        {
                            return Err("vehicle door cannot be locked or unlocked by this actor");
                        }
                        part.door_locked = *locked;
                        vehicle::PART_DOOR
                    }
                    Operation::Window(open)
                        if spec.window
                            && self.vehicles.live[&id].seat(actor).is_some()
                            && part.condition > 0
                            && (spec.items.is_empty() || part.item.is_some()) =>
                    {
                        part.window_open = *open;
                        vehicle::PART_WINDOW
                    }
                    Operation::Smash
                        if spec.window
                            && part.condition > 0
                            && !part.window_open
                            && (spec.items.is_empty() || part.item.is_some()) =>
                    {
                        part.condition = 0;
                        let removed = part.item.take().is_some();
                        vehicle::PART_WINDOW
                            | vehicle::PART_CONDITION
                            | if removed { vehicle::PART_ITEM } else { 0 }
                    }
                    Operation::Install(container, item) if part.item.is_none() && !engine => {
                        let record = self
                            .own_inventory_item(actor, container, *item)
                            .ok_or("part item no longer owned")?;
                        if !spec.items.iter().any(|item| {
                            self.inventory.catalog().lookup(item) == Some(record.registry_id())
                        }) {
                            return Err("item cannot be installed in this part");
                        }
                        part.condition = i32::from(record.condition().unwrap_or(100));
                        let contents = record
                            .base_fields()
                            .and_then(|base| base.item_capacity)
                            .unwrap_or(0.0);
                        part.item = Some(record.into_bytes());
                        part.initialize_storage(&self.inventory, &spec);
                        if spec.air {
                            part.install_tire(&self.inventory, contents).ok_or("invalid tire")?;
                        }
                        if spec.gas_tank {
                            part.initialize_tank(
                                &self.inventory,
                                contents.clamp(0.0, tank_capacity(&self.inventory, part)),
                            );
                        }
                        edits.push(ItemEdit {
                            container: container.clone(),
                            remove: Some(*item),
                            insert: None,
                        });
                        vehicle::PART_ITEM
                            | vehicle::PART_CONDITION
                            | if spec.gas_tank || spec.air { vehicle::PART_DATA } else { 0 }
                    }
                    Operation::Uninstall if !engine => {
                        let record =
                            ItemRecord::from_bytes(part.item.take().ok_or("part already removed")?)
                                .map_err(|_| "invalid installed item")?;
                        if spec.container.is_some()
                            && self
                                .inventory
                                .vehicle_contents(id, job.part.unwrap())
                                .is_some_and(|container| !container.items.is_empty())
                        {
                            return Err("empty the part container first");
                        }
                        edits.push(ItemEdit {
                            container: ContainerId::PlayerInventory { player: actor },
                            remove: None,
                            insert: Some(record),
                        });
                        part.installer_skill = 0;
                        if spec.gas_tank {
                            part.set_fuel(0.0);
                        }
                        vehicle::PART_ITEM
                            | vehicle::PART_CONDITION
                            | if spec.gas_tank || spec.air { vehicle::PART_DATA } else { 0 }
                    }
                    Operation::Tire(change) if spec.air => {
                        change.apply(self, actor, part, progress)?;
                        vehicle::PART_DATA
                    }
                    Operation::Fix(fixing, fixer) if !engine && part.condition < 100 => {
                        let item = installed_item(part).ok_or("repair item is missing")?;
                        let name = &self
                            .inventory
                            .catalog()
                            .info(item.registry_id())
                            .ok_or("repair item is unknown")?
                            .full_type;
                        let recipe = self
                            .vehicles
                            .content
                            .repairs
                            .get(name)
                            .and_then(|rows| rows.get(*fixing))
                            .ok_or("repair recipe does not match the installed part")?
                            .clone();
                        let fix = recipe
                            .fixers
                            .get(*fixer)
                            .ok_or("repair method is invalid")?
                            .clone();
                        let mut materials = BTreeMap::from([fix.material.clone()]);
                        if let Some((name, count)) = recipe.global {
                            *materials.entry(name).or_default() += count;
                        }
                        self.consume_repair_materials(actor, materials, &mut edits)?;
                        fix_attempt = Some(fixing::Attempt {
                            method: fix,
                            index: *fixer,
                            modifier: recipe.modifier,
                            part: spec.name.clone(),
                        });
                        vehicle::PART_ITEM | vehicle::PART_CONDITION
                    }
                    Operation::Repair { tool, condition, kind } => {
                        if part.condition != *condition || !kind.accepts(&spec.name, *condition) {
                            return Err("wrong part or condition changed during service");
                        }
                        if *kind != service::Kind::Lightbar {
                            if engine { return Err("stop the engine first"); }
                            let car = &self.vehicles.live[&job.id];
                            let exposed = script.parts.iter().any(|candidate| {
                                car.saved.parts.get(&candidate.name).is_some_and(|state| {
                                    (candidate.name != "EngineDoor"
                                        && candidate.door
                                        && (state.door_open
                                            || !state.door_locked
                                            || state.item.is_none()))
                                        || (candidate.window
                                            && (state.window_open
                                                || state.condition <= 0
                                                || state.item.is_none()))
                                })
                            });
                            if (spec.require_key
                                && !(has_key
                                    || easy
                                    || exposed
                                    || self.player_mechanics_cheat(actor)))
                                || car
                                    .saved
                                    .parts
                                    .get("EngineDoor")
                                    .is_some_and(|hood| hood.item.is_some() && !hood.door_open)
                                || self.seated_position(actor).is_some()
                                || !self
                                    .positions
                                    .get(&actor)
                                    .copied()
                                    .zip(spec.area.as_ref().and_then(|name| script.areas.get(name)))
                                    .is_some_and(|(at, area)| car.in_area(at, *area))
                            {
                                return Err("engine is not accessible");
                            }
                        }
                        self.plan_service(actor, *kind, tool, script.engine_repair_level, part, &mut edits)?
                    }
                    Operation::Fuel {
                        item: (container, item),
                        fill,
                        litres,
                    } if part.fuel.is_some() && !engine => {
                        let record = self
                            .own_inventory_item(actor, container, *item)
                            .ok_or("fuel item no longer owned")?;
                        let mut fluid = self
                            .inventory_fluid(&record)
                            .ok_or("fuel item has no fluid container")?;
                        let tank = part.fuel.unwrap();
                        if fluid.ingredients().any(|(name, _)| name != Some("Petrol")) {
                            return Err("item has incompatible fuel");
                        }
                        part.set_fuel(
                            if *fill
                                && tank + litres <= tank_capacity(&self.inventory, part) + 0.0001
                            {
                                fluid.consume(*litres).ok_or("source fuel changed")?;
                                tank + litres
                            } else if !*fill
                                && tank >= *litres
                                && fluid.capacity() - fluid.amount() >= *litres
                            {
                                fluid
                                    .add_pure("Petrol", *litres)
                                    .ok_or("destination fuel changed")?;
                                tank - litres
                            } else {
                                return Err("vehicle fuel changed");
                            },
                        );
                        let next = fluid
                            .write_item(&record)
                            .ok_or("could not update fuel item")?;
                        let info = self.inventory.catalog().info(next.registry_id())
                            .ok_or("fuel item type missing")?;
                        fuel_update = Some(super::medical::consumption::fluid_item_update(
                            actor, container, &next, &info.script, &fluid,
                        ));
                        edits.push(ItemEdit {
                            container: container.clone(),
                            remove: Some(*item),
                            insert: Some(next),
                        });
                        vehicle::PART_DATA
                    }
                    Operation::Pump(pump) if spec.gas_tank && !engine => {
                        let object = pump.object;
                        let status = self
                            .pump_source(object, false)
                            .ok_or("gas pump no longer exists")?;
                        if !status.powered
                            || status.sprite != pump.sprite
                            || status.supply != pump.supply
                            || part.fuel != Some(pump.fuel)
                            || installed_item(part).is_none_or(|item| item.id() != pump.tank_item)
                            || pump.fuel + pump.litres
                                > tank_capacity(&self.inventory, part) + 0.0001
                        {
                            return Err("pump or tank changed during the action");
                        }
                        let amount = pump.fuel + pump.litres * progress;
                        let amount = if progress < 1.0 {
                            amount.floor().max(pump.fuel)
                        } else {
                            amount
                        };
                        // Debit the exact litres retained by the tank.  Rounding the
                        // visible pump counter up never creates or loses fuel.
                        let supply = match status.supply {
                            PumpSupply::Infinite => PumpSupply::Infinite,
                            PumpSupply::Finite(before) => {
                                let after = before - (amount - pump.fuel) / LITRES_PER_PUMP_UNIT;
                                if after < -0.0001 {
                                    return Err("gas pump has too little fuel");
                                }
                                PumpSupply::Finite(after.max(0.0))
                            }
                            PumpSupply::Unavailable => return Err("gas pump has no supply"),
                        };
                        part.set_fuel(amount);
                        pump_change = Some(PumpChange {
                            object,
                            sprite: status.sprite,
                            supply,
                            tank_changed: amount != pump.fuel,
                        });
                        vehicle::PART_DATA
                    }
                    _ => return Err("the current part does not allow this action"),
                }
            }
        };
        // ISOpenVehicleDoor.complete records the first opening separately
        // from vehicle motion. VehicleWindow.damage uses the same alarm.
        let first_open = matches!(job.operation, Operation::Door(true)) && !saved.entered;
        let mut mask = mask;
        if saved.alarms && (matches!(job.operation, Operation::Smash) || (first_open && !has_key)) {
            saved.alarms = false;
            if !saved.entered && vehicle_has_battery_charge(&saved)
                && !saved.alarm_sound(&self.vehicles.content.scripts[&saved.script]).is_empty()
            {
                saved.alarm_started = Some(self.world_age.max(f64::EPSILON));
                mask |= vehicle::SOUNDS;
            }
        }
        saved.entered |= first_open;
        if matches!(job.operation, Operation::Install(..) | Operation::Uninstall | Operation::Fix(..)) {
            saved.previous_attraction = None;
        }
        Ok(VehicleActionResult {
            fix: fix_attempt,
            sync_part,
            saved,
            engine,
            starter_failure,
            mask,
            edits,
            fuel_update,
            pump_change,
            writes,
            body: None,
        })
    }

    pub(super) fn finish_vehicle_action(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), &'static str> {
        self.apply_vehicle_action(actor, job, 1.0)
    }

    pub(super) fn stop_vehicle_action(&mut self, actor: i16, job: Job, due_ms: u64) {
        if !matches!(job.operation, Operation::Pump(_) | Operation::Tire(_)) {
            return;
        }
        let duration = job.duration.max(1) as u64;
        let remaining = due_ms.saturating_sub(self.now_ms()).min(duration);
        let progress = (duration - remaining) as f32 / duration as f32;
        let _ = self.apply_vehicle_action(actor, job, progress);
    }

    fn apply_vehicle_action(
        &mut self,
        actor: i16,
        job: Job,
        progress: f32,
    ) -> Result<(), &'static str> {
        let result = self.commit_vehicle_action(actor, &job, progress);
        if let (Err(_), Operation::Pump(pump)) = (result, &job.operation) {
            self.reconcile_pump_action(job.id, job.part, pump.object);
        }
        result
    }

    fn commit_vehicle_action(
        &mut self,
        actor: i16,
        job: &Job,
        progress: f32,
    ) -> Result<(), &'static str> {
        if let Operation::Dismantle { durable, torch } = job.operation {
            return self.dismantle_wreck(actor, job.id, durable, torch);
        }
        let mut result = self.vehicle_action_result(actor, job, progress)?;
        let mut rng = nec_game::loot::Rng::new(crate::server_nanos() as u64 ^ self.zombie_seed);
        let service = match &job.operation {
            Operation::Repair { kind, tool, condition } => {
                self.complete_service(actor, *kind, tool.1, *condition, &mut result, &mut rng)?
            }
            _ => self.resolve_service(actor, job, &mut result, &mut rng)?,
        };
        let fix_failed = self.resolve_fix(actor, &mut result, &mut rng)?;
        let VehicleActionResult {
            fix: _,
            sync_part,
            saved,
            engine,
            starter_failure,
            mask,
            edits,
            fuel_update,
            pump_change,
            mut writes,
            body,
        } = result;
        if let Some(change) = pump_change {
            if !change.tank_changed {
                self.publish_pump(change.object, change.supply.amount());
                self.broadcast_vehicle_delta(
                    job.id,
                    mask,
                    crate::server_nanos() / 1_000_000,
                    job.part,
                );
                return Ok(());
            }
        }
        writes.push(saved.write().map_err(|_| "invalid vehicle record")?);
        if let Some(PumpChange {
            object,
            sprite,
            supply: PumpSupply::Finite(amount),
            ..
        }) = pump_change
        {
            writes.push(write_supply(self.stored_pump_ref(object), sprite, amount));
        }
        let smash_at = matches!(job.operation, Operation::Smash)
            .then(|| super::topology::position_square(self.vehicles.live[&job.id].position()))
            .flatten();
        let injury = if matches!(job.operation, Operation::Smash) {
            let (primary, secondary) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
            let armed = [primary, secondary].into_iter()
                .any(|id| id > 0 && self.player_weapon(actor, id).is_some());
            if armed {
                None
            } else {
                self.bodies.get(&actor).cloned().map(|mut body| {
                    let mut rng = self.bite_rng.clone();
                    super::health::window_glass_wound(&mut body, self.sandbox.injury_severity, &mut rng);
                    (body, rng)
                })
            }
        } else {
            None
        };
        if let Some((body, _)) = &injury {
            writes.push(self.profile_write(actor, body).ok_or("missing player profile")?);
        }
        let glass = smash_at.and_then(|square| Some((square, self.broken_glass_at(square)?)));
        if let Some((square, object)) = glass {
            let mut rows = self.objects_on_site(square);
            rows.push(object);
            self.commit_topology(square, rows, &edits, writes)?;
            self.publish_broken_glass(square);
        } else {
            self.inventory
                .apply_item_edits(&edits, writes)
                .map_err(|_| "vehicle action transaction failed")?;
        }
        let car = self
            .vehicles
            .live
            .get_mut(&job.id)
            .expect("validated vehicle");
        car.saved = saved;
        let started = engine && !car.engine && matches!(job.operation, Operation::Start);
        if started {
            car.starter = Some(starter::Pending::begin(crate::server_nanos() / 1_000_000));
        }
        // BaseVehicle's ShuttingDown transition lets the driver apply the
        // local leave-key preference and send removeKeyFromIgnition.
        if car.engine && matches!(job.operation, Operation::Stop) {
            car.shutdown_until = Some(crate::server_nanos() / 1_000_000 + ENGINE_SHUTDOWN_MS);
        } else if engine || starter_failure {
            car.shutdown_until = None;
        }
        car.engine = engine && !started;
        if matches!(job.operation, Operation::Stop) {
            car.starter = None;
        }
        if starter_failure {
            car.failure_reason = ENGINE_NO_POWER;
            car.starter_failure_until = Some(crate::server_nanos() / 1_000_000 + STARTER_FAILURE_MS);
        }
        if let Some((kind, payload)) = fuel_update {
            // The native follow-up unequip still holds the same item. Replacing
            // it clears the hand before ISUnequipAction can use that reference.
            debug_assert_eq!(edits.len(), 1);
            self.push(Target::Player(actor), kind, payload);
        } else {
            self.publish_item_edits(actor, edits);
        }
        if let Some(body) = body {
            let xp = body.condition.player_xp(actor);
            self.bodies.insert(actor, body);
            self.push(Target::Player(actor), PacketType::PlayerXp, xp);
        }
        if let Some(change) = pump_change {
            self.publish_pump(change.object, change.supply.amount());
        }
        if matches!(
            job.operation,
            Operation::Install(..)
                | Operation::Uninstall
                | Operation::Repair { .. }
        ) {
            let mut payload = vec![1];
            put_i16(&mut payload, actor);
            payload.extend_from_slice(&[32, u8::from(service == mechanics::Outcome::Success)]);
            self.push(Target::Player(actor), PacketType::ObjectChange, payload);
            if let mechanics::Outcome::Failure(1..) = service {
                if let Some(&(x, y, z)) = self.positions.get(&actor) {
                    self.emit_square_audio((x.floor() as i32, y.floor() as i32, z as i32), "PZ_MetalSnap", 5.0);
                }
            }
        }
        if fix_failed {
            self.emit_character_audio(actor, "FixingItemFailed");
        }
        // A single Starting update moves the carried key into the ignition.
        // The vehicle tick publishes the result and later grants driving authority.
        if mask != 0 {
            self.broadcast_vehicle_delta(job.id, mask, crate::server_nanos() / 1_000_000, sync_part);
        }
        if let Some((body, rng)) = injury {
            let dead = body.overall() <= 0.0;
            self.bodies.insert(actor, body);
            self.bite_rng = rng;
            self.sync_injury(actor);
            if dead {
                self.kill_player_by(actor, (-1, 0), 0.0);
            }
        }
        if let Some(square) = smash_at {
            self.vehicle_glass_noise(square);
        }
        Ok(())
    }

    pub(super) fn publish_pump(&mut self, object: ObjectRef, amount: f32) {
        // Infinite is a client-side override. Never overwrite the finite
        // reserve in a loaded square with the virtual 1,000 units.
        if self.sandbox.pump.infinite {
            return;
        }
        let at = (object.x, object.y, i32::from(object.z));
        let mut out = vec![1];
        put_i16(&mut out, object.index);
        put_i32(&mut out, object.x);
        put_i32(&mut out, object.y);
        out.extend([object.z as u8, 1]);
        nec_proto::table::write_save(&pump_fields(amount), &mut out);
        self.announce_m8_square(at, PacketType::ObjectModData, out);
    }

    pub(super) fn publish_item_edits(&mut self, actor: i16, edits: Vec<ItemEdit>) {
        for mut edit in edits {
            if let Some(inserted) = edit.insert.as_mut().filter(|item| {
                self.inventory
                    .catalog()
                    .info(item.registry_id())
                    .is_some_and(|info| matches!(info.script.kind.as_str(), "food" | "container"))
            }) {
                // Topology and animal commits publish through here as well. The
                // inventory batch may have aged a reward or the contents of a bag.
                if let Ok(records) = self.inventory.items_in(&edit.container) {
                    if let Some(committed) =
                        records.into_iter().find(|item| item.id() == inserted.id())
                    {
                        *inserted = committed;
                    }
                }
            }
            let target = Target::Player(actor);
            match (edit.remove, edit.insert) {
                (Some(old), Some(item)) => self.push(
                    target,
                    PacketType::ReplaceInventoryItemInContainer,
                    nec_proto::inventory::replace_item(&edit.container, old, &item),
                ),
                (Some(old), None) => self.push(
                    target,
                    PacketType::RemoveInventoryItemFromContainer,
                    nec_proto::inventory::encode_remove_items(&edit.container, &[old]),
                ),
                (None, Some(item)) => self.push(
                    target,
                    PacketType::AddInventoryItemToContainer,
                    nec_proto::inventory::encode_add_items(&edit.container, &[item]),
                ),
                _ => {}
            }
        }
    }

    fn vehicle_driver_command(&mut self, actor: i16, command: &Command, now: i64) {
        let Some(id) = self.driver_vehicle(actor) else {
            return;
        };
        if !self.vehicle_access(actor, id, false) {
            return;
        }
        let car = &self.vehicles.live[&id];
        let mut saved = car.saved.clone();
        let mut ignition_ring = car.ignition_ring;
        let mut edits = Vec::new();
        let mask = match command.verb.as_str() {
            "startEngine" => {
                let _ = self.finish_vehicle_action(
                    actor,
                    Job {
                        id,
                        part: None,
                        operation: Operation::Start,
                        duration: 0,
                    },
                );
                return;
            }
            "onHorn" | "onBackSignal" => {
                let Some(Value::Text(state)) = Value::get(&command.args, "state") else { return };
                let on = match state.as_str() {
                    "start" => true,
                    "stop" => false,
                    _ => return,
                };
                let car = self.vehicles.live.get_mut(&id).expect("validated vehicle");
                if command.verb == "onHorn" {
                    car.horn = on;
                    if on && self.vehicles.content.scripts.get(&car.saved.script)
                        .is_some_and(|script| script.horn_enabled)
                    {
                        if let Some(at) = super::topology::position_square(car.position()) {
                            self.horn_noise(at);
                        }
                    }
                } else {
                    car.backup_beep = on;
                }
                self.broadcast_vehicle_delta(id, vehicle::SOUNDS, now, None);
                return;
            }
            "putKeyInIgnition" if saved.ignition.is_none() && saved.door_key.is_none() => {
                let Some(Value::Item(supplied)) = Value::get(&command.args, "key") else {
                    return;
                };
                let Some((container, key)) = self.vehicle_key(actor, saved.key_id, Some(supplied.id())) else {
                    return;
                };
                ignition_ring = match &container {
                    ContainerId::InventoryContainer { world_item_id, .. }
                        if command.integer("container") == Some(*world_item_id) =>
                    {
                        Some(*world_item_id)
                    }
                    _ => None,
                };
                let mut mod_data = key.mod_data().unwrap_or_default();
                mod_data.remove("keyRing");
                if let Some(ring) = ignition_ring {
                    mod_data.insert_num("keyRing", f64::from(ring));
                }
                let Some(key) = (if mod_data.0.is_empty() {
                    key.without_mod_data()
                } else {
                    key.with_mod_data(&mod_data)
                }) else {
                    return;
                };
                edits.push(ItemEdit {
                    container,
                    remove: Some(key.id()),
                    insert: None,
                });
                saved.ignition = Some(key.into_bytes());
                vehicle::PROPERTIES
            }
            "removeKeyFromIgnition" if !car.engine => {
                let Some(key) = saved
                    .ignition
                    .take()
                    .and_then(|bytes| ItemRecord::from_bytes(bytes).ok())
                else {
                    return;
                };
                let container = ignition_ring
                    .take()
                    .map(|world_item_id| ContainerId::InventoryContainer { player: actor, world_item_id })
                    .filter(|ring| self.inventory.items_in(ring).is_ok())
                    .unwrap_or(ContainerId::PlayerInventory { player: actor });
                edits.push(ItemEdit {
                    container,
                    remove: None,
                    insert: Some(key),
                });
                vehicle::PROPERTIES
            }
            _ => return,
        };
        let Ok(write) = saved.write() else { return };
        if self
            .inventory
            .apply_item_edits(&edits, vec![write])
            .is_err()
        {
            return;
        }
        let car = self.vehicles
            .live
            .get_mut(&id)
            .expect("validated vehicle");
        car.saved = saved;
        car.ignition_ring = ignition_ring;
        self.publish_item_edits(actor, edits);
        self.broadcast_vehicle_delta(id, mask, now, None);
    }
}

impl Game {
    pub(super) fn vehicle_sound_source(&self, actor: i16, id: i16) -> Option<[f32; 3]> {
        self.vehicles
            .live
            .get(&id)
            .filter(|car| car.driver() == Some(actor))
            .map(Live::position)
    }

    fn tick_vehicle_alarms(&mut self, now: u64) {
        let duration = 0.66 * 30.0 / self.sandbox.minutes_per_day();
        let emit = now >= self.vehicles.alarm_noise_due;
        let mut updates = Vec::new();
        let mut noises = Vec::new();
        for (&id, car) in &mut self.vehicles.live {
            let Some(start) = car.saved.alarm_started else { continue };
            let stop = self.world_age >= start + duration || !vehicle_has_battery_charge(&car.saved);
            // VehicleAlarm alternates the light switch every 24 nominal 30 Hz frames.
            let seconds = (self.world_age - start).max(0.0) * self.sandbox.minutes_per_day() * 2.5;
            let headlights = !stop && (seconds / 0.8) as u64 % 2 == 0;
            if stop || car.saved.headlights != headlights {
                let mut saved = car.saved.clone();
                saved.headlights = headlights;
                let mut mask = vehicle::LIGHTS;
                if stop {
                    saved.alarm_started = None;
                    mask |= vehicle::SOUNDS;
                }
                let Ok(write) = saved.write() else { continue };
                if self.inventory.store_mut().commit(&[write]).is_ok() {
                    car.saved = saved;
                    updates.push((id, mask));
                }
            }
            if !stop && emit {
                noises.extend(super::topology::position_square(car.position()));
            }
        }
        if !noises.is_empty() {
            self.vehicles.alarm_noise_due = now + 1000;
            for square in noises {
                self.inject_world_noise(square, 150, 150, -1, 0, true, false);
            }
        }
        for (id, mask) in updates {
            self.broadcast_vehicle_delta(id, mask, crate::server_nanos() / 1_000_000, None);
        }
    }

    fn siren_sounding(&self, car: &Live) -> bool {
        car.saved.siren > 0
            && self.vehicles.content.scripts[&car.saved.script].lightbar
            && !car
                .saved
                .parts
                .get("lightbar")
                .is_some_and(|p| p.condition <= 0)
            && vehicle_has_battery_charge(&car.saved)
    }

    fn tick_siren_noise(&mut self, now: u64) {
        if !self.vehicles.rules.siren_attracts || now < self.vehicles.siren_noise_due {
            return;
        }
        self.vehicles.siren_noise_due = now + 1_000;
        let sources: Vec<_> = self
            .vehicles
            .live
            .values()
            .filter(|car| self.siren_sounding(car))
            .filter_map(|car| super::topology::position_square(car.position()))
            .collect();
        for at in sources {
            // BaseVehicle.updateWorldSounds sends a repeating world sound.
            // FMOD sound delivery is independent of this sandbox switch.
            self.engine_noise(at, 100, 60, true);
        }
    }

    fn tick_engine_noise(&mut self, now: u64) {
        if now < self.vehicles.engine_noise_due {
            return;
        }
        self.vehicles.engine_noise_due = now + 100;
        let modifier = self.engine_attraction_modifier();
        let running: Vec<_> = self.vehicles.live.iter().filter_map(|(&id, car)| {
            if !car.engine {
                return None;
            }
            let at = super::topology::position_square(car.position())?;
            let script = self.vehicles.content.scripts.get(&car.saved.script)?;
            let loudness = self.engine_loudness(script, &car.saved);
            Some((id, at, car.physics.engine_speed, f64::from(loudness)))
        }).collect();
        for (id, at, speed, loudness) in running {
            // Until the driver sends physics, use the stock idle RPM.
            let rpm = if speed > 0.0 { f64::from(speed) } else { 750.0 };
            let level = ((loudness * rpm / 2500.0).trunc() * modifier) as i32;
            let volume = (level / 3).max(6);
            let mut rng = nec_game::loot::Rng::new(
                self.zombie_seed ^ now.rotate_left(17) ^ u64::from(id as u16),
            );
            // VehicleEngine.updateWorldSounds rolls each band independently.
            // Normal dedicated time multiplier at 10 Hz is 60 / 10 * 0.8.
            for (offset, divisor) in [(0.0, 1), (85.0, 2), (110.0, 4)] {
                let bound = ((120.0 * modifier - offset) / 4.8) as u32;
                if rng.below(bound) == 0 {
                    self.engine_noise(at, (level / divisor).max(8), volume, true);
                }
            }
            self.engine_noise(at, (level / 6).max(8), volume, true);
            self.engine_noise(at, (level / 6).max(26), volume, false);
        }
    }

    pub(super) fn tick_vehicle_audio(&mut self, now: u64) {
        self.tick_engine_noise(now);
        self.tick_siren_noise(now);
        if now < self.vehicles.sound_tick {
            return;
        }
        self.vehicles.sound_tick = now + 350;
        self.tick_vehicle_alarms(now);
        let mut previous = std::mem::take(&mut self.vehicles.sound_known);
        let mut seen = HashMap::new();
        let mut deliveries = Vec::new();
        for (&id, car) in &self.vehicles.live {
            // vehicleNetworkSound.Manager takes the largest active radius.
            // A door alarm requires a running engine, which already reaches farther.
            let siren = self.siren_sounding(car);
            let radius = if car.horn || siren || car.saved.alarm_started.is_some() {
                500.0
            } else if car.engine || car.starter.is_some() || car.starter_failure_until.is_some() {
                200.0
            } else if car.backup_beep {
                150.0
            } else {
                continue;
            };
            let [x, y, z] = car.position();
            let script = &self.vehicles.content.scripts[&car.saved.script];
            let door_alarm = car.engine && script.passenger_access.values()
                .filter_map(|seat| seat.door.as_ref())
                .filter_map(|name| car.saved.parts.get(name))
                .any(|part| part.item.is_some() && part.door_open);
            let state = vehicle::Sound {
                id,
                script: &car.saved.script,
                position: [x, y, z],
                engine_state: if let Some(pending) = car.starter {
                    pending.state
                } else if car.starter_failure_until.is_some() {
                    ENGINE_STARTING_FAILED
                } else if car.engine {
                    5
                } else {
                    0
                },
                flags: i16::from(car.saved.alarm_started.is_some())
                    | (i16::from(car.backup_beep) << 1)
                    | (i16::from(vehicle_has_battery_charge(&car.saved)) << 2)
                    | (i16::from(door_alarm) << 3)
                    | (i16::from(car.horn) << 4)
                    | (i16::from(siren) << 5)
                    | (i16::from(car.physics.throttle > 0.0) << 7)
                    | (i16::from(car.saved.alarm_started.is_some()) << 9),
                siren: car.saved.siren,
                speed: car.physics.speed_kmh,
                engine_speed: car.physics.engine_speed,
                // SharedVehicleState uses the signed gear index, unlike physics.
                transmission: car.physics.transmission.wrapping_sub(1),
                condition: car
                    .saved
                    .parts
                    .get("Engine")
                    .map_or(0, |part| part.condition.clamp(0, 100) as u8),
                quality: car.saved.engine_quality,
                alarm_sound: car.saved.alarm_sound(script),
                wheel_skid: 100,
                steering: 0,
                road_material: 0,
            };
            let delta = state.encode_update();
            // UdpConnection.RelevantTo uses inclusive XY bounds, even outside
            // the loaded vehicle area and across different building floors.
            for (&actor, &(px, py, _)) in &self.positions {
                if (px - x).abs() > radius || (py - y).abs() > radius {
                    continue;
                }
                let key = (actor, id);
                let old = previous.remove(&key);
                if old.is_none() {
                    deliveries.push((
                        actor,
                        PacketType::VehicleSoundAddVehicle,
                        state.encode_full(),
                    ));
                } else if old.as_ref() != Some(&delta) {
                    deliveries.push((actor, PacketType::VehicleSoundUpdateVehicle, delta.clone()));
                }
                seen.insert(key, delta.clone());
            }
        }
        for ((actor, id), _) in previous {
            deliveries.push((
                actor,
                PacketType::VehicleSoundRemoveVehicle,
                id.to_be_bytes().to_vec(),
            ));
        }
        self.vehicles.sound_known = seen;
        for (actor, kind, payload) in deliveries {
            self.push(Target::Player(actor), kind, payload);
        }
    }

    pub(super) fn story_trailer_door(&self, durable: i32) -> Option<(bool, f32)> {
        let car = &self.vehicles.live.get(self.vehicles.ids.get(&durable)?)?.saved;
        let open = car.parts.get("TrunkDoorOpened").is_some_and(|p| p.door_open);
        Some((open, self.vehicles.content.scripts.get(&car.script)?.animal_capacity))
    }

    pub(super) fn visible_egg_containers(&self) -> Vec<(ContainerId, Vec<i16>)> {
        let mut result = BTreeMap::<i16, Vec<i16>>::new();
        for (&actor, known) in &self.vehicles.known {
            for &vehicle in known {
                result.entry(vehicle).or_default().push(actor);
            }
        }
        result.into_iter().filter_map(|(vehicle, actors)| {
            let live = self.vehicles.live.get(&vehicle)?;
            let script = self.vehicles.content.scripts.get(&live.saved.script)?;
            let part = script.parts.iter().position(|p| p.name == "TrailerAnimalEggs")?;
            let [x, y, z] = live.tile();
            Some((ContainerId::Vehicle { vehicle, part: part as i16, x, y, z: z as i8 }, actors))
        }).collect()
    }

    pub(super) fn trailer_food_container(&self, durable: i32) -> Option<ContainerId> {
        let vehicle = *self.vehicles.ids.get(&durable)?;
        let live = self.vehicles.live.get(&vehicle)?;
        let script = self.vehicles.content.scripts.get(&live.saved.script)?;
        let part = script.parts.iter().position(|p| p.name == "TrailerAnimalFood")?;
        let [x, y, z] = live.tile();
        Some(ContainerId::Vehicle { vehicle, part: part as i16, x, y, z: z as i8 })
    }

    pub(super) fn publish_trailer_meals(&mut self, edits: &[ItemEdit]) {
        if let Some(ContainerId::Vehicle { vehicle, .. }) = edits.first().map(|edit| &edit.container) {
            for actor in self.vehicle_targets(*vehicle) {
                self.publish_item_edits(actor, edits.to_vec());
            }
        }
    }

    pub(super) fn vehicle_for_animal(&self, actor: i16, durable: i32) -> Option<i16> {
        let id = *self.vehicles.ids.get(&durable)?;
        self.vehicles.knows(actor, id).then_some(id)
    }

    pub(super) fn animal_trailer(&self, actor: i16, id: i16) -> Option<(i32, [f32; 3], f32)> {
        let car = self.vehicles.live.get(&id)?;
        let capacity = self
            .vehicles
            .content
            .scripts
            .get(&car.saved.script)?
            .animal_capacity;
        if capacity <= 0.0 || !self.vehicle_access(actor, id, true) {
            return None;
        }
        Some((car.saved.durable, car.position(), capacity))
    }

    pub(super) fn animal_trailer_position(&self, id: i16) -> Option<[f32; 3]> {
        Some(self.vehicles.live.get(&id)?.position())
    }

    // ISAddAnimalInTrailer.complete uses the animal's square, not its
    // interpolated center. BaseVehicle.getAreaDist measures in local axes.
    pub(super) fn trailer_reaches_animal(&self, runtime: i16, at: (i32, i32, i32), led: bool) -> bool {
        let Some(car) = self.vehicles.live.get(&runtime) else { return false };
        let Some(area) = self.vehicles.content.scripts.get(&car.saved.script)
            .and_then(|script| script.areas.get("AnimalEntry")) else { return false };
        let Some([xx, xz, zx, zz, ..]) = car.horizontal_axes() else { return false };
        let [ox, oy, z] = car.position();
        let dx = at.0 as f32 - ox;
        let dy = at.1 as f32 - oy;
        let [x, y, w, h] = *area;
        let distance = (xx * dx + zx * dy + (x - w * 0.5).abs()).abs()
            + (xz * dx + zz * dy + (y - h * 0.5).abs()).abs();
        at.2 == z.floor() as i32 && distance <= if led { 5.0 } else { 3.0 }
    }

    pub(super) fn animal_trailer_entry(&self, runtime: i16) -> Option<(i32, i32, i32)> {
        let car = self.vehicles.live.get(&runtime)?;
        let script = self.vehicles.content.scripts.get(&car.saved.script)?;
        let center = car.area_center(*script.areas.get("AnimalEntry")?)?;
        super::topology::position_square(center)
    }

    pub(super) fn animal_trailer_speed(&self, durable: i32) -> Option<f32> {
        let runtime = self.vehicles.ids.get(&durable)?;
        Some(self.vehicles.live.get(runtime)?.physics.speed_kmh)
    }

    pub(super) fn loaded_animal_trailer_position(&self, durable: i32) -> Option<[f32; 3]> {
        let runtime = self.vehicles.ids.get(&durable)?;
        let car = self.vehicles.live.get(runtime)?;
        let script = self.vehicles.content.scripts.get(&car.saved.script)?;
        if !(script.animal_capacity > 0.0) {
            return None;
        }
        let position = car.position();
        super::topology::position_square(position)?;
        Some(position)
    }

    pub(super) fn contact_vehicle_position(&self, id: i16) -> Option<[f32; 3]> {
        self.vehicles.live.get(&id).map(|car| car.position())
    }

    pub(super) fn can_hit_vehicle(&self, actor: i16, id: i16, range: Option<f32>) -> bool {
        let Some(car) = self.vehicles.live.get(&id) else { return false };
        if car.seat(actor).is_some() {
            return false;
        }
        // PlayerHitVehicle is a ranged contact too. Do not apply a parked
        // mechanic's reach to it. Bound it by the server's held weapon,
        // independently of the connection-level HitLongDistance check.
        let Some(range) = range else { return self.vehicle_access(actor, id, true) };
        let [x, y, _] = car.tile();
        !self.dead.contains(&actor)
            && self.vehicles.knows(actor, id)
            && range.is_finite()
            && range > 0.0
            && self.house_interaction_allowed(actor, x, y)
            && near(self.positions.get(&actor).copied(), car.position(), range + 5.0)
    }

    pub(super) fn hit_vehicle_by_player(
        &mut self,
        actor: i16,
        id: i16,
        entry: &nec_proto::lifecycle::PlayerHitEntry,
    ) {
        // Only called for entries admitted by accepts_hit, including the
        // target vehicle and the authoritative weapon's range.
        let damage: f32 = entry
            .hits
            .iter()
            .filter(|hit| !hit.ignore_damage)
            .map(|hit| hit.damage)
            .sum();
        if damage <= 0.0 {
            return;
        }
        let car = &self.vehicles.live[&id];
        let script = &self.vehicles.content.scripts[&car.saved.script];
        let (x, y, _) = self.positions[&actor];
        let at = car.position();
        let yaw = 2.0 * car.physics.quaternion[1].atan2(car.physics.quaternion[3]);
        let front = (x - at[0]) * yaw.sin() + (y - at[1]) * yaw.cos() > 0.0;
        let part = if front { "EngineDoor" } else { "TrunkDoor" };
        let Some(index) = script.parts.iter().position(|row| row.name == part) else {
            return;
        };
        let mut saved = car.saved.clone();
        let Some(state) = saved.parts.get_mut(part) else {
            return;
        };
        let loss = (damage * 2.0).ceil().clamp(1.0, 30.0) as i32;
        state.condition = state.condition.saturating_sub(loss).max(0);
        let end = if front { 0 } else { 1 };
        saved.condition[end] = saved.condition[end].saturating_sub(loss).max(0);
        let Ok(write) = saved.write() else { return };
        if self.inventory.store_mut().commit(&[write]).is_err() {
            return;
        }
        self.vehicles
            .live
            .get_mut(&id)
            .expect("validated vehicle")
            .saved = saved;
        self.broadcast_vehicle_delta(
            id,
            vehicle::PART_CONDITION,
            crate::server_nanos() / 1_000_000,
            Some(index),
        );
    }
}

// BaseVehicle.calculateDamageWithCharacter uses PZMath.lerpFunc_EaseOutQuad
// (x * x) and rounds each contribution before summing by end of the car.
fn bodywork_damage(speed: f32, animal_weight: Option<f32>) -> i32 {
    let factor = ((speed - 5.0) / 155.0).clamp(0.0, 1.0);
    let scale = animal_weight.map_or(1.0, |weight| (weight / 50.0).clamp(0.0, 1.5));
    (60.0 * scale * (factor * factor)).round() as i32
}

// IsoGameCharacter.onHitByVehicleApplyDamage uses PZMath.equal with
// epsilon 1e-7. The server recomputes from horizontal velocity even
// when the client sent a hit before the latest physics snapshot.
fn pedestrian_impact(velocity: f32, prone: bool) -> f32 {
    let damage = if prone {
        0.5 * ((velocity - 0.2).max(0.0) / 9.8).powi(2)
    } else {
        10.0 * ((velocity - 2.0).max(0.0) / 18.0).powi(2)
    };
    if damage < 1.0e-7 { 0.0 } else { damage }
}

#[test]
fn vehicle_contact_uses_horizontal_damage_thresholds_not_the_speed_limit() {
    // At 2 m/s standing and 0.2 m/s prone the curve reaches zero.
    // The stock float comparison also discards the first small positive values.
    for (prone, at, below, above) in [
        (false, 2.0, 2.00179, 2.00181),
        (true, 0.2, 0.20438, 0.20439),
    ] {
        assert_eq!(pedestrian_impact(at, prone), 0.0);
        assert_eq!(pedestrian_impact(below, prone), 0.0);
        assert!(pedestrian_impact(above, prone) >= 1.0e-7);
    }
    assert!(pedestrian_impact(10.0 / 3.6, false) > 0.0);
}

// A native contact can arrive between 150 ms vehicle snapshots. Test
// the short segment covered since the last admitted movement, keeping
// the normal radius across the lane and the existing floor check.
fn near_moving_vehicle(
    position: [f32; 3],
    victim: [f32; 3],
    velocity: [f32; 3],
    speed_kmh: f32,
    age_ms: u64,
    allow_queued: bool,
) -> bool {
    let [x, y, z] = position;
    if near(Some((x, y, z)), victim, 3.5) {
        return true;
    }
    let [vx, _, vy] = velocity;
    let speed = vx.hypot(vy);
    if speed <= 0.0 || (age_ms > 150 && !allow_queued) {
        return false;
    }
    // Standing zombie and animal reports can overtake queued physics.
    // Project at most two snapshots from admitted motion, even when
    // the server spends longer draining the queue. The caller still
    // rejects motion older than 450 ms before checking proximity.
    let travel = speed.min(speed_kmh / 3.6).min(15.0) * (age_ms.min(300) as f32 / 1000.0);
    near(Some((x + vx / speed * travel, y + vy / speed * travel, z)), victim, 3.5)
}

#[test]
fn highway_contact_between_admitted_frames_uses_only_forward_travel() {
    // Muldraugh frame 905, player report 909, next physics 915.
    let at = [10642.0, 9505.751, 0.0];
    let victim = [10641.968, 9510.0, 0.0];
    let motion = [0.0, 0.1, 15.557];
    let check = |target, velocity, speed, age| near_moving_vehicle(at, target, velocity, speed, age, false);
    assert!(!check(victim, motion, 55.932, 0));
    assert!(check(victim, motion, 55.932, 110));
    assert!(!check(victim, motion, 55.932, 151));
    assert!(!check(victim, motion, 7.0, 110));
    assert!(!check(victim, [0.0, 0.0, -15.557], 55.932, 110));
    assert!(!check([10646.0, 9507.0, 0.0], motion, 55.932, 110));
    assert!(!check([10642.0, 9510.0, 1.0], motion, 55.932, 110));
    assert!(!check([10642.0, 9512.0, 0.0], motion, 55.932, 150));
    // 42.23 frames 7677, 7690 and 7692 were separated by 145 and
    // 10 ms on the wire. The server uses elapsed processing time.
    assert!(near_moving_vehicle(
        [10642., 9505.844, 0.], [10642.538, 9510.462, 0.],
        [0., 0.1, 15.1], 54.4, 145, true,
    ));
    // Sow contact 17049 arrived 160 ms after 17010, before the
    // intervening physics packet 17048 had been applied.
    let sow = |allow_queued| near_moving_vehicle(
        [10642., 9505.967, 0.], [10642.5, 9509.5, 0.],
        [0., 0.102, 5.218], 18.753, 160, allow_queued,
    );
    assert!(!sow(false));
    assert!(sow(true));
}

impl Game {
    fn note_zombie_contact(&mut self, id: i16, mut before: f32, now: u64) {
        let Some(state) = self.zombies.zombie(id) else { return };
        let Some(owner) = state.owner else { return };
        let Some(incarnation) = self.zombies.incarnation(id) else { return };
        // One owner packet may cover several wheel reports. Preserve the
        // initial ceiling only while no other damage or handoff intervenes.
        if let Some(last) = self.vehicles.zombie_contacts.get(&id) {
            if last.expires >= now && last.incarnation == incarnation && last.owner == owner
                && last.owner_since == state.last_change_ms && last.after == before
            {
                before = last.before;
            }
        }
        let Some(after) = self.zombies.health(id) else { return };
        self.vehicles.zombie_contacts.insert(id, ZombieContact {
            incarnation, owner, owner_since: state.last_change_ms,
            expires: now + 3500, before, after,
        });
    }

    pub(super) fn reconcile_zombie_contact(&mut self, owner: i16, id: i16, wire: i16) {
        let Some(&hit) = self.vehicles.zombie_contacts.get(&id) else { return };
        if hit.owner != owner || wire <= 0 || hit.expires < self.now_ms()
            || self.zombies.incarnation(id) != Some(hit.incarnation)
            || self.zombies.health(id) != Some(hit.after)
            || self.zombies.zombie(id).is_none_or(|z| {
                z.owner != Some(owner) || z.last_change_ms != hit.owner_since
            })
        {
            return;
        }
        // Never accept the pre-contact snapshot or unrelated injury. Allow
        // at most one extra predicted loss for locally simulated wheel overlap.
        let scale = nec_proto::zombie::HEALTH_SCALE;
        let health = f32::from(wire) / scale;
        if wire >= (hit.before * scale) as i16 || health + 1.0 / scale < 2.0 * hit.after - hit.before {
            return;
        }
        match self.ordinary_zombie_health_write(id, health) {
            Ok(Some(write)) => {
                if self.inventory.store_mut().commit(&[write]).is_err() {
                    return;
                }
            }
            Ok(None) => {}
            Err(_) => return,
        }
        self.zombies.reconcile_vehicle_health(id, wire);
        self.vehicles.zombie_contacts.remove(&id);
    }

    pub fn on_vehicle_impact(&mut self, actor: i16, kind: PacketType, bytes: &[u8]) {
        self.on_vehicle_impact_at(actor, kind, bytes, self.now_ms());
    }

    fn on_vehicle_impact_at(&mut self, actor: i16, kind: PacketType, bytes: &[u8], now: u64) {
        let Ok(mut hit) = vehicle::impact(kind, bytes) else {
            return;
        };
        if !self.vehicles.live.contains_key(&hit.vehicle) {
            return;
        }
        let owner = self.connection_owner(actor);
        if self.connection_owner(hit.driver) != owner
            || !self.vehicles.knows(owner, hit.vehicle)
            || self.dead.contains(&hit.driver)
            || self.pending_player_deaths.contains_key(&hit.driver)
        {
            return;
        }
        let actor = hit.driver;
        let driver = self.vehicles.contact_driver(hit.vehicle);
        let mut animal_weight = None;
        let victim = match kind {
            PacketType::VehicleHitAnimal => {
                let Some((position, weight)) = self.animal_impact(hit.victim) else {
                    return;
                };
                animal_weight = Some(weight);
                Some(position)
            }
            PacketType::VehicleHitZombie => self
                .zombies
                .packet(hit.victim)
                .map(|zombie| [zombie.x, zombie.y, f32::from(zombie.z.unwrap_or(0))]),
            PacketType::VehicleHitPlayer => {
                if actor == hit.victim
                    || self.dead.contains(&hit.victim)
                    || self.pending_player_deaths.contains_key(&hit.victim)
                {
                    return;
                }
                self.positions.get(&hit.victim).map(|&(x, y, z)| [x, y, z])
            }
            _ => None,
        };
        let Some(victim) = victim else {
            return;
        };
        let packet = match kind {
            PacketType::VehicleHitPlayer => "VehicleHitPlayerPacket",
            PacketType::VehicleHitAnimal => "VehicleHitAnimalPacket",
            PacketType::VehicleHitZombie => "VehicleHitZombiePacket",
            _ => return,
        };
        if let Some(&(x, y, _)) = self.positions.get(&actor) {
            let distance = (x - victim[0]).hypot(y - victim[1]);
            if self.reject_distant_contact(actor, packet, distance) {
                return;
            }
        }
        if kind == PacketType::VehicleHitPlayer
            && !self.player_event_allowed(actor, hit.victim, true, packet)
        {
            return;
        }
        if driver.is_none_or(|id| self.connection_owner(id) != owner) {
            let reason = if driver.is_none() { "driver not found" } else { "driver is not authorized" };
            self.report_hit_validation(actor, "HitVehicle", packet, reason);
            return;
        }
        // Account ownership alone cannot substitute a passenger for the driver.
        if driver != Some(actor) {
            return;
        }
        let car = &self.vehicles.live[&hit.vehicle];
        let key = (hit.vehicle, hit.victim, kind.id());
        let speed = car.physics.speed_kmh.abs();
        // NetworkCharacterAI.hasHitIntervalPassed allows successive wheel
        // contacts after 100 ms. Keep the standing push debounce separate.
        let wheel_contact = hit.target_on_floor();
        // IsoGameCharacter tests prone contacts only with a running engine.
        // BaseVehicle tests wheel overlap starting at 3 km/h in either direction.
        let min_speed = if wheel_contact { 3.0 } else { 7.0 };
        let interval = if wheel_contact { 100 } else { 700 };
        // NetworkCharacterAI gates on the client clock. A delayed receive
        // batch can compress two wheel reports. Only a newer admitted
        // physics frame permits borrowing up to half an interval, and
        // charge the full interval so the sustained rate stays unchanged.
        let mut charged_at = now;
        if let Some(&last) = self.vehicles.impacts.get(&key) {
            let due = last.saturating_add(interval);
            if now < due {
                if !wheel_contact || due - now > interval / 2
                    || car.last_impact_motion.is_none_or(|(_, received, _)| received <= last)
                {
                    return;
                }
                charged_at = due;
            }
        }
        if (wheel_contact && !car.engine)
            || speed < min_speed
            || car.last_impact_motion.is_none_or(|(owner, received, sampled_speed)| {
                owner != actor || sampled_speed < min_speed || now.saturating_sub(received) > 450
            })
        {
            return;
        }
        let [x, y, z] = car.position();
        let [vx, _, vz] = car.physics.velocity;
        let age = now.saturating_sub(car.last_impact_motion.expect("validated motion").1);
        let allow_queued = !wheel_contact
            && matches!(kind, PacketType::VehicleHitZombie | PacketType::VehicleHitAnimal);
        if !near_moving_vehicle([x, y, z], victim, car.physics.velocity, speed, age, allow_queued) {
            return;
        }
        let rotation = car.physics.quaternion;
        // BaseVehicle.getImpactVelocity uses horizontal linear velocity.
        let velocity = vx.hypot(vz).min(15.0);
        let damage = pedestrian_impact(velocity, hit.target_on_floor());
        // queue_impact_death consumes the final motion. A missing facing is
        // not evidence of an east-facing fall.
        let standing_fall = kind == PacketType::VehicleHitPlayer && !wheel_contact
            && self.latest_player_motion.get(&hit.victim)
                .and_then(|m| nec_proto::zombie::PlayerPosition::facing_angle(m).ok())
                .is_some_and(f32::is_finite);
        let before_injury = self.outbox.len();
        if kind == PacketType::VehicleHitPlayer
            && !self.pedestrian_hit(hit.victim, actor, damage, velocity, now)
        {
            return;
        }
        if !hit.target_on_floor() {
            let yaw = 2.0 * rotation[1].atan2(rotation[3]);
            let end = usize::from(
                (victim[0] - x) * yaw.sin() + (victim[1] - y) * yaw.cos() <= 0.0,
            );
            // Allow 5 km/h for the client's frame between physics reports.
            let damage_limit = bodywork_damage(speed + 5.0, animal_weight);
            let car = self.vehicles.live.get_mut(&hit.vehicle).expect("validated vehicle");
            car.note_bodywork(actor, end, now, damage_limit);
        }
        // Stock VehicleDamage kills an animal on accepted vehicle contact.
        // A dead animal is no longer a valid impact target.
        if kind == PacketType::VehicleHitAnimal {
            let (direction, force) = hit.reaction_impulse((0.0, 1.0), (speed / 15.0).min(2.0));
            let reaction = hit.visual(kind, victim, direction, force);
            let _ = self.vehicle_animal_death(hit.victim, actor, reaction);
            return;
        }
        let at = (
            victim[0].floor() as i32,
            victim[1].floor() as i32,
            victim[2].floor() as i32,
        );
        self.vehicles.impacts.retain(|_, last| *last + 1_000 > now);
        self.vehicles.impacts.insert(key, charged_at);
        if kind == PacketType::VehicleHitZombie && damage > 0.0 {
            let id = hit.victim;
            let before = self.zombies.health(id);
            if let Some((x, y, z, dead)) = self.take_saved_zombie_health(id, damage) {
                if dead {
                    self.vehicles.zombie_contacts.remove(&id);
                    self.zombie_died(id, (x, y, z), actor, 0.0);
                    if self.zombies.zombie(id).is_none() {
                        hit.confirm_zombie_death();
                    }
                } else if let Some(before) = before {
                    self.note_zombie_contact(id, before, now);
                }
            }
        }
        let dx = victim[0] - x;
        let dy = victim[1] - y;
        let distance = dx.hypot(dy).max(0.01);
        let direction = (dx / distance, dy / distance);
        let force = (speed / 15.0).min(2.0);
        let (direction, force) = hit.reaction_impulse(direction, force);
        if kind == PacketType::VehicleHitPlayer && self.pending_player_deaths.contains_key(&hit.victim) {
            self.vehicle_death_effects(hit.victim, victim, direction, wheel_contact, now);
            if standing_fall {
                let death = self.pending_player_deaths[&hit.victim];
                let body = self.vehicles.body_turns.get(&hit.victim)
                    .map_or(death.angle, |turn| turn.angle);
                let [x, y, z] = self.vehicle_fall_position(victim, body, death.angle);
                self.positions.insert(hit.victim, (x, y, z));
            }
        }
        let payload = hit.visual(kind, victim, direction, force);
        let before_relay = self.outbox.len();
        for observer in self.m8_recipients(at, 65.0) {
            if self.connection_owner(observer) != owner {
                self.push(Target::Player(observer), kind, payload.clone());
            }
        }
        // Stock relays the native reaction before its injury messages. Stage both
        // only after persistence succeeds, then order this contact's packets.
        self.outbox[before_injury..].rotate_left(before_relay - before_injury);
    }

    fn vehicle_glass_noise(&mut self, square: super::topology::At) {
        self.emit_structure_audio(square, "VehicleWindowSmash");
        self.inject_world_noise(square, 10, 20, -1, 0, true, false);
    }

    fn commit_collision_parts<'a>(
        &mut self,
        cars: impl IntoIterator<Item = (&'a Saved, &'a BTreeMap<usize, i16>)>,
        writes: Vec<StoreWrite>,
    ) -> bool {
        let mut panes = BTreeMap::new();
        for (saved, changed) in cars {
            let script = &self.vehicles.content.scripts[&saved.script];
            let broken = changed.iter().filter(|&(&index, &mask)| {
                mask & vehicle::PART_WINDOW != 0
                    && saved.parts[&script.parts[index].name].condition == 0
            }).count();
            if broken > 0 {
                if let Some(at) = super::topology::position_square(saved.position) {
                    *panes.entry(at).or_insert(0) += broken;
                }
            }
        }
        // A linked crash may shatter glass on two different squares.
        // Allocate distinct object IDs in the same topology transaction.
        let mut squares = Vec::new();
        let mut publish = Vec::new();
        for &at in panes.keys() {
            if let Some(mut glass) = self.broken_glass_at(at) {
                let Some(id) = glass.id.checked_add(squares.len() as i32) else {
                    return false;
                };
                glass.id = id;
                let mut rows = self.objects_on_site(at);
                rows.push(glass);
                squares.push((at, rows));
                publish.push(at);
            }
        }
        if squares.is_empty() {
            if self.inventory.store_mut().commit(&writes).is_err() {
                return false;
            }
        } else if self.commit_topologies(squares, &[], writes).is_err() {
            return false;
        }
        for at in publish {
            self.publish_broken_glass(at);
        }
        for (at, broken) in panes {
            for _ in 0..broken {
                self.vehicle_glass_noise(at);
            }
        }
        true
    }

    fn vehicle_pedestrian_damage(&mut self, actor: i16, id: i16, reported: [i32; 2], now: i64) {
        let Some(car) = self.vehicles.live.get(&id) else {
            return;
        };
        if car.driver() != Some(actor) || !self.vehicles.knows(actor, id) {
            return;
        }
        let contact_time = self.now_ms();
        let accepted: [i32; 2] = std::array::from_fn(|end| {
            let Some((driver, at, limit)) = car.pedestrian_contacts[end] else {
                return 0;
            };
            if driver != actor || contact_time.saturating_sub(at) > 450 {
                return 0;
            }
            if (1..=limit).contains(&reported[end]) {
                reported[end]
            } else {
                0
            }
        });
        if accepted == [0; 2] {
            return;
        }
        let mut saved = car.saved.clone();
        let script = &self.vehicles.content.scripts[&saved.script];
        let mut changed = BTreeMap::new();
        let mut rng = nec_game::loot::Rng::new(now as u64 ^ u64::from(id as u16));
        let protected = self.player_god_mode(actor);
        for (end, damage) in accepted.into_iter().enumerate() {
            // BaseVehicle skips minor wear on Rand.NextBool(7), i.e. roll zero.
            if !protected && damage > 0 && (damage >= 4 || rng.below(7) != 0) {
                saved.blood[end] = saved.blood[end].saturating_add(1).min(100);
                crash::pedestrian_bodywork(&mut saved, script, &mut changed, end, damage, &mut rng);
            }
        }
        if saved.blood != car.saved.blood || !changed.is_empty() {
            let Ok(write) = saved.write() else { return };
            if !self.commit_collision_parts([(&saved, &changed)], vec![write]) {
                return;
            }
        }
        let car = self.vehicles.live.get_mut(&id).expect("validated vehicle");
        car.saved = saved;
        for (end, damage) in accepted.into_iter().enumerate() {
            if damage > 0 {
                car.pedestrian_contacts[end] = None;
            }
        }
        self.broadcast_vehicle_delta(id, vehicle::PROPERTIES, now, None);
        for (index, mask) in changed {
            self.broadcast_vehicle_delta(id, mask, now, Some(index));
        }
    }
}
