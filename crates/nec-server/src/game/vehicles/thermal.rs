use super::{vehicle_has_battery_charge, Game, PartState};
use nec_game::{loot::Rng, vehicle_content::ThermalUpdate};
use nec_proto::{
    table::{self, Command, Value},
    vehicle,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(super) struct Cabin {
    heater_on: bool,
    target: f64,
    engine: f64,
    temperature: f64,
    windows: f64,
}

// Vehicles.Update.Engine and .Heater independently accumulate elapsed
// minutes. Only a change during the current part update resets its clock.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SyncClocks {
    engine: f64,
    heater: f64,
}

fn publish_part(clock: &mut f64, minutes: f64, before: f64, after: f64) -> bool {
    *clock += minutes;
    if *clock > 2.0 && temperature_changed(before, after) {
        *clock = 0.0;
        true
    } else {
        false
    }
}

// Vehicles.Update.GasTank runs on the part clock, not the physics stream.
// The network gear is the enum ordinal. Reverse, neutral and first use
// indexes -1, 0 and 1 in the Lua calculation.
fn fuel_per_minute(
    script: &nec_game::vehicle_content::Script,
    quality: u8,
    heater: bool,
    motion: &vehicle::Physics,
    multiplier: f64,
) -> f64 {
    let quality = 1.0 + (100.0 - f64::from(quality)) / 200.0;
    let rate = if heater { 85_000.0 } else { 90_000.0 } / quality;
    let speed = f64::from(motion.speed_kmh);
    let (speed_factor, rate) = if speed.floor() > 0.0 {
        let mass = 1.0 + (1_000.0 - f64::from(script.mass)).abs() / 300.0;
        let gear = f64::from(motion.transmission) - 1.0;
        let shift = f64::from(script.speed) / f64::from(script.gear_count.max(1)) * 0.71 * gear;
        let factor = (shift - speed) * 350.0;
        (
            if factor == 1.0 {
                300.0
            } else {
                factor.max(800.0)
            },
            rate / mass,
        )
    } else {
        (300.0, rate * 2.0)
    };
    let rpm = if motion.engine_speed > 0.0 {
        motion.engine_speed
    } else {
        script.engine_idle_speed
    };
    speed_factor / rate * multiplier * (f64::from(rpm) / 2_500.0)
}

fn fuel_sync(before: f32, after: f32) -> bool {
    let scale = if after < 0.5 { 100.0 } else { 10.0 };
    (before == 0.0) != (after == 0.0)
        || (before == 1.0) != (after == 1.0)
        || (f64::from(before) * scale).round() != (f64::from(after) * scale).round()
}

impl Cabin {
    pub(super) fn shut_off_heater(&mut self) -> bool {
        std::mem::take(&mut self.heater_on)
    }

    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(super) fn temperature_delta(self) -> f32 {
        self.temperature as f32 + self.windows as f32
    }

    pub(super) fn mod_data(self, name: &str) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        match name {
            "Engine" => table::write_save_numbers(&[("temperature", self.engine)], &mut out),
            "Heater" => table::write_save(
                &vec![
                    (Value::Text("active".into()), Value::Bool(self.heater_on)),
                    (
                        Value::Text("temperature".into()),
                        Value::Number(self.target),
                    ),
                ],
                &mut out,
            ),
            "PassengerCompartment" => table::write_save_numbers(
                &[
                    ("temperature", self.temperature),
                    ("windowtemperature", self.windows),
                ],
                &mut out,
            ),
            _ => return None,
        }
        Some(out)
    }

    fn advance_engine(&mut self, minutes: f64, running: bool, door: Option<&PartState>, roll: u32) {
        if running {
            let maximum = door.map_or(100.0, |door| {
                if door.item.is_none() {
                    200.0
                } else {
                    100.0 + f64::from(100 - door.condition) / 3.0
                }
            });
            self.engine = (self.engine + f64::from(roll) * minutes).min(maximum);
        } else {
            self.engine = (self.engine - 2.0 * minutes).max(0.0);
        }
    }

    fn advance_heater(&mut self, minutes: f64, running: bool) {
        if self.heater_on && running && self.engine > 30.0 {
            let step = (0.5 + (self.engine / 100.0).min(0.7)) * minutes;
            if self.target > 0.0 && self.temperature <= self.target {
                self.temperature = (self.temperature + step).min(self.target);
                return;
            }
            if self.target < 0.0 && self.temperature >= self.target {
                self.temperature = (self.temperature - step).max(self.target);
                return;
            }
        }
        let magnitude = (self.temperature.abs() - 0.1 * minutes).max(0.0);
        self.temperature = magnitude.copysign(self.temperature);
    }

    fn advance_windows(&mut self, minutes: f64, open: usize, room: bool) {
        if open > 0 {
            let step = 0.1 * open as f64 * minutes;
            self.temperature = (self.temperature - step).max(if room { 0.0 } else { -5.0 });
            self.windows = (self.windows - step).max(0.0);
        } else if self.heater_on {
            self.windows = (self.windows - 0.1 * minutes).max(0.0);
        } else {
            self.windows = (self.windows + 0.1 * minutes).min(5.0);
        }
    }
}

