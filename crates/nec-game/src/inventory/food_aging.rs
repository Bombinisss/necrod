use super::food_power::{ApplianceSite, GeneratorProof};
use super::{CookingHeat, ItemCatalog, ItemInfo, ItemRecord, Reject, Store, StoreWrite};
use nec_persist::Key;
use nec_proto::classes::FoodTail;
use nec_proto::inventory::ContainerId;
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) const MAX_DEPTH: usize = 32;
pub const WORLD_AGE_KEY: &str = "m6:world_age_hours";

const FLOOR_SETTINGS_KEY: &str = "m6:floor_food_settings";
const GRID_SETTINGS_KEY: &str = "m6:food_grid_settings";

/// Transient state of a Food item in the dedicated server's process list.
#[derive(Clone, Copy)]
pub(super) struct ProcessHeat {
    last_ms: Option<u64>,
    accumulated: f32,
    pub(super) queued: bool,
    pub(super) cooking: bool,
}

impl Default for ProcessHeat {
    fn default() -> Self {
        Self {
            last_ms: None,
            accumulated: 0.0,
            queued: true,
            cooking: false,
        }
    }
}

impl ProcessHeat {
    fn step(&mut self, now: u64, heat: f32, target: f32) -> f32 {
        let elapsed = self
            .last_ms
            .map_or(0, |last| now.saturating_sub(last).min(6000));
        self.last_ms = Some(now);
        let multiplier = elapsed as f32 * 0.001_f32 * 0.8_f32 * 60.0_f32;
        self.accumulated += multiplier / 1.6_f32;
        if self.accumulated < 10.0 {
            return heat;
        }
        let step = std::mem::take(&mut self.accumulated);
        let mut heat = heat;
        if heat > target {
            heat = (heat - 0.001_f32 * step).max(target.max(0.2));
        }
        if heat < target {
            heat = (heat + target / 1000.0_f32 * step).min(target.min(3.0));
        }
        heat
    }
}
const INTERVAL_WITH_THERMAL: u8 = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Storage {
    Carried,
    Floor(u64),
    Fridge(Appliance),
    Freezer(Appliance),
    AmbientContainer(ContainerSite),
    BuiltContainer { durable: i32, food_epoch: u64 },
}

impl Storage {
    fn decode(bytes: &[u8]) -> Option<Self> {
        match bytes.split_first()? {
            (1, []) => Some(Self::Carried),
            (2, epoch) => Some(Self::Floor(u64::from_be_bytes(epoch.try_into().ok()?))),
            (tag @ (3 | 7), appliance) => Some(Self::Fridge(Appliance::decode(appliance, *tag == 3)?)),
            (tag @ (4 | 8), appliance) => Some(Self::Freezer(Appliance::decode(appliance, *tag == 4)?)),
            (5, container) => Some(Self::AmbientContainer(ContainerSite::decode(container)?)),
            (6, container) if container.len() == 12 => Some(Self::BuiltContainer {
                durable: i32::from_be_bytes(container[..4].try_into().ok()?),
                food_epoch: u64::from_be_bytes(container[4..].try_into().ok()?),
            }),
            _ => None,
        }
    }

    fn encode(self) -> Vec<u8> {
        match self {
            Self::Carried => vec![1],
            Self::Floor(epoch) => [vec![2], epoch.to_be_bytes().to_vec()].concat(),
            // Preserve existing grid-capable saves. Off-grid appliances still
            // need an interval for thawing, age, and generator transitions.
            Self::Fridge(appliance) => appliance.encode(if appliance.grid_eligible { 3 } else { 7 }),
            Self::Freezer(appliance) => appliance.encode(if appliance.grid_eligible { 4 } else { 8 }),
            Self::AmbientContainer(container) => container.encode(5),
            Self::BuiltContainer { durable, food_epoch } => {
                let mut bytes = vec![6];
                bytes.extend(durable.to_be_bytes());
                bytes.extend(food_epoch.to_be_bytes());
                bytes
            }
        }
    }

    fn is_cold(self) -> bool {
        matches!(self, Self::Fridge(_) | Self::Freezer(_))
    }

