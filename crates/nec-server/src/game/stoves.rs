//! Authoritative stock `IsoStove` state and cooking-container heat for fluid vessels.
//!
//! Stock uses knob sync, a panel command and a timed toggle. The server
//! determines power, temperature ramp and vessel heat. Item heat is
//! `InventoryItem.itemHeat`: runtime only, never saved, separate from `Food.heat`.
use super::{Game, Target};
use nec_game::inventory::{Change, CookingHeat, ItemEdit, Notice, Reject};
use nec_proto::{
    inventory::{ContainerId, SyncIsoObject},
    item::ItemRecord,
    PacketType,
};
use std::collections::{BTreeMap, HashMap, HashSet};

type Key = (i32, i32, i32, i16);

#[cfg(test)]
mod cooking_eggs_tests;
#[cfg(test)]
mod cooking_xp_tests;

/// `getMultiplierFromTimeDelta`: item and stove multiplier units per wall second.
const UNITS_PER_SECOND: f32 = 48.0;
const SUBSTEP: f32 = 0.1;
const MAX_STEP: f32 = 6.0;
// ISOvenUI and ISMicrowaveUI offer settings above the first-use defaults.
const MAX_STOVE: f32 = 300.0;
const MAX_MICROWAVE: f32 = 130.0;
const STATS_PERIOD: f32 = 1.0;
/// `IsoFireplace.getTemperature` and `IsoBarbecue.getTemperature` when lit.
const FIRE_CONTAINER_TEMPERATURE: f32 = 1.8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Stove {
    activated: bool,
    timer: i32,
    max: f32,
    current: f32,
    first_turn_on: bool,
    /// World-age hours at which the timer runs out (`stopTime`).
    stop: f64,
    microwave: bool,
}

impl Stove {
    fn new(microwave: bool) -> Self {
        Self { activated: false, timer: -1, max: 0.0, current: 0.0, first_turn_on: true, stop: 0.0, microwave }
    }

    /// `IsoStove.setActivated`.
    fn set_activated(&mut self, on: bool, world_age: f64) {
        self.activated = on;
        if self.first_turn_on && self.max == 0.0 && self.timer < 0 {
            self.max = if self.microwave { 100.0 } else { 200.0 };
        }
        self.first_turn_on = false;
        if on {
            if self.microwave && self.timer <= 0 {
                self.timer = 60;
            }
            if self.timer > 0 {
                self.stop = world_age + f64::from(self.timer) / 3600.0;
            }
        } else {
            self.stop = 0.0;
        }
    }

    /// `IsoStove.getCurrentTemperature`, valid only while powered.
    fn container_temperature(&self) -> f32 {
        (self.current + 100.0) / 100.0
    }

    /// One `IsoStove.update` at `multiplier` units.
    fn update(&mut self, multiplier: f32, powered: bool, world_age: f64) {
        if self.activated && !powered {
            self.set_activated(false, world_age);
        }
        if self.activated && self.microwave && self.stop > 0.0 && self.stop < world_age {
            self.set_activated(false, world_age);
        }
        if self.activated {
            if self.stop > 0.0 && self.stop < world_age {
                self.stop = 0.0;
                self.timer = -1;
            }
            if self.max > 0.0 && self.current < self.max {
                let increase = ((self.max - self.current) / 700.0).max(0.05);
                self.current = (self.current + increase * multiplier).min(self.max);
            } else if self.current > self.max {
                self.current = (self.current - (self.current - self.max) / 1000.0 * multiplier).max(0.0);
            }
        } else if self.current > 0.0 {
            self.current = (self.current - 0.1 * multiplier).max(0.0);
        }
        if self.microwave {
            self.current = if self.activated { self.max } else { 0.0 };
        }
    }
}