impl Game {
    // VehicleCommands accepts the occupant's own vehicle, including passengers.
    // Never let a command choose a different car, or add equipment by sending a mode.
    pub(super) fn vehicle_lightbar_command(&mut self, actor: i16, command: &Command, now: i64) {
        let Some(mode) = command.integer("mode") else {
            return;
        };
        let Some((&id, car)) = self
            .vehicles
            .live
            .iter()
            .find(|(_, car)| car.seat(actor).is_some())
        else {
            return;
        };
        if !self.vehicle_access(actor, id, false)
            || !self.vehicles.content.scripts[&car.saved.script].lightbar
        {
            return;
        }
        let mut saved = car.saved.clone();
        let mode = if saved
            .parts
            .get("lightbar")
            .is_some_and(|p| p.condition <= 0)
        {
            0
        } else {
            mode.clamp(0, 3) as u8
        };
        if command.verb == "setLightbarSirenMode" {
            saved.siren = mode;
            saved.siren_started = Some(self.world_age);
        } else {
            if saved.lightbar == mode {
                return;
            }
            saved.lightbar = mode;
        }
        let Ok(write) = saved.write() else { return };
        if self.inventory.store_mut().commit(&[write]).is_ok() {
            self.vehicles
                .live
                .get_mut(&id)
                .expect("occupied vehicle")
                .saved = saved;
            self.broadcast_vehicle_delta(id, vehicle::SOUNDS, now, None);
        }
    }

    pub(super) fn vehicle_heater_command(&mut self, actor: i16, command: &Command, now: i64) {
        let (Some(Value::Bool(on)), Some(target @ -25..=25)) =
            (Value::get(&command.args, "on"), command.integer("temp"))
        else {
            return;
        };
        let Some((&id, car)) = self
            .vehicles
            .live
            .iter()
            .find(|(_, car)| car.seat(actor).is_some())
        else {
            return;
        };
        if !self.vehicle_access(actor, id, false) {
            return;
        }
        let Some(part) = self.vehicles.content.scripts[&car.saved.script]
            .parts
            .iter()
            .position(|part| part.name == "Heater" && car.saved.parts.contains_key(&part.name))
        else {
            return;
        };

        let mut saved = car.saved.clone();
        saved.cabin.heater_on = *on;
        saved.cabin.target = f64::from(target);
        let Ok(write) = saved.write() else { return };
        if self.inventory.store_mut().commit(&[write]).is_ok() {
            self.vehicles
                .live
                .get_mut(&id)
                .expect("occupied vehicle")
                .saved = saved;
            self.broadcast_vehicle_delta(id, vehicle::PART_DATA, now, Some(part));
        }
    }

