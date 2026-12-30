use super::farming::{argument_square, field, global_row};
use super::topology::{position_square, At, Form, Object};
use super::{Game, Target};
use nec_game::inventory::ItemEdit;
use nec_persist::{Key, StoreWrite};
use nec_proto::fluid::FluidContainer;
use nec_proto::inventory::ContainerId;
use nec_proto::services::{put_f32, put_i16, put_i32, put_i64, put_utf};
use nec_proto::table::{self, Command, Table, Value};
use nec_proto::timed_action::{self, Argument, TimedRequest};
use nec_proto::{PacketType, Reader};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

mod burn;
mod blast;
mod character;
mod authored;
mod cooking;
mod corpse;
#[cfg(test)]
mod campfire_tests;

const FIRE: &str = "m8:flame:";
const CAMP: &str = "m8:campfire:";
pub(super) const CAMP_SYSTEM: &str = "campfire";
const CAMPFIRE_UNLIT_SPRITE: &str = "camping_01_6";
const MAX_FIRES: usize = 128;
const LEGACY_TICKS_PER_HOUR: f64 = 900.0;

fn legacy_spread_delay() -> i32 {
    90
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct FlameClock {
    age: f64,
    ticks: f64,
    rate: f64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Flame {
    id: i32,
    started: f64,
    last_update: f64,
    life: i32,
    energy: i32,
    smoke: bool,
    spread: bool,
    #[serde(default)]
    clock: Option<FlameClock>,
    #[serde(default = "legacy_spread_delay")]
    spread_delay: i32,
    #[serde(default)]
    spread_checked_through: i32,
    #[serde(default, alias = "food_ignition_energy", skip_serializing_if = "Option::is_none")]
    ignition_energy: Option<i32>,
}

impl Flame {
    fn new(id: i32, age: f64, rate: f64, energy: i32, smoke: bool) -> Self {
        let life = 500;
        let mut rng = nec_game::loot::Rng::new(age.to_bits() ^ id as u64);
        Self {
            id,
            started: age,
            last_update: age,
            life,
            energy,
            smoke,
            spread: false,
            clock: Some(FlameClock {
                age,
                ticks: 0.0,
                rate,
            }),
            spread_delay: if smoke {
                0
            } else {
                rng.below((life - life / 2) as u32) as i32
            },
            spread_checked_through: 0,
            ignition_energy: None,
        }
    }

    fn elapsed_ticks(&self, age: f64) -> f64 {
        self.clock.map_or_else(
            || (age.max(self.last_update) - self.started).max(0.0) * LEGACY_TICKS_PER_HOUR,
            |clock| clock.ticks + (age - clock.age).max(0.0) * clock.rate,
        )
    }

    fn running_ticks(&self, age: f64) -> i32 {
        // Keep exact integer boundaries stable through f64 world-age rebasings.
        (self.elapsed_ticks(age) + 1e-8).floor() as i32
    }

    fn checkpoint(&mut self, age: f64, rate: f64) {
        let ticks = self.elapsed_ticks(age);
        self.last_update = age;
        self.clock = Some(FlameClock { age, ticks, rate });
    }

    fn stage_duration(&self) -> i32 {
        (self.life / if self.smoke { 4 } else { 5 }).max(1)
    }

    fn spread_attempts(&self, running: i32) -> Option<(i32, i32)> {
        if self.smoke || self.spread || self.spread_delay <= 0 {
            return None;
        }
        let cutoff = running
            .min(self.life - 1)
            .min(self.stage_duration() * 4 - 1);
        let first = self.stage_duration() + self.spread_delay - 1;
        if cutoff < first {
            return None;
        }
        let last = first + (cutoff - first) / self.spread_delay * self.spread_delay;
        let next = first
            + ((self.spread_checked_through - first).div_euclid(self.spread_delay) + 1).max(0)
                * self.spread_delay;
        (next <= last).then_some((next, last))
    }

    fn write(&self, at: At) -> Result<StoreWrite, &'static str> {
        let bytes = serde_json::to_vec(self).map_err(|_| "invalid flame record")?;
        Ok(StoreWrite::put(storage(FIRE, at), bytes))
    }

    fn object(&self, age: f64, sprite: i32) -> Option<Object> {
        let running = self.running_ticks(age);
        let life = self.life.saturating_sub(running);
        if life <= 0 {
            return None;
        }
        let duration = self.stage_duration();
        let half_stage = (duration / 2).max(1);
        let (stage, timer) = if self.smoke {
            if running < duration {
                (4, duration - running)
            } else {
                (5, (duration + half_stage - running).max(0))
            }
        } else if running < duration * 4 {
            (running / duration, duration - running % duration)
        } else if running < duration * 4 + half_stage {
            (4, duration * 4 + half_stage - running)
        } else {
            (5, life)
        };
        let spread_delay = if self.smoke { 0 } else { self.spread_delay };
        let spread_timer = if self.smoke || self.spread || spread_delay <= 0 {
            0
        } else {
            spread_delay - (running - duration + 1).max(0) % spread_delay
        };
        let mut bytes = Vec::new();
        for value in [
            life,
            spread_delay,
            stage - 1,
            timer,
            duration,
            self.energy.max(0),
            self.particles(),
            spread_timer,
            running,
        ] {
            put_i32(&mut bytes, value);
        }
        bytes.extend_from_slice(&[0, 4, self.smoke.into()]);
        // This snapshot has already been advanced from the durable start age.
        put_i64(&mut bytes, -1);
        Some(Object {
            id: self.id,
            name: "Fire".to_owned(),
            sprite,
            health: 1,
            max_health: 1,
            form: Form::Fixture {
                class: 32,
                special: false,
                header: 0,
                body: bytes,
            },
        })
    }

    fn live_packet(&self, at: At, anywhere: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        square(&mut bytes, at);
        put_i32(&mut bytes, self.ignition_energy.unwrap_or(self.energy));
        bytes.push(anywhere.into());
        put_i32(&mut bytes, self.life);
        bytes.push(self.smoke.into());
        put_i32(&mut bytes, if self.smoke { 0 } else { self.spread_delay });
        put_i32(&mut bytes, self.particles());
        bytes
    }

    fn particles(&self) -> i32 {
        if self.smoke {
            0
        } else if self.ignition_energy.is_some() {
            1
        } else {
            2
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Campfire {
    id: i32,
    fuel: f64,
    lit: bool,
    update: f64,
    #[serde(default)]
    flame: Option<i32>,
    #[serde(default)]
    flame_started: Option<f64>,
}

impl Campfire {
    fn fields(&self) -> Table {
        campfire_fields(self.fuel, self.lit)
    }

    fn custom_temperature(&self) -> f32 {
        if !self.lit {
            0.0
        } else if self.fuel <= 180.0 {
            1.7
        } else {
            1.9
        }
    }

    fn light_radius(&self) -> u8 {
        (10.0 * self.fuel.min(360.0) / 360.0).max(2.0) as u8
    }

    fn flame_body(&self, id: i32, time: i64) -> Object {
        let mut body = Vec::new();
        for field in [0, 0, -1, 0, 0, 0, 0, 0, 0] {
            put_i32(&mut body, field);
        }
        body.extend([1, self.light_radius(), 0]); // permanent, light radius, not smoke
        put_i64(&mut body, time);
        Object {
            id,
            name: "Fire".to_owned(),
            sprite: -1, // the permanent IsoFire loader creates its attached animation
            health: 1,
            max_health: 1,
            form: Form::Fixture {
                class: 32,
                special: false,
                header: 0,
                body,
            },
        }
    }
}

pub(super) fn campfire_fields(fuel: f64, lit: bool) -> Table {
    vec![
        field("fuelAmt", Value::Number(fuel)),
        field("isLit", Value::Bool(lit)),
        field("exterior", Value::Bool(true)),
    ]
}

fn campfire_temperature_change(at: At, index: i16, temperature: f32) -> Vec<u8> {
    let mut body = vec![0]; // ObjectChange square object.
    square(&mut body, at);
    put_i32(&mut body, i32::from(index));
    body.push(4); // IsoObjectChange.CONTAINER_CUSTOM_TEMPERATURE.
    put_f32(&mut body, temperature);
    body
}

#[derive(Default)]
pub(super) struct Fires {
    flames: BTreeMap<At, Flame>,
    campfires: BTreeMap<At, Campfire>,
    authored: authored::AuthoredFires,
    placing: HashMap<(i16, u8), (At, u64)>,
    characters: HashMap<i16, character::Cursor>,
    corpse_burns: corpse::BurnTimers,
    burnt: BTreeMap<At, burn::BurntSquare>,
    spread: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct ItemRef(ContainerId, i32);

#[derive(Clone, Debug, PartialEq)]
enum Operation {
    BurnCorpse((i16, u8), ItemRef, ItemRef),
    Extinguish(Vec<At>, ItemRef),
    Fuel(At, ItemRef),
    LightLiterature(At, ItemRef, ItemRef),
    LightPetrol(At, ItemRef, ItemRef),
    Kindle(At, Kindling),
    Stop(At),
    Remove(At),
    Authored(authored::Job),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job {
    operation: Operation,
    pub duration: i64,
}

const KINDLING_DURATION: i64 = 1500;
const KINDLING_INTERVAL_MS: u64 = 100;

#[derive(Clone, Debug, PartialEq)]
struct Kindling {
    plank: ItemRef,
    stick: ItemRef,
    checks: u16,
}

impl Kindling {
    fn new(plank: ItemRef, stick: ItemRef) -> Self {
        Self { plank, stick, checks: 0 }
    }
}

impl Job {
    pub(super) fn interval(&self) -> Option<u64> {
        (matches!(self.operation, Operation::Kindle(..))
            || matches!(&self.operation, Operation::Authored(job) if job.kindling().is_some()))
        .then_some(KINDLING_INTERVAL_MS)
    }

    pub fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISPutOutFire"
                | "ISBurnCorpseAction"
                | "ISAddFuelAction"
                | "ISLightFromLiterature"
                | "ISLightFromKindle"
                | "ISLightFromPetrol"
                | "ISPutOutCampfireAction"
                | "ISRemoveCampfireAction"
                | "ISBBQAddFuel"
                | "ISBBQLightFromLiterature"
                | "ISBBQLightFromPetrol"
                | "ISBBQLightFromKindle"
                | "ISBBQExtinguish"
                | "ISBBQToggle"
                | "ISBBQInsertPropaneTank"
                | "ISBBQRemovePropaneTank"
        )
    }
}

fn square(out: &mut Vec<u8>, at: At) {
    for value in [at.0, at.1, at.2] {
        put_f32(out, value as f32);
    }
}

fn storage(prefix: &str, at: At) -> Key {
    Key::Meta(format!("{prefix}{}:{}:{}", at.0, at.1, at.2))
}

fn stored_coords(prefix: &str, name: &str) -> Option<At> {
    let mut list = name.strip_prefix(prefix)?.split(':');
    Some((
        list.next()?.parse().ok()?,
        list.next()?.parse().ok()?,
        list.next()?.parse().ok()?,
    ))
}

fn action_packet(actor: i16, id: u8, state: u8, time: Option<i64>) -> Vec<u8> {
    let mut bytes = vec![id, state];
    put_i16(&mut bytes, actor);
    if let Some(time) = time {
        put_i64(&mut bytes, time);
    }
    bytes
}

impl Game {
    pub(super) fn animal_in_smoke(&self, at: At) -> bool {
        self.fires.flames.get(&at).is_some_and(|flame| flame.smoke)
    }

    pub(super) fn nearby_fire_heat(&self, at: At) -> impl Iterator<Item = (At, u8)> + '_ {
        let range = (
            (at.0.saturating_sub(10), i32::MIN, i32::MIN),
            (at.0.saturating_add(10), i32::MAX, i32::MAX),
        );
        self.fires
            .campfires
            .range(range.0..=range.1)
            .filter_map(move |(&source, camp)| {
                (source.2 == at.2
                    && source.1.abs_diff(at.1) < 10
                    && camp.lit
                    && camp.fuel > 0.0
                    && camp.flame.is_some())
                .then(|| (source, camp.light_radius()))
            })
            .chain(self.nearby_fireplace_heat(at))
    }

    pub fn load_fires(&mut self, sandbox: &str) -> io::Result<()> {
        let bool_setting = |key: &str, options: &str, default| {
            options
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once('=')?;
                    (name.trim() == key).then(|| value.trim().trim_end_matches(',') == "true")
                })
                .unwrap_or(default)
        };
        self.fires.spread = bool_setting("FireSpread", sandbox, true);
        self.load_burnt_squares()?;
        let rate = self.brush_ticks_per_hour();
        for (key, bytes) in self.inventory.store().meta_entries(FIRE)? {
            if let Some(at) = stored_coords(FIRE, &key) {
                let mut flame: Flame = serde_json::from_slice(&bytes)?;
                flame.checkpoint(self.world_age, rate);
                self.fires.flames.insert(at, flame);
            }
        }
        let capacity = self.campfire_capacity();
        for (key, bytes) in self.inventory.store().meta_entries(CAMP)? {
            if let Some(at) = stored_coords(CAMP, &key) {
                let camp: Campfire = serde_json::from_slice(&bytes)?;
                let migrate_body = self.object_rows(at).iter().any(|row| {
                    if row.id != camp.id || row.name != "Campfire" {
                        return false;
                    }
                    match row.form {
                        Form::Fixture { class: 0, .. } => true,
                        Form::Campfire { capacity: saved, .. } => saved != capacity,
                        _ => false,
                    }
                });
                self.fires.campfires.insert(at, camp.clone());
                if migrate_body || (camp.lit && camp.flame.is_none()) {
                    self.commit_camp(at, Some(camp), &[])
                        .map_err(io::Error::other)?;
                }
            }
        }
        self.load_authored_fires()?;
        Ok(())
    }

    // ConnectionDetails predates terrain import. A loading session is not
    // eligible for broadcasts until PlayerConnect, so replay only additions
    // since its global-object baseline, using the same ID cursor as crops.
    pub(crate) fn send_new_campfires(&mut self, actor: i16, cursor: i32) {
        let pending: Vec<_> = self.fires.campfires.iter()
            .filter(|(_, camp)| camp.id >= cursor)
            .map(|(&at, camp)| table::object_message(3, CAMP_SYSTEM, at, &camp.fields()))
            .collect();
        for message in pending {
            self.push(Target::Player(actor), PacketType::GlobalObjects, message);
        }
    }

    pub(super) fn campfire_initial(&self) -> Table {
        let rows = self
            .fires
            .campfires
            .iter()
            .enumerate()
            .map(|(index, (&at, camp))| {
                (
                    Value::Number((index + 1) as f64),
                    global_row(&camp.fields(), at),
                )
            })
            .collect();
        vec![field("_objects", Value::Table(rows))]
    }

    pub(super) fn on_fire_command(&mut self, actor: i16, command: &Command) {
        if !self.has_capability(actor, "UseBrushToolManager") {
            return;
        }
        if !matches!(
            command.verb.as_str(),
            "addFireOnSquare" | "addSmokeOnSquare" | "addExplosionOnSquare"
        ) {
            return;
        }
        let (Some(x), Some(y), Some(z)) = (
            command.integer("x"),
            command.integer("y"),
            command.integer("z"),
        ) else {
            return;
        };
        let at = (x, y, z);
        if !self.near_site(actor, at, 8.0) || !self.house_interaction_allowed(actor, x, y) {
            return;
        }
        if command.verb == "addExplosionOnSquare" {
            if self.site(at).is_some() {
                if let Err(error) = self.brush_explosion(at) {
                    eprintln!("brush explosion at {at:?} failed: {error}");
                }
            }
        } else {
            self.ignite(at, command.verb == "addSmokeOnSquare", 100, true);
        }
    }

    fn fire_allowed(&self, at: At) -> bool {
        self.fire_policy_allows(at.0, at.1) && !self.water_tile(at) && self.site(at).is_some()
    }

    /// Refresh smoke already present in a sustained trap's visible circle.
    pub(super) fn refresh_trap_smoke_area(&mut self, center: At, radius: i32) -> Result<usize, &'static str> {
        if radius <= 0 { return Ok(0); }
        let squares: Vec<_> = self.fires.flames.iter().filter_map(|(&at, flame)| {
            let dx = f64::from(at.0) - f64::from(center.0);
            let dy = f64::from(at.1) - f64::from(center.1);
            (flame.smoke && at.2 == center.2 && dx * dx + dy * dy <= f64::from(radius).powi(2)
                && !self.non_pvp_zone_at(at.0, at.1) && self.heat_line_clear(center, at)).then_some(at)
        }).collect();
        let mut refreshed = 0;
        for at in squares {
            if self.refresh_trap_smoke(at)? {
                self.zombies.disorient_in_smoke(&[at]);
                refreshed += 1;
            }
        }
        Ok(refreshed)
    }

    /// Refresh an existing smoke cloud for a sustained stock smoke trap.
    /// Selection (range, LOS and non-PvP zone) belongs to the trap lifecycle.
    pub(super) fn refresh_trap_smoke(&mut self, at: At) -> Result<bool, &'static str> {
        let Some(old) = self.fires.flames.get(&at).filter(|flame| flame.smoke) else { return Ok(false); };
        let mut rng = self.bite_rng.clone();
        let mut next = Flame::new(old.id, self.world_age, self.brush_ticks_per_hour(), 40, true);
        next.life = (800 + rng.below(2200) as i32) / 5;
        let mut rows = self.objects_on_site(at);
        let row = rows.iter_mut().find(|row| row.id == old.id).ok_or("smoke object missing")?;
        *row = next.object(self.world_age, row.sprite).ok_or("invalid smoke object")?;
        let write = next.write(at)?;
        self.commit_topology(at, rows, &[], vec![write])?;
        self.fires.flames.insert(at, next);
        self.bite_rng = rng;
        Ok(true)
    }

    fn stock_ignition(
        &self,
        at: At,
        id: i32,
        initial: i32,
        started: f64,
        vegetation: bool,
        rng: &mut nec_game::loot::Rng,
    ) -> Flame {
        let floor = self.brush_floor_requirement(at);
        let starting_energy = (initial.saturating_sub(floor.unwrap_or(0))).max(5);
        let mut life = 800 + rng.below(2200) as i32;
        if let Some(requirement) = floor.filter(|_| !vegetation) {
            life -= requirement * 100;
            if life < 600 {
                life = 300 + rng.below(300) as i32;
            }
        }
        let energy = starting_energy + if vegetation { 50 } else { 0 };
        let mut flame = Flame::new(
            id,
            started,
            self.brush_ticks_per_hour(),
            energy,
            false,
        );
        flame.life = life;
        flame.spread_delay = rng.below((life - life / 2) as u32) as i32;
        flame.ignition_energy = Some(starting_energy);
        flame
    }

    fn ignite(&mut self, at: At, smoke: bool, energy: i32, anywhere: bool) -> bool {
        self.ignite_with_items(at, smoke, energy, anywhere, &[])
            .unwrap_or(false)
    }

    pub(super) fn ignite_heated_petrol(&mut self, at: At, edit: &ItemEdit) -> Result<bool, &'static str> {
        self.ignite_with_items(at, false, 500_000, true, std::slice::from_ref(edit))
    }

    fn ignite_with_items(
        &mut self, at: At, smoke: bool, energy: i32, anywhere: bool, edits: &[ItemEdit],
    ) -> Result<bool, &'static str> {
        if self.fires.flames.len() >= MAX_FIRES || !self.brush_fire_allowed(at, smoke, anywhere) {
            return Ok(false);
        }
        let Some(id) = self.next_object_id() else {
            return Ok(false);
        };
        let Some(sprite) = self.fire_sprite() else {
            return Ok(false);
        };
        let energy = if energy > 0 && !smoke {
            energy
                .saturating_sub(self.brush_floor_requirement(at).unwrap_or(0))
                .max(5)
        } else {
            energy
        };
        let flame = Flame::new(
            id,
            self.world_age,
            self.brush_ticks_per_hour(),
            energy,
            smoke,
        );
        self.commit_ignition(at, flame, sprite, edits, Vec::new())?;
        Ok(true)
    }

    fn commit_ignition(
        &mut self, at: At, flame: Flame, sprite: i32, edits: &[ItemEdit], mut writes: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let mut rows = self.objects_on_site(at);
        let row = flame.object(self.world_age, sprite).ok_or("invalid fire object")?;
        rows.push(row);
        writes.push(flame.write(at)?);
        self.settle_square_player_fire(at)?;
        self.commit_topology(at, rows, edits, writes)?;
        self.publish_flame(at, flame);
        Ok(())
    }

    fn publish_flame(&mut self, at: At, flame: Flame) {
        self.publish_flame_with_noise(at, flame, Some((22, 16)), true);
    }

    fn publish_flame_with_noise(&mut self, at: At, flame: Flame, noise: Option<(i32, i32)>, anywhere: bool) {
        self.announce_m8_square(at, PacketType::StartFire, flame.live_packet(at, anywhere));
        if !flame.smoke {
            if let Some((radius, volume)) = noise {
                self.inject_world_noise(at, radius, volume, -1, 0, false, false);
            }
            self.emit_world_audio(at, "FireLoop");
        }
        self.fires.flames.insert(at, flame);
    }

    fn brush_ticks_per_hour(&self) -> f64 {
        75.0 * self.sandbox.minutes_per_day()
    }

    pub(super) fn rebase_brush_clock(&mut self, minutes_per_day: f64) {
        if self.sandbox.minutes_per_day() == minutes_per_day {
            return;
        }
        self.settle_player_fire_clocks();
        for flame in self.fires.flames.values_mut() {
            flame.checkpoint(self.world_age, 75.0 * minutes_per_day);
        }
    }

    pub(super) fn checkpoint_brush_fires(&self) -> Vec<StoreWrite> {
        let rate = self.brush_ticks_per_hour();
        self.fires
            .flames
            .iter()
            .filter_map(|(&at, flame)| {
                let mut flame = flame.clone();
                flame.checkpoint(self.world_age, rate);
                flame.write(at).ok()
            })
            .collect()
    }

    fn fire_sprite(&self) -> Option<i32> {
        self.map
            .as_ref()
            .map(|map| map.tiles().sprite_id("Fire_01_0").unwrap_or(-1))
    }

    // DebugContextMenu uses ClientCommand for fixtures and GlobalObjects for camps.
    // Check the sender again here, independent of how the menu was opened.
    pub(super) fn editor_fuel(&mut self, actor: i16, command: &Command) -> Option<()> {
        let at = (command.integer("x")?, command.integer("y")?, command.integer("z")?);
        let &Value::Number(fuel) = Value::get(&command.args, "fuelAmt")? else {
            return None;
        };
        if command.args.len() != 4
            || !(0.0..=100.0).contains(&fuel)
            || !self.has_capability(actor, "UseDebugContextMenu")
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || !self.near_site(actor, at, 24.0)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return None;
        }
        match command.module.as_str() {
            CAMP_SYSTEM => {
                let mut camp = self.fires.campfires.get(&at)?.clone();
                camp.fuel = fuel;
                camp.lit &= fuel > 0.0;
                camp.update = self.world_age;
                self.commit_camp(at, Some(camp), &[]).ok()
            }
            "bbq" | "fireplace" => {
                self.set_editor_fixture_fuel(at, command.module == "fireplace", fuel as i32)
            }
            _ => None,
        }
    }

    pub(super) fn placing_campfire(&self, actor: i16) -> bool {
        self.fires.placing.keys().any(|&(player, _)| player == actor)
    }

    pub(super) fn on_campfire_build(&mut self, actor: i16, bytes: &[u8]) -> bool {
        let mut r = Reader::new(bytes);
        let (Ok(id), Ok(state), Ok(slot)) = (r.u8(), r.u8(), r.i16()) else {
            return false;
        };
        if self.slots.get(&actor).copied() != Some(slot) {
            return false;
        }
        if state == 0 {
            return self.fires.placing.remove(&(actor, id)).is_some();
        }
        if state != 1 {
            return false;
        }
        let (Ok(x), Ok(y), Ok(z), Ok(_), Ok(sprite)) =
            (r.f32(), r.f32(), r.f32(), r.bool(), r.utf())
        else {
            return false;
        };
        if sprite != CAMPFIRE_UNLIT_SPRITE {
            return false;
        }
        let valid_class = timed_action::arguments(r.rest()).is_ok_and(|args| {
            super::topology::build_class(&args) == Some("campingCampfire")
        });
        let at = position_square([x, y, z]).filter(|_| valid_class);
        if let Some(at) =
            at.filter(|&at| self.camp_site(actor, at) && !self.fires.campfires.contains_key(&at))
        {
            let duration = self.build_duration_ms(actor);
            self.fires
                .placing
                .insert((actor, id), (at, self.build_deadline(duration)));
            self.push(
                Target::Player(actor),
                PacketType::BuildAction,
                action_packet(actor, id, 2, Some(duration)),
            );
        } else {
            self.push(
                Target::Player(actor),
                PacketType::BuildAction,
                action_packet(actor, id, 0, None),
            );
        }
        true
    }

    fn camp_site(&self, actor: i16, at: At) -> bool {
        !self.dead.contains(&actor)
            && self.near_site(actor, at, 3.0)
            && self.house_interaction_allowed(actor, at.0, at.1)
            && self.site(at).is_some()
            && !self.water_tile(at)
    }

    fn campfire_place(&mut self, actor: i16, at: At) -> Result<(), &'static str> {
        if !self.can_build_campfire(actor, at) {
            return Err("campfire placement no longer valid");
        }
        let registry = self
            .inventory
            .catalog()
            .lookup("Base.Stone2")
            .ok_or("stone item missing")?;
        let container = ContainerId::PlayerInventory { player: actor };
        let edits: Vec<_> = self
            .inventory
            .items_in(&container)
            .map_err(|_| "missing builder inventory")?
            .into_iter()
            .filter(|item| item.registry_id() == registry)
            .take(3)
            .map(|item| ItemEdit {
                container: container.clone(),
                remove: Some(item.id()),
                insert: None,
            })
            .collect();
        if edits.len() != 3 {
            return Err("campfire needs three stones");
        }
        self.build_campfire(actor, at, edits)
    }

    pub(super) fn can_build_campfire(&self, actor: i16, at: At) -> bool {
        self.camp_site(actor, at)
            && self.objects_on_site(at).is_empty()
            && !self.fires.campfires.contains_key(&at)
    }

    /// Stock `RecipeCodeOnTest.openFire`: a lit fire anywhere in the actor's same-floor 3x3
    /// (own tile and diagonals, no line of sight).
    pub(super) fn open_fire_near(&self, actor: i16) -> bool {
        let Some(&(x, y, z)) = self.positions.get(&actor) else { return false };
        let (cx, cy, cz) = (x.floor() as i32, y.floor() as i32, z.round() as i32);
        self.lit_authored_fire_near((cx, cy, cz), |_| true) || (cx - 1..=cx + 1).any(|px| {
            (cy - 1..=cy + 1).any(|py| {
                let at = (px, py, cz);
                self.fires.campfires.get(&at).is_some_and(|camp| {
                    camp.lit && !self.object_rows(at).iter().any(|row| {
                        row.id == camp.id && matches!(row.form, Form::Campfire { authored: true, .. })
                    })
                })
            })
        })
    }

    pub(super) fn smoking_fire_available(&self, actor: i16) -> bool {
        let Some(&(x, y, z)) = self.positions.get(&actor) else { return false };
        let (x, y, z) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let campfire = (x - 1..=x + 1).any(|px| (y - 1..=y + 1).any(|py| {
            let at = (px, py, z);
            self.fires.campfires.get(&at).is_some_and(|camp| camp.lit)
                && self.services.house_container_allowed(actor, &ContainerId::Floor {
                    x: px, y: py, z: z as i8, squares: vec![],
                })
                && self.can_reach_ignition_tile(actor, at)
        }));
        campfire || self.lit_authored_fire_near((x, y, z), |at| {
            self.can_reach_ignition_tile(actor, at)
        })
    }

    #[cfg(test)]
    pub(super) fn test_brush_contact(&mut self, at: At, smoke: bool) {
        let flame = Flame::new(1, self.world_age, self.brush_ticks_per_hour(), 100, smoke);
        self.fires.flames.insert(at, flame);
    }

    #[cfg(test)]
    pub(super) fn test_set_campfire(&mut self, at: At, lit: Option<bool>) {
        match lit {
            Some(lit) => {
                let camp = Campfire { id: 900, fuel: 72.0, lit, update: self.world_age, flame: None, flame_started: None };
                self.fires.campfires.insert(at, camp);
            }
            None => {
                self.fires.campfires.remove(&at);
            }
        }
    }

    pub(super) fn has_campfire_at(&self, at: At) -> bool {
        self.fires.campfires.contains_key(&at)
    }

    pub(super) fn announce_scene_campfire(&mut self, at: At, id: i32) {
        if let Some(camp) = self.fires.campfires.get(&at).filter(|camp| camp.id == id) {
            // The joining client's global object list can precede its terrain.
            self.push(Target::Near, PacketType::GlobalObjects,
                table::object_message(3, CAMP_SYSTEM, at, &camp.fields()));
        }
    }

    pub(super) fn restore_scene_storage(&mut self, at: At, row: &mut Object) {
        let Some(world) = &self.map else { return };
        let tiles = world.tiles();
        let Some(spec) = tiles.containers_of(row.sprite) else { return };
        let Some(kind) = spec.primary.as_deref() else { return };
        if !matches!(kind, "tent" | "shelter" | "campfire" | "barbecue") {
            return;
        }
        let capacity = spec.primary_capacity.unwrap_or(nec_game::inventory::DEFAULT_CAPACITY);
        if tiles.sheet_of(row.sprite) == Some(("camping_01", 6)) {
            // MOCampfire.NewExtinguished installs a cold global campfire.
            // Any saved fuel/lighting state is restored later by load_fires.
            self.fires.campfires.entry(at).or_insert(Campfire {
                id: row.id, fuel: 0., lit: false, update: self.world_age,
                flame: None, flame_started: None,
            });
            row.form = Form::Campfire { authored: true, fuel: 0., lit: false, capacity };
        } else {
            row.form = Form::Furniture { storage: Some((kind.to_owned(), capacity)) };
        }
    }

    fn campfire_capacity(&self) -> i32 {
        self.map
            .as_ref()
            .and_then(|map| {
                let tiles = map.tiles();
                let sprite = tiles.sprite_id(CAMPFIRE_UNLIT_SPRITE)?;
                tiles.containers_of(sprite)?.primary_capacity
            })
            .unwrap_or(10)
    }

    fn campfire_container_index(&self, at: At, id: i32) -> Option<i16> {
        let offset = self
            .object_rows(at)
            .iter()
            .position(|row| row.id == id && matches!(row.form, Form::Campfire { .. }))?;
        let base = self.map.as_ref()?.square(at.0, at.1, at.2)?.sprites.len();
        i16::try_from(base + offset).ok()
    }

    pub(super) fn lit_campfire_containers(
        &self,
    ) -> impl Iterator<Item = ((i32, i32, i32, i16), f32)> + '_ {
        self.fires.campfires.iter().filter_map(|(&at, camp)| {
            camp.lit.then_some(())?;
            let index = self.campfire_container_index(at, camp.id)?;
            Some(((at.0, at.1, at.2, index), camp.custom_temperature()))
        })
    }

    pub(super) fn send_campfire_temperatures(
        &mut self,
        peer: std::net::SocketAddr,
        wx: i32,
        wy: i32,
    ) {
        // ItemContainer.save omits custom temperature. The client requests
        // chunk object state after loading the chunk and its containers.
        let x = wx * 8;
        let y = wy * 8;
        let changes: Vec<_> = self
            .fires
            .campfires
            .range((x, i32::MIN, i32::MIN)..=(x + 7, i32::MAX, i32::MAX))
            .filter_map(|(&at, camp)| {
                if !(y..y + 8).contains(&at.1) {
                    return None;
                }
                let index = self.campfire_container_index(at, camp.id)?;
                Some(campfire_temperature_change(at, index, camp.custom_temperature()))
            })
            .collect();
        for body in changes {
            self.push(Target::Peer(peer), PacketType::ObjectChange, body);
        }
    }

    fn publish_campfire_temperature(&mut self, at: At, index: i16, temperature: f32) {
        let body = campfire_temperature_change(at, index, temperature);
        let recipients: Vec<_> = self
            .positions
            .iter()
            .filter_map(|(&actor, &(x, y, _))| {
                let range = f32::from(self.player_relevant_range(actor)) * 8.0;
                ((x - at.0 as f32).abs() <= range && (y - at.1 as f32).abs() <= range)
                    .then_some(actor)
            })
            .collect();
        for actor in recipients {
            self.push(Target::Player(actor), PacketType::ObjectChange, body.clone());
        }
    }

    pub(super) fn build_campfire(
        &mut self,
        actor: i16,
        at: At,
        edits: Vec<ItemEdit>,
    ) -> Result<(), &'static str> {
        self.build_campfire_with_records(actor, at, edits, Vec::new())
    }

    pub(super) fn build_campfire_with_records(
        &mut self,
        actor: i16,
        at: At,
        edits: Vec<ItemEdit>,
        records: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let id = self.next_object_id().ok_or("campfire identity exhausted")?;
        self.commit_camp_change(
            at,
            Some(Campfire {
                id,
                fuel: 0.0,
                lit: false,
                update: self.world_age,
                flame: None,
                flame_started: None,
            }),
            &edits,
            records,
            false,
        )?;
        self.publish_build_materials(actor, edits);
        Ok(())
    }

    fn commit_camp(
        &mut self,
        at: At,
        next: Option<Campfire>,
        edits: &[ItemEdit],
    ) -> Result<(), &'static str> {
        self.commit_camp_change(at, next, edits, Vec::new(), false)
    }

    pub(super) fn import_campfire(
        &mut self,
        at: At,
        fuel: f64,
        removal: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let camp = Campfire {
            id: self.next_object_id().ok_or("campfire identity exhausted")?,
            fuel,
            lit: fuel > 0.0,
            update: self.world_age,
            flame: None,
            flame_started: None,
        };
        self.commit_camp_change(at, Some(camp), &[], removal, true)
    }

    fn commit_camp_change(
        &mut self,
        at: At,
        next: Option<Campfire>,
        edits: &[ItemEdit],
        mut writes: Vec<StoreWrite>,
        importing: bool,
    ) -> Result<(), &'static str> {
        let old = self.fires.campfires.get(&at).cloned();
        if old.as_ref().is_some_and(|camp| camp.lit) != next.as_ref().is_some_and(|camp| camp.lit) {
            self.settle_square_player_fire(at)?;
        }
        let mut rows = self.objects_on_site(at);
        let base = self
            .site(at)
            .ok_or("campfire square unavailable")?
            .sprites
            .len();
        let offset = old
            .as_ref()
            .and_then(|camp| rows.iter().position(|row| row.id == camp.id));
        if let Some(mut camp) = next {
            let name = if camp.lit {
                "camping_01_5"
            } else {
                CAMPFIRE_UNLIT_SPRITE
            };
            let sprite = self
                .map
                .as_ref()
                .and_then(|map| map.tiles().sprite_id(name))
                .ok_or("campfire sprite unavailable")?;
            let fields = camp.fields();
            let row = Object {
                id: camp.id,
                name: "Campfire".to_owned(),
                sprite,
                health: 1,
                max_health: 1,
                form: Form::Campfire {
                    authored: importing || offset.is_some_and(|i| {
                        matches!(rows[i].form, Form::Campfire { authored: true, .. })
                    }),
                    fuel: camp.fuel,
                    lit: camp.lit,
                    capacity: self.campfire_capacity(),
                },
            };
            let index = if let Some(index) = offset {
                rows[index] = row.clone();
                index
            } else {
                if old.is_some() {
                    return Err("campfire object missing");
                }
                let index = rows.len();
                rows.push(row.clone());
                index
            };
            let flame_offset = camp
                .flame
                .and_then(|id| rows.iter().position(|row| row.id == id));
            let mut flame_added = None;
            if camp.lit {
                let offset = flame_offset.unwrap_or(rows.len());
                let id = if let Some(offset) = flame_offset {
                    rows[offset].id
                } else {
                    // A lit map camp and its flame can be created in the same commit.
                    let next = self.next_object_id().ok_or("fire identity exhausted")?;
                    if next == camp.id {
                        next.checked_add(1).ok_or("fire identity exhausted")?
                    } else {
                        next
                    }
                };
                let flame = camp.flame_body(id, Self::world_calendar_ms(self.world_age));
                camp.flame = Some(id);
                if flame_offset.is_none() {
                    camp.flame_started = Some(self.world_age);
                } else if camp.flame_started.is_none() {
                    camp.flame_started = old.as_ref().map(|camp| camp.update);
                }
                if flame_offset.is_some() {
                    rows[offset] = flame;
                } else {
                    rows.push(flame.clone());
                    flame_added = Some((base + offset, flame));
                }
            } else if let Some(offset) = flame_offset {
                rows.remove(offset);
                camp.flame = None;
                camp.flame_started = None;
            }
            let bytes = serde_json::to_vec(&camp).map_err(|_| "invalid campfire record")?;
            writes.push(StoreWrite::put(storage(CAMP, at), bytes));
            self.commit_topology(at, rows, edits, writes)?;
            if importing {
                // The physical objects arrive in the pending chunk. The joining
                // client may already have its global object baseline.
                self.push(
                    Target::Near,
                    PacketType::GlobalObjects,
                    table::object_message(3, CAMP_SYSTEM, at, &fields),
                );
                self.fires.campfires.insert(at, camp);
                return Ok(());
            }
            if old.is_none() {
                self.tell_topology_added(at, base + index, &row);
            } else {
                if old.as_ref().is_some_and(|prior| prior.lit != camp.lit) {
                    let mut body = Vec::new();
                    put_i32(&mut body, sprite);
                    put_utf(&mut body, name);
                    for value in [at.0, at.1, at.2, (base + index) as i32] {
                        put_i32(&mut body, value);
                    }
                    body.push(0); // no attached sprites on the physical campfire
                    self.announce_m8_square(at, PacketType::UpdateItemSprite, body);
                }
                // The campfire menu refreshes its global row from the physical object.
                let mut body = vec![1]; // MovingObject object reference
                put_i16(&mut body, (base + index) as i16);
                put_i32(&mut body, at.0);
                put_i32(&mut body, at.1);
                body.extend_from_slice(&[at.2 as u8, 1]); // z and hasData
                table::write_save(&fields, &mut body);
                self.announce_m8_square(at, PacketType::ObjectModData, body);
            }
            let temperature = camp.custom_temperature();
            if old.as_ref().map_or(0.0, Campfire::custom_temperature) != temperature {
                self.publish_campfire_temperature(at, (base + index) as i16, temperature);
            }
            if let Some((index, flame)) = flame_added {
                self.tell_topology_added(at, index, &flame);
            } else if let Some(offset) = flame_offset {
                if !camp.lit {
                    self.tell_topology_removed(at, base + offset);
                    self.invalidate_campfire_square_items(at, base + offset);
                } else if old
                    .as_ref()
                    .is_some_and(|old| old.light_radius() != camp.light_radius())
                {
                    let mut body = vec![0]; // ObjectChange square object
                    square(&mut body, at);
                    put_i32(&mut body, (base + offset) as i32);
                    body.push(1); // IsoObjectChange.LIGHT_RADIUS
                    put_i32(&mut body, i32::from(camp.light_radius()));
                    self.announce_m8_square(at, PacketType::ObjectChange, body);
                }
            }
            self.push(
                Target::Near,
                PacketType::GlobalObjects,
                table::object_message(if old.is_some() { 5 } else { 3 }, CAMP_SYSTEM, at, &fields),
            );
            self.fires.campfires.insert(at, camp);
        } else {
            let index = offset.ok_or("campfire object missing")?;
            let flame = old.as_ref().and_then(|camp| camp.flame)
                .and_then(|id| rows.iter().position(|row| row.id == id && row.id != rows[index].id));
            let row = rows.remove(index);
            if let Some(slot) = flame {
                rows.remove(if slot > index { slot - 1 } else { slot });
            }
            let container = ContainerId::ObjectContainer {
                x: at.0,
                y: at.1,
                z: at.2 as i8,
                index: (base + index) as i16,
                container_index: 0,
            };
            let drops = self
                .inventory
                .built_contents(row.id)
                .ok_or("cannot read campfire container")?
                .items;
            let mut edits = edits.to_vec();
            edits.extend(drops.iter().map(|item| ItemEdit {
                container: container.clone(),
                remove: Some(item.id()),
                insert: None,
            }));
            let object_count = base + rows.len();
            let first_drop = self.append_topology_drops(at, object_count, &drops, &mut edits)?;
            self.commit_topology(
                at,
                rows,
                &edits,
                vec![StoreWrite::delete(storage(CAMP, at))],
            )?;
            // Publish higher indices first so the lower index stays valid.
            let mut removed = vec![index];
            removed.extend(flame);
            removed.sort_unstable();
            for slot in removed.into_iter().rev() {
                self.tell_topology_removed(at, base + slot);
                self.invalidate_campfire_square_items(at, base + slot);
            }
            if !drops.is_empty() {
                let committed = self
                    .inventory
                    .floor_items_at(at)
                    .into_iter()
                    .skip(first_drop - object_count)
                    .map(|item| item.record)
                    .collect::<Vec<_>>();
                for item in &committed {
                    self.set_combustion_vessel_grounded(item.id(), true);
                }
                self.tell_topology_drops(at, first_drop, committed);
            }
            self.push(
                Target::Near,
                PacketType::GlobalObjects,
                table::object_message(4, CAMP_SYSTEM, at, &Vec::new()),
            );
            self.fires.campfires.remove(&at);
        }
        Ok(())
    }

    fn invalidate_campfire_square_items(&mut self, at: At, index: usize) {
        for (owner, reply) in self.transactions.object_removed(at, index) {
            self.push(
                Target::Player(owner as i16),
                PacketType::ItemTransaction,
                reply.encode(),
            );
        }
    }

    pub(super) fn prepare_fire_action(
        &self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid fire action")?;
        let named = |name| Argument::named(&args, name);
        let item = |name| -> Option<ItemRef> {
            let Argument::Item(container, id) = named(name)? else {
                return None;
            };
            let mut container = container.clone();
            self.resolve_container_player(actor, &mut container);
            Some(ItemRef(container, *id))
        };
        let required = |name| item(name).ok_or("required fire equipment missing");
        let camp = || {
            named("campfire")
                .and_then(argument_square)
                .ok_or("campfire missing")
        };
        let (operation, time) = match request.kind.as_str() {
            "ISBBQAddFuel" | "ISBBQLightFromLiterature" | "ISBBQLightFromPetrol" | "ISBBQLightFromKindle" | "ISBBQExtinguish"
            | "ISBBQToggle" | "ISBBQInsertPropaneTank" | "ISBBQRemovePropaneTank" => {
                let (job, time) = self.prepare_authored_fire_action(actor, &request.kind, &args)?;
                (Operation::Authored(job), time)
            }
            "ISBurnCorpseAction" => {
                let Some(&Argument::Corpse(id, kind)) = named("corpse") else {
                    return Err("missing corpse");
                };
                let lighter = required("lighter")?;
                let petrol = required("petrol")?;
                self.validate_burn(actor, (id, kind), &lighter, &petrol)?;
                (Operation::BurnCorpse((id, kind), lighter, petrol), 110)
            }
            "ISPutOutFire" => {
                let Some(Argument::Table(squares)) = named("squares") else {
                    return Err("no targets");
                };
                let squares: Vec<_> = squares
                    .iter()
                    .filter_map(|(_, value)| argument_square(value))
                    .take(9)
                    .collect();
                if squares.is_empty() {
                    return Err("no targets");
                }
                (Operation::Extinguish(squares, required("item")?), 50)
            }
            "ISAddFuelAction" => (Operation::Fuel(camp()?, required("item")?), 100),
            "ISLightFromLiterature" => (
                Operation::LightLiterature(camp()?, required("lighter")?, required("item")?),
                100,
            ),
            "ISLightFromPetrol" => (
                Operation::LightPetrol(camp()?, required("lighter")?, required("petrol")?),
                20,
            ),
            "ISLightFromKindle" => (
                Operation::Kindle(camp()?, Kindling::new(required("plank")?, required("item")?)),
                KINDLING_DURATION,
            ),
            "ISPutOutCampfireAction" => (Operation::Stop(camp()?), 60),
            "ISRemoveCampfireAction" => (Operation::Remove(camp()?), 60),
            _ => return Err("unknown fire action"),
        };
        Ok(Job {
            operation,
            duration: time * timed_action::DURATION_UNIT_MS,
        })
    }

    fn validate_kindling(&mut self, actor: i16, kit: &Kindling) -> Result<(), &'static str> {
        let plank = self.own_inventory_item(actor, &kit.plank.0, kit.plank.1)
            .ok_or("notched plank missing")?;
        let stick = self.own_inventory_item(actor, &kit.stick.0, kit.stick.1)
            .ok_or("kindling stick missing")?;
        let catalog = self.inventory.catalog();
        if catalog.lookup("Base.PercedWood") != Some(plank.registry_id())
            || !["Base.WoodenStick", "Base.WoodenStick2", "Base.TreeBranch", "Base.TreeBranch2"]
                .iter().any(|name| catalog.lookup(name) == Some(stick.registry_id()))
        {
            return Err("kindling materials do not match the stock action");
        }
        Ok(())
    }

    pub(super) fn advance_kindling(&mut self, actor: i16, job: &mut Job) -> Result<Option<u64>, &'static str> {
        use nec_proto::health::ENDURANCE;

        let campfire = matches!(job.operation, Operation::Kindle(..));
        let (kit, at) = match &mut job.operation {
            Operation::Kindle(at, kit) if self.camp_site(actor, *at)
                && self.fire_allowed(*at)
                && self.fires.campfires.get(at).is_some_and(|camp| !camp.lit && camp.fuel > 0.0) => (kit, *at),
            Operation::Authored(authored) if self.authored_kindling_ready(actor, authored) => {
                authored.kindling_mut().ok_or("missing kindling job")?
            }
            _ => return Err("fire is unavailable for kindling"),
        };
        self.validate_kindling(actor, kit)?;
        // Both stock complete() callbacks are empty. If the action ends before
        // the first animation event, there is no roll or endurance cost.
        if job.duration < KINDLING_INTERVAL_MS as i64 {
            return Ok(None);
        }
        let body = self.bodies.get_mut(&actor).ok_or("missing condition")?;
        let endurance = &mut body.condition.stats[ENDURANCE];
        if *endurance <= 0.0 {
            return Ok(None);
        }
        // The campfire's server animation event runs updateKindling, which
        // charges endurance. The appliance event only rolls the outcome.
        if campfire {
            *endurance = (*endurance - 0.0001 * nec_game::condition::REFERENCE_UPDATE_MULTIPLIER)
                .max(0.0);
        }
        kit.checks += 1;
        let elapsed = u64::from(kit.checks) * KINDLING_INTERVAL_MS;
        let duration = job.duration.max(0) as u64;
        if elapsed >= duration {
            return Ok(None);
        }
        if elapsed * 5 >= duration {
            let trait_present = |name| nec_game::condition::has_trait(&body.condition, name);
            let (light, break_stick) = if campfire {
                if trait_present("wildernessknowledge") || trait_present("formerscout") {
                    (150, 450)
                } else {
                    (300, 300)
                }
            } else if trait_present("outdoorsman") {
                (15, 45)
            } else {
                (30, 30)
            };
            let mut rng = self.bite_rng.clone();
            if rng.below(light) == 0 {
                self.finish_fire_action(actor, job.clone())?;
                self.bite_rng = rng;
                return Ok(None);
            }
            if rng.below(break_stick) == 0 {
                let removed = self.inventory.commit_item_edits(&[authored::consume(kit.stick.clone())], Vec::new())
                    .map_err(|_| "could not save broken kindling")?;
                self.publish_item_edits(actor, removed);
                self.emit_world_audio(at, "BreakWoodItem");
                self.bite_rng = rng;
                return Ok(None);
            }
            self.bite_rng = rng;
        }
        Ok(Some(KINDLING_INTERVAL_MS))
    }

    pub(super) fn finish_fire_action(&mut self, actor: i16, job: Job) -> Result<(), &'static str> {
        if self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor) {
            return Err("actor is dead");
        }
        let at = match job.operation {
            Operation::BurnCorpse(body, lighter, petrol) => return self.finish_burn(actor, body, lighter, petrol),
            Operation::Authored(job) => return self.finish_authored_fire_action(actor, job),
            Operation::Extinguish(sites, tool) => return self.extinguish_sites(actor, sites, tool),
            Operation::Fuel(at, _)
            | Operation::LightLiterature(at, ..)
            | Operation::LightPetrol(at, ..)
            | Operation::Kindle(at, ..)
            | Operation::Stop(at)
            | Operation::Remove(at) => at,
        };
        if !self.camp_site(actor, at) {
            return Err("campfire is out of reach or protected");
        }
        let mut camp = self
            .fires
            .campfires
            .get(&at)
            .cloned()
            .ok_or("campfire is unavailable")?;
        let mut edits = Vec::new();
        let mut remove = false;
        match job.operation {
            Operation::BurnCorpse(..) | Operation::Extinguish(..) | Operation::Authored(_) => unreachable!(),
            Operation::Fuel(_, item) => {
                let record = self
                    .own_inventory_item(actor, &item.0, item.1)
                    .ok_or("fuel is no longer owned")?;
                let fuel = self.camping_fuel_minutes(actor, &record, false)?;
                let maximum = f64::from(self.sandbox.maximum_fire_fuel_hours) * 60.0;
                if camp.fuel + fuel > maximum {
                    return Err("fire fuel capacity exceeded");
                }
                camp.fuel += fuel;
                edits.push(self.camping_add_fuel_edit(item, record)?);
            }
            Operation::LightLiterature(_, starter, tinder) => {
                if camp.lit || !self.fire_allowed(at) || starter.1 == tinder.1 {
                    return Err("campfire cannot be lit");
                }
                let record = self
                    .own_inventory_item(actor, &tinder.0, tinder.1)
                    .ok_or("tinder is no longer owned")?;
                camp.fuel += self.camping_fuel_minutes(actor, &record, true)?;
                if camp.fuel <= 0.0 {
                    return Err("campfire needs fuel");
                }
                edits.push(self.camping_starter_edit(actor, starter)?);
                edits.push(authored::consume(tinder));
                camp.lit = true;
            }
            Operation::LightPetrol(_, lighter, source) => {
                if camp.lit || camp.fuel <= 0.0 || lighter.1 == source.1 || !self.fire_allowed(at) {
                    return Err("campfire cannot be lit");
                }
                edits.push(self.camping_starter_edit(actor, lighter)?);
                edits.push(self.camping_petrol_edit(actor, source)?);
                camp.lit = true;
            }
            Operation::Kindle(_, kit) => {
                if camp.lit || camp.fuel <= 0.0 || !self.fire_allowed(at) {
                    return Err("campfire cannot be kindled");
                }
                self.validate_kindling(actor, &kit)?;
                camp.lit = true;
            }
            Operation::Stop(_) => {
                if !camp.lit {
                    return Err("campfire is already out");
                }
                camp.lit = false;
                camp.fuel *= 0.9;
            }
            Operation::Remove(_) => {
                // The loot button hides while lit, but the context menu still
                // queues ISRemoveCampfireAction and stock removes both objects.
                let registry = self
                    .inventory
                    .catalog()
                    .lookup("Base.Stone2")
                    .ok_or("stone item missing")?;
                for _ in 0..3 {
                    let id = self.inventory.allocate_container_id();
                    let item = self
                        .inventory
                        .build_item(registry, id)
                        .ok_or("cannot rebuild stone")?;
                    edits.push(ItemEdit {
                        container: ContainerId::PlayerInventory { player: actor },
                        remove: None,
                        insert: Some(item),
                    });
                }
                remove = true;
            }
        }
        camp.update = self.world_age;
        self.commit_camp(at, (!remove).then_some(camp), &edits)?;
        self.publish_consumed_items(actor, edits);
        Ok(())
    }

    fn extinguish_sites(
        &mut self,
        actor: i16,
        sites: Vec<At>,
        tool: ItemRef,
    ) -> Result<(), &'static str> {
        let item = self
            .own_inventory_item(actor, &tool.0, tool.1)
            .ok_or("extinguisher is no longer owned")?;
        let info = self
            .inventory
            .catalog()
            .info(item.registry_id())
            .ok_or("unknown fire-fighting equipment")?;
        let drainable = info.script.kind == "drainable";
        let replacement = info.script.replace_on_deplete.as_ref().map(|name| {
            if name.contains('.') {
                name.clone()
            } else {
                let (module, _) = info.full_type.split_once('.').unwrap_or(("Base", ""));
                format!("{module}.{name}")
            }
        });
        let available = item
            .base_fields()
            .and_then(|fields| fields.uses)
            .unwrap_or(1);
        let mut fluid = self.inventory_fluid(&item);
        let primary = fluid.as_ref().and_then(primary_fluid);
        let ordinary_tool = matches!(
            info.full_type.as_str(),
            "Base.Extinguisher" | "Base.Sandbag" | "Base.Gravelbag" | "Base.Dirtbag"
        );
        let water_litres = fluid
            .as_ref()
            .filter(|_| matches!(primary, Some("Water" | "TaintedWater")))
            .map_or(0.0, FluidContainer::amount);
        let (uses_per_square, possible) = if ordinary_tool && drainable {
            (1, i32::from(available >= 1))
        } else if drainable && matches!(primary, Some("Water" | "TaintedWater" | "CarbonatedWater"))
        {
            let charges = available / 10;
            let squares = if water_litres > 0.0 && water_litres < 1.0 {
                0
            } else {
                charges
            };
            (10, squares)
        } else if water_litres >= 1.0 {
            (0, water_litres.floor() as i32)
        } else {
            return Err("item cannot put out a fire");
        };
        let &(x, y, z) = self.positions.get(&actor).ok_or("actor has not joined")?;
        let floor = position_square([x, y, z]).ok_or("actor has no square")?.2;
        let rain = self.farm_weather().0;
        let mut seen = HashSet::new();
        let mut targets = Vec::new();
        for at in sites {
            if !seen.insert(at)
                || at.2 != floor
                || !self.near_site(actor, at, 4.0)
                || !self.house_interaction_allowed(actor, at.0, at.1)
            {
                continue;
            }
            self.settle_square_player_fire(at)?;
            let players = self.positions.iter().filter_map(|(&player, &(x, y, z))| {
                (self.player_on_fire(player)
                    && self.health_sync.contains_key(&player)
                    && !self.dead.contains(&player)
                    && !self.pending_player_deaths.contains_key(&player)
                    && position_square([x, y, z]) == Some(at))
                .then_some(player)
            }).collect::<Vec<_>>();
            let square_burning = self.fires.flames.get(&at).is_some_and(|flame| {
                !flame.smoke
                    && flame.energy > 0
                    && flame.running_ticks(self.world_age) < self.brush_lifetime(at, flame, rain)
            });
            let permanent = !square_burning
                && self.fires.campfires.contains_key(&at)
                && self.live_flame_contact(at);
            if square_burning || permanent || !players.is_empty() {
                targets.push((at, square_burning, permanent, players));
            }
        }
        if possible == 0 {
            return Err("insufficient extinguishing equipment uses");
        }
        // FireFighting excludes a lone permanent flame. Once the area is
        // eligible, ISPutOutFire charges every burning square in wire order.
        if !targets.iter().any(|(_, brush, _, players)| *brush || !players.is_empty()) {
            return Ok(());
        }
        targets.truncate(possible as usize);
        let used = targets.len() as i32;
        let mut fires = Vec::new();
        let mut permanent_stops = Vec::new();
        let mut extinguished = Vec::new();
        for (at, brush, permanent, players) in targets {
            if brush {
                fires.push(at);
            } else if permanent {
                permanent_stops.push(at);
            }
            extinguished.extend(players);
        }
        let insert = if uses_per_square == 0 {
            let water = fluid.as_mut().ok_or("not enough water")?;
            water.consume(used as f32).ok_or("not enough water")?;
            Some(water.write_item(&item).ok_or("cannot save water")?)
        } else {
            let remaining = available - used * uses_per_square;
            if remaining > 0 {
                Some(
                    self.inventory.catalog().with_item_uses(&item, remaining)
                        .ok_or("cannot save remaining charges")?,
                )
            } else if let Some(replacement) = replacement {
                let registry = self
                    .inventory
                    .catalog()
                    .lookup(&replacement)
                    .ok_or("unknown depleted equipment replacement")?;
                let id = self.inventory.allocate_container_id();
                Some(
                    self.inventory
                        .build_item(registry, id)
                        .ok_or("cannot build depleted equipment replacement")?,
                )
            } else {
                None
            }
        };
        let old_hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let mut hands = old_hands;
        if insert.as_ref().is_none_or(|item| item.id() != tool.1) {
            if hands.0 == tool.1 {
                hands.0 = -1;
            }
            if hands.1 == tool.1 {
                hands.1 = -1;
            }
        }
        let edit = ItemEdit {
            container: tool.0,
            remove: Some(tool.1),
            insert,
        };
        let mut bodies = Vec::new();
        let mut writes = Vec::new();
        extinguished.sort_unstable();
        for player in extinguished {
            let mut body = self.bodies[&player].clone();
            body.on_fire = false;
            let write = if player == actor {
                self.profile_write_with_hands(player, &body, hands)
            } else {
                self.profile_write(player, &body)
            };
            writes.push(write.ok_or("cannot save extinguished player")?);
            bodies.push((player, body));
        }
        if old_hands != hands && !bodies.iter().any(|&(player, _)| player == actor) {
            let body = self.bodies.get(&actor).ok_or("actor has no profile")?;
            writes.push(
                self.profile_write_with_hands(actor, body, hands)
                    .ok_or("cannot save depleted equipment hands")?,
            );
        }
        self.commit_removed_flames(&fires, std::slice::from_ref(&edit), writes, true)?;
        for at in permanent_stops {
            // StopFire affects the square, not the static campfire updater.
            let mut packet = vec![0];
            square(&mut packet, at);
            self.announce_m8_square(at, PacketType::StopFire, packet);
        }
        if old_hands != hands {
            self.hands.insert(actor, hands);
            self.send_equip(actor, Target::OthersOfPlayer(actor));
        }
        for (player, body) in bodies {
            self.bodies.insert(player, body);
            self.sync_injury(player);
            self.publish_player_fire(player, true);
        }
        self.publish_item_edits(actor, vec![edit]);
        Ok(())
    }

    fn commit_removed_flames(
        &mut self,
        sites: &[At],
        edits: &[ItemEdit],
        mut extra: Vec<StoreWrite>,
        broadcast_stop: bool,
    ) -> Result<(), &'static str> {
        let mut squares = Vec::new();
        for &at in sites {
            let flame = self.fires.flames.get(&at).ok_or("fire already out")?;
            let mut rows = self.objects_on_site(at);
            rows.retain(|row| row.id != flame.id);
            squares.push((at, rows));
            extra.push(StoreWrite::delete(storage(FIRE, at)));
        }
        self.commit_topologies(squares, edits, extra)?;
        for &at in sites {
            self.fires.flames.remove(&at);
            if broadcast_stop {
                let mut packet = vec![0];
                square(&mut packet, at);
                self.announce_m8_square(at, PacketType::StopFire, packet);
            }
        }
        Ok(())
    }

    /// Run due durable transitions before the chunk reads object ordinals.
    pub(crate) fn prepare_chunk_fires(&mut self, wx: i32, wy: i32) -> Result<(), &'static str> {
        let rain = self.farm_weather().0;
        let min_x = wx * 8;
        let sites: Vec<_> = self
            .fires
            .flames
            .range((min_x, i32::MIN, i32::MIN)..=(min_x + 7, i32::MAX, i32::MAX))
            .filter_map(|(&at, _)| (at.1.div_euclid(8) == wy).then_some(at))
            .collect();
        for at in sites {
            self.advance_brush_lifecycle(at, rain)?;
        }
        Ok(())
    }

    fn brush_lifetime(&self, at: At, flame: &Flame, rain: Option<f32>) -> i32 {
        if rain.is_some_and(|intensity| intensity > 0.8)
            && self.site(at).is_some_and(|site| site.room.is_none())
        {
            flame.life.min(flame.stage_duration() + 1)
        } else {
            flame.life
        }
    }

    fn advance_brush_lifecycle(&mut self, at: At, rain: Option<f32>) -> Result<(), &'static str> {
        let Some(flame) = self.fires.flames.get(&at).cloned() else {
            return Ok(());
        };
        self.advance_brush_burn(at, flame)?;
        let mut flame = self.fires.flames[&at].clone();
        let running = flame.running_ticks(self.world_age);
        if let Some((first_due, last_due)) = flame.spread_attempts(running) {
            if self.fires.spread && rain.is_none() {
                if let Some((target, energy, required)) = self.spread_site(at, &flame) {
                    self.commit_brush_spread(
                        at,
                        flame.clone(),
                        target,
                        energy,
                        required,
                        first_due,
                    )?;
                    flame = self.fires.flames[&at].clone();
                }
            }
            if !flame.spread {
                flame.spread_checked_through = last_due;
                self.inventory
                    .store_mut()
                    .commit(&[flame.write(at)?])
                    .map_err(|_| "could not save the brush timer")?;
                self.fires.flames.insert(at, flame.clone());
            }
        }
        if running >= self.brush_lifetime(at, &flame, rain) || (!flame.smoke && flame.energy <= 0) {
            self.settle_square_player_fire(at)?;
            // Stock IsoFire.extinctFire removes its local object. Natural
            // expiry does not broadcast StopFire to independently aged peers.
            self.commit_removed_flames(&[at], &[], Vec::new(), false)?;
        }
        Ok(())
    }

    fn spread_site(&self, at: At, flame: &Flame) -> Option<(At, i32, i32)> {
        if self.fires.flames.len() >= MAX_FIRES {
            return None;
        }
        [
            (at.0 + 1, at.1, at.2),
            (at.0 - 1, at.1, at.2),
            (at.0, at.1 + 1, at.2),
            (at.0, at.1 - 1, at.2),
        ]
        .into_iter()
        .find_map(|target| {
            if !self.brush_fire_allowed(target, false, false) {
                return None;
            }
            let indoor = self.site(target).is_some_and(|site| site.room.is_some());
            let required = self
                .brush_floor_requirement(target)
                .unwrap_or(if indoor { 40 } else { 30 })
                .max(0);
            let energy = if indoor {
                required.saturating_mul(2)
            } else {
                flame.energy - required
            };
            (flame.energy >= required).then_some((target, energy, required))
        })
    }

    fn commit_brush_spread(
        &mut self,
        source: At,
        mut parent: Flame,
        target: At,
        energy: i32,
        required: i32,
        due: i32,
    ) -> Result<(), &'static str> {
        let rate = self.brush_ticks_per_hour();
        let started =
            self.world_age - (parent.elapsed_ticks(self.world_age) - f64::from(due)) / rate;
        let id = self.next_object_id().ok_or("no brush object ID")?;
        let sprite = self.fire_sprite().ok_or("no flame sprite")?;
        let site = self.site(target).ok_or("missing spread square")?;
        let tiles = self.map.as_ref().ok_or("missing fire tiles")?.tiles();
        let vegetation = site.sprites.iter().copied()
            .chain(self.object_rows(target).iter().map(|row|row.sprite))
            .any(|sprite|tiles.fire_properties(sprite).is_some_and(|p|p.vegetation));
        let mut rng = self.bite_rng.clone();
        let child = self.stock_ignition(target, id, energy, started, vegetation, &mut rng);
        // Keep the initial body internally so a late poll can still process the child's burn.
        let row = child.object(started, sprite).ok_or("empty brush flame")?;
        let mut rows = self.objects_on_site(target);
        rows.push(row);
        parent.spread = true;
        parent.energy -= required;
        let writes = vec![parent.write(source)?, child.write(target)?];
        self.commit_topology(target, rows, &[], writes)?;
        self.bite_rng = rng;
        self.fires.flames.insert(source, parent);
        if child.running_ticks(self.world_age) < child.life && child.energy > 0 {
            self.publish_flame_with_noise(target, child, Some((22, 16)), false);
        } else {
            self.fires.flames.insert(target, child);
        }
        Ok(())
    }

    pub(super) fn chunk_brush_fire(&self, at: At, row: &Object) -> Option<Object> {
        let flame = self
            .fires
            .flames
            .get(&at)
            .filter(|flame| flame.id == row.id)?;
        flame.object(self.world_age, row.sprite)
    }

    pub fn on_stop_fire(&mut self, actor: i16, bytes: &[u8]) {
        let mut r = Reader::new(bytes);
        let Ok(kind) = r.u8() else { return };
        if kind == 0 {
            // FireBrushUI stops the local effect before sending GridSquare.
            // Never let this shortcut replace an ordinary timed action.
            let (Ok(x), Ok(y), Ok(z)) = (r.f32(), r.f32(), r.f32()) else { return };
            let Some(at) = position_square([x, y, z]) else { return };
            if r.finish().is_err()
                || !self.has_capability(actor, "UseBrushToolManager")
                || self.dead.contains(&actor)
                || !self.near_site(actor, at, 8.0)
                || !self.house_interaction_allowed(actor, at.0, at.1)
                || !self.fires.flames.contains_key(&at)
            {
                return;
            }
            if self.commit_removed_flames(&[at], &[], Vec::new(), false).is_ok() {
                let mut packet = vec![0];
                square(&mut packet, at);
                for id in self.m8_recipients(at, 88.0) {
                    if id != actor {
                        self.push(Target::Player(id), PacketType::StopFire, packet.clone());
                    }
                }
            }
            return;
        }
        if kind != 1 {
            return;
        }
        let (Ok(slot), Ok(())) = (r.i16(), r.finish()) else {
            return;
        };
        if self.slots.get(&actor).copied() != Some(slot) {
            return;
        }
        // A stock slot report is not an extinguishing action. The dedicated
        // update and successful timed action publish their own stop.
    }

    pub(super) fn leave_fire(&mut self, actor: i16) {
        self.fires.placing.retain(|&(player, _), _| player != actor);
        self.forget_player_fire_clock(actor);
    }

    pub(super) fn tick_fires(&mut self, now: u64) {
        let mut builds: Vec<_> = self
            .fires
            .placing
            .extract_if(|_, (_, due)| *due <= now)
            .map(|(key, value)| (key, value.0))
            .collect();
        builds.sort_by_key(|(id, _)| *id);
        for ((actor, id), at) in builds {
            let state = if self.campfire_place(actor, at).is_ok() {
                3
            } else {
                0
            };
            self.push(
                Target::Player(actor),
                PacketType::BuildAction,
                action_packet(actor, id, state, None),
            );
        }
        let rain = self.farm_weather().0;
        self.tick_character_fires();
        let active = !self.fires.flames.is_empty()
            || self.fires.campfires.values().any(|camp| camp.lit && camp.flame.is_some());
        self.tick_animal_fires(active);
        self.tick_burning_corpses(now);
        let active: Vec<_> = self.fires.flames.keys().copied().collect();
        for at in active {
            let _ = self.advance_brush_lifecycle(at, rain);
        }

        let age = self.world_age;
        self.tick_authored_fires(age);
        self.tick_campfire_fuel(age);
    }

    fn tick_campfire_fuel(&mut self, age: f64) {
        // SCampfireSystem.lowerFuelAmount runs on EveryOneMinute,
        // independently of the damage timer. Count crossed boundaries.
        let minute = (age * 60.0).floor();
        let camps: Vec<_> = self
            .fires
            .campfires
            .iter()
            .filter(|(_, camp)| camp.lit && minute > (camp.update * 60.0).floor())
            .map(|(&at, camp)| (at, camp.clone()))
            .collect();
        for (at, mut camp) in camps {
            let elapsed = minute - (camp.update * 60.0).floor();
            camp.fuel = (camp.fuel - elapsed).max(0.0);
            camp.lit = camp.fuel > 0.0;
            camp.update = age;
            let _ = self.commit_camp(at, Some(camp), &[]);
        }
    }
}