    fn appliance(self) -> Option<Appliance> {
        match self {
            Self::Fridge(appliance) | Self::Freezer(appliance) => Some(appliance),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Thermal {
    Ambient,
    PoweredFridge(u64),
    PoweredFreezer(u64),
    UnpoweredFreezer(u64),
    UnpoweredFridge(u64),
    GeneratorFridge,
    GeneratorFreezer,
}

impl Thermal {
    fn grid_epoch(self) -> Option<u64> {
        match self {
            Self::PoweredFridge(epoch)
            | Self::UnpoweredFridge(epoch)
            | Self::PoweredFreezer(epoch)
            | Self::UnpoweredFreezer(epoch) => Some(epoch),
            _ => None,
        }
    }

    fn fits(self, storage: Storage) -> bool {
        match (self, storage) {
            (Self::GeneratorFridge, Storage::Fridge(appliance))
            | (Self::GeneratorFreezer, Storage::Freezer(appliance)) => appliance.generator.powered,
            _ if storage
                .appliance()
                .is_some_and(|appliance| appliance.generator.powered) =>
            {
                false
            }
            _ => matches!(
                (self, storage),
                (
                    Self::Ambient,
                    Storage::Carried | Storage::Floor(_) | Storage::AmbientContainer(_)
                        | Storage::BuiltContainer { .. }
                ) | (
                    Self::PoweredFridge(_) | Self::UnpoweredFridge(_),
                    Storage::Fridge(_)
                ) | (
                    Self::PoweredFreezer(_) | Self::UnpoweredFreezer(_),
                    Storage::Freezer(_)
                )
            ),
        }
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        match bytes.split_first()? {
            (1, []) => Some(Self::Ambient),
            (2, epoch) => Some(Self::PoweredFridge(u64::from_be_bytes(
                epoch.try_into().ok()?,
            ))),
            (3, epoch) => Some(Self::PoweredFreezer(u64::from_be_bytes(
                epoch.try_into().ok()?,
            ))),
            (4, epoch) => Some(Self::UnpoweredFreezer(u64::from_be_bytes(
                epoch.try_into().ok()?,
            ))),
            (5, []) => Some(Self::GeneratorFridge),
            (6, []) => Some(Self::GeneratorFreezer),
            (7, epoch) => Some(Self::UnpoweredFridge(u64::from_be_bytes(
                epoch.try_into().ok()?,
            ))),
            _ => None,
        }
    }

    fn encode(self, bytes: &mut Vec<u8>) {
        match self {
            Self::Ambient => bytes.push(1),
            Self::PoweredFridge(epoch) => {
                bytes.push(2);
                bytes.extend(epoch.to_be_bytes());
            }
            Self::PoweredFreezer(epoch) => {
                bytes.push(3);
                bytes.extend(epoch.to_be_bytes());
            }
            Self::UnpoweredFreezer(epoch) => {
                bytes.push(4);
                bytes.extend(epoch.to_be_bytes());
            }
            Self::GeneratorFridge => bytes.push(5),
            Self::GeneratorFreezer => bytes.push(6),
            Self::UnpoweredFridge(epoch) => {
                bytes.push(7);
                bytes.extend(epoch.to_be_bytes());
            }
        }
    }

    fn sample(self, food: &mut FoodTail, hour: f32, can_freeze: bool) {
        let last = food.last_frozen_update.unwrap_or_default();
        if last.is_finite() && (0.0..hour).contains(&last) && can_freeze {
            let elapsed = hour - last;
            let progress = food.freezing_time.unwrap_or_default();
            let next = match self {
                Self::PoweredFreezer(_) | Self::GeneratorFreezer if progress < 100.0 => {
                    Some(progress + (elapsed / 4.0) * 100.0)
                }
                Self::Ambient | Self::UnpoweredFreezer(_) | Self::UnpoweredFridge(_)
                    if progress > 0.0 =>
                {
                    Some(progress - (elapsed / 1.5) * 100.0)
                }
                Self::PoweredFridge(_) | Self::GeneratorFridge if progress > 0.0 => {
                    Some(progress - (elapsed / 3.0) * 100.0)
                }
                _ => None,
            };
            if let Some(next) = next {
                if next >= 100.0 {
                    food.is_frozen = true;
                } else if next <= 0.0 {
                    food.is_frozen = false;
                }
                food.freezing_time = (next > 0.0).then_some(next.min(100.0));
            }
        }
        food.last_frozen_update = freeze_stamp(hour);
    }
}

/// Apply the same thaw clock to food aged outside the appliance pass.
pub fn sample_ambient_freezing(food: &mut FoodTail, hour: f32, can_freeze: bool) {
    Thermal::Ambient.sample(food, hour, can_freeze);
}

fn freeze_stamp(hour: f32) -> Option<f32> {
    (hour != 0.0).then_some(hour)
}

#[derive(Clone, Copy)]
struct Interval {
    storage: Storage,
    thermal: Option<Thermal>,
}

impl Interval {
    fn decode(bytes: &[u8]) -> Option<Self> {
        let Some(sized) = bytes.strip_prefix(&[INTERVAL_WITH_THERMAL]) else {
            return Some(Self {
                storage: Storage::decode(bytes)?,
                thermal: None,
            });
        };
        let (&size, sized) = sized.split_first()?;
        let (storage, thermal) = sized.split_at_checked(usize::from(size))?;
        let storage = Storage::decode(storage)?;
        let thermal = Thermal::decode(thermal)?;
        thermal.fits(storage).then_some(Self {
            storage,
            thermal: Some(thermal),
        })
    }

    fn encode(self) -> Vec<u8> {
        let storage = self.storage.encode();
        let Some(thermal) = self.thermal else {
            return storage;
        };
        let mut bytes = vec![INTERVAL_WITH_THERMAL, storage.len() as u8];
        bytes.extend(storage);
        thermal.encode(&mut bytes);
        bytes
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ContainerSite {
    pub(super) site: ApplianceSite,
    pub(super) food_epoch: u64,
}

impl ContainerSite {
    fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; 28] = bytes.try_into().ok()?;
        Some(Self {
            site: ApplianceSite {
                at: std::array::from_fn(|index| {
                    let offset = index * 4;
                    i32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap())
                }),
                object: i16::from_be_bytes(bytes[12..14].try_into().unwrap()),
                slot: i16::from_be_bytes(bytes[14..16].try_into().unwrap()),
                sprite: i32::from_be_bytes(bytes[16..20].try_into().unwrap()),
            },
            food_epoch: u64::from_be_bytes(bytes[20..28].try_into().unwrap()),
        })
    }

    fn encode(self, class: u8) -> Vec<u8> {
        let mut bytes = vec![class];
        for coordinate in self.site.at {
            bytes.extend(coordinate.to_be_bytes());
        }
        bytes.extend(self.site.object.to_be_bytes());
        bytes.extend(self.site.slot.to_be_bytes());
        bytes.extend(self.site.sprite.to_be_bytes());
        bytes.extend(self.food_epoch.to_be_bytes());
        bytes
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Appliance {
    pub(super) grid_eligible: bool,
    pub(super) site: ApplianceSite,
    pub(super) food_epoch: u64,
    pub(super) generator: GeneratorProof,
}

impl Appliance {
    fn decode(bytes: &[u8], grid_eligible: bool) -> Option<Self> {
        let (basic, generator) = bytes.split_at_checked(28)?;
        let generator = if generator.is_empty() {
            GeneratorProof::default()
        } else {
            GeneratorProof::decode(generator)?
        };
        let container = ContainerSite::decode(basic)?;
        Some(Self {
            site: container.site,
            grid_eligible,
            food_epoch: container.food_epoch,
            generator,
        })
    }

    fn encode(self, class: u8) -> Vec<u8> {
        let mut bytes = ContainerSite {
            site: self.site,
            food_epoch: self.food_epoch,
        }
        .encode(class);
        if self.generator != GeneratorProof::default() {
            bytes.extend(self.generator.encode());
        }
        bytes
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Location {
    storage: Option<Storage>,
    containing_bags: usize,
    unproved_source: bool,
    cooking_container: bool,
}

impl Location {
    pub(super) fn new(storage: Option<Storage>) -> Self {
        Self {
            storage,
            containing_bags: 0,
            unproved_source: false,
            cooking_container: false,
        }
    }

    pub(super) fn with_cooking_container(mut self, cooking_container: bool) -> Self {
        self.cooking_container = cooking_container;
        self
    }

    pub(super) fn in_bags(mut self, count: usize) -> Self {
        self.containing_bags += count;
        self
    }

    pub(super) fn can_descend_into_bag(self) -> bool {
        self.containing_bags < MAX_DEPTH
    }

    pub(super) fn at(self, depth: usize) -> Option<Storage> {
        self.storage
            .filter(|storage| !storage.is_cold() || self.containing_bags + depth <= 16)
    }

    pub(super) fn with_unproved_source(mut self, unproved: bool) -> Self {
        self.unproved_source = unproved;
        self
    }

    pub(super) fn source_at(self, depth: usize) -> Option<Storage> {
        if self.unproved_source {
            None
        } else {
            self.at(depth)
        }
    }
}

/// Invalidates storage history when the automatic rot policy changes.
#[derive(Clone, Copy)]
pub(super) struct FloorSettings {
    epoch: u64,
    days: Option<i32>,
}

impl FloorSettings {
    pub(super) fn load(store: &dyn Store) -> Self {
        let Some(bytes) = store.meta(FLOOR_SETTINGS_KEY) else {
            return Self {
                epoch: 0,
                days: Some(-1),
            };
        };
        let epoch = bytes
            .get(1..9)
            .and_then(|part| part.try_into().ok())
            .map_or(u64::MAX, u64::from_be_bytes);
        let days = match (bytes.first(), bytes.len()) {
            (Some(1), 9) => Some(-1),
            (Some(2), 13) => bytes[9..]
                .try_into()
                .ok()
                .map(i32::from_be_bytes)
                .filter(|value| *value >= -1),
            _ => None,
        };
        Self {
            epoch,
            days: days.filter(|_| epoch < u64::MAX),
        }
    }

    pub(super) fn storage(self) -> Option<Storage> {
        self.epoch().map(Storage::Floor)
    }

    pub(super) fn epoch(self) -> Option<u64> {
        self.days.map(|_| self.epoch)
    }

    pub(super) fn removal_days(self) -> Option<i32> {
        self.days.filter(|days| *days >= 0)
    }

    pub(super) fn change(&mut self, days: i32) -> Option<StoreWrite> {
        if self.days == Some(days) || self.epoch == u64::MAX {
            return None;
        }
        self.epoch += 1;
        self.days = (self.epoch < u64::MAX).then_some(days);
        let bytes = [
            vec![2],
            self.epoch.to_be_bytes().to_vec(),
            days.to_be_bytes().to_vec(),
        ]
        .concat();
        Some(StoreWrite::put(Key::Meta(FLOOR_SETTINGS_KEY.into()), bytes))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Clock {
    world_age: f64,
    rot_speed: f32,
    pub(super) fridge: FridgeRules,
    pub(super) grid: GridSettings,
}

/// A persisted epoch invalidates a thermal anchor when grid timing settings
/// change, including changes away and then back between item observations.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct GridSettings {
    epoch: Option<u64>,
    shut: i32,
    apocalypse: u8,
}

impl GridSettings {
    pub(super) fn load(store: &dyn Store) -> Self {
        let sandbox = crate::population::Sandbox::default();
        let mut config = Self {
            epoch: Some(0),
            shut: sandbox.pump.electricity_shut,
            apocalypse: sandbox.time_since_apocalypse,
        };
        if let Some(bytes) = store.meta(GRID_SETTINGS_KEY) {
            if let Ok(bytes) = <[u8; 13]>::try_from(bytes) {
                let epoch = u64::from_be_bytes(bytes[0..8].try_into().unwrap());
                config.shut = i32::from_be_bytes(bytes[8..12].try_into().unwrap());
                config.apocalypse = bytes[12];
                config.epoch = (epoch < u64::MAX
                    && (1..=13).contains(&config.apocalypse)
                    && config.shut >= -1)
                    .then_some(epoch);
            } else {
                config.epoch = None;
            }
        }
        config
    }

    pub(super) fn change(&mut self, sandbox: &crate::population::Sandbox) -> Option<StoreWrite> {
        if self.shut == sandbox.pump.electricity_shut
            && self.apocalypse == sandbox.time_since_apocalypse
        {
            return None;
        }
        let epoch = self.epoch?.saturating_add(1);
        self.epoch = (epoch < u64::MAX).then_some(epoch);
        self.shut = sandbox.pump.electricity_shut;
        self.apocalypse = sandbox.time_since_apocalypse;
        let mut bytes = epoch.to_be_bytes().to_vec();
        bytes.extend(self.shut.to_be_bytes());
        bytes.push(self.apocalypse);
        Some(StoreWrite::put(Key::Meta(GRID_SETTINGS_KEY.into()), bytes))
    }

    fn at(self, hour: f32) -> Option<(u64, bool)> {
        let grid_days = (f64::from(hour) / 24.0 + self.apocalypse_offset()) as f32;
        Some((self.epoch?, grid_days <= self.shut as f32))
    }

    fn apocalypse_offset(self) -> f64 {
        f64::from(30 * (i32::from(self.apocalypse) - 1))
    }

    fn steady_outage_epoch(self, hour: f32) -> Option<u64> {
        let (epoch, powered) = self.at(hour)?;
        // World age starts at 07:00. At 13:00 of the effective finite
        // cutoff day, six more world hours have elapsed.
        let warmup_end = (f64::from(self.shut) - self.apocalypse_offset()) * 24.0 + 6.0;
        (!powered && self.shut >= 0 && f64::from(hour) >= warmup_end).then_some(epoch)
    }
}

#[derive(Clone, Copy)]
pub(super) struct FridgeRules {
    selector: u8,
    electricity_shut: i32,
    minutes_per_day: f32,
}

impl FridgeRules {
    pub(super) fn from_sandbox(sandbox: &crate::population::Sandbox) -> Self {
        Self {
            selector: sandbox.fridge_factor,
            electricity_shut: sandbox.pump.electricity_shut,
            minutes_per_day: sandbox.minutes_per_day() as f32,
        }
    }

    fn factor(self) -> f32 {
        match self.selector {
            1 => 0.4_f32,
            2 => 0.3,
            4 => 0.1,
            5 => 0.03,
            6 => 0.0,
            _ => 0.2,
        }
    }

    fn age_hours(self, start: f32, end: f32, generator: bool) -> f64 {
        let factor = self.factor();
        if generator {
            return f64::from(end - start) * f64::from(factor);
        }
        let cutoff = self.electricity_shut.wrapping_mul(24) as f32;
        if self.electricity_shut > -1 && start < cutoff {
            let cooled = (end.min(cutoff) - start) * factor;
            return f64::from(cooled) + f64::from((end - cutoff).max(0.0));
        }
        f64::from(end - start)
    }
}

/// Food.updateRotting checks isRotten before adding the signed Java delay.
/// Even when that sum wraps, fresh food must stay in the container.
pub fn rotten_food_due(food: &FoodTail, days: i32) -> bool {
    days >= 0 && food.fertilized.is_none() && food.off_age_max.is_some_and(|limit| {
        limit != 1_000_000_000
            && food.age >= limit as f32
            && food.age > limit.wrapping_add(days) as f32
    })
}

/// Stock Food.getFoodRotSpeed, shared by container and hutch ageing.
pub fn food_rot_multiplier(selector: u8) -> f32 {
    match selector {
        1 => 1.7,
        2 => 1.4,
        4 => 0.7,
        5 => 0.4,
        _ => 1.0,
    }
}

impl Clock {
    pub(super) fn new(
        world_age: f64,
        selector: u8,
        fridge: FridgeRules,
        grid: GridSettings,
    ) -> Option<Self> {
        (world_age.is_finite() && world_age >= 0.0 && (world_age as f32).is_finite()).then_some(
            Self {
                world_age,
                fridge,
                grid,
                rot_speed: food_rot_multiplier(selector),
            },
        )
    }

    pub(super) fn steady_outage_epoch(self) -> Option<u64> {
        self.grid.steady_outage_epoch(self.world_age as f32)
    }

    fn thermal(self, storage: Storage) -> Option<Thermal> {
        match storage {
            Storage::Carried | Storage::Floor(_) | Storage::AmbientContainer(_)
            | Storage::BuiltContainer { .. } => {
                Some(Thermal::Ambient)
            }
            Storage::Fridge(appliance) if appliance.generator.powered => {
                Some(Thermal::GeneratorFridge)
            }
            Storage::Freezer(appliance) if appliance.generator.powered => {
                Some(Thermal::GeneratorFreezer)
            }
            Storage::Fridge(appliance) => {
                let (epoch, powered) = self.grid.at(self.world_age as f32)?;
                let powered = appliance.grid_eligible && powered && !appliance.generator.unplugged;
                Some(if powered {
                    Thermal::PoweredFridge(epoch)
                } else {
                    Thermal::UnpoweredFridge(epoch)
                })
            }
            Storage::Freezer(appliance) => {
                let (epoch, powered) = self.grid.at(self.world_age as f32)?;
                let powered = appliance.grid_eligible && powered && !appliance.generator.unplugged;
                // A grid setting epoch and two off observations prove a wholly
                // off interval in the admitted generator-free static model.
                Some(if powered {
                    Thermal::PoweredFreezer(epoch)
                } else {
                    Thermal::UnpoweredFreezer(epoch)
                })
            }
        }
    }

    fn appliance_temperature(self, storage: Storage) -> Option<(f32, bool)> {
        let hour = self.world_age as f32;
        let day = (f64::from(hour) / 24.0 + self.grid.apocalypse_offset()) as i32;
        let time_of_day = (hour.rem_euclid(24.0) + 7.0).rem_euclid(24.0);
        let warming = day == self.grid.shut && time_of_day < 13.0;
        match self.thermal(storage)? {
            Thermal::PoweredFridge(_)
            | Thermal::PoweredFreezer(_)
            | Thermal::GeneratorFridge
            | Thermal::GeneratorFreezer => Some((0.2, warming)),
            Thermal::UnpoweredFridge(_) | Thermal::UnpoweredFreezer(_) => {
                if warming {
                    let fraction = ((time_of_day - 7.0) / 6.0).clamp(0.0, 1.0);
                    Some((0.2_f32 + (1.0_f32 - 0.2_f32) * fraction, true))
                } else {
                    Some((1.0, false))
                }
            }
            Thermal::Ambient => None,
        }
    }

    /// Seed newly rolled Food using the stock item picker's world-age rule.
    /// This calculation is independent of the later observed storage interval.
    pub(super) fn auto_age_food(
        self,
        item: ItemRecord,
        kind: &str,
        location: Location,
        can_freeze: bool,
    ) -> ItemRecord {
        let Some(mut food) = item.food() else {
            return item;
        };
        let hour = self.world_age as f32;
        let days = (f64::from(hour) / 24.0 + self.grid.apocalypse_offset()) as f32;
        let mut age = days;
        if matches!(kind, "fridge" | "freezer") && self.fridge.electricity_shut >= 0 {
            let powered_days = days.min(self.fridge.electricity_shut as f32);
            if kind == "freezer" && can_freeze {
                let mut frozen_days = powered_days;
                let mut progress = 100.0_f32;
                if days > powered_days {
                    let hours = (days - powered_days) * 24.0;
                    let turns_per_hour = 1440.0 / self.fridge.minutes_per_day * 60.0 * 5.0;
                    let thaw_rate = 0.0095999995_f32 * turns_per_hour;
                    progress -= thaw_rate * hours;
                    frozen_days += if progress > 0.0 {
                        hours / 24.0
                    } else {
                        (100.0 / thaw_rate) / 24.0
                    };
                }
                age -= frozen_days;
                food.freezing_time = (progress > 0.0).then_some(progress);
                food.is_frozen = progress >= 100.0;
            } else {
                age -= powered_days;
                age += powered_days * self.fridge.factor();
            }
        }
        food.age = age * self.rot_speed;
        food.last_aged = hour;
        food.last_frozen_update = freeze_stamp(hour);
        let heat = location
            .at(0)
            .and_then(|storage| self.appliance_temperature(storage))
            .map_or(1.0, |(temperature, _)| temperature);
        food.heat = (heat != 1.0).then_some(heat);
        item.with_food(&food)
            .expect("new Food record accepts its own save tail")
    }
}

/// An uncommitted aging sample. The shadow records transitions inside a batch,
/// including an item entering, leaving, and re-entering during one transaction.
pub(super) struct Batch<'a> {
    clock: Clock,
    destination_clock: Clock,
    catalog: &'a ItemCatalog,
    store: &'a dyn Store,
    markers: BTreeMap<i32, Option<Interval>>,
    appliance_proofs: BTreeMap<ApplianceSite, GeneratorProof>,
    move_from_process_list: Option<bool>,
    queued_children: HashSet<i32>,
    removal_days: Option<i32>,
    spoilage_depth: Option<usize>,
    changed_food: bool,
    cooking: Option<CookingSample>,
    pub(super) cooking_stats: Vec<(ContainerId, ItemRecord)>,
    pub(super) cooking_replacements: HashMap<i32, bool>,
    pub(super) cooking_chefs: Vec<String>,
    pub(super) cooking_ignitions: Vec<(ContainerId, i32)>,
}

#[derive(Clone, Copy)]
pub(super) struct CookingSample {
    pub minute: i32,
    pub heater: Option<CookingHeat>,
}

#[derive(Default)]
struct AgeSample {
    cooking: bool,
    age_fertile: bool,
}

pub(super) fn marker(id: i32) -> Key {
    Key::Meta(format!("m6:carried_food:{id}"))
}

pub(super) fn append_sample_writes(records: &mut Vec<StoreWrite>, writes: Vec<StoreWrite>) {
    for write in writes {
        if matches!(&write.key, Key::Meta(name) if name == WORLD_AGE_KEY) {
            let newer = records
                .iter()
                .rev()
                .find(|pending| pending.key == write.key)
                .and_then(|pending| pending.value.as_deref())
                .and_then(world_age_from)
                .zip(write.value.as_deref().and_then(world_age_from))
                .is_some_and(|(pending, sample)| pending >= sample);
            if newer {
                continue;
            }
        }
        records.push(write);
    }
}

fn world_age_from(bytes: &[u8]) -> Option<f64> {
    let age = f64::from_be_bytes(bytes.try_into().ok()?);
    (age.is_finite() && age >= 0.0).then_some(age)
}

fn is_food(catalog: &ItemCatalog, item: &ItemRecord) -> bool {
    catalog
        .info(item.registry_id())
        .is_some_and(|info| info.script.kind == "food")
}

pub(super) fn can_process_appliance(catalog: &ItemCatalog, item: &ItemRecord) -> bool {
    let Some(info) = catalog
        .info(item.registry_id())
        .filter(|info| info.script.kind == "food")
    else {
        return false;
    };
    item.food().is_some_and(|food| {
        let heat = food.heat.unwrap_or(1.0);
        food.fertilized.is_none()
            && food.age.is_finite()
            && heat.is_finite()
            && (heat <= 1.6 || !(food.is_cookable || info.script.food.is_cookable))
            && (0.0..=100.0).contains(&food.freezing_time.unwrap_or_default())
    })
}

pub(super) fn can_process_cooking(catalog: &ItemCatalog, item: &ItemRecord) -> bool {
    is_food(catalog, item)
        && item.food().is_some_and(|food| {
            (food.fertilized.is_none() || food.is_cookable)
                && food.age.is_finite()
                && food.heat.unwrap_or(1.0).is_finite()
                && (0.0..=100.0).contains(&food.freezing_time.unwrap_or_default())
        })
}

pub(super) fn has_cooking_heat(item: &ItemRecord) -> bool {
    item.food()
        .is_some_and(|food| food.heat.is_some_and(|heat| heat > 1.0))
}

pub(super) fn active_spoilage_food(
    catalog: &ItemCatalog,
    item: &ItemRecord,
    days: Option<i32>,
) -> bool {
    can_process_appliance(catalog, item)
        && item.food().is_some_and(|food| {
            food.off_age_max.is_some_and(|age| age != 1_000_000_000)
                && (days.is_some()
                    || catalog
                        .info(item.registry_id())
                        .is_some_and(|info| info.script.food.replace_on_rotten.is_some()))
        })
}

pub(super) fn collect_food_ids(
    catalog: &ItemCatalog,
    items: &[ItemRecord],
    ids: &mut HashSet<i32>,
) {
    visit_food(catalog, items, 0, &mut |item, _| {
        ids.insert(item.id());
    });
}

pub(super) fn visit_food(
    catalog: &ItemCatalog,
    items: &[ItemRecord],
    depth: usize,
    visit: &mut impl FnMut(&ItemRecord, usize),
) {
    for item in items {
        if is_food(catalog, item) {
            visit(item, depth);
        } else if depth < MAX_DEPTH && catalog.is_bag(item) {
            if let Some(bag) = item.bag() {
                visit_food(catalog, &bag.contents.items, depth + 1, visit);
            }
        }
    }
}

impl<'a> Batch<'a> {
    pub(super) fn new(clock: Clock, catalog: &'a ItemCatalog, store: &'a dyn Store) -> Self {
        Self {
            clock,
            destination_clock: clock,
            catalog,
            store,
            markers: BTreeMap::new(),
            appliance_proofs: BTreeMap::new(),
            move_from_process_list: None,
            queued_children: HashSet::new(),
            removal_days: None,
            spoilage_depth: None,
            changed_food: false,
            cooking: None,
            cooking_stats: Vec::new(),
            cooking_replacements: HashMap::new(),
            cooking_chefs: Vec::new(),
            cooking_ignitions: Vec::new(),
        }
    }

    pub(super) fn with_destination_clock(mut self, clock: Clock) -> Self {
        self.destination_clock = clock;
        self
    }

    pub(super) fn set_move_appliance_source(&mut self, queued: Option<bool>) {
        self.move_from_process_list = queued;
        self.queued_children.clear();
    }

    pub(super) fn keep_queued_child(&mut self, id: i32) {
        self.queued_children.insert(id);
    }

    pub(super) fn set_spoilage(&mut self, days: Option<i32>, depth: Option<usize>) {
        self.removal_days = depth.and(days);
        self.spoilage_depth = depth;
    }

    pub(super) fn set_cooking(&mut self, sample: Option<CookingSample>) {
        self.cooking = sample;
    }

    pub(super) fn rotten_replacement(&self, item: &ItemRecord) -> Option<&str> {
        self.spoilage_depth?;
        let food = item.food()?;
        let limit = food.off_age_max.filter(|age| *age != 1_000_000_000)?;
        if food.fertilized.is_some() || food.age < limit as f32 {
            return None;
        }
        self.catalog
            .info(item.registry_id())?
            .script
            .food
            .replace_on_rotten
            .as_deref()
    }

    pub(super) fn should_remove_rotten(&self, item: &ItemRecord) -> bool {
        self.removal_days.is_some_and(|days| {
            item.food().is_some_and(|food| rotten_food_due(&food, days))
        })
    }

    fn evidence(&self, id: i32) -> Option<Vec<u8>> {
        self.markers
            .get(&id)
            .map(|value| value.map(Interval::encode))
            .unwrap_or_else(|| self.store.get(&marker(id)))
    }

    fn mark(&mut self, id: i32, previous: Option<&[u8]>, interval: Option<Interval>) {
        if interval.map(Interval::encode).as_deref() != previous {
            self.markers.insert(id, interval);
        }
    }

    pub(super) fn forget(&mut self, id: i32) {
        self.mark(id, self.evidence(id).as_deref(), None);
    }

    pub(super) fn process_tree(
        &mut self,
        item: &mut ItemRecord,
        location: Location,
        states: &mut HashMap<i32, ProcessHeat>,
        now: u64,
        depth: usize,
        container: Option<&ContainerId>,
    ) -> Result<bool, Reject> {
        let id = item.id();
        if let Some(state) = states.get_mut(&id).filter(|state| state.queued) {
            let cooking = self.cooking.filter(|sample| {
                (sample.heater.is_some() || state.cooking || has_cooking_heat(item))
                    && can_process_cooking(self.catalog, item)
            });
            if cooking.is_none() && !can_process_appliance(self.catalog, item) {
                states.remove(&id);
                return Ok(false);
            }
            if let Some(sample) = cooking {
                let updated =
                    self.process_cooking(item, location, state, now, depth, sample, container)?;
                return Ok(updated);
            }
            let (updated, keep) = self.process_food(item, location, state, now, depth)?;
            state.queued = keep;
            return Ok(updated);
        }
        if depth >= MAX_DEPTH || !self.catalog.is_bag(item) {
            return Ok(false);
        }
        let Some(mut bag) = item.bag() else {
            return Ok(false);
        };
        let mut changed = false;
        let nested = match container {
            Some(
                ContainerId::PlayerInventory { player }
                | ContainerId::InventoryContainer { player, .. },
            ) => Some(ContainerId::InventoryContainer {
                player: *player,
                world_item_id: id,
            }),
            _ => None,
        };
        for inner in &mut bag.contents.items {
            changed |=
                self.process_tree(inner, location, states, now, depth + 1, nested.as_ref())?;
        }
        if changed {
            *item = item.with_bag(&bag).ok_or_else(|| {
                Reject::Storage("cannot write processed food inside a bag".into())
            })?;
        }
        Ok(changed)
    }

    fn process_cooking(
        &mut self,
        item: &mut ItemRecord,
        location: Location,
        state: &mut ProcessHeat,
        now: u64,
        depth: usize,
        sample: CookingSample,
        container: Option<&ContainerId>,
    ) -> Result<bool, Reject> {
        let storage = location.at(depth);
        let aged = self.age(
            item,
            location.source_at(depth),
            storage,
            None,
            AgeSample {
                cooking: true,
                age_fertile: location.cooking_container,
            },
        )?;
        let info = self
            .catalog
            .info(item.registry_id())
            .expect("validated Food");
        let mut food = item.food().expect("validated Food");
        let before = food.clone();
        let script = &info.script.food;
        let cook = script.minutes_to_cook.unwrap_or(60.0);
        if info
            .script
            .tags
            .iter()
            .any(|tag| tag == "base:alreadycooked")
        {
            food.cooked = true;
            if food.cooking_time.unwrap_or_default() < cook {
                food.cooking_time = Some(cook);
            }
        }
        let thermal = storage.and_then(|storage| self.clock.appliance_temperature(storage));
        let heater = sample.heater.or_else(|| {
            thermal.map(|(temperature, _)| CookingHeat {
                temperature,
                microwave: false,
            })
        });
        let temperature = heater.map_or(1.0, |source| source.temperature);
        let heat = state.step(now, food.heat.unwrap_or(1.0), temperature);
        food.heat = (heat != 1.0).then_some(heat);
        state.cooking = sample.heater.is_some() || heat > 1.0;
        let mut replacing = false;
        let hot_cookable = food.is_cookable
            && heat > 1.6
            && !food.is_frozen
            && !matches!(container, Some(ContainerId::Floor { .. }))
            && (food.fertilized.is_none() || container.is_some());
        // Stock clears fertility as soon as the egg is hot, even if this game
        // minute has already been sampled for cooking progress.
        let lost_fertility = hot_cookable && food.fertilized.take().is_some();
        if hot_cookable && food.last_cook_minute.unwrap_or(0) != sample.minute {
            food.last_cook_minute = (sample.minute != 0).then_some(sample.minute);
            let delta = heat / 1.5 * if temperature <= 1.6 { 0.05 } else { 1.0 };
            let progress = food.cooking_time.unwrap_or_default() + delta;
            food.cooking_time = Some(progress);
            let burn = script.minutes_to_burn.unwrap_or(120.0);
            if !food.cooked && !food.burnt && (progress > cook || progress > burn) {
                let microwave = sample.heater.is_some_and(|source| source.microwave);
                replacing = !script.replace_on_cooked.is_empty()
                    && food.off_age_max.is_none_or(|limit| food.age < limit as f32)
                    && container.is_some();
                if replacing {
                    self.cooking_replacements.insert(item.id(), microwave);
                } else {
                    self.apply_cooked_effects(item, &mut food, info)?;
                    if microwave && script.bad_in_microwave {
                        food.unhappy_change = Some(5.0);
                        food.boredom_change = Some(5.0);
                        food.cooked_in_microwave = true;
                    }
                    if let Some(chef) = food.chef.as_ref().filter(|chef| !chef.is_empty()) {
                        if food.age < food.off_age_max.unwrap_or(1_000_000_000) as f32
                            && !info.script.tags.iter().any(|tag| tag == "base:nocookingxp")
                        {
                            self.cooking_chefs.push(chef.clone());
                        }
                    }
                }
            }
            if progress > burn {
                food.burnt = true;
                food.cooked = false;
            }
            if !replacing && food.burnt && progress >= 50.0 && progress >= cook * 2.0 + burn / 2.0 {
                if let Some(container @ ContainerId::ObjectContainer { .. }) = container {
                    self.cooking_ignitions.push((container.clone(), item.id()));
                }
            }
        }
        if food == before {
            return Ok(aged);
        }
        *item = item
            .with_food(&food)
            .ok_or_else(|| Reject::Storage("cannot write cooked Food".into()))?;
        if lost_fertility && !location.cooking_container {
            // Residual heat can clear fertility outside a cooking container.
            // Begin the ordinary interval there from the current observation.
            self.age(item, None, storage, None, AgeSample { cooking: true, age_fertile: false })?;
        }
        if !replacing {
            if let Some(container) = container {
                self.cooking_stats.push((container.clone(), item.clone()));
            }
        }
        Ok(true)
    }

    fn apply_cooked_effects(
        &self,
        item: &mut ItemRecord,
        food: &mut FoodTail,
        info: &ItemInfo,
    ) -> Result<(), Reject> {
        let script = &info.script.food;
        food.cooked = true;
        if script.remove_unhappiness_when_cooked {
            food.unhappy_change = None;
        }
        if matches!(
            info.full_type.rsplit('.').next(),
            Some(
                "RicePot"
                    | "PastaPot"
                    | "RicePan"
                    | "PastaPan"
                    | "WaterPotRice"
                    | "WaterPotPasta"
                    | "WaterSaucepanRice"
                    | "WaterSaucepanPasta"
                    | "RiceBowl"
                    | "PastaBowl"
            )
        ) {
            food.age = 0.0;
            food.off_age = Some(1);
            food.off_age_max = Some(2);
        }
        if script.remove_negative_effect_on_cooked {
            if food.thirst_change.is_some_and(|value| value > 0.0) {
                food.thirst_change = None;
            }
            if food.unhappy_change.is_some_and(|value| value > 0.0) {
                food.unhappy_change = None;
            }
            if food.boredom_change.is_some_and(|value| value > 0.0) {
                food.boredom_change = None;
            }
        }
        match script.on_cooked.as_deref() {
            Some("RecipeCodeOnCooked.cannedFood") => {
                let previous_rotten = food
                    .off_age_max
                    .or(script.days_totally_rotten)
                    .unwrap_or(1_000_000_000);
                let aged = food.age / previous_rotten as f32;
                food.off_age_max = Some(1560);
                food.off_age = Some(730);
                food.age = 1560.0 * aged;
            }
            Some("RecipeCodeOnCooked.nameCakePrep") => {
                let default_name = self
                    .catalog
                    .display_name(&info.full_type)
                    .unwrap_or(&info.full_type);
                let name = self
                    .catalog
                    .display_name("Base.CakeRaw")
                    .unwrap_or("Base.CakeRaw");
                let saved = item
                    .item_stats_fields()
                    .ok_or_else(|| Reject::Storage("cannot read cake preparation name".into()))?;
                let mut data = item.mod_data().unwrap_or_default();
                // Stock setCustomName records the old display name before setName.
                data.insert_str("customName", saved.name.as_deref().unwrap_or(default_name));
                *item = item
                    .with_custom_name((name != default_name).then_some(name))
                    .and_then(|item| item.with_mod_data(&data))
                    .ok_or_else(|| Reject::Storage("cannot name cooked cake preparation".into()))?;
            }
            _ => {}
        }
        Ok(())
    }

    fn process_food(
        &mut self,
        item: &mut ItemRecord,
        location: Location,
        state: &mut ProcessHeat,
        now: u64,
        depth: usize,
    ) -> Result<(bool, bool), Reject> {
        let Some(storage) = location.at(depth) else {
            return Ok((false, false));
        };
        let (target, warming) = self
            .clock
            .appliance_temperature(storage)
            .unwrap_or((1.0, false));
        let changed = self.age(
            item,
            location.source_at(depth),
            Some(storage),
            Some((state, now, target)),
            AgeSample::default(),
        )?;
        let (finish_target, finish_warming) = if depth == 0 {
            (target, warming)
        } else {
            (1.0, false)
        };
        let replacement = self
            .catalog
            .info(item.registry_id())
            .is_some_and(|info| info.script.food.replace_on_rotten.is_some());
        let keep = (self.spoilage_depth.is_some_and(|limit| depth <= limit)
            && (self.removal_days.is_some() || replacement)
            && item
                .food()
                .is_some_and(|food| food.off_age_max.is_some_and(|age| age != 1_000_000_000)))
            || finish_warming
            || self
                .catalog
                .info(item.registry_id())
                .is_some_and(|info| info.script.food.is_cookable)
            || item
                .food()
                .is_some_and(|food| food.is_cookable || food.heat.unwrap_or(1.0) != finish_target);
        Ok((changed, keep))
    }

    pub(super) fn move_appliance_food(
        &mut self,
        item: &mut ItemRecord,
        source: Location,
        destination: Location,
        state: &mut ProcessHeat,
        now: u64,
    ) -> Result<(), Reject> {
        let processing = source.at(0).and_then(|storage| match storage {
            Storage::Carried | Storage::Floor(_) | Storage::AmbientContainer(_)
            | Storage::BuiltContainer { .. } => Some(1.0),
            _ => self
                .clock
                .appliance_temperature(storage)
                .map(|(target, _)| target),
        });
        self.age(
            item,
            source.source_at(0),
            destination.at(0),
            processing.map(|t| (state, now, t)),
            AgeSample::default(),
        )?;
        Ok(())
    }

    pub(super) fn move_cooking_food(
        &mut self,
        item: &mut ItemRecord,
        source: Location,
        destination: Location,
    ) -> Result<(), Reject> {
        let fertile = item.food().is_some_and(|food| food.fertilized.is_some());
        // A fertile egg's age history starts and ends at the cooker, including
        // when a transfer interrupts preheating before fertility clears.
        self.age(
            item,
            source.source_at(0).filter(|_| !fertile || source.cooking_container),
            destination.at(0).filter(|_| !fertile || destination.cooking_container),
            None,
            AgeSample {
                cooking: true,
                age_fertile: source.cooking_container || destination.cooking_container,
            },
        )?;
        Ok(())
    }

    /// `source` selects affected Food IDs and gives the storage class they left.
    pub(super) fn apply(
        &mut self,
        item: &mut ItemRecord,
        source: &mut impl FnMut(i32, usize) -> Option<Option<Storage>>,
        destination: Location,
        updated: &mut impl FnMut(&ItemRecord),
    ) -> Result<bool, Reject> {
        self.apply_depth(item, source, destination, 0, updated)
    }

    fn apply_depth(
        &mut self,
        item: &mut ItemRecord,
        source: &mut impl FnMut(i32, usize) -> Option<Option<Storage>>,
        destination: Location,
        depth: usize,
        updated: &mut impl FnMut(&ItemRecord),
    ) -> Result<bool, Reject> {
        let changed = if is_food(self.catalog, item) {
            match source(item.id(), depth) {
                Some(previous) => {
                    let storage = destination.at(depth);
                    let age_fertile = destination.cooking_container
                        && (previous.is_none() || previous == storage);
                    self.age(item, previous, storage, None, AgeSample { cooking: false, age_fertile })?
                }
                None => false,
            }
        } else if depth < MAX_DEPTH && self.catalog.is_bag(item) {
            let Some(mut bag) = item.bag() else {
                return Ok(false);
            };
            let mut changed = false;
            for inner in &mut bag.contents.items {
                changed |= self.apply_depth(inner, source, destination, depth + 1, updated)?;
            }
            if changed {
                *item = item
                    .with_bag(&bag)
                    .ok_or_else(|| Reject::Storage("cannot write food inside a bag".into()))?;
            }
            changed
        } else {
            false
        };
        if changed {
            updated(item);
        }
        Ok(changed)
    }

    fn age(
        &mut self,
        item: &mut ItemRecord,
        source: Option<Storage>,
        destination: Option<Storage>,
        processing: Option<(&mut ProcessHeat, u64, f32)>,
        sample: AgeSample,
    ) -> Result<bool, Reject> {
        let id = item.id();
        let evidence = self.evidence(id);
        let Some(mut food) = item.food().filter(|food| {
            (food.fertilized.is_none() || sample.age_fertile)
                && food.age.is_finite()
                && (0.0..=100.0).contains(&food.freezing_time.unwrap_or_default())
        }) else {
            self.mark(id, evidence.as_deref(), None);
            return Ok(false);
        };
        let script = &self
            .catalog
            .info(item.registry_id())
            .expect("Food script")
            .script
            .food;
        let active_cooking = (script.is_cookable || food.is_cookable)
            && !food.is_frozen
            && food
                .heat
                .is_some_and(|heat| !heat.is_finite() || heat > 1.6);
        let ordinary = sample.cooking || !active_cooking;
        let known = evidence.as_deref().and_then(Interval::decode);
        // The cooking pass owns this sample. A container snapshot between
        // passes must leave the proven interval available to that pass.
        if !ordinary
            && processing.is_none()
            && food.heat.is_some_and(f32::is_finite)
            && source == destination
            && matches!(
                source,
                Some(Storage::AmbientContainer(_) | Storage::BuiltContainer { .. })
            )
            && known.is_some_and(|interval| Some(interval.storage) == source)
        {
            return Ok(false);
        }
        let has_freeze_state = food.is_frozen || food.freezing_time.unwrap_or_default() > 0.0;
        let interval = |clock: Clock, storage, has_freeze_state| {
            let thermal = ordinary.then(|| clock.thermal(storage)).flatten();
            let needs_thermal = has_freeze_state || matches!(storage, Storage::Freezer(_));
            if (!ordinary && storage != Storage::Carried) || (needs_thermal && thermal.is_none()) {
                None
            } else {
                Some(Interval { storage, thermal })
            }
        };
        let source = source.and_then(|storage| interval(self.clock, storage, has_freeze_state));
        let initial_destination = destination
            .and_then(|storage| interval(self.destination_clock, storage, has_freeze_state));
        if source.is_none() && initial_destination.is_none() {
            self.mark(id, evidence.as_deref(), None);
            return Ok(false);
        }
        self.changed_food = true;

        let same_storage =
            matches!((known, source), (Some(old), Some(current)) if old.storage == current.storage);
        let source_thermal = source.and_then(|interval| interval.thermal);
        let previous_thermal = known.and_then(|interval| interval.thermal);
        let same_grid_epoch = source_thermal
            .and_then(Thermal::grid_epoch)
            .is_some_and(|epoch| previous_thermal.and_then(Thermal::grid_epoch) == Some(epoch));
        // Stock's loaded process list samples with the current power at
        // each pass. A cold load does not establish the preceding pass.
        let observed_cadence = processing
            .as_ref()
            .is_some_and(|(state, _, _)| state.last_ms.is_some());
        let freeze_interval = same_storage
            && source_thermal.is_some()
            && (previous_thermal == source_thermal || (observed_cadence && same_grid_epoch))
            && food.last_frozen_update.unwrap_or_default().is_finite();
        let freezer_source =
            source.is_some_and(|interval| matches!(interval.storage, Storage::Freezer(_)));
        let grid_fridge = matches!(
            source.map(|interval| interval.storage),
            Some(Storage::Fridge(appliance)) if !appliance.generator.powered
        );
        let same_grid = !grid_fridge || same_grid_epoch;
        let elapsed_known = same_storage
            && (freeze_interval || (same_grid && !(has_freeze_state || freezer_source)));
        let before = age_fields(&food);
        let hour = self.clock.world_age as f32;
        let heat = food.heat.unwrap_or(1.0);
        let age_delta =
            (elapsed_known && (0.0..hour).contains(&food.last_aged)).then(|| hour - food.last_aged);
        if let Some((state, now, target)) = processing {
            let mut updated = state.step(now, heat, target);
            if let Some(delta) = age_delta {
                if delta >= 0.33333334_f32 {
                    updated = target;
                } else if !state.queued {
                    updated += (target - updated) * (delta / 0.33333334_f32);
                }
            }
            if updated != heat {
                food.heat = (updated != 1.0).then_some(updated);
            }
        } else if let (Some(queued), Some(delta), Some((target, _))) = (
            self.move_from_process_list,
            age_delta,
            source.and_then(|interval| self.clock.appliance_temperature(interval.storage)),
        ) {
            let updated = if delta >= 0.33333334_f32 {
                target
            } else if queued || self.queued_children.contains(&id) {
                heat
            } else {
                heat + (target - heat) * (delta / 0.33333334_f32)
            };
            if updated != heat {
                food.heat = (updated != 1.0).then_some(updated);
            }
        }
        if let Some(thermal) = source_thermal.filter(|_| freeze_interval) {
            thermal.sample(&mut food, hour, !script.cant_be_frozen);
        } else if source_thermal.is_some()
            || initial_destination
                .and_then(|interval| interval.thermal)
                .is_some()
        {
            food.last_frozen_update = freeze_stamp(hour);
        }
        if elapsed_known && !food.is_frozen && (0.0..hour).contains(&food.last_aged) {
            let elapsed =
                if let Some(appliance) = source.and_then(|interval| interval.storage.appliance())
                    .filter(|a| !a.generator.unplugged) {
                    self.clock
                        .fridge
                        .age_hours(food.last_aged, hour, appliance.generator.local)
                } else {
                    f64::from(hour - food.last_aged)
                };
            let rot_speed = f64::from(self.clock.rot_speed);
            food.age = (f64::from(food.age) + elapsed * rot_speed / 24.0) as f32;
            if !food.age.is_finite() {
                return Err(Reject::Storage("food age overflowed".into()));
            }
        }
        food.last_aged = hour;
        let remains_frozen = food.is_frozen || food.freezing_time.unwrap_or_default() > 0.0;
        let destination = destination
            .and_then(|storage| interval(self.destination_clock, storage, remains_frozen));
        if let Some(appliance) = destination.and_then(|interval| interval.storage.appliance()) {
            self.appliance_proofs
                .insert(appliance.site, appliance.generator);
        }
        self.mark(id, evidence.as_deref(), destination);
        if age_fields(&food) == before {
            // The interval proof itself can still have changed.
            return Ok(false);
        }
        *item = item
            .with_food(&food)
            .ok_or_else(|| Reject::Storage("cannot write food age and freeze progress".into()))?;
        Ok(true)
    }

    pub(super) fn writes(self) -> Vec<StoreWrite> {
        let mut writes: Vec<_> = self
            .markers
            .into_iter()
            .map(|(id, carried)| {
                if let Some(storage) = carried {
                    StoreWrite::put(marker(id), storage.encode())
                } else {
                    StoreWrite::delete(marker(id))
                }
            })
            .collect();
        for (site, proof) in self.appliance_proofs {
            let existing = self.store.get(&site.key());
            if existing.as_deref() != Some(proof.encode().as_slice()) {
                writes.push(proof.write(site));
            }
        }
        if self.changed_food || !writes.is_empty() {
            let saved = self
                .store
                .meta(WORLD_AGE_KEY)
                .as_deref()
                .and_then(world_age_from);
            if !saved.is_some_and(|age| age >= self.clock.world_age) {
                writes.push(StoreWrite::put(
                    Key::Meta(WORLD_AGE_KEY.into()),
                    self.clock.world_age.to_be_bytes().to_vec(),
                ));
            }
        }
        writes
    }
}

fn age_fields(food: &FoodTail) -> (u32, u32, bool, Option<u32>, Option<u32>, Option<u32>) {
    (
        food.age.to_bits(),
        food.last_aged.to_bits(),
        food.is_frozen,
        food.freezing_time.map(f32::to_bits),
        food.last_frozen_update.map(f32::to_bits),
        food.heat.map(f32::to_bits),
    )
}