    pub(in crate::game) fn advance_vehicle_cabins(&mut self) {
        let hour = self.world_age;
        let mut due = Vec::new();
        for (&id, car) in &mut self.vehicles.live {
            let cabin_active = car.engine || car.saved.cabin.engine > 0.0 || car.driver().is_some();
            let bar_active = car.saved.lightbar != 0 || car.saved.siren != 0;
            if !cabin_active && !bar_active && car.saved.alarm_started.is_none() && car.saved.active_headlights.is_empty() {
                continue;
            }
            if cabin_active {
                let last = car.last_cabin_update.get_or_insert(hour);
                *last = last.min(hour);
            }
            let script = &self.vehicles.content.scripts[&car.saved.script];
            let bar_broken = bar_active && (!script.lightbar
                || car.saved.parts.get("lightbar").is_some_and(|p| p.condition <= 0));
            let mut parts_due = Vec::new();
            let mut active_headlights = car.saved.active_headlights.clone();
            let powered = car.saved.headlights && vehicle_has_battery_charge(&car.saved);
            for (index, part) in script.parts.iter().enumerate() {
                let Some(update) = part.thermal_update else { continue };
                let alarm_bulb = car.saved.alarm_started.is_some()
                    && matches!(update, ThermalUpdate::Headlight);
                let bar_battery = bar_active && matches!(update, ThermalUpdate::Battery);
                if !cabin_active && !bar_battery && !alarm_bulb && !car.saved.active_headlights.contains(&part.name) {
                    continue;
                }
                if matches!(update, ThermalUpdate::Headlight) {
                    if powered && car.saved.parts.get(&part.name).is_some_and(|part| part.item.is_some()) {
                        active_headlights.insert(part.name.clone());
                    } else {
                        active_headlights.remove(&part.name);
                    }
                }
                let last = car.saved.thermal_part_updates.entry(part.name.clone()).or_insert(hour);
                *last = last.min(hour);
                let minutes = (hour - *last) * 60.0;
                if minutes >= 1.0 {
                    parts_due.push((index, minutes));
                }
            }
            if bar_broken || !parts_due.is_empty() || active_headlights != car.saved.active_headlights {
                due.push((id, cabin_active, parts_due, active_headlights, bar_broken));
            }
        }
        let mut updates = Vec::new();
        let mut writes = Vec::new();
        for (id, cabin_active, parts_due, active_headlights, bar_broken) in &due {
            let (id, cabin_active) = (*id, *cabin_active);
            let car = &self.vehicles.live[&id];
            let mut cabin = car.saved.cabin;
            let mut clocks = car.cabin_sync;
            let mut engine_changed = false;
            let mut heater_changed = false;
            let mut fuel_update = None;
            let script = &self.vehicles.content.scripts[&car.saved.script];
            let parts = &car.saved.parts;
            let battery = parts.get("Battery").and_then(super::installed_item);
            let catalog = self.inventory.catalog();
            let charge = battery.as_ref().and_then(|item| {
                let delta = catalog.info(item.registry_id())?.script.use_delta?;
                let uses = item.base_fields()?.uses?;
                Some((uses, delta))
            });
            let mut battery_uses = charge.map(|(uses, _)| uses);
            let mut publish_charge = false;
            let mut adjust_charge = |change: f64, twice: bool| {
                if let (Some(uses), Some((_, delta))) = (&mut battery_uses, charge) {
                    let current = f64::from(*uses as f32 * delta);
                    let changed = (current + change).max(0.0);
                    let changed = if twice { changed + change } else { changed };
                    // Each stock callback can request a sync. A full recharge
                    // followed by heater draw can hide the crossing in the net delta.
                    let changed = changed.clamp(0.0, 1.0);
                    publish_charge |= temperature_changed(current, changed);
                    *uses = (changed as f32 / delta).round() as i32;
                }
            };
            let mut saved = car.saved.clone();
            if *bar_broken {
                saved.lightbar = 0;
                saved.siren = 0;
            }
            for &(index, minutes) in parts_due {
                let part = &script.parts[index];
                saved.thermal_part_updates.insert(part.name.clone(), hour);
                if matches!(
                    part.thermal_update,
                    Some(ThermalUpdate::Engine | ThermalUpdate::Heater | ThermalUpdate::PassengerCompartment)
                ) {
                    saved.cabin_updated_at = Some(hour);
                }
                match part.thermal_update {
                    Some(ThermalUpdate::GasTank) if car.engine => {
                        let Some(tank) = saved.parts.get_mut(&part.name) else { continue };
                        let Some(amount) = tank.fuel.filter(|&n| n > 0.0 && tank.item.is_some()) else {
                            continue;
                        };
                        let rate = fuel_per_minute(
                            script, saved.engine_quality, cabin.heater_on,
                            &car.physics, self.vehicles.rules.consumption,
                        );
                        let leak = tank.condition < 70 && {
                            let seed = self.zombie_seed ^ (hour * 60.0) as u64
                                ^ (saved.durable as u64) << 32 ^ 0x7461_6e6b;
                            Rng::new(seed).below((tank.condition.max(0) as u32) * 2) == 0
                        };
                        let after = (f64::from(amount) - minutes * rate - if leak { 0.01 } else { 0.0 })
                            .max(0.0) as f32;
                        if after != amount {
                            tank.set_fuel(after);
                            if fuel_sync(amount, after) {
                                fuel_update = Some((index, after == 0.0));
                            }
                        }
                    }
                    Some(ThermalUpdate::Battery) => {
                        if car.engine {
                            adjust_charge(0.001 * minutes, false);
                        }
                        // Stock calls Vehicles.Update.Lightbar from the Battery callback.
                        let duration = self.vehicles.rules.siren_hours;
                        if saved.siren > 0 && duration > 0.0 {
                            let started = saved.siren_started.get_or_insert(hour);
                            *started = started.min(hour);
                            if *started + duration < hour {
                                saved.siren = 0;
                            }
                        }
                        if !car.engine && script.lightbar {
                            for mode in [saved.lightbar, saved.siren] {
                                if mode > 0 {
                                    adjust_charge(-0.000025 * minutes, true);
                                }
                            }
                        }
                    }
                    Some(ThermalUpdate::Headlight)
                        if !car.engine && active_headlights.contains(&part.name) =>
                    {
                        adjust_charge(-0.000025 * minutes, true);
                    }
                    Some(ThermalUpdate::Engine) if cabin_active => {
                        let seed = self.zombie_seed
                            ^ (hour * 60.0) as u64
                            ^ (car.saved.durable as u64) << 32;
                        let before = cabin.engine;
                        cabin.advance_engine(
                            minutes,
                            car.engine,
                            parts.get("EngineDoor"),
                            Rng::new(seed).below(3),
                        );
                        engine_changed = publish_part(&mut clocks.engine, minutes, before, cabin.engine);
                    }
                    Some(ThermalUpdate::Heater)
                        if cabin_active && parts.contains_key("PassengerCompartment")
                            && parts.contains_key("Engine") =>
                    {
                        let before = cabin.temperature;
                        cabin.advance_heater(minutes, car.engine);
                        heater_changed = publish_part(&mut clocks.heater, minutes, before, cabin.temperature);
                        if cabin.heater_on && car.engine {
                            // VehicleUtils.chargeBattery applies the draw at both clamps.
                            adjust_charge(-0.000035 * minutes, true);
                        }
                    }
                    Some(ThermalUpdate::PassengerCompartment)
                        if cabin_active && parts.contains_key("Heater") =>
                    {
                        let open = script
                            .parts
                            .iter()
                            .filter(|part| {
                                part.window
                                    && parts.get(&part.name).is_some_and(|part| part.window_open)
                            })
                            .count();
                        let [x, y, z] = car.tile();
                        let room = open > 0
                            && self
                                .site((x, y, z))
                                .is_some_and(|square| square.room.is_some());
                        cabin.advance_windows(minutes, open, room);
                    }
                    _ => {}
                }
            }
            let battery_change = charge.zip(battery_uses).and_then(|((previous, delta), uses)| {
                if previous == uses {
                    return None;
                }
                let item = catalog.with_item_uses(battery.as_ref()?, uses)?;
                Some((item, publish_charge.then_some(uses as f32 * delta)))
            });
            saved.cabin = cabin;
            let lights_changed = saved.active_headlights != *active_headlights;
            saved.active_headlights.clone_from(active_headlights);
            let mut battery_sync = None;
            if let Some((item, publish)) = battery_change {
                saved.parts.get_mut("Battery").expect("installed battery").item =
                    Some(item.into_bytes());
                battery_sync = publish.and_then(|charge| {
                    let index = script.parts.iter().position(|part| part.name == "Battery")?;
                    Some(vehicle::part_used_delta(id, car.physics.position, index as u8, charge))
                });
            }
            let Ok(write) = saved.write() else { return };
            updates.push((id, saved, battery_sync, lights_changed, clocks, engine_changed, heater_changed, fuel_update));
            writes.push(write);
        }
        if !writes.is_empty() && self.inventory.store_mut().commit(&writes).is_err() {
            return;
        }
        let now = crate::server_nanos() / 1_000_000;
        let mut changed = Vec::new();
        for (id, saved, battery_sync, lights_changed, clocks, engine_changed, heater_changed, fuel_update) in updates {
            let car = self.vehicles.live.get_mut(&id).expect("heated vehicle");
            let sounds_changed = saved.siren != car.saved.siren || saved.lightbar != car.saved.lightbar;
            car.saved = saved;
            car.cabin_sync = clocks;
            car.last_cabin_update = car.saved.cabin_updated_at;
            if engine_changed || heater_changed {
                let script = &self.vehicles.content.scripts[&car.saved.script];
                for (index, part) in script.parts.iter().enumerate() {
                    if (engine_changed && part.name == "Engine")
                        || (heater_changed && part.name == "PassengerCompartment")
                    {
                        changed.push((id, index));
                    }
                }
            }
            if let Some((index, empty)) = fuel_update {
                if empty {
                    car.engine = false;
                }
                let mask = vehicle::PART_DATA | if empty { vehicle::ENGINE } else { 0 };
                self.broadcast_vehicle_delta(id, mask, now, Some(index));
            }
            if sounds_changed {
                self.broadcast_vehicle_delta(id, vehicle::SOUNDS, now, None);
            }
            if let Some(packet) = battery_sync {
                self.vehicle_broadcast(id, None, nec_proto::PacketType::VehicleUpdate, &packet);
            }
            if lights_changed {
                self.broadcast_vehicle_delta(id, vehicle::LIGHTS, now, None);
            }
        }
        for (id, part) in changed {
            self.broadcast_vehicle_delta(id, vehicle::PART_DATA, now, Some(part));
        }
    }
}

