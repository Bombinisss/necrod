//! Dedicated AddVehicleCommand repairs the car and sets its current key.
use super::{sample, Game, Spawn, VehicleRules};

const USAGE: &str = "Usage: /addvehicle script [username or x,y,z]";
const INVALID: &str =
    "ERROR: I can not spawn the vehicle. Invalid position. Try to change position.";

fn coordinates(input: &str) -> Option<(f32, f32, f32)> {
    let mut fields = input.split(',');
    let mut value = || fields.next()?.parse::<f32>().ok().filter(|n| n.is_finite());
    let pos = (value()?, value()?, value()?);
    fields.next().is_none().then_some(pos)
}

impl Game {
    pub(in crate::game) fn add_vehicle_command(
        &mut self,
        caller: Option<i16>,
        line: &str,
    ) -> Option<String> {
        let line = line.trim().trim_start_matches('/');
        let verb = line.split_whitespace().next()?;
        if !verb.eq_ignore_ascii_case("addvehicle") {
            return None;
        }
        if let Some(id) = caller {
            if !self.has_capability(id, "ManipulateVehicle") {
                let actor = self.names.get(&id)?;
                let command = if line.len() > 4096 { verb } else { line };
                return Some(format!(
                    "Player \"{actor}\" has not right to execute \"{command}\" command"
                ));
            }
        }
        let args = nec_game::commands::split_words(line);
        if !(2..=3).contains(&args.len()) || line.matches('"').count() % 2 != 0 {
            return Some(USAGE.into());
        }
        let name = &args[1];
        let content = self.vehicles.content.clone();
        let Some(script) = content
            .scripts
            .get(name)
            .or_else(|| content.scripts.get(&format!("Base.{name}")))
        else {
            return Some(format!("Unknown vehicle script \"{name}\""));
        };
        let pos = match args.get(2) {
            Some(coord) if coord.contains(',') => {
                let Some(pos) = coordinates(coord) else {
                    return Some(USAGE.into());
                };
                pos
            }
            Some(user) => {
                let Some(&pos) = self
                    .service_player(user)
                    .and_then(|id| self.positions.get(&id))
                else {
                    return Some(format!("User \"{user}\" not found"));
                };
                pos
            }
            None => {
                let Some(&pos) = caller.and_then(|id| self.positions.get(&id)) else {
                    return Some("Pass a username or coordinate".into());
                };
                pos
            }
        };
        let [x, y, z] = [pos.0, pos.1, pos.2].map(|n| n.floor() as i32);
        if z > 0 {
            return Some("Z coordinate must be 0 for now".into());
        }
        let loaded = |x: i32, y: i32| {
            self.vehicles
                .loaded
                .values()
                .any(|set| set.contains(&(x.div_euclid(8), y.div_euclid(8))))
        };
        if !loaded(x, y) || i8::try_from(z).is_err() || self.site((x, y, z)).is_none() {
            return Some(format!("Invalid location {x},{y},{z}"));
        }
        // Stock validates the square under the offset vehicle center separately.
        let (sx, sy) = (x.saturating_sub(1), y.saturating_sub(1));
        if !loaded(sx, sy)
            || self
                .site((sx, sy, z))
                .is_none_or(|sq| sq.room.is_some() && !content.in_parking_area(sx, sy, z))
        {
            return Some(INVALID.into());
        }
        let Some(id) = self.vehicles.last_durable.checked_add(1) else {
            return Some(INVALID.into());
        };
        if self.vehicles.last_runtime == i16::MAX {
            return Some(INVALID.into());
        }
        let spawn = Spawn {
            key: format!("command:{id}"),
            position: [x as f32 - 1.0, y as f32 - 0.1, z as f32],
            script: script.name.clone(),
            facing_east: false,
        };
        // Full tank and pristine parts regardless of the natural spawn settings.
        let mut rng = nec_game::loot::Rng::new(
            self.zombie_seed ^ (id as u64).wrapping_mul(0x9e3779b97f4a7c15),
        );
        let mut writes = Vec::new();
        // AddVehicleCommand assigns the requested square, not the offset center.
        let Ok(script) = self.spawn_script(&content, script, (x, y), &mut rng, &mut writes) else {
            return Some("Could not save vehicle.".into());
        };
        let mut saved = sample(
            &spawn,
            id,
            script,
            &mut self.inventory,
            VehicleRules {
                easy: true,
                ..self.vehicles.rules
            },
            Some(&mut rng),
        );
        saved.engine_quality = 100;
        // Stock addToWorld rolls locks and tries a normal key before the
        // command sets its own current key, repairs and unlocks only the driver.
        super::fire_crew::zone_car::create_locks(&mut saved, script, self.vehicles.rules, &mut rng);
        let mut scene = crate::game::outdoor::Outdoor::default();
        scene.level = z as i8;
        if self.scene_car_cargo(&mut saved, script, None, None, false, 0, 70,
            &mut scene, &mut rng, &mut writes).is_err()
        {
            return Some("Could not save vehicle.".into());
        }
        let Ok(key) = self.create_vehicle_key(&saved) else {
            return Some(INVALID.into());
        };
        saved.ignition = Some(key.into_bytes());
        for part in saved.parts.values_mut() {
            part.lock_broken = false;
        }
        if let Some(door) = script.passengers.first()
            .and_then(|seat| script.passenger_access.get(seat))
            .and_then(|access| access.door.as_ref())
            .and_then(|name| saved.parts.get_mut(name))
        {
            door.door_locked = false;
        }
        let Ok(write) = saved.write() else {
            return Some(INVALID.into());
        };
        writes.push(write);
        if scene.commit_vehicle(self, writes).is_err() {
            return Some("Could not save vehicle.".into());
        }
        // The script and runtime ID were checked before the durable write.
        self.vehicles
            .add(saved, &mut self.inventory)
            .expect("preflighted command vehicle");
        self.vehicles.last_durable = id;
        Some("Vehicle spawned".into())
    }
}
