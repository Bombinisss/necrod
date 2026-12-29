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
            if !cabin_active && car.saved.alarm_started.is_none() && car.saved.active_headlights.is_empty() {
                continue;
            }
            if cabin_active {
                let last = car.last_cabin_update.get_or_insert(hour);
                *last = last.min(hour);
            }
            let script = &self.vehicles.content.scripts[&car.saved.script];
            let mut parts_due = Vec::new();
            let mut active_headlights = car.saved.active_headlights.clone();
            let powered = car.saved.headlights && vehicle_has_battery_charge(&car.saved);
            for (index, part) in script.parts.iter().enumerate() {
                let Some(update) = part.thermal_update else { continue };
                let alarm_bulb = car.saved.alarm_started.is_some()
                    && matches!(update, ThermalUpdate::Headlight);
                if !cabin_active && !alarm_bulb && !car.saved.active_headlights.contains(&part.name) {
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
            if !parts_due.is_empty() || active_headlights != car.saved.active_headlights {
                due.push((id, cabin_active, parts_due, active_headlights));
            }
        }
        let mut updates = Vec::new();
        let mut writes = Vec::new();
        for (id, cabin_active, parts_due, active_headlights) in &due {
            let (id, cabin_active) = (*id, *cabin_active);
            let car = &self.vehicles.live[&id];
            let mut cabin = car.saved.cabin;
            let mut clocks = car.cabin_sync;
            let mut engine_changed = false;
            let mut heater_changed = false;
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
                    Some(ThermalUpdate::Battery) if car.engine => {
                        adjust_charge(0.001 * minutes, false);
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
            updates.push((id, saved, battery_sync, lights_changed, clocks, engine_changed, heater_changed));
            writes.push(write);
        }
        if !writes.is_empty() && self.inventory.store_mut().commit(&writes).is_err() {
            return;
        }
        let now = crate::server_nanos() / 1_000_000;
        let mut changed = Vec::new();
        for (id, saved, battery_sync, lights_changed, clocks, engine_changed, heater_changed) in updates {
            let car = self.vehicles.live.get_mut(&id).expect("heated vehicle");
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