/// `InventoryItem.update` heat rules for a `FluidContainer` item on the dedicated server.
pub(super) fn step_item_heat(heat: f32, container: f32, cookable: bool, multiplier: f32) -> f32 {
    let mut heat = heat;
    let change = 0.06 * multiplier;
    if container == 1.0 && heat < 1.0 {
        heat = (heat + change).min(container);
    }
    if heat > container {
        heat = (heat - change).max(0.2_f32.max(container));
    }
    if heat < container && cookable {
        heat = (heat + container / 16.0 * multiplier).min(3.0_f32.min(container));
    }
    heat
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Tracked {
    heat: f32,
    since_stats: f32,
    heater: VesselHeater,
    grounded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VesselHeater {
    Electric { microwave: bool },
    Combustion,
}

#[derive(Debug, Default)]
pub(super) struct Stoves {
    stoves: HashMap<Key, Stove>,
    items: HashMap<i32, Tracked>,
    last_ms: Option<u64>,
}

impl Stoves {
    /// `InventoryItem.getItemHeat`; 1.0 for anything never heated.
    pub(super) fn item_heat(&self, id: i32) -> f32 {
        self.items.get(&id).map_or(1.0, |tracked| tracked.heat)
    }

    #[cfg(test)]
    pub(super) fn stove_max(&self, key: Key) -> Option<f32> {
        self.stoves.get(&key).map(|stove| stove.max)
    }

    pub(super) fn stove_active(&self, key: Key) -> bool {
        self.stoves.get(&key).is_some_and(|stove| stove.activated)
    }
}

fn kind_of(kind: &str) -> Option<bool> {
    match kind {
        "stove" => Some(false),
        "microwave" => Some(true),
        _ => None,
    }
}

impl Game {
    pub(super) fn smoking_stove_available(&self, actor: i16) -> bool {
        self.stoves.stoves.iter().any(|(&(x, y, z, index), stove)| {
            let at = (x, y, z);
            if !stove.activated || stove.microwave
                || !self.can_reach_ignition_tile(actor, at)
                || !self.services.house_container_allowed(actor, &ContainerId::IsoObject {
                    x, y, z: z as i8, index,
                })
            {
                return false;
            }
            let Some((world, site)) = self.map.as_ref().zip(self.site(at)) else { return false };
            let index = index as usize;
            let sprite = site.sprites.get(index).copied().or_else(|| {
                self.object_rows(at).get(index - site.sprites.len()).map(|row| row.sprite)
            });
            sprite.is_some_and(|sprite| world.tiles().appliance_can_light_tobacco(sprite))
        })
    }

    /// Whether the object at `key` has a stove or microwave container, and which.
    fn stove_kind(&mut self, key: Key) -> Option<bool> {
        let containers = self.inventory.object_containers(key.0, key.1, key.2, key.3).ok()?;
        containers.iter().find_map(|container| kind_of(&container.kind))
    }

    /// `IsoObject.getContainer().isPowered()` for a square: utility grid or a covering generator.
    fn stove_powered(&self, (x, y, z, _): Key) -> bool {
        self.appliance_powered((x, y, z))
    }

    pub(super) fn appliance_powered(&self, at @ (x, y, z): (i32, i32, i32)) -> bool {
        let exterior = self.generator_consumer_exterior(at);
        let derelict = self.map.as_ref().and_then(|map| map.chunk(x.div_euclid(8), y.div_euclid(8))).is_some_and(|chunk| {
            chunk.squares.iter().any(|square| {
                i32::from(square.x) == x.rem_euclid(8)
                    && i32::from(square.y) == y.rem_euclid(8)
                    && square.z == z
                    && square.room.as_ref().is_some_and(|room| room.to_ascii_lowercase().contains("derelict"))
            })
        });
        let grid = !exterior
            && nec_game::electricity::grid_available(
                &self.sandbox,
                self.world_age,
                self.pump_grid_excluded(x, y) || derelict,
            );
        grid || self.generator_power_at(at, exterior)
    }

    /// The `IsoStove` a map object is sent as: any sprite whose `container` is a stove or
    /// microwave, carrying the authoritative state if the stove has been used.
    pub(super) fn stove_chunk_body(&self, key: Key, sprite: i32) -> Option<nec_proto::map_object::ObjectBody> {
        let primary = self.map.as_ref()?.tiles().containers_of(sprite)?.primary.as_deref()?;
        let microwave = kind_of(primary)?;
        let state = self.stoves.stoves.get(&key).copied().unwrap_or_else(|| Stove::new(microwave));
        Some(
            nec_proto::map_object::StoveSave {
                activated: state.activated,
                seconds_timer: state.timer,
                max_temperature: state.max,
                first_turn_on: state.first_turn_on,
                broken: false,
            }
            .body(),
        )
    }

    fn stove_sync_payload(key: Key, stove: &Stove) -> Vec<u8> {
        let mut body = stove.timer.to_be_bytes().to_vec();
        body.extend(stove.max.to_be_bytes());
        SyncIsoObject { class_id: nec_proto::map_object::CLASS_STOVE, x: key.0, y: key.1, z: key.2, index: key.3 as i8, exist: 1, state: u8::from(stove.activated), body }
            .encode()
    }

    /// Access and power rules shared by the request and its completion: the actor is alive, within
    /// reach of a real stove, and a stove that is off needs power to be switched on.
    fn stove_toggle_target(&mut self, actor: i16, key: Key) -> Result<bool, &'static str> {
        let Some(microwave) = self.stove_kind(key) else {
            return Err("object is not a stove");
        };
        if self.dead.contains(&actor) || !self.near_site(actor, (key.0, key.1, key.2), 3.0) {
            return Err("stove is out of reach");
        }
        let on = self.stoves.stoves.get(&key).is_some_and(|stove| stove.activated);
        if !on && !self.stove_powered(key) {
            return Err("stove has no power");
        }
        Ok(microwave)
    }

    /// `ISToggleStoveAction:isValid`/`getDuration` (1 unit).
    pub(super) fn prepare_stove_toggle(
        &mut self,
        actor: i16,
        request: &nec_proto::timed_action::TimedRequest,
    ) -> Result<Key, &'static str> {
        let object = request.object.ok_or("stove is missing")?;
        let key = (object.x, object.y, i32::from(object.z), object.index);
        self.stove_toggle_target(actor, key)?;
        Ok(key)
    }

    /// `ISToggleStoveAction:complete` -> `IsoStove.Toggle()`, then the state broadcast.
    pub(super) fn finish_stove_toggle(&mut self, actor: i16, key: Key) -> Result<(), &'static str> {
        let microwave = self.stove_toggle_target(actor, key)?;
        self.toggle_stove(key, microwave, None);
        Ok(())
    }

    /// ClientCommands.lua addresses the square, with no object index.
    pub(super) fn on_stove_panel(&mut self, actor: i16, command: &nec_proto::table::Command) {
        let [Some(x), Some(y), Some(z), Some(timer), Some(max)] =
            ["x", "y", "z", "timer", "maxTemperature"].map(|field| command.integer(field))
        else { return };
        let at = (x, y, z);
        if !self.near_site(actor, at, 3.0) || !(0..=7200).contains(&timer) || max < 0 {
            return;
        }
        let Some(site) = self.site(at) else { return };
        let placed = self.object_rows(at).iter().map(|row| row.sprite).collect::<Vec<_>>();
        for (index, sprite) in site.sprites.into_iter().chain(placed).enumerate() {
            let Ok(index) = i16::try_from(index) else { break };
            // Avoid loading the inventory of every unrelated container on the square.
            if self.map.as_ref().and_then(|map| map.tiles().containers_of(sprite))
                .and_then(|types| types.primary.as_deref()).and_then(kind_of).is_none()
            {
                continue;
            }
            let key = (x, y, z, index);
            let Ok(microwave) = self.stove_toggle_target(actor, key) else { continue };
            if microwave && timer > 3600 {
                continue;
            }
            let limit = if microwave { MAX_MICROWAVE } else { MAX_STOVE };
            self.toggle_stove(key, microwave, Some((timer, (max as f32).min(limit))));
        }
    }

    fn toggle_stove(&mut self, key: Key, microwave: bool, settings: Option<(i32, f32)>) {
        let world_age = self.world_age;
        let stove = self.stoves.stoves.entry(key).or_insert_with(|| Stove::new(microwave));
        if let Some((timer, max)) = settings {
            stove.timer = timer;
            stove.max = max;
        }
        let on = !stove.activated;
        stove.set_activated(on, world_age);
        let payload = Self::stove_sync_payload(key, stove);
        self.generator_load_changes.insert((key.0, key.1, key.2));
        self.push(Target::Near, PacketType::SyncIsoObject, payload);
    }

    /// `IsoStove.syncIsoObject` on the server. Only activation, timer and requested maximum come
    /// from the client; power, current temperature and heat stay server state. Returns whether the
    /// object was a stove (and so fully handled).
    pub(super) fn on_stove_sync(&mut self, peer: std::net::SocketAddr, actor: Option<i16>, sync: &SyncIsoObject) -> bool {
        let key = (sync.x, sync.y, sync.z, i16::from(sync.index));
        let Some(microwave) = self.stove_kind(key) else {
            return false;
        };
        if sync.exist != 1 || sync.body.len() < 8 {
            return true;
        }
        let near = actor.is_some_and(|actor| self.near_site(actor, (sync.x, sync.y, sync.z), 3.0));
        let world_age = self.world_age;
        let powered = self.stove_powered(key);
        let stove = self.stoves.stoves.entry(key).or_insert_with(|| Stove::new(microwave));
        let was_active = stove.activated;
        if near {
            let timer = i32::from_be_bytes(sync.body[0..4].try_into().unwrap());
            let max = f32::from_be_bytes(sync.body[4..8].try_into().unwrap());
            let limit = if microwave { MAX_MICROWAVE } else { MAX_STOVE };
            stove.timer = timer;
            stove.max = if max.is_finite() { max.clamp(0.0, limit) } else { 0.0 };
            stove.set_activated(sync.state == 1, world_age);
            if !powered {
                stove.update(0.0, false, world_age);
            }
        }
        let payload = Self::stove_sync_payload(key, stove);
        if was_active != stove.activated {
            self.generator_load_changes.insert((key.0, key.1, key.2));
        }
        // Stock relays its own state; a refused request is also corrected on the sender.
        let target = if near && sync.state == u8::from(self.stoves.stoves[&key].activated) {
            Target::Others(peer)
        } else {
            Target::Near
        };
        self.push(target, PacketType::SyncIsoObject, payload);
        true
    }

    /// The periodic stove and vessel update, driven by wall time like stock item updates.
    pub(super) fn tick_stoves(&mut self, now: u64) {
        let last = self.stoves.last_ms.replace(now);
        let Some(last) = last else { return };
        if now < last + 100 {
            self.stoves.last_ms = Some(last);
            return;
        }
        self.advance_stoves(((now - last) as f32 / 1000.0).min(MAX_STEP));
    }

    /// Advances cooking sources and tracked vessels by `seconds` (at most [`MAX_STEP`]).
    pub(super) fn advance_stoves(&mut self, seconds: f32) {
        let mut remaining = seconds.clamp(0.0, MAX_STEP);
        let lit_fires: Vec<_> = self.combustion_heaters().collect();
        while remaining > 0.0 {
            let step = remaining.min(SUBSTEP);
            remaining -= step;
            self.stove_substep(step, remaining <= 0.0, &lit_fires);
        }
    }

    fn combustion_heaters(&self) -> impl Iterator<Item = (Key, f32, bool)> + '_ {
        self.lit_authored_fire_containers()
            .map(|(key, can_ignite)| (key, FIRE_CONTAINER_TEMPERATURE, can_ignite))
            .chain(self.lit_campfire_containers().map(|(key, heat)| (key, heat, false)))
    }

    fn stove_substep(&mut self, seconds: f32, last: bool, lit_fires: &[(Key, f32, bool)]) {
        let multiplier = seconds * UNITS_PER_SECOND;
        let keys: Vec<Key> = self.stoves.stoves.keys().copied().collect();
        let mut heaters = Vec::with_capacity(keys.len() + lit_fires.len());
        for key in keys {
            let powered = self.stove_powered(key);
            let world_age = self.world_age;
            let Some(stove) = self.stoves.stoves.get_mut(&key) else { continue };
            let was_active = stove.activated;
            stove.update(multiplier, powered, world_age);
            let temperature = if powered { stove.container_temperature() } else { 1.0 };
            let changed = was_active != stove.activated;
            let snapshot = *stove;
            if changed {
                self.generator_load_changes.insert((key.0, key.1, key.2));
                self.push(Target::Near, PacketType::SyncIsoObject, Self::stove_sync_payload(key, &snapshot));
            }
            heaters.push((
                key,
                temperature,
                VesselHeater::Electric { microwave: snapshot.microwave },
                true,
            ));
        }
        heaters.extend(lit_fires.iter().map(|&(key, temperature, can_ignite)| {
            (key, temperature, VesselHeater::Combustion, can_ignite)
        }));

        let mut visited = HashSet::new();
        let mut publish = Vec::new();
        for (key, temperature, heater, can_ignite) in heaters {
            let Ok(containers) = self.inventory.object_containers(key.0, key.1, key.2, key.3) else { continue };
            for (slot, container) in containers.iter().enumerate() {
                let cooks_here = match heater {
                    VesselHeater::Electric { .. } => kind_of(&container.kind).is_some(),
                    VesselHeater::Combustion => slot == 0,
                };
                if !cooks_here {
                    continue;
                }
                let slot = slot as i16;
                let microwave = heater == (VesselHeater::Electric { microwave: true });
                for item in &container.items {
                    if !self.is_cookable_vessel(item, microwave) {
                        continue;
                    }
                    visited.insert(item.id());
                    let tracked = self.stoves.items.entry(item.id()).or_insert(Tracked {
                        heat: 1.0,
                        since_stats: 0.0,
                        heater,
                        grounded: false,
                    });
                    tracked.heater = heater;
                    tracked.grounded = false;
                    tracked.heat = step_item_heat(tracked.heat, temperature, true, multiplier);
                    tracked.since_stats += seconds;
                    if tracked.heat <= 1.6 {
                        continue;
                    }
                    let heat = tracked.heat;
                    let periodic = last && tracked.since_stats >= STATS_PERIOD;
                    if periodic {
                        tracked.since_stats = 0.0;
                    }
                    let mut petrol = false;
                    let updated = self.inventory_fluid(item).and_then(|mut fluid| {
                        petrol = fluid.ingredients().any(|(name, _)| name == Some("Petrol"));
                        if petrol {
                            fluid.adjust_amount(0.0)?;
                        } else {
                            self.purify_tainted_water(&mut fluid, 0.6 * multiplier)?;
                        }
                        fluid.write_item(item)
                    });
                    if let Some(updated) = updated {
                        let edit = ItemEdit {
                            container: ContainerId::ObjectContainer {
                                x: key.0, y: key.1, z: key.2 as i8, index: key.3, container_index: slot,
                            },
                            remove: Some(item.id()),
                            insert: Some(updated.clone()),
                        };
                        let ignition = if petrol && can_ignite {
                            self.ignite_heated_petrol((key.0, key.1, key.2), &edit)
                        } else {
                            Ok(false)
                        };
                        if ignition.is_ok_and(|committed| {
                            committed || self.inventory.apply_item_edits(&[edit], Vec::new()).is_ok()
                        }) {
                            publish.push((key, slot, updated, heat, heater, petrol));
                        }
                    } else if periodic {
                        publish.push((key, slot, item.clone(), heat, heater, false));
                    }
                }
            }
        }
        // Tracked vessels outside operating cooking containers cool by item ID.
        for (id, tracked) in &mut self.stoves.items {
            if !visited.contains(id) {
                tracked.heat = if tracked.grounded {
                    // InventoryItem.update cools a bare world item at the
                    // smaller rate even on a dedicated server.
                    (tracked.heat - 0.001 * multiplier).max(1.0)
                } else {
                    step_item_heat(tracked.heat, 1.0, false, multiplier)
                };
            }
        }
        self.stoves.items.retain(|id, tracked| visited.contains(id) || tracked.heat != 1.0);
        for (key, slot, item, heat, heater, fluid_changed) in publish {
            // Stock sends generic fluid heat only while there is something in
            // the vessel. Electric stove updates keep their existing behavior.
            if !fluid_changed && heater == VesselHeater::Combustion
                && !self.inventory_fluid(&item).is_some_and(|fluid| fluid.amount() > 0.0)
            {
                continue;
            }
            let container = ContainerId::ObjectContainer { x: key.0, y: key.1, z: key.2 as i8, index: key.3, container_index: slot };
            let Some(info) = self.inventory.catalog().info(item.registry_id()) else { continue };
            let payload = super::medical::consumption::item_stats_with_heat(
                &container, &item, &info.script, heat,
            );
            self.announce_m8_square((key.0, key.1, key.2), PacketType::ItemStats, payload);
        }
    }

    fn is_cookable_vessel(&self, item: &ItemRecord, microwave: bool) -> bool {
        let Some(info) = self.inventory.catalog().info(item.registry_id()) else { return false };
        let has_tag = |wanted: &str| info.script.tags.iter().any(|tag| tag.eq_ignore_ascii_case(wanted));
        info.script.fluid.is_some() && (has_tag("base:cookable") || (microwave && has_tag("base:cookablemicrowave")))
    }

    pub(super) fn set_combustion_vessel_grounded(&mut self, id: i32, grounded: bool) {
        if let Some(tracked) = self.stoves.items.get_mut(&id) {
            if tracked.heater == VesselHeater::Combustion {
                tracked.grounded = grounded;
            }
        }
    }

    pub(super) fn raw_food_heaters(&self) -> HashMap<Key, CookingHeat> {
        let electric = self.stoves.stoves.iter().map(|(&key, stove)| {
            let temperature = if self.stove_powered(key) { stove.container_temperature() } else { 1.0 };
            (key, CookingHeat { temperature, microwave: stove.microwave })
        });
        let combustion = self.combustion_heaters().map(|(key, temperature, _)| {
            (key, CookingHeat { temperature, microwave: false })
        });
        electric.chain(combustion).collect()
    }

    pub(super) fn process_cooking_pass(
        &mut self,
        now: u64,
        chunks: HashSet<(i32, i32)>,
        minute: i32,
        heaters: &HashMap<Key, CookingHeat>,
    ) -> Result<Vec<Notice>, Reject> {
        let Some(pass) = self.inventory.prepare_appliance_food_with_cooking(now, chunks, minute, heaters)? else {
            return Ok(Vec::new());
        };
        use nec_game::inventory::ApplianceSave;
        let mut pass = match self.inventory.begin_appliance_refresh(pass)? {
            ApplianceSave::Queued(refresh) => {
                self.pending_appliances = Some((now, refresh));
                return Ok(Vec::new());
            }
            ApplianceSave::Inline(pass) => pass,
        };
        let mut fires = self.stage_cooking_fires(&mut pass)?;
        let mut earned = BTreeMap::new();
        for chef in pass.cooking_chefs() {
            let chef = chef.to_lowercase();
            let Some(actor) = self.names.iter().filter_map(|(&actor, name)| {
                (name.to_lowercase() == chef
                    && self.positions.contains_key(&actor)
                    && !self.dead.contains(&actor)
                    && !self.pending_player_deaths.contains_key(&actor))
                    .then_some(actor)
            }).min() else {
                continue;
            };
            if let Some(body) = self.bodies.get(&actor) {
                let updated = earned.entry(actor).or_insert_with(|| body.clone());
                self.award_xp(actor, &mut updated.condition, "Cooking", 10.0);
            }
        }

        let mut writes = Vec::new();
        let mut profiles = Vec::new();
        for (actor, body) in earned {
            let mut hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
            for notice in pass.notices() {
                if let Change::Remove { container: ContainerId::PlayerInventory { player }, ids } = &notice.change {
                    if *player == actor {
                        let keep = |id| if ids.contains(&id) { -1 } else { id };
                        hands = (keep(hands.0), keep(hands.1));
                    }
                }
            }
            if let Some(write) = self.profile_write_with_hands(actor, &body, hands) {
                writes.push(write);
                profiles.push((actor, body));
            }
        }
        let updates = fires.commit(self, pass, writes)?;
        for (actor, body) in profiles {
            let payload = body.condition.player_xp(actor);
            self.bodies.insert(actor, body);
            self.push(Target::Player(actor), PacketType::PlayerXp, payload);
        }
        for (container, item) in updates.cooking_stats {
            self.publish_cooking_stats(container, item);
        }
        fires.publish(self);
        Ok(updates.notices)
    }

    pub(super) fn publish_cooking_stats(&mut self, container: ContainerId, item: ItemRecord) {
        let Some(food) = item.food() else { return };
        let Some(payload) = super::item_stats::food_item_stats(
            &container, &item, &food, self.inventory.catalog(), None,
        ) else { return };
        match container {
            ContainerId::PlayerInventory { player } | ContainerId::InventoryContainer { player, .. } => {
                self.push(Target::Player(player), PacketType::ItemStats, payload);
            }
            ContainerId::ObjectContainer { x, y, z, .. } | ContainerId::Floor { x, y, z, .. } => {
                self.announce_m8_square((x, y, i32::from(z)), PacketType::ItemStats, payload);
            }
            _ => {}
        }
    }

    /// Item heat as `RecipeCodeOnTest.hotFluidContainer` reads it.
    pub(super) fn item_heat(&self, id: i32) -> f32 {
        self.stoves.item_heat(id)
    }
}