fn temperature_changed(previous: f64, next: f64) -> bool {
    (previous == 0.0) != (next == 0.0)
        || (previous == 1.0) != (next == 1.0)
        || (previous * 100.0).round() != (next * 100.0).round()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gas_tank_uses_installed_gear_index_idle_load_and_wire_thresholds() {
        let game = crate::game::vehicles::tests::installed_vehicle(
            "Base.CarLightsPolice",
            Box::new(nec_persist::MemoryStore::new()),
        );
        let script = &game.vehicles.content.scripts["Base.CarLightsPolice"];
        assert_eq!(
            (script.mass, script.speed, script.gear_count),
            (800.0, 100.0, 4)
        );
        assert!(script
            .parts
            .iter()
            .any(|part| matches!(part.thermal_update, Some(ThermalUpdate::GasTank))));
        let mut frame = game.vehicles.live[&1].physics.clone();
        frame.engine_speed = 2_500.0;
        frame.transmission = 2;
        let check = |got: f64, expected: f64| {
            assert!((got - expected).abs() < 1e-10, "{got} vs {expected}")
        };
        for speed in [0.0, 0.99, -10.0] {
            frame.speed_kmh = speed;
            check(
                fuel_per_minute(script, 60, false, &frame, 1.0),
                300.0 * 1.2 / 180_000.0,
            );
            check(
                fuel_per_minute(script, 60, true, &frame, 5.0),
                300.0 * 1.2 * 5.0 / 170_000.0,
            );
        }
        frame.speed_kmh = 10.0;
        check(
            fuel_per_minute(script, 60, false, &frame, 1.0),
            (17.75 - 10.0) * 350.0 * 2.0 / 90_000.0,
        );
        frame.transmission = 3;
        frame.engine_speed = 1_250.0;
        check(
            fuel_per_minute(script, 60, true, &frame, 2.0),
            (35.50 - 10.0) * 350.0 * 2.0 / 85_000.0,
        );
        frame.speed_kmh = 70.0;
        check(
            fuel_per_minute(script, 60, false, &frame, 1.0),
            800.0 / 90_000.0,
        );
        check(fuel_per_minute(script, 60, false, &frame, 0.0), 0.0);
        assert!(fuel_sync(1.0, 0.999));
        assert!(!fuel_sync(2.011, 2.01));
        assert!(fuel_sync(0.401, 0.391));
        assert!(fuel_sync(0.001, 0.0));
    }

    #[test]
    fn gas_tank_commits_elapsed_draw_once_and_never_charges_a_stopped_car() {
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = crate::game::vehicles::tests::stock_vehicle_game_with_store(store);
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.engine = true;
        car.physics.engine_speed = 750.0;
        car.saved.engine_quality = 100;
        let tank = car.saved.parts.get_mut("GasTank").unwrap();
        tank.condition = 100;
        tank.set_fuel(1.0);
        let amount = |g: &Game| g.vehicles.live[&1].saved.parts["GasTank"].fuel.unwrap();
        game.world_age = 10.0;
        game.advance_vehicle_cabins();
        game.vehicles.rules.consumption = 0.0;
        game.world_age += 1.0 / 12.0;
        game.advance_vehicle_cabins();
        assert_eq!(amount(&game), 1.0);
        game.vehicles.rules.consumption = 100.0;
        let start = game.world_age;
        game.world_age = start + 0.99 / 60.0;
        game.advance_vehicle_cabins();
        assert_eq!(amount(&game), 1.0);
        game.world_age = start + 0.125;
        game.outbox.clear();
        fail();
        game.advance_vehicle_cabins();
        assert_eq!(amount(&game), 1.0);
        assert!(game.outbox.is_empty());
        game.advance_vehicle_cabins();
        assert_eq!(amount(&game), 0.625);
        game.advance_vehicle_cabins();
        assert_eq!(amount(&game), 0.625);
        game.world_age += 0.25;
        game.outbox.clear();
        game.advance_vehicle_cabins();
        assert_eq!(amount(&game), 0.0);
        assert!(!game.vehicles.live[&1].engine);
        assert!(game
            .outbox
            .iter()
            .any(|m| m.kind == nec_proto::PacketType::VehicleUpdate
                && i16::from_be_bytes(m.payload[14..16].try_into().unwrap())
                    == vehicle::PART_DATA | vehicle::ENGINE));
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.parts.get_mut("GasTank").unwrap().set_fuel(3.0);
        car.seats[0] = 1;
        game.world_age += 1.0;
        game.advance_vehicle_cabins();
        assert_eq!(amount(&game), 3.0);
        // Bad-tank leaks are independent of the consumption multiplier.
        let car = game.vehicles.live.get_mut(&1).unwrap();
        car.saved.parts.get_mut("GasTank").unwrap().condition = 0;
        car.engine = true;
        game.vehicles.rules.consumption = 0.0;
        game.world_age += 1.0;
        game.advance_vehicle_cabins();
        assert_eq!(amount(&game), 2.99);
    }

    #[test]
    fn lightbar_occupants_power_noise_shutoff_and_rollback_use_the_same_modes() {
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game =
            crate::game::vehicles::tests::installed_vehicle("Base.CarLightsPolice", store);
        let mode = |g: &Game| {
            let state = &g.vehicles.live[&1].saved;
            (state.lightbar, state.siren, state.siren_started)
        };
        let charge = |g: &Game| {
            crate::game::vehicles::installed_item(&g.vehicles.live[&1].saved.parts["Battery"])
                .unwrap()
                .base_fields()
                .unwrap()
                .uses
                .unwrap()
        };
        let command = |g: &mut Game, verb: &str, value: f64| {
            g.on_vehicle_command(
                1,
                &Command {
                    slot: 0,
                    module: "vehicle".into(),
                    verb: verb.into(),
                    args: vec![(Value::Text("mode".into()), Value::Number(value))],
                },
                200,
            );
        };
        let siren = "setLightbarSirenMode";
        let lights = "setLightbarLightsMode";
        assert!(game.vehicles.content.scripts["Base.CarLightsPolice"].lightbar);
        assert!(!game.vehicles.content.scripts["Base.CarNormal"].lightbar);
        game.world_age = 8.0;
        game.outbox.clear();
        command(&mut game, siren, 1.0);
        assert_eq!(mode(&game), (0, 0, None));
        game.vehicles.live.get_mut(&1).unwrap().seats[1] = 1;
        fail();
        command(&mut game, siren, 1.0);
        assert_eq!(mode(&game), (0, 0, None));
        assert!(game.outbox.is_empty());
        command(&mut game, siren, 4.0);
        command(&mut game, lights, 2.0);
        assert_eq!(mode(&game), (2, 3, Some(8.0)));
        assert!(game
            .outbox
            .iter()
            .any(|m| m.kind == nec_proto::PacketType::VehicleUpdate
                && i16::from_be_bytes(m.payload[14..16].try_into().unwrap()) == vehicle::SOUNDS
                && m.payload[19..21] == [2, 3]));
        game.vehicles.live.get_mut(&1).unwrap().seats[1] = -1;
        game.advance_vehicle_cabins();
        let initial = charge(&game);
        let noise = |g: &mut Game, now| {
            g.outbox.clear();
            g.tick_vehicle_audio(now);
            g.outbox
                .iter()
                .filter(|m| m.kind == nec_proto::PacketType::WorldSoundPacket)
                .map(|m| {
                    let b = &m.payload;
                    assert_eq!(&b[29..33], &[0, 1, 1, 1]);
                    (
                        i32::from_be_bytes(b[12..16].try_into().unwrap()),
                        i32::from_be_bytes(b[16..20].try_into().unwrap()),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(noise(&mut game, 1_000), [(100, 60)]);
        assert!(noise(&mut game, 1_999).is_empty());
        game.vehicles.rules.siren_attracts = false;
        assert!(noise(&mut game, 2_000).is_empty());
        assert!(game.siren_sounding(&game.vehicles.live[&1]));
        game.vehicles.rules.siren_attracts = true;
        let item = game
            .vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("Battery")
            .unwrap()
            .item
            .take();
        assert!(noise(&mut game, 3_000).is_empty());
        assert!(!game.siren_sounding(&game.vehicles.live[&1]));
        game.vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("Battery")
            .unwrap()
            .item = item;
        assert_eq!(noise(&mut game, 4_000), [(100, 60)]);
        game.world_age = 8.25;
        game.advance_vehicle_cabins();
        assert_eq!(mode(&game), (2, 3, Some(8.0)));
        assert!(charge(&game) < initial);
        game.vehicles.rules.siren_hours = 0.5;
        game.world_age = 8.5;
        game.advance_vehicle_cabins();
        assert_eq!(mode(&game), (2, 3, Some(8.0)));
        game.world_age = 8.55;
        game.outbox.clear();
        fail();
        game.advance_vehicle_cabins();
        assert_eq!(mode(&game), (2, 3, Some(8.0)));
        assert!(game.outbox.is_empty());
        game.advance_vehicle_cabins();
        assert_eq!(mode(&game), (2, 0, Some(8.0)));
        assert!(noise(&mut game, 5_000).is_empty());
        game.vehicles.live.get_mut(&1).unwrap().seats[0] = 1;
        command(&mut game, siren, 2.0);
        game.world_age = 7.0;
        game.advance_vehicle_cabins();
        game.world_age = 7.05;
        game.advance_vehicle_cabins();
        assert_eq!(mode(&game), (2, 2, Some(7.05)));
        game.vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("lightbar")
            .unwrap()
            .condition = 0;
        game.advance_vehicle_cabins();
        command(&mut game, siren, 1.0);
        assert_eq!(mode(&game), (0, 0, Some(7.05)));
    }

    #[test]
    fn heater_can_publish_one_update_after_an_engine_sample() {
        let mut clocks = SyncClocks::default();
        for (before, after) in [(27.0, 28.0), (28.0, 29.0)] {
            assert!(!publish_part(&mut clocks.engine, 1.0, before, after));
            assert!(!publish_part(&mut clocks.heater, 1.0, 0.0, 0.0));
        }
        assert!(publish_part(&mut clocks.engine, 1.0, 29.0, 30.0));
        assert!(!publish_part(&mut clocks.heater, 1.0, 0.0, 0.0));
        assert!(!publish_part(&mut clocks.engine, 1.0, 30.0, 31.0));
        assert!(publish_part(&mut clocks.heater, 1.0, 0.0, 0.81));
        assert_eq!(clocks.engine, 1.0);
        assert_eq!(clocks.heater, 0.0);
    }
}