fn primary_fluid(fluid: &FluidContainer) -> Option<&str> {
    fluid
        .ingredients()
        .reduce(|first, next| if next.1 > first.1 { next } else { first })
        .and_then(|(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn campfire_fuel_counts_minute_boundaries_even_for_short_burns() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let at = (10760, 9423, 0);
        game.world_age = 10.015;
        let camp = Campfire {
            id: 201,
            fuel: 72.0,
            lit: true,
            update: game.world_age,
            flame: None,
            flame_started: None,
        };
        game.commit_camp(at, Some(camp), &[]).unwrap();
        for (age, fuel) in [(10.016, 72.0), (10.017, 71.0), (10.02, 71.0), (10.07, 68.0), (12.0, 0.0)] {
            game.world_age = age;
            game.tick_campfire_fuel(age);
            let camp = &game.fires.campfires[&at];
            assert_eq!(camp.fuel, fuel);
            assert_eq!(camp.lit, fuel > 0.0);
        }
    }

    #[test]
    fn thermal_camp_heat_respects_open_door_radius_floor_and_extinguishing() {
        let media = nec_game::find_media_dir().expect("thermal fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let source = (10755, 9413, 0);
        let neighbor = (10756, 9413, 0);
        assert!(game.heat_line_clear(source, neighbor));
        let camp = Campfire {
            id: 201,
            fuel: 72.0,
            lit: true,
            update: game.world_age,
            flame: None,
            flame_started: None,
        };
        game.commit_camp(source, Some(camp.clone()), &[]).unwrap();
        assert_eq!(
            game.local_fire_heat([10755, 9413, 0], 5.0, -5.0),
            (20.0, 20.0)
        );
        assert_eq!(
            game.local_fire_heat([10756, 9413, 0], 5.0, -5.0),
            (12.5, 7.5)
        );
        assert_eq!(
            game.local_fire_heat([10757, 9413, 0], 5.0, -5.0),
            (5.0, -5.0)
        );
        assert_eq!(
            game.local_fire_heat([10755, 9413, 1], 5.0, -5.0),
            (5.0, -5.0)
        );

        // IsoCell.getHeatSourceHighestTemperature compares each candidate
        // against the same ambient. Neither traversal order nor a second
        // nearby source should raise the maximum or cool a warmer baseline.
        game.commit_camp(neighbor, Some(Campfire { id: 203, ..camp.clone() }), &[])
            .unwrap();
        for x in [10755, 10756] {
            assert_eq!(game.local_fire_heat([x, 9413, 0], 5.0, -5.0), (20.0, 20.0));
            assert_eq!(game.local_fire_heat([x, 9413, 0], 42.0, 5.0), (42.0, 20.0));
        }
        game.commit_camp(neighbor, None, &[]).unwrap();
        assert_eq!(game.local_fire_heat([10756, 9413, 0], 5.0, -5.0), (12.5, 7.5));

        let sprite = data
            .world
            .tiles()
            .sprite_id("walls_exterior_house_01_4")
            .unwrap();
        let door = |open| Object {
            id: 202,
            name: "Door".into(),
            sprite,
            health: 100,
            max_health: 100,
            form: Form::Thumpable {
                materials: Default::default(),
                north: false,
                frame: false,
                door: true,
                open,
                open_sprite: Some(sprite),
                lock_key: -1,
                lock_code: 0,
                padlocked: false, entity_build: None, finish: None,
                container: false,
            },
        };
        game.commit_topology(neighbor, vec![door(false)], &[], Vec::new())
            .unwrap();
        assert_eq!(
            game.local_fire_heat([10756, 9413, 0], 5.0, -5.0),
            (5.0, -5.0)
        );
        game.commit_topology(neighbor, vec![door(true)], &[], Vec::new())
            .unwrap();
        assert_eq!(
            game.local_fire_heat([10756, 9413, 0], 5.0, -5.0),
            (12.5, 7.5)
        );
        game.commit_camp(source, Some(Campfire { lit: false, ..camp }), &[])
            .unwrap();
        assert_eq!(
            game.local_fire_heat([10756, 9413, 0], 5.0, -5.0),
            (5.0, -5.0)
        );
    }

    #[test]
    fn construction_menu_campfire_commits_stones_and_native_global_object() {
        use nec_proto::services::{put_f32, put_i32, put_utf};

        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Client/media");
        if !media.is_dir() {
            return;
        }
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.prepare_character(1, "camper", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let indoor = (10_638, 10_267, 0);
        game.positions.insert(1, (10_637.5, 10_267.5, 0.0));
        assert!(game.site(indoor).unwrap().room.is_some());
        assert!(game.can_build_campfire(1, indoor));
        game.positions.insert(1, (10_760.5, 9_423.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let stone = game.inventory.catalog().lookup("Base.Stone2").unwrap();
        for _ in 0..3 {
            let id = game.inventory.allocate_container_id();
            let item = game.inventory.build_item(stone, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
        }

        let mut body = vec![1, 1, 0, 0];
        for value in [10_760.0, 9_423.0, 0.0] {
            put_f32(&mut body, value);
        }
        body.extend([0, 0, 0]); // west and no legacy sprite
        put_i32(&mut body, 3);
        for (key, value) in [("Type", "ISBuildIsoEntity"), ("Name", "Campfire")] {
            body.push(1);
            put_utf(&mut body, key);
            body.push(1);
            put_utf(&mut body, value);
        }
        body.push(1);
        put_utf(&mut body, "Arguments");
        body.push(4);
        put_i32(&mut body, 2);
        body.push(1);
        put_utf(&mut body, "objectInfo");
        body.push(18);
        put_utf(&mut body, "Campfire");
        body.push(1);
        put_utf(&mut body, "nSprite");
        body.push(2);
        body.extend(1_f64.to_be_bytes());
        game.on_build_action(1, &body);
        let accepted = game
            .outbox
            .iter()
            .find(|packet| packet.kind == PacketType::BuildAction && packet.payload.starts_with(&[1, 2]))
            .expect("the stock campfire construction request was accepted");
        let duration = u64::from_be_bytes(accepted.payload[4..12].try_into().unwrap());
        assert_eq!(duration, 4000);
        assert_eq!(game.action_metabolic_target(1), 6.0);
        assert_eq!(game.action_metabolic_target(2), 0.0);
        game.skew_ms = duration;
        game.tick();
        assert_eq!(game.action_metabolic_target(1), 0.0);

        let at = (10_760, 9_423, 0);
        let camp = &game.fires.campfires[&at];
        assert!(!camp.lit);
        assert_eq!(camp.fuel, 0.0);
        let container = game.inventory.built_contents(camp.id).unwrap();
        assert_eq!(
            (&*container.kind, container.capacity, container.explored),
            ("campfire", 15, true)
        );
        assert!(container.items.is_empty());
        assert!(game.inventory.items_in(&bag).unwrap().is_empty());
        assert!(game.inventory.store().get(&storage(CAMP, at)).is_some());
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::GlobalObjects && packet.payload[0] == 3));
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::BuildAction && packet.payload[..2] == [1, 3]));

        let twig = game.inventory.catalog().lookup("Base.Twigs").unwrap();
        let id = game.inventory.allocate_container_id();
        let item = game.inventory.build_item(twig, id).unwrap();
        game.inventory.insert_item(&bag, item).unwrap();
        let mut fuel = vec![2, 1, 0, 0];
        put_utf(&mut fuel, "ISAddFuelAction");
        put_utf(&mut fuel, "");
        put_i32(&mut fuel, 3);
        fuel.push(1);
        put_utf(&mut fuel, "campfire");
        fuel.push(3);
        table::write_save_numbers(
            &[("x", f64::from(at.0)), ("y", f64::from(at.1)), ("z", 0.0)],
            &mut fuel,
        );
        fuel.push(1);
        put_utf(&mut fuel, "item");
        fuel.extend_from_slice(&[6, 7, 0, 0]);
        put_i32(&mut fuel, id);
        fuel.push(1);
        put_utf(&mut fuel, "fuelAmt");
        fuel.push(2);
        fuel.extend_from_slice(&999_f64.to_be_bytes()); // the server derives fuel from the item
        game.outbox.clear();
        game.on_net_timed_action("127.0.0.1:16261".parse().unwrap(), 1, &fuel);
        game.skew_ms = 7_000;
        game.tick();

        let camp = &game.fires.campfires[&at];
        assert!((camp.fuel - 8.0).abs() < 1e-6);
        assert!(game.inventory.items_in(&bag).unwrap().is_empty());
        let mut expected = Vec::new();
        table::write_save(&camp.fields(), &mut expected);
        let mod_data = game
            .outbox
            .iter()
            .find(|packet| packet.kind == PacketType::ObjectModData)
            .unwrap();
        let mut read = Reader::new(&mod_data.payload);
        assert_eq!(read.u8().unwrap(), 1);
        assert_eq!(
            read.i16().unwrap(),
            game.site(at).unwrap().sprites.len() as i16
        );
        assert_eq!(
            (read.i32().unwrap(), read.i32().unwrap(), read.u8().unwrap()),
            (at.0, at.1, 0)
        );
        assert!(read.bool().unwrap());
        assert_eq!(read.rest(), expected);
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::GlobalObjects && packet.payload[0] == 5));

        let mut lit = game.fires.campfires[&at].clone();
        lit.lit = true;
        game.outbox.clear();
        game.commit_camp(at, Some(lit), &[]).unwrap();
        let id = game.fires.campfires[&at].flame.unwrap();
        let rows = game.objects_on_site(at);
        let flame = rows.iter().find(|row| row.id == id).unwrap();
        let Form::Fixture { class, body, .. } = &flame.form else {
            panic!("expected permanent IsoFire")
        };
        assert_eq!(*class, 32);
        assert_eq!(i32::from_be_bytes(body[8..12].try_into().unwrap()), -1);
        assert_eq!(&body[36..39], &[1, 2, 0]);
        assert!(game.outbox.iter().any(|packet| {
            packet.kind == PacketType::AddItemToMap && packet.payload.get(1) == Some(&32)
        }));
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::UpdateItemSprite));
        game.fires.campfires.clear();
        game.load_fires("").unwrap();
        assert_eq!(game.fires.campfires[&at].flame, Some(id));
        game.outbox.clear();
        let mut stop = vec![3, 1, 0, 0];
        put_utf(&mut stop, "ISPutOutCampfireAction");
        put_utf(&mut stop, "");
        put_i32(&mut stop, 1);
        stop.push(1);
        put_utf(&mut stop, "campfire");
        stop.push(3);
        table::write_save_numbers(
            &[("x", f64::from(at.0)), ("y", f64::from(at.1)), ("z", 0.0)],
            &mut stop,
        );
        game.on_net_timed_action("127.0.0.1:16261".parse().unwrap(), 1, &stop);
        assert!(game.outbox.iter().any(|packet| {
            packet.kind == PacketType::NetTimedAction
                && packet.payload.ends_with(&1200_i64.to_be_bytes())
        }));
        game.skew_ms += 2000;
        game.tick();
        assert!(game.fires.campfires[&at].flame.is_none());
        assert!(!game.objects_on_site(at).iter().any(|row| row.id == id));
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::RemoveItemFromSquare));
    }

    #[test]
    fn stock_brush_clock_preserves_legacy_ticks_and_fractional_rebases() {
        let mut flame: Flame = serde_json::from_str(
            r#"{"id":7,"started":2.0,"last_update":2.1,"life":500,"energy":100,"smoke":false,"spread":false}"#,
        )
        .unwrap();
        let start = 2.125;
        flame.checkpoint(start, 75.0 * 90.0);
        assert_eq!(flame.running_ticks(start), 112);
        let next = start + 12.25 / 6750.0;
        let mut split = flame.clone();
        split.checkpoint(next, 6750.0);
        let decoded: Flame = serde_json::from_slice(&serde_json::to_vec(&split).unwrap()).unwrap();
        let later = next + 24.50 / 6750.0;
        assert_eq!(flame.running_ticks(later), 149);
        assert_eq!(decoded.running_ticks(later), 149);
        split.checkpoint(later, 75.0 * 60.0);
        assert_eq!(split.running_ticks(later), 149);
        assert_eq!(split.running_ticks(later + 50.75 / 4500.0), 200);
        assert_eq!(split.spread_attempts(200), Some((189, 189)));
        split.spread_checked_through = 189;
        assert_eq!(split.spread_attempts(500), Some((279, 369)));
        split.spread_delay = 0;
        assert_eq!(split.spread_attempts(500), None);
    }

    #[test]
    fn fire_tick_does_not_duplicate_owner_zombie_damage() {
        let mut game = crate::game::tests::game();
        let mut zombie = nec_proto::zombie::ZombiePacket::new(7, 10.5, 10.5);
        zombie.health = 1000;
        zombie.boolean_variables = Some(1 << 6);
        game.zombies.insert(zombie);
        game.test_brush_contact((10, 10, 0), false);
        game.world_age += 0.03;
        game.tick_fires(4500);
        assert!(game.live_flame_contact((10, 10, 0)));
        assert_eq!(game.zombies.health(7), Some(1.0));
    }

    #[test]
    fn saved_fire_keeps_live_layout_and_ages_without_reset_on_snapshot() {
        let fire = Flame {
            id: 1,
            started: 1.0,
            last_update: 1.0,
            life: 500,
            energy: 100,
            smoke: false,
            spread: false,
            clock: None,
            spread_delay: 90,
            spread_checked_through: 0,
            ignition_energy: None,
        };
        let wire = fire.live_packet((12, 13, 0), true);
        assert_eq!(wire.len(), 30);
        let mut r = Reader::new(&wire);
        assert_eq!(
            [r.f32().unwrap(), r.f32().unwrap(), r.f32().unwrap()],
            [12.0, 13.0, 0.0]
        );
        assert_eq!(r.i32().unwrap(), 100);
        assert!(r.bool().unwrap());
        assert_eq!(r.i32().unwrap(), 500);
        assert!(!r.bool().unwrap());
        let restored: Flame = serde_json::from_slice(&serde_json::to_vec(&fire).unwrap()).unwrap();
        let decode = |flame: &Flame, age| {
            let row = flame.object(age, -1).unwrap();
            let Form::Fixture {
                class: 32, body, ..
            } = row.form
            else {
                panic!("expected fire object")
            };
            let mut read = Reader::new(&body);
            let values: [i32; 9] = std::array::from_fn(|_| read.i32().unwrap());
            let flags = [read.u8().unwrap(), read.u8().unwrap(), read.u8().unwrap()];
            assert_eq!(read.i64().unwrap(), -1);
            read.finish().unwrap();
            (values, flags)
        };
        assert_eq!(
            decode(&restored, 1.0),
            ([500, 90, -1, 100, 100, 100, 2, 90, 0], [0, 4, 0])
        );
        assert_eq!(
            decode(&restored, 1.0625),
            ([444, 90, -1, 44, 100, 100, 2, 90, 56], [0, 4, 0])
        );
        assert_eq!(
            decode(&restored, 1.25),
            ([275, 90, 1, 75, 100, 100, 2, 54, 225], [0, 4, 0])
        );
        assert_eq!(decode(&restored, 1.5).0[..5], [50, 90, 4, 50, 100]);
        let smoke = Flame {
            smoke: true,
            ..restored
        };
        assert_eq!(
            decode(&smoke, 1.0),
            ([500, 0, 3, 125, 125, 100, 0, 0, 0], [0, 4, 1])
        );
        assert!(smoke.object(2.0, -1).is_none());
    }

    #[test]
    fn trap_smoke_refresh_retries_failed_save_and_reloads() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 17));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.load_fires("FireSpread=false").unwrap();
        let at = (10755,9411,0);
        assert!(game.ignite(at,true,100,true));
        let old = game.fires.flames[&at].clone();
        game.world_age += 0.001;
        fail();
        assert!(game.refresh_trap_smoke(at).is_err());
        assert_eq!(game.fires.flames[&at].started,old.started);
        assert_eq!(game.refresh_trap_smoke_area((at.0,at.1,1),5).unwrap(),0);
        assert_eq!(game.refresh_trap_smoke_area((at.0+10,at.1,0),5).unwrap(),0);
        assert_eq!(game.refresh_trap_smoke_area(at,5).unwrap(),1);
        let refreshed = game.fires.flames[&at].clone();
        assert_eq!(refreshed.id,old.id);
        assert_eq!(refreshed.energy,40);
        assert!((160..=599).contains(&refreshed.life));
        assert_eq!(refreshed.started,game.world_age);
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.load_fires("FireSpread=false").unwrap();
        assert_eq!(game.fires.flames[&at].life,refreshed.life);
        assert_eq!(game.fires.flames[&at].started,refreshed.started);
        assert!(!game.refresh_trap_smoke((10756,9411,0)).unwrap());
        game.fires.flames.get_mut(&at).unwrap().smoke = false;
        assert!(!game.refresh_trap_smoke(at).unwrap());
    }

    #[test]
    fn natural_smoke_expiry_preserves_peer_lifetime_but_extinguishing_sends_stop() {
        let assets=Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data=nec_game::GameData::load(&assets,"Muldraugh, KY").unwrap();
        let (store,fail)=nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game=Game::new(data.inventory(store,17));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.load_fires("FireSpread=false").unwrap();
        let at=(10755,9411,0);
        game.positions.insert(1,(10757.5,9413.5,0.0));
        assert!(game.ignite(at,true,40,true));
        let flame=game.fires.flames[&at].clone();
        game.world_age=flame.started+f64::from(flame.life+1)/game.brush_ticks_per_hour();
        game.outbox.clear();
        fail();
        assert!(game.advance_brush_lifecycle(at,None).is_err());
        assert!(game.fires.flames.contains_key(&at));
        assert!(game.inventory.store().get(&storage(FIRE,at)).is_some());
        assert!(game.outbox.is_empty());
        game.advance_brush_lifecycle(at,None).unwrap();
        assert!(!game.fires.flames.contains_key(&at));
        assert!(game.inventory.store().get(&storage(FIRE,at)).is_none());
        assert!(!game.outbox.iter().any(|out|out.kind==PacketType::StopFire));
        assert!(game.ignite(at,true,40,true));
        game.outbox.clear();
        game.positions.insert(1,(at.0 as f32+0.5,at.1 as f32+0.5,at.2 as f32));
        game.commit_removed_flames(&[at],&[],Vec::new(),true).unwrap();
        assert_eq!(game.outbox.iter().filter(|out|out.kind==PacketType::StopFire).count(),1);
    }

    #[test]
    fn fire_brush_square_stop_is_authorized_atomic_and_observer_only() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(
            Box::new(nec_persist::MemoryStore::new()),
        );
        let mut game = Game::new(data.inventory(store, 17));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.load_fires("FireSpread=false").unwrap();
        game.setup_m7_options("FireSpread=false", None, None).unwrap();
        let login = nec_proto::Login {
            username: "brushuser".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(1);
        let at = (10644, 9462, 0);
        // GridSquare in edit27 fbrush frame 349.
        let packet = [0, 0x46, 0x26, 0x50, 0, 0x46, 0x13, 0xd8, 0, 0, 0, 0, 0];
        let near = (10641.0, 9463.0, 0.0);
        game.positions.insert(1, near);
        game.positions.insert(2, near);
        game.positions.insert(3, (10760.0, 9463.0, 0.0));
        assert!(game.ignite(at, true, 100, true));
        game.on_stop_fire(1, &packet);
        assert!(game.fires.flames.contains_key(&at));
        game.console_command("setrole brushuser admin");
        game.outbox.clear();
        game.on_stop_fire(1, &packet[..12]);
        game.on_stop_fire(1, &[packet.as_slice(), &[1]].concat());
        game.positions.insert(1, (10660.0, 9463.0, 0.0));
        game.on_stop_fire(1, &packet);
        game.positions.insert(1, near);
        fail();
        game.on_stop_fire(1, &packet);
        assert!(game.fires.flames.contains_key(&at));
        assert!(game.inventory.store().get(&storage(FIRE, at)).is_some());
        assert!(!game.outbox.iter().any(|e| e.kind == PacketType::StopFire));
        game.on_stop_fire(1, &packet);
        game.on_stop_fire(1, &packet);
        assert!(!game.fires.flames.contains_key(&at));
        assert!(game.inventory.store().get(&storage(FIRE, at)).is_none());
        let mut stops = game.outbox.iter().filter(|e| e.kind == PacketType::StopFire);
        let event = stops.next().unwrap();
        assert!(matches!(event.target, Target::Player(2)));
        assert_eq!(event.payload, packet);
        assert!(stops.next().is_none());
    }

    #[test]
    fn brush_explosion_requires_permission_and_reloads_burnt_eligible_squares() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-brush-area-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let open = || {
            let store = nec_persist::SqliteStore::open(&path).unwrap();
            let mut game = Game::new(data.inventory(Box::new(store), 17));
            game.set_world(data.world.clone());
            game.load_topology(Some(&assets)).unwrap();
            game.load_fires("FireSpread=false").unwrap();
            game
        };
        let mut game = open();
        game.setup_m7_options("FireSpread=false", None, None).unwrap();
        let login = nec_proto::Login {
            username: "brushuser".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(1);
        let cmd = Command {
            slot: 0, module: "object".into(), verb: "addExplosionOnSquare".into(),
            args: [("x", 10755.), ("y", 9411.), ("z", 0.)].into_iter()
                .map(|(k, v)| (Value::Text(k.into()), Value::Number(v))).collect(),
        };
        game.positions.insert(1, (10755.5, 9412.5, 0.));
        game.on_fire_command(1, &cmd);
        assert!(game.fires.flames.is_empty());
        game.console_command("setrole brushuser admin");
        assert!(game.has_capability(1, "UseBrushToolManager"));
        let mut expected = HashSet::new();
        for x in 10753..=10757 {
            for y in 9409..=9413 {
                for z in 0..=1 {
                    if game.brush_fire_allowed((x, y, z), false, true) {
                        expected.insert((x, y, z));
                    }
                }
            }
        }
        assert!(expected.contains(&(10755, 9411, 0)));
        game.on_fire_command(1, &cmd);
        assert_eq!(game.fires.flames.keys().copied().collect::<HashSet<_>>(), expected);
        drop(game);
        let game = open();
        assert_eq!(game.fires.flames.keys().copied().collect::<HashSet<_>>(), expected);
        for at in expected {
            assert!(game.fires.burnt.contains_key(&at));
            assert!(!game.fires.flames[&at].smoke);
        }
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn late_chunk_uses_current_brush_life_and_retires_expiry_before_shifting_objects() {
        use nec_game::fixtures::store_with_failure_injection;
        use nec_persist::SqliteStore;
        use nec_proto::map_object::ObjectBody;

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let path =
            std::env::temp_dir().join(format!("necrod-cold-brush-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, 17));
            game.set_world(data.world.clone());
            game.load_topology(Some(&assets)).unwrap();
            game.load_fires("FireSpread=false").unwrap();
            (game, fail)
        };
        let (mut game, _) = open();
        let at: At = (10_755, 9_411, 0);
        let (wx, wy) = (at.0.div_euclid(8), at.1.div_euclid(8));
        let base = game.site(at).unwrap().sprites.len();
        game.positions.insert(1, (10_755.5, 9_412.5, 0.0));
        assert!(game.ignite(at, false, 100, true));
        let start = game.world_age;
        let rate = game.brush_ticks_per_hour();
        let original = game.fires.flames[&at].clone();
        let next_id = game.next_object_id().unwrap();
        let mut rows = game.objects_on_site(at);
        // Emulate a legacy cached topology body. Chunk publication must use the Flame row.
        let Form::Fixture { body, .. } = &mut rows[0].form else {
            unreachable!()
        };
        body[8..12].copy_from_slice(&0_i32.to_be_bytes());
        body[39..47].copy_from_slice(&7_200_000_i64.to_be_bytes());
        let following = game
            .map
            .as_ref()
            .unwrap()
            .tiles()
            .sprite_id("floors_burnt_01_1")
            .unwrap();
        rows.push(Object {
            id: next_id,
            name: "Following".into(),
            sprite: following,
            health: 1,
            max_health: 1,
            form: Form::Fixture {
                class: 0,
                special: false,
                header: 0,
                body: Vec::new(),
            },
        });
        game.commit_topology(at, rows, &[], vec![]).unwrap();
        game.world_age = start + 168.0 / rate;
        game.save_world_age();
        drop(game);

        let (mut reopened, fail) = open();
        reopened.positions.insert(1, (10_755.5, 9_412.5, 0.0));
        let terrain = data.world.chunk(wx, wy).unwrap();
        let now_cached = |game: &mut Game| {
            game.dynamic_chunk_objects(wx, wy, &terrain)
                .into_iter()
                .filter(|(pos, _, _)| {
                    (i32::from(pos.x), i32::from(pos.y), pos.z)
                        == (at.0.rem_euclid(8), at.1.rem_euclid(8), at.2)
                })
                .collect::<Vec<_>>()
        };
        reopened.prepare_chunk_fires(wx, wy).unwrap();
        let objects = now_cached(&mut reopened);
        let active: Vec<_> = objects
            .iter()
            .filter(|(_, _, body)| body.class_id() == 32)
            .collect();
        assert_eq!(active.len(), 1);
        let (pos, _, ObjectBody::Custom { body, .. }) = active[0] else {
            unreachable!()
        };
        assert_eq!(pos.index, base);
        let int = |at| i32::from_be_bytes(body[at..at + 4].try_into().unwrap());
        assert_eq!(int(0), 332);
        assert_eq!(int(8), 0);
        assert_eq!(int(12), 32);
        assert_eq!(int(20), original.energy);
        assert_eq!(i64::from_be_bytes(body[39..47].try_into().unwrap()), -1);
        assert!(objects
            .iter()
            .any(|(pos, sprite, _)| pos.index == base + 1 && *sprite == following));
        assert!(!reopened
            .outbox
            .iter()
            .any(|out| out.kind == PacketType::StartFire));
        reopened.world_age = start + 225.0 / rate;
        let again = now_cached(&mut reopened);
        let (_, _, ObjectBody::Custom { body, .. }) = again
            .iter()
            .find(|(_, _, body)| body.class_id() == 32)
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(i32::from_be_bytes(body[..4].try_into().unwrap()), 275);
        assert_eq!(
            reopened.fires.flames[&at].running_ticks(reopened.world_age),
            225
        );

        reopened.world_age = start + 501.0 / rate;
        fail();
        assert!(reopened.prepare_chunk_fires(wx, wy).is_err());
        assert!(reopened.inventory.store().get(&storage(FIRE, at)).is_some());
        assert!(!reopened
            .outbox
            .iter()
            .any(|out| out.kind == PacketType::StopFire));
        reopened.prepare_chunk_fires(wx, wy).unwrap();
        assert!(!reopened.fires.flames.contains_key(&at));
        assert!(reopened.inventory.store().get(&storage(FIRE, at)).is_none());
        assert_eq!(
            reopened
                .outbox
                .iter()
                .filter(|out| out.kind == PacketType::StopFire)
                .count(),
            0
        );
        let after = now_cached(&mut reopened);
        assert!(!after.iter().any(|(_, _, body)| body.class_id() == 32));
        assert!(after
            .iter()
            .any(|(pos, sprite, _)| pos.index == base && *sprite == following));
        assert!(reopened.burnt_chunk_squares(wx, wy).contains(&(
            at.0.rem_euclid(8) as u8,
            at.1.rem_euclid(8) as u8,
            0
        )));
        drop(reopened);
        let (mut final_reload, _) = open();
        assert!(!now_cached(&mut final_reload)
            .iter()
            .any(|(_, _, body)| body.class_id() == 32));
        drop(final_reload);
        std::fs::remove_file(path).unwrap();
    }
}