#[cfg(test)]
mod chunk_wire_tests {
    use super::*;
    use nec_game::GameData;
    use nec_proto::map_object::{ObjectBody, CLASS_STOVE};
    use std::path::Path;

    #[test]
    fn hot_oven_empties_petrol_and_starts_fire_in_one_commit() {
        use nec_proto::fluid::FluidContainer;

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 105));
        game.set_world(data.world.clone());
        let key = (10_639, 10_266, 0, 1);
        game.positions.insert(1, (10_639.5, 10_266.5, 0.0));
        let oven = ContainerId::ObjectContainer {
            x: key.0, y: key.1, z: 0, index: key.3, container_index: 0,
        };
        let id = game.inventory.allocate_container_id();
        let registry = game.inventory.catalog().lookup("Base.Pot").unwrap();
        let pot = game.inventory.build_item(registry, id).unwrap();
        let petrol = FluidContainer::filled(1.5, "Pot", "Petrol", 0.5).unwrap();
        game.inventory.insert_item(&oven, petrol.write_item(&pot).unwrap()).unwrap();
        let volume = |game: &mut Game| {
            let vessel = game.inventory.items_in(&oven).unwrap().into_iter()
                .find(|item| item.id() == id).unwrap();
            FluidContainer::from_item(&vessel).unwrap().amount()
        };
        game.advance_stoves(0.1);
        assert_eq!(volume(&mut game), 0.5);
        game.finish_stove_toggle(1, key).unwrap();
        game.stoves.stoves.get_mut(&key).unwrap().current = 200.0;
        game.stoves.items.insert(id, Tracked {
            heat: 1.59,
            since_stats: 0.0,
            heater: VesselHeater::Electric { microwave: false },
            grounded: false,
        });
        game.outbox.clear();
        fail();
        game.stove_substep(0.1, true, &[]);
        assert_eq!(volume(&mut game), 0.5);
        assert!(!game.outbox.iter().any(|out| out.kind == PacketType::StartFire));

        game.stove_substep(0.1, true, &[]);
        assert_eq!(volume(&mut game), 0.0);
        assert!(game.outbox.iter().any(|out| out.kind == PacketType::StartFire));
        assert!(game.outbox.iter().any(|out| out.kind == PacketType::ItemStats));
    }

    #[test]
    fn hot_oven_purifies_a_pot_and_preserves_water_volume() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 105));
        game.set_world(data.world.clone());
        let key = (10_639, 10_266, 0, 1);
        game.positions.insert(1, (10_639.5, 10_266.5, 0.0));
        let oven = ContainerId::ObjectContainer {
            x: key.0,
            y: key.1,
            z: 0,
            index: key.3,
            container_index: 0,
        };
        let id = game.inventory.allocate_container_id();
        let registry = game.inventory.catalog().lookup("Base.Pot").unwrap();
        let pot = game.inventory.build_item(registry, id).unwrap();
        let water = nec_proto::fluid::FluidContainer::filled(1.5, "Pot", "TaintedWater", 1.5).unwrap();
        game.inventory.insert_item(&oven, water.write_item(&pot).unwrap()).unwrap();

        let read = |game: &mut Game| {
            let pot = game.inventory.items_in(&oven).unwrap().into_iter()
                .find(|item| item.id() == id).unwrap();
            nec_proto::fluid::FluidContainer::from_item(&pot).unwrap()
        };
        game.advance_stoves(0.1);
        assert_eq!(read(&mut game).ingredients().collect::<Vec<_>>(), [(Some("TaintedWater"), 1.5)]);
        game.finish_stove_toggle(1, key).unwrap();
        game.stoves.stoves.get_mut(&key).unwrap().current = 200.0;
        game.advance_stoves(0.5);
        assert!(game.item_heat(id) > 1.6);
        assert_eq!(read(&mut game).ingredients().collect::<Vec<_>>(), [(Some("Water"), 1.5)]);
    }

    #[test]
    fn smoking_stove_accepts_the_kitchen_side_and_blocks_the_wall_side() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 105));
        game.set_world(data.world.clone());
        let key = (10746, 9410, 0, 2);
        assert_eq!(game.stove_kind(key), Some(false));
        let mut stove = Stove::new(false);
        stove.set_activated(true, 0.0);
        game.stoves.stoves.insert(key, stove);
        game.positions.insert(1, (10746.5, 9409.5, 0.0));
        assert!(!game.smoking_stove_available(1));
        game.positions.insert(1, (10746.5, 9411.5, 0.0));
        assert!(game.smoking_stove_available(1));
        game.stoves.stoves.get_mut(&key).unwrap().set_activated(false, 0.0);
        assert!(!game.smoking_stove_available(1));
    }

    #[test]
    fn live_stove_tile_is_sent_as_an_iso_stove_with_stock_state_bytes() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 105));
        game.set_world(data.world.clone());
        let sprite = data.world.tiles().sprite_id("appliances_cooking_01_14").unwrap();
        let (x, y) = (10_639, 10_266);
        let nec_world::ChunkLookup::Chunk(chunk) = data.world.lookup_chunk(x / 8, y / 8) else {
            panic!("missing installed stove chunk")
        };
        let find = |game: &mut Game| {
            let objects = game.dynamic_chunk_objects(x / 8, y / 8, &chunk);
            objects
                .into_iter()
                .find(|(pos, s, _)| {
                    i32::from(pos.x) == x % 8 && i32::from(pos.y) == y % 8 && pos.z == 0 && pos.index == 1 && *s == sprite
                })
                .expect("stove kept at its authored object index")
                .2
        };
        let ObjectBody::Custom { class, special, header, body } = find(&mut game) else {
            panic!("expected IsoStove")
        };
        assert_eq!((class, special, header), (CLASS_STOVE, false, 0));
        assert_eq!(body, [0, 255, 255, 255, 255, 0, 0, 0, 0, 1, 0]);

        game.stoves.stoves.insert((x, y, 0, 1), {
            let mut stove = Stove::new(false);
            stove.set_activated(true, 0.0);
            stove.max = 200.0;
            stove
        });
        let ObjectBody::Custom { body, .. } = find(&mut game) else { panic!("expected IsoStove") };
        let mut expected = vec![1, 255, 255, 255, 255];
        expected.extend(200.0f32.to_be_bytes());
        expected.extend([0, 0]);
        assert_eq!(body, expected);
    }

    #[test]
    fn authored_oven_reads_keep_hot_food_aging_between_cooking_passes() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 105));
        game.set_world(data.world.clone());
        game.set_sandbox(
            game.sandbox
                .clone()
                .overridden_by("DayLength = 2,\nFoodRotSpeed = 3,\nElecShutModifier = 14,"),
        );
        game.world_age = 24.0;
        game.sample_carried_food_clock();
        let key @ (x, y, z, index) = (10_639_i32, 10_266_i32, 0, 1);
        game.positions.insert(1, (x as f32 + 0.5, y as f32 + 0.5, 0.0));
        game.finish_stove_toggle(1, key).unwrap();
        game.stoves.stoves.get_mut(&key).unwrap().current = 200.0;
        let oven = ContainerId::ObjectContainer {
            x,
            y,
            z: z as i8,
            index,
            container_index: 0,
        };
        let id = game.inventory.allocate_container_id();
        let registry = game.inventory.catalog().lookup("Base.CannedCarrots").unwrap();
        let jar = game.inventory.build_item(registry, id).unwrap();
        let mut raw = jar.food().unwrap();
        raw.age = 12.0;
        raw.last_aged = 17.0; // A saved timestamp without a proven storage interval.
        raw.heat = Some(3.0);
        raw.cooking_time = Some(57.0);
        game.inventory.insert_item(&oven, jar.with_food(&raw).unwrap()).unwrap();

        let marker = nec_persist::Key::Meta(format!("m6:carried_food:{id}"));
        let read_between_passes = |game: &mut Game| {
            game.advance_stoves(0.25); // The fluid-vessel substeps read the live container.
            game.inventory.open_container(&oven).unwrap();
        };
        let sample = |game: &mut Game, hour, minute| {
            game.world_age = hour;
            game.sample_carried_food_clock();
            let heaters = game.raw_food_heaters();
            assert_eq!(heaters[&key].temperature, 3.0);
            game.inventory
                .process_appliance_food_with_cooking(
                    6_000 + minute as u64 * 6_000,
                    [(x.div_euclid(8), y.div_euclid(8))].into(),
                    minute,
                    &heaters,
                )
                .unwrap();
            game.inventory
                .items_in(&oven)
                .unwrap()
                .into_iter()
                .find(|jar| jar.id() == id)
                .unwrap()
                .food()
                .unwrap()
        };
        read_between_passes(&mut game);
        assert!(game.inventory.store().get(&marker).is_none());
        let first = sample(&mut game, 24.0, 0);
        assert_eq!((first.age, first.last_aged), (12.0, 24.0));
        let proof = game.inventory.store().get(&marker).unwrap();
        let assert_read_at = |game: &mut Game, hour| {
            game.world_age = hour;
            game.sample_carried_food_clock();
            read_between_passes(game);
            assert_eq!(game.inventory.store().get(&marker), Some(proof.clone()));
        };
        assert_read_at(&mut game, 24.25);
        let warming = sample(&mut game, 24.5, 1);
        assert_eq!(warming.age, (12.0_f64 + 0.5 / 24.0) as f32);
        assert_eq!(warming.cooking_time, Some(59.0));
        assert!(!warming.cooked);
        assert_read_at(&mut game, 24.75);
        let cooked = sample(&mut game, 25.0, 2);
        let raw_age = (f64::from((12.0_f64 + 0.5 / 24.0) as f32) + 0.5 / 24.0) as f32;
        assert_eq!(cooked.age, 1560.0 * (raw_age / 60.0));
        assert_eq!((cooked.off_age, cooked.off_age_max), (Some(730), Some(1560)));
        assert!(cooked.cooked);
    }

    #[test]
    fn authored_food_cooking_applies_effects_and_publishes_stock_fields() {
        use nec_proto::{classes::FoodTail, Reader};

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 105));
        game.set_world(data.world.clone());
        game.world_age = 24.0;
        game.sample_carried_food_clock();
        let key @ (x, y, z, index) = (10_639_i32, 10_266_i32, 0, 1);
        game.positions
            .insert(1, (x as f32 + 0.5, y as f32 + 0.5, 0.0));
        let oven = ContainerId::ObjectContainer {
            x,
            y,
            z: z as i8,
            index,
            container_index: 0,
        };
        let mut minute = 0;
        let mut cook = |game: &mut Game, name: &str, microwave, edit: fn(&mut FoodTail)| {
            minute += 1;
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let cook = game
                .inventory
                .catalog()
                .info(registry)
                .unwrap()
                .script
                .food
                .minutes_to_cook
                .unwrap();
            let id = game.inventory.allocate_container_id();
            let mut item = game.inventory.build_item(registry, id).unwrap();
            if name == "Base.CakePrep" {
                item = item.with_custom_name(Some("Birthday mix")).unwrap();
            }
            let mut raw = item.food().unwrap();
            assert!(raw.is_cookable && !raw.cooked, "{name}");
            raw.heat = Some(1.9);
            raw.age = 0.5;
            raw.cooking_time = Some(cook);
            edit(&mut raw);
            game.inventory
                .insert_item(&oven, item.with_food(&raw).unwrap())
                .unwrap();

            let heaters = HashMap::from([(
                key,
                CookingHeat {
                    temperature: 1.9,
                    microwave,
                },
            )]);
            let mut updates = game
                .inventory
                .process_appliance_food_with_cooking(
                    minute as u64 * 6_000,
                    [(x.div_euclid(8), y.div_euclid(8))].into(),
                    minute,
                    &heaters,
                )
                .unwrap();
            assert!(updates.notices.is_empty());
            let (container, published) = updates.cooking_stats.pop().unwrap();
            assert!(updates.cooking_stats.is_empty());
            assert_eq!(container, oven);
            assert_eq!(published.id(), id);
            game.outbox.clear();
            game.publish_cooking_stats(container, published.clone());
            let message = game
                .outbox
                .iter()
                .find(|msg| msg.kind == PacketType::ItemStats)
                .unwrap();
            let mut read = Reader::new(&message.payload);
            let address = oven.encode();
            assert_eq!(read.take(address.len()).unwrap(), address);
            assert_eq!(read.i32().unwrap(), id);
            read.take(12).unwrap(); // condition, uses and usedDelta
            assert!(!read.bool().unwrap(), "{name} unexpectedly carries fluid");
            assert_eq!(read.f32().unwrap(), 1.9);
            assert!(read.bool().unwrap());
            let flags = read.i32().unwrap();
            assert_ne!(flags & (1 << 2), 0);
            let mut effects = [0.0; 3]; // thirst, unhappiness and boredom
            for bit in 4..=21 {
                if flags & (1 << bit) == 0 {
                    continue;
                }
                match bit {
                    8 => {
                        read.take(16).unwrap();
                    } // nutrition
                    9 => effects[0] = read.f32().unwrap(),
                    16 => effects[1] = read.f32().unwrap(),
                    17 => effects[2] = read.f32().unwrap(),
                    18 | 19 => {
                        read.u8().unwrap();
                    }
                    20 => {} // alcoholic flag has no payload
                    _ => {
                        read.take(4).unwrap();
                    }
                }
            }
            for (bit, value) in [9, 16, 17].into_iter().zip(effects) {
                assert_eq!(flags & (1 << bit) != 0, value != 0.0, "{name} bit {bit}");
            }
            assert_eq!(flags & ((1 << 22) | (1 << 23) | (1 << 25)), 0);
            let wire_name = read.utf().unwrap().to_owned();
            let key = nec_persist::Key::ObjectContainer {
                x,
                y,
                z,
                object: index,
                container: 0,
            };
            let bytes = game.inventory.store().get(&key).unwrap();
            let saved = nec_proto::item::ItemContainerData::decode(&bytes).unwrap();
            assert_eq!(saved.items.as_slice(), std::slice::from_ref(&published));
            let stored = game.inventory.remove_item(&oven, id).unwrap();
            assert_eq!(stored, published);
            (stored, raw, effects, wire_name, flags & (1 << 24) != 0)
        };

        let (potato, raw, effects, _, _) = cook(&mut game, "Base.Potato", false, |food| {
            food.unhappy_change = Some(-6.0);
            food.boredom_change = Some(9.0);
        });
        assert_eq!(potato.food().unwrap().unhappy_change, None);
        assert_eq!(effects, [raw.thirst_change.unwrap() / 2.0, -2.0, 9.0]);

        let (bread, _, effects, _, _) = cook(&mut game, "Base.BreadDough", false, |food| {
            food.boredom_change = Some(9.0);
        });
        let bread = bread.food().unwrap();
        assert_eq!(
            (
                bread.thirst_change,
                bread.unhappy_change,
                bread.boredom_change
            ),
            (None, None, None)
        );
        assert_eq!(effects, [0.0, 0.0, 0.0]);

        let (bread, _, effects, _, _) = cook(&mut game, "Base.BreadDough", false, |food| {
            food.age = 4.0;
            food.thirst_change = Some(-0.2);
            food.unhappy_change = Some(-4.0);
            food.boredom_change = Some(-3.0);
        });
        let bread = bread.food().unwrap();
        assert_eq!(
            (
                bread.thirst_change,
                bread.unhappy_change,
                bread.boredom_change
            ),
            (Some(-0.2), Some(-4.0), Some(-3.0))
        );
        assert_eq!(effects, [-0.1, 6.0, 7.0]); // The stale modifier remains in the stock getters.

        for name in [
            "Base.RicePot",
            "Base.PastaPot",
            "Base.RicePan",
            "Base.PastaPan",
            "Base.WaterPotRice",
            "Base.WaterPotPasta",
            "Base.WaterSaucepanRice",
            "Base.WaterSaucepanPasta",
            "Base.RiceBowl",
            "Base.PastaBowl",
        ] {
            let (item, _, _, _, _) = cook(&mut game, name, false, |_| {});
            let food = item.food().unwrap();
            assert_eq!(
                (food.age, food.off_age, food.off_age_max),
                (0.0, Some(1), Some(2)),
                "{name}"
            );
        }
        for name in [
            "Base.RiceBowlClay",
            "Base.PastaBowlClay",
            "Base.RicePotForged",
            "Base.PastaPotForged",
        ] {
            let (item, raw, _, _, _) = cook(&mut game, name, false, |_| {});
            let food = item.food().unwrap();
            assert_eq!(
                (food.age, food.off_age, food.off_age_max),
                (raw.age, raw.off_age, raw.off_age_max),
                "{name}"
            );
        }

        let (cake, raw, effects, name, custom) = cook(&mut game, "Base.CakePrep", true, |_| {});
        let translated = game
            .inventory
            .catalog()
            .display_name("Base.CakeRaw")
            .unwrap();
        let fields = cake.item_stats_fields().unwrap();
        assert_eq!(fields.name.as_deref(), Some(translated));
        assert!(fields.custom_name && custom);
        assert_eq!(name, translated);
        assert_eq!(
            cake.mod_data().unwrap().get_str("customName"),
            Some("Birthday mix")
        );
        let food = cake.food().unwrap();
        assert_eq!(
            (food.age, food.off_age, food.off_age_max),
            (raw.age, raw.off_age, raw.off_age_max)
        );
        assert_eq!(
            (food.unhappy_change, food.boredom_change),
            (Some(5.0), Some(5.0))
        );
        assert!(food.cooked_in_microwave);
        assert_eq!(&effects[1..], &[5.0, 5.0]);
    }
}
