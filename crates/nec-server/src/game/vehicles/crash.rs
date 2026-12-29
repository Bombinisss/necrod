use super::{installed_item, Game, Physics, Saved};
use nec_game::body_damage::{BodyHealth, Part};
use nec_game::condition::{has_trait, random_unit};
use nec_game::loot::Rng;
use nec_game::vehicle_content::Script;
use nec_proto::table::{Command, Value};
use nec_proto::vehicle;
use std::collections::BTreeMap;

const PAIR_MS: i64 = 850;

#[derive(Clone, Copy)]
struct Impact {
    actor: i16,
    received: i64,
    before: f32,
    after: f32,
    amount_limit: f32,
    front: bool,
}

#[derive(Clone, Copy)]
struct Intent {
    actor: i16,
    received: i64,
    amount: f64,
    front: bool,
}

impl Intent {
    fn same_report(self, other: Self) -> bool {
        self.actor == other.actor && self.amount == other.amount && self.front == other.front
    }
}

#[derive(Default)]
pub(super) struct CrashPair {
    driver_sample: Option<i16>,
    impact: Option<Impact>,
    intent: Option<Intent>,
    consumed: Option<Intent>,
}

impl CrashPair {
    pub(super) fn expire(&mut self, now: i64) {
        if self.impact.is_some_and(|proof| !fresh(now, proof.received)) {
            self.impact = None;
        }
        if self.intent.is_some_and(|note| !fresh(now, note.received)) {
            self.intent = None;
        }
        if self.consumed.is_some_and(|note| !fresh(now, note.received)) {
            self.consumed = None;
        }
    }

    pub(super) fn note_motion(
        &mut self,
        actor: i16,
        before: &Physics,
        after: &Physics,
        distance: f32,
        now: i64,
    ) {
        self.expire(now);
        let same_driver = self.driver_sample.replace(actor) == Some(actor);
        if !same_driver
            || !fresh(after.time, before.time)
            || distance > 5.0
        {
            return;
        }
        let delta = (after.velocity[0] - before.velocity[0])
            .hypot(after.velocity[2] - before.velocity[2]);
        // A collision can send a driver back faster than they approached.
        // Require the horizontal velocity to corroborate a signed rebound.
        let rebound = before.speed_kmh * after.speed_kmh < 0.
            && before.velocity[0] * after.velocity[0] + before.velocity[2] * after.velocity[2] < 0.
            && delta > 1.;
        let loss = if rebound {
            (before.speed_kmh - after.speed_kmh).abs()
        } else {
            before.speed_kmh.abs() - after.speed_kmh.abs()
        };
        // Stock reports horizontal changes over 1 m/s, including slow parking
        // impacts. Require a matching speed drop for this lower range too.
        if loss < 12.0 && (loss <= 3.6 || delta <= 1.0) {
            return;
        }
        let mut amount_limit = (loss * 1.2).min(95.0);
        let speed_squared = |sample: &Physics| sample.velocity.iter().map(|v| v * v).sum::<f32>();
        if rebound {
            // BaseVehicle.update caps sharp speed increases at 6 m/s.
            // These are network samples rather than adjacent Bullet frames.
            let previous = speed_squared(before);
            let change = if speed_squared(after) > previous { delta.min(6.) } else { delta };
            let multiplier = if previous < 36. { 1. } else { 3. };
            amount_limit = amount_limit.min(change * multiplier);
        } else if loss < 12.0 && speed_squared(before) < 36.0 {
            amount_limit = amount_limit.min(delta);
        }
        if let Some(front) = impact_end(before, after) {
            self.impact = Some(Impact {
                actor,
                received: now,
                before: before.speed_kmh,
                after: after.speed_kmh,
                amount_limit,
                front,
            });
        }
    }

    fn note_intent(&mut self, intent: Intent) {
        self.expire(intent.received);
        if self.consumed.is_some_and(|spent| spent.same_report(intent)) {
            return;
        }
        // A repeated pending command must not extend its original deadline.
        if !self
            .intent
            .is_some_and(|waiting| waiting.same_report(intent))
        {
            self.intent = Some(intent);
        }
    }

    fn matched(&mut self, actor: i16, now: i64) -> Option<(Impact, Intent)> {
        self.expire(now);
        let (proof, intent) = (self.impact?, self.intent?);
        if proof.actor != actor || intent.actor != actor || proof.front != intent.front {
            self.intent = None;
            return None;
        }
        Some((proof, intent))
    }

    fn finish(&mut self, mut intent: Intent, now: i64) {
        intent.received = now;
        self.consumed = Some(intent);
        self.impact = None;
        self.intent = None;
    }
}

#[test]
fn moving_cars_rebound_even_when_the_forward_driver_gains_speed() {
    // G07, stock then Necrod. The reports fall between 150 ms physics
    // samples. Retain the signed speeds and longitudinal velocity, with
    // the straight north/south lane projected onto the forward axis.
    let sample = |time, speed_kmh, vz| Physics {
        id: 1,
        time,
        force: 0.,
        position: [0.; 3],
        quaternion: [0., 0., 0., 1.],
        velocity: [0., 0., vz],
        engine_speed: 0.,
        throttle: 0.,
        transmission: 0,
        wheels: Vec::new(),
        speed_kmh,
    };
    for (incoming, outgoing, vz, next_vz, amount, front) in [
        (22.687, -31.216, 6.336, -8.517, 21.542, true),
        (-26.549, 12.611, -7.360, 3.443, 18.654, false),
        (22.754, -35.495, 6.355, -9.702, 9.867, true),
        (-26.883, 16.255, -7.453, 4.370, 11.625, false),
    ] {
        let before = sample(100, incoming, vz);
        let after = sample(250, outgoing, next_vz);
        let report = Intent { actor: 1, received: 160, amount, front };
        let mut pair = CrashPair::default();
        pair.note_motion(1, &before, &before, 0., 100);
        pair.note_intent(report);
        pair.note_motion(1, &before, &after, 0.9, 250);
        let (proof, note) = pair.matched(1, 250).expect("two moving drivers");
        assert_eq!(proof.front, front);
        if front {
            assert_eq!(proof.amount_limit, 18.0);
        } else {
            assert!(f64::from(proof.amount_limit) >= amount);
        }
        pair.finish(note, 250);
        pair.note_intent(report);
        assert!(pair.matched(1, 260).is_none());
    }
    let before = sample(100, 23., 6.4);
    for after in [sample(250, -35., 7.), sample(250, 35., -9.), sample(250, 35., 9.)] {
        let mut pair = CrashPair::default();
        pair.note_motion(1, &before, &before, 0., 100);
        pair.note_motion(1, &before, &after, 0.9, 250);
        assert!(pair.impact.is_none());
    }
}

#[test]
fn native_low_speed_crash_pairs_across_the_report() {
    // CarNormal into a parked car. Driver snapshots around client command 511.
    let decode = |hex: &str| {
        let bytes: Vec<_> = (0..hex.len()).step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        Physics::decode(&bytes).unwrap()
    };
    let before = decode(concat!(
        "00010000000000031dd444468bf5462881a24613cd2f3e88b425bb920bf23ce4f2ed",
        "3a75d8b63f7fe5b83e17519f3db2d548403aea98450bc0013f800000030004000000",
        "00428853243f8000003ea03679000000004288c13d3f8000003e9f1d340000000042",
        "8852ee3f8000003e940185000000004288c0403f8000003e92e84141279e2d",
    ));
    let after = decode(concat!(
        "00010000000000031e6044528a78462881b74613cd853e88bfb9bb8eaaa23c80122e",
        "bb165a313f7ff7323ce570563df4c1f43d9bc775451000013f800000030004000000",
        "0042890bae3f8000003e9dda640000000042894d713f8000003ea10ba80000000042",
        "890b763f8000003e9217cd0000000042894c723f8000003e9549103e87e8ee",
    ));
    assert!(before.speed_kmh < 12.0 && after.speed_kmh.abs() < 1.0);
    let intent = Intent { actor: 1, received: 200, amount: f64::from_bits(0x3ff80bfa60000000), front: true };
    let mut pair = CrashPair::default();
    pair.note_motion(1, &before, &before, 0.0, 100);
    pair.note_intent(intent);
    assert!(pair.matched(1, 200).is_none());
    pair.note_motion(1, &before, &after, 0.34, 240);
    let (proof, report) = pair.matched(1, 240).expect("native crash");
    assert!(proof.front);
    assert!((2.8..2.9).contains(&proof.amount_limit));
    pair.finish(report, 240);
    pair.note_intent(intent);
    assert!(pair.matched(1, 250).is_none());

    // A speedometer-only dip, a turn at constant speed or a gentle stop
    // must not provide the extra low-speed corroboration.
    for (speed, velocity) in [
        (after.speed_kmh, before.velocity),
        (before.speed_kmh, after.velocity),
        (before.speed_kmh - 3.5, after.velocity),
        (after.speed_kmh, [before.velocity[0], 0.0, before.velocity[2] - 1.0]),
    ] {
        let mut sample = after.clone();
        sample.velocity = velocity;
        sample.speed_kmh = speed;
        let mut pair = CrashPair::default();
        pair.note_motion(1, &before, &before, 0.0, 100);
        pair.note_motion(1, &before, &sample, 0.34, 240);
        pair.note_intent(intent);
        assert!(pair.matched(1, 240).is_none());
    }
}

fn fresh(now: i64, received: i64) -> bool {
    (0..=PAIR_MS).contains(&now.saturating_sub(received))
}

fn impact_end(before: &Physics, after: &Physics) -> Option<bool> {
    // Stock getForwardVector reads column 2 of Bullet's transform basis.
    let [x, y, z, w] = after.quaternion;
    let length = after.quaternion.iter().map(|v| v * v).sum::<f32>();
    let forward_x = 2.0 * (x * z + y * w) / length;
    let forward_z = 1.0 - 2.0 * (x * x + y * y) / length;
    let dx = after.velocity[0] - before.velocity[0];
    let dz = after.velocity[2] - before.velocity[2];
    if dx.hypot(dz) >= 0.25 {
        let dot = forward_x * dx + forward_z * dz;
        return (dot.abs() >= 0.25).then_some(dot < 0.0);
    }
    // An axial speedometer drop can corroborate an ordinary coast when
    // the two snapshots have no useful horizontal velocity change.
    (before.speed_kmh.signum() == after.speed_kmh.signum() || after.speed_kmh == 0.0)
        .then_some(before.speed_kmh > 0.0)
}

impl Game {
    pub(super) fn vehicle_crash(&mut self, actor: i16, id: i16, command: &Command, now: i64) {
        let (Some(Value::Number(amount)), Some(Value::Bool(front))) = (
            Value::get(&command.args, "amount"),
            Value::get(&command.args, "front"),
        ) else {
            return;
        };
        if !amount.is_finite() || *amount <= 0.0 || !self.crash_driver(actor, id) {
            return;
        }
        if let Some(car) = self.vehicles.live.get_mut(&id) {
            car.crash.note_intent(Intent {
                actor,
                received: now,
                amount: *amount,
                front: *front,
            });
        }
        self.try_vehicle_crash(actor, id, now);
    }

    pub(in crate::game) fn invalidate_vehicle_crash(&mut self, player: i16) {
        for vehicle in self.vehicles.live.values_mut() {
            if vehicle.driver() == Some(player) {
                vehicle.crash = CrashPair::default();
            }
        }
    }

    fn crash_driver(&self, actor: i16, id: i16) -> bool {
        self.slots.contains_key(&actor)
            && self.positions.contains_key(&actor)
            && !self.dead.contains(&actor)
            && !self.pending_player_deaths.contains_key(&actor)
            && self.vehicles.knows(actor, id)
            && self.vehicles.live.get(&id).and_then(super::Live::driver) == Some(actor)
    }

    pub(super) fn try_vehicle_crash(&mut self, actor: i16, id: i16, now: i64) {
        if !self.crash_driver(actor, id) {
            return;
        }
        let car = self.vehicles.live.get_mut(&id).expect("validated vehicle");
        let Some((proof, intent)) = car.crash.matched(actor, now) else {
            return;
        };
        let amount = intent
            .amount
            .min(f64::from(proof.amount_limit)) as f32;
        let towed = car.saved.towing.as_ref()
            .and_then(|edge| self.vehicles.ids.get(&edge.to).copied())
            .filter(|&other| self.vehicles.live[&other].towed_by == Some(id));
        let level = self.sandbox.car_damage_on_impact.clamp(1, 5);
        let divisor = [1.9, 1.6, 1.3, 1.1, 0.9][usize::from(level - 1)];
        let mut writes = Vec::new();
        let mut injuries = Vec::new();
        let mut updates = Vec::new();
        let mut cargo = Vec::new();
        let mut rng = Rng::new(
            proof.received as u64
                ^ u64::from(id as u16).rotate_left(24)
                ^ u64::from(actor as u16).rotate_left(48),
        );
        // BaseVehicle.crash passes its scaled amount to the attached car.
        // Each car applies its own divisor, window count and seat protection.
        for (vehicle_id, amount) in std::iter::once((id, amount))
            .chain(towed.map(|other| (other, amount / divisor)))
        {
            let car = &self.vehicles.live[&vehicle_id];
            let mut saved = car.saved.clone();
            let script = &self.vehicles.content.scripts[&saved.script];
            let mut changed = BTreeMap::new();
            if !self.player_god_mode(car.driver().unwrap_or(actor)) {
                let scaled = amount / divisor;
                let damage = if proof.front {
                    scaled
                } else {
                    scaled / divisor
                } as i32;
                damage_vehicle(
                    &mut saved,
                    script,
                    proof.front,
                    damage,
                    &mut rng,
                    &mut changed,
                );
            }
            let Ok(vehicle_write) = saved.write() else {
                return;
            };
            writes.push(vehicle_write);
            if self.sandbox.player_damage_from_crash {
                // BaseVehicle counts damaged windows after applying the part rolls.
                let broken = script.parts.iter().filter(|part| {
                    part.window && saved.parts.get(&part.name).is_some_and(|p| p.condition < 15)
                }).count() as u32;
                for occupant in car.seats.iter().copied().filter(|&occupant| {
                    occupant >= 0
                        && !self.dead.contains(&occupant)
                        && !self.pending_player_deaths.contains_key(&occupant)
                        && !self.player_god_mode(occupant)
                }) {
                    let Some(mut body) = self.bodies.get(&occupant).cloned() else {
                        continue;
                    };
                    let fractures = damage_occupant(
                        &mut body,
                        amount,
                        script.damage_protection.unwrap_or(1.0),
                        self.sandbox.injury_severity,
                        self.sandbox.bone_fracture,
                        broken,
                        &mut rng,
                    );
                    let Some(write) = self.profile_write(occupant, &body) else {
                        // Keep the impact pending until every affected profile can commit.
                        return;
                    };
                    writes.push(write);
                    injuries.push((occupant, body, fractures));
                }
            }
            if script.animal_capacity > 0.0 {
                let Ok(injured) = self.stage_trailer_crash(
                    saved.durable, amount / divisor, proof.front, &mut writes,
                ) else {
                    return;
                };
                cargo.extend(injured);
            }
            updates.push((vehicle_id, saved, changed));
        }
        if !self.commit_collision_parts(
            updates.iter().map(|(_, saved, changed)| (saved, changed)),
            writes,
        ) {
            return;
        }
        self.vehicles.live.get_mut(&id).unwrap().crash.finish(intent, now);
        for (id, saved, changed) in updates {
            let car = self.vehicles.live.get_mut(&id).expect("validated vehicle");
            car.saved = saved;
            let was_running = car.engine;
            if car
                .saved
                .parts
                .get("Engine")
                .is_some_and(|part| part.condition <= 0)
            {
                car.engine = false;
            }
            let stopped = was_running && !car.engine;
            for (part, mask) in changed {
                self.broadcast_vehicle_delta(id, mask, now, Some(part));
            }
            if stopped {
                self.broadcast_vehicle_delta(id, vehicle::ENGINE, now, None);
            }
        }
        self.publish_trailer_crash(cargo);
        for (occupant, body, fractures) in injuries {
            for _ in 0..fractures {
                self.emit_character_audio(occupant, "FirstAidFracture");
            }
            let fatal = body.overall() <= 0.0;
            self.bodies.insert(occupant, body);
            if fatal {
                self.kill_player_by(occupant, (-1, 0), 0.0);
            } else {
                self.sync_injury(occupant);
            }
        }
        eprintln!(
            "m8: vehicle {id} crash by {actor}: accepted {:.2}â†’{:.2} km/h, {} amount {amount:.3}, {} first",
            proof.before, proof.after, if proof.front { "front" } else { "rear" },
            if proof.received <= intent.received { "physics" } else { "command" }
        );
    }
}

fn range(rng: &mut Rng, low: i32, high: i32) -> i32 {
    low + rng.below((high - low).max(0) as u32) as i32
}

fn damage_vehicle(
    vehicle: &mut Saved,
    script: &Script,
    front: bool,
    damage: i32,
    rng: &mut Rng,
    changed: &mut BTreeMap<usize, i16>,
) {
    let side = usize::from(!front);
    vehicle.condition[side] = (vehicle.condition[side] - damage).max(0);
    if front {
        damage_installed(
            vehicle,
            script,
            changed,
            "EngineDoor",
            range(rng, (damage - 5).max(1), damage + 5),
        );
        if vehicle
            .parts
            .get("EngineDoor")
            .is_none_or(|door| installed_item(door).is_none() || door.condition < 25)
        {
            damage_part(
                vehicle,
                script,
                changed,
                "Engine",
                range(rng, (damage - 3).max(1), damage + 3),
            );
        }
        damage_installed(
            vehicle,
            script,
            changed,
            "Windshield",
            range(rng, (damage - 5).max(1), damage + 5),
        );
    } else {
        for name in ["TruckBed", "DoorRear", "TrunkDoor"] {
            damage_installed(
                vehicle,
                script,
                changed,
                name,
                range(rng, (damage - 5).max(1), damage + 5),
            );
        }
        damage_installed(vehicle, script, changed, "WindshieldRear", damage);
    }
    let (door_groups, lights) = if front {
        (
            [
                ["DoorFrontLeft", "WindowFrontLeft"],
                ["DoorFrontRight", "WindowFrontRight"],
            ],
            ["HeadlightLeft", "HeadlightRight"],
        )
    } else {
        (
            [
                ["DoorRearLeft", "WindowRearLeft"],
                ["DoorRearRight", "WindowRearRight"],
            ],
            ["HeadlightRearLeft", "HeadlightRearRight"],
        )
    };
    for names in door_groups {
        if rng.below(4) == 0 {
            for name in names {
                damage_installed(
                    vehicle,
                    script,
                    changed,
                    name,
                    range(rng, (damage - 5).max(1), damage + 5),
                );
            }
        }
    }
    for name in lights {
        if (rng.below(20) as i32) < damage {
            damage_installed(vehicle, script, changed, name, damage);
        }
    }
    if !front && (rng.below(20) as i32) < damage {
        damage_installed(
            vehicle,
            script,
            changed,
            "Muffler",
            range(rng, (damage - 5).max(1), damage + 5),
        );
    }
}

fn damage_installed(
    vehicle: &mut Saved,
    script: &Script,
    changed: &mut BTreeMap<usize, i16>,
    name: &str,
    amount: i32,
) {
    if vehicle.parts.get(name).and_then(installed_item).is_some() {
        damage_part(vehicle, script, changed, name, amount);
    }
}

pub(super) fn pedestrian_bodywork(
    vehicle: &mut Saved,
    script: &Script,
    changed: &mut BTreeMap<usize, i16>,
    end: usize,
    damage: i32,
    rng: &mut Rng,
) {
    let front = end == 0;
    let primary: &[&str] = if front {
        &["EngineDoor"]
    } else {
        &["TruckBed", "DoorRear", "TrunkDoor"]
    };
    let low = (damage - 10).max(1);
    for &name in primary {
        if vehicle.parts.get(name).and_then(installed_item).is_some() {
            let amount = low + rng.below((damage + 3 - low) as u32) as i32;
            damage_part(vehicle, script, changed, name, amount);
        }
    }
    if front
        && vehicle.parts.get("EngineDoor").is_some_and(|part| {
            part.condition <= 0 || installed_item(part).is_none()
        })
        && rng.below(4) == 0
    {
        damage_part(vehicle, script, changed, "Engine", 2 + rng.below(2) as i32);
    }
    let glass = if front { "Windshield" } else { "WindshieldRear" };
    if damage > 12 && vehicle.parts.get(glass).and_then(installed_item).is_some() {
        let amount = if front {
            low + rng.below((damage + 3 - low) as u32) as i32
        } else {
            damage
        };
        damage_part(vehicle, script, changed, glass, amount);
    }
    if rng.below(5) < damage as u32 {
        let tires = if front {
            ["TireFrontLeft", "TireFrontRight"]
        } else {
            ["TireRearLeft", "TireRearRight"]
        };
        let tire = tires[rng.below(2) as usize];
        if vehicle.parts.get(tire).and_then(installed_item).is_some() {
            damage_part(vehicle, script, changed, tire, 1 + rng.below(2) as i32);
        }
    }
    let lights = if front {
        ["HeadlightLeft", "HeadlightRight"]
    } else {
        ["HeadlightRearLeft", "HeadlightRearRight"]
    };
    for light in lights {
        if rng.below(7) < damage as u32 && vehicle.parts.get(light).and_then(installed_item).is_some() {
            damage_part(vehicle, script, changed, light, 1 + rng.below(3) as i32);
        }
    }
    if !front
        && rng.below(6) < damage as u32
        && vehicle.parts.get("GasTank").and_then(installed_item).is_some()
    {
        damage_part(vehicle, script, changed, "GasTank", 1 + rng.below(2) as i32);
    }
}

fn damage_part(
    vehicle: &mut Saved,
    script: &Script,
    changed: &mut BTreeMap<usize, i16>,
    name: &str,
    amount: i32,
) {
    let Some(index) = script.parts.iter().position(|part| part.name == name) else {
        return;
    };
    let Some(part) = vehicle.parts.get_mut(name) else {
        return;
    };
    if script.parts[index].window && part.window_open {
        return;
    }
    let condition = (part.condition - amount).max(0);
    if condition == part.condition {
        return;
    }
    part.condition = condition;
    let mut mask = vehicle::PART_CONDITION;
    let spec = &script.parts[index];
    if spec.window {
        mask |= vehicle::PART_WINDOW;
    }
    if let Some(mut item) = installed_item(part) {
        if condition == 0 && (spec.window || name.starts_with("Headlight")) {
            part.item = None;
            mask |= vehicle::PART_ITEM;
        } else if item.set_condition(condition as u8).is_some() {
            part.item = Some(item.into_bytes());
            mask |= vehicle::PART_ITEM;
        }
    }
    changed.insert(index, mask);
}

#[test]
fn crash_only_damages_closed_installed_side_windows() {
    let game = super::tests::stock_vehicle_game();
    let original = &game.vehicles.live[&1].saved;
    let script = &game.vehicles.content.scripts[&original.script];
    let name = "WindowFrontLeft";
    let index = script.parts.iter().position(|p| p.name == name).unwrap();
    let mut car = original.clone();
    let mut changes = BTreeMap::new();
    car.parts.get_mut(name).unwrap().window_open = true;
    damage_installed(&mut car, script, &mut changes, name, 100);
    assert!(changes.is_empty());
    assert_eq!(car.parts[name].condition, original.parts[name].condition);
    car.parts.get_mut(name).unwrap().window_open = false;
    damage_installed(&mut car, script, &mut changes, name, 1);
    assert_eq!(car.parts[name].condition, original.parts[name].condition - 1);
    assert_ne!(changes[&index] & vehicle::PART_WINDOW, 0);
    changes.clear();
    damage_installed(&mut car, script, &mut changes, name, 100);
    assert_eq!(car.parts[name].condition, 0);
    assert!(car.parts[name].item.is_none());
    assert_ne!(changes[&index] & vehicle::PART_ITEM, 0);
    changes.clear();
    damage_installed(&mut car, script, &mut changes, name, 100);
    assert!(changes.is_empty());
}

#[test]
fn severe_crashes_can_cause_secondary_injuries() {
    let mut outcomes = [false; 3];
    for seed in 1..=512 {
        let mut body = BodyHealth::default();
        damage_occupant(&mut body, 85.0, 1.0, 2, true, 0, &mut Rng::new(seed));
        for (i, part) in body.condition.body.parts.iter().enumerate() {
            if part.fracture_time > 0.0 {
                assert!(!matches!(Part::ALL[i], Part::Neck | Part::Groin));
                assert!((10.0..107.0).contains(&part.fracture_time));
                outcomes[0] = true;
            }
            if part.deep_wounded {
                assert!(part.bleeding && part.bleeding_time > 0.0);
                assert!((15.0..20.0).contains(&part.deep_wound_time));
                outcomes[1] = true;
            }
            if part.glass {
                assert!(i < 4 && part.deep_wounded);
                outcomes[2] = true;
            }
        }
    }
    assert_eq!(outcomes, [true; 3]);
}

#[test]
fn crash_injury_thresholds_use_adjusted_damage_and_window_count() {
    let mut scratches = [0; 2];
    let mut deep_without_fracture = false;
    for seed in 1..=512 {
        let mut body = BodyHealth::default();
        damage_occupant(&mut body, 85.0, 1.0, 2, false, 0, &mut Rng::new(seed));
        for part in &body.condition.body.parts {
            assert_eq!(part.fracture_time, 0.0);
            deep_without_fracture |= part.deep_wounded;
        }
        // Even a severe impact stays under 30 after both reductions.
        let mut protected = BodyHealth::default();
        damage_occupant(&mut protected, 85.0, 0.75, 1, true, 6, &mut Rng::new(seed));
        assert!(protected.condition.body.parts.iter().all(|p| {
            !p.scratched && !p.deep_wounded && p.fracture_time == 0.0
        }));
        // One part, 22.5..36 damage. Only window injuries can break skin.
        for (i, broken) in [0, 6].into_iter().enumerate() {
            let mut body = BodyHealth::default();
            damage_occupant(&mut body, 40.0, 1.0, 2, true, broken, &mut Rng::new(seed));
            if body.condition.body.parts.iter().any(|p| p.scratched || p.deep_wounded) {
                scratches[i] += 1;
            }
        }
    }
    assert!(deep_without_fracture);
    assert!(scratches[0] > 0 && scratches[1] > scratches[0], "{scratches:?}");
}

#[test]
fn crash_wound_duration_uses_healing_trait_and_injury_severity() {
    for (trait_id, scale, duration) in [
        ("base:fasthealer", 0.5, 5.5..7.5),
        ("base:slowhealer", 1.5, 30.0..48.0),
    ] {
        let mut body = BodyHealth::default();
        body.condition.traits.push(trait_id.into());
        crash_wound(&mut body, Part::Neck, scale, &mut Rng::new(42));
        let wound = body.part_mut(Part::Neck);
        assert!(duration.contains(&wound.deep_wound_time));
        assert!(wound.deep_wounded && wound.bleeding_time > 0.0);
    }
}

fn damage_occupant(
    body: &mut BodyHealth,
    amount: f32,
    protection: f32,
    injury_severity: u8,
    bone_fracture: bool,
    broken: u32,
    rng: &mut Rng,
) -> u8 {
    let mut fractures = 0;
    let count = if amount > 70.0 {
        range(rng, 2, 4)
    } else if amount > 40.0 {
        range(rng, 1, 3)
    } else {
        1
    };
    let (healer, severity) = injury_factors(body, injury_severity);
    for _ in 0..count {
        let part = Part::ALL[rng.below(Part::ALL.len() as u32) as usize];
        let loss = (amount - 15.0 + random_unit(rng) * 15.0).max(5.0);
        let damage = loss * healer * severity * protection * 0.9;
        body.add_damage(part, damage);
        if damage > 40.0 && rng.below(12) == 0 {
            crash_wound(body, part, severity, rng);
        } else if damage > 50.0 && rng.below(10) == 0 && bone_fracture {
            if matches!(part, Part::Neck | Part::Groin) {
                crash_wound(body, part, severity, rng);
            } else {
                fractures += fracture(body, part, damage, false, rng);
            }
        }
        if damage > 30.0 && rng.below(12u32.saturating_sub(broken).max(1)) == 0 {
            let arm = super::super::health::window_glass_wound(body, injury_severity, rng);
            if rng.below(5) == 0 {
                // Stock rolls the additional wound on the same hand or forearm.
                crash_wound(body, arm, severity, rng);
                body.part_mut(arm).glass = true;
            }
        }
    }
    fractures
}

fn injury_factors(body: &BodyHealth, injury_severity: u8) -> (f32, f32) {
    let healer = if has_trait(&body.condition, "fasthealer") {
        0.8
    } else if has_trait(&body.condition, "slowhealer") {
        1.2
    } else {
        1.0
    };
    let severity = match injury_severity {
        1 => 0.5,
        3 => 1.5,
        _ => 1.0,
    };
    (healer, severity)
}

#[test]
fn pedestrian_damage_levels_use_stock_body_rolls() {
    // At 15 m/s only extreme damage can reach a third body part.
    let impact = 10.0 * (13.0_f32 / 18.0).powi(2);
    for (level, multiplier, count) in [(1, 0.0, 0), (2, 0.5, 2), (3, 1.0, 2), (4, 2.0, 2), (5, 5.0, 3)] {
        let mut body = BodyHealth::default();
        let mut expected = Rng::new(72);
        let mut total = 0.0;
        for _ in 0..count {
            expected.below(Part::ALL.len() as u32);
            total += (impact * multiplier - 15.0 + random_unit(&mut expected) * 15.0).max(5.0) * 0.9;
        }
        // Keep all rolls below 10 so no extra fracture draws intervene.
        let severity = if level == 5 { 1 } else { 2 };
        if level == 5 {
            body.condition.traits.push("base:fasthealer".into());
            total *= 0.4;
        }
        pedestrian_injuries(&mut body, impact, level, severity, true, &mut Rng::new(72));
        let lost: f32 = body.condition.body.parts.iter().map(|p| 100.0 - p.health).sum();
        assert!((lost - total).abs() < 0.0001, "level {level}: {lost} vs {total}");
    }
}

// IsoPlayer overrides the generic character health subtraction. The PvP
// log records the unscaled hit even when DamageModifier.NONE is selected.
fn pedestrian_injuries(
    body: &mut BodyHealth,
    impact: f32,
    level: u8,
    injury_severity: u8,
    bone_fracture: bool,
    rng: &mut Rng,
) -> u8 {
    let damage = impact * match level {
        2 => 0.5,
        3 => 1.0,
        4 => 2.0,
        5 => 5.0,
        _ => return 0,
    };
    let (healer, severity) = injury_factors(body, injury_severity);
    let mut fractures = 0;
    for _ in 0..(2.0 + damage * 0.07) as usize {
        let index = rng.below(Part::ALL.len() as u32) as usize;
        let part = Part::ALL[index];
        let loss = (damage - 15.0 + random_unit(rng) * 15.0).max(5.0)
            * healer * severity * 0.9;
        body.add_damage(part, loss);
        if loss > 40.0 && rng.below(12) == 0 {
            crash_wound(body, part, severity, rng);
        }
        // Independent rolls can replace the duration on an existing fracture.
        if loss > 10.0 && rng.below(100) <= 10 && bone_fracture {
            fractures += fracture(body, part, loss, false, rng);
        }
        if loss > 30.0 && rng.below(100) <= 80 && bone_fracture && part == Part::Head {
            fractures += fracture(body, part, loss, false, rng);
        }
        if loss > 10.0 && rng.below(100) <= 60 && bone_fracture && index > Part::Groin as usize {
            fractures += fracture(body, part, loss, true, rng);
        }
    }
    fractures
}

fn fracture(body: &mut BodyHealth, part: Part, damage: f32, leg: bool, rng: &mut Rng) -> u8 {
    let base = damage + if leg { 10.0 } else { 0.0 };
    let low = 10.0 + random_unit(rng) * base;
    let high = base + 20.0 + random_unit(rng) * 10.0;
    let injury = body.part_mut(part);
    let new = injury.fracture_time <= 0.0;
    injury.fracture_time = low + random_unit(rng) * (high - low);
    u8::from(new)
}

impl Game {
    pub(super) fn pedestrian_hit(
        &mut self, victim: i16, actor: i16, impact: f32, speed: f32, now: u64,
    ) -> bool {
        let level = self.sandbox.pedestrian_damage;
        if level == 1 || impact < 1.0e-7 {
            return true;
        }
        let Some(mut body) = self.bodies.get(&victim).cloned() else {
            return false;
        };
        let mut rng = Rng::new(now ^ ((actor as u16 as u64) << 32) ^ ((victim as u16 as u64) << 48));
        let fractures = pedestrian_injuries(
            &mut body, impact, level, self.sandbox.injury_severity,
            self.sandbox.bone_fracture, &mut rng,
        );
        let Some(write) = self.profile_write(victim, &body) else {
            return false;
        };
        if self.inventory.store_mut().commit(&[write]).is_err() {
            return false;
        }
        // IsoGameCharacter.addBloodFromVehicleImpact rolls on horizontal m/s.
        // BloodLevel scales wall spatters, but every enabled level adds one floor mark.
        if self.sandbox.blood_level > 1 && rng.below(10) as f32 <= speed {
            if let Some(&(x, y, z)) = self.positions.get(&victim) {
                self.save_impact_wall_marks([x, y, z], &mut rng);
                self.add_floor_blood(&[[x, y, z]]);
            }
        }
        for _ in 0..fractures {
            self.emit_character_audio(victim, "FirstAidFracture");
        }
        let fatal = body.overall() <= 0.0;
        self.bodies.insert(victim, body);
        // IsoPlayer.applyDamageFromVehicleHit syncs the final injury before
        // IsoGameCharacter resolves death and the player's body is retired.
        if fatal {
            self.sync_fatal_vehicle_injury(victim);
            self.queue_impact_death(victim, (actor, super::super::CHARACTER_PLAYER));
        } else {
            self.sync_injury(victim);
        }
        true
    }
}

fn crash_wound(body: &mut BodyHealth, part: Part, severity: f32, rng: &mut Rng) {
    use super::super::medical::{generated_bleeding_time, mark_deep_wound};
    let (min, max) = if has_trait(&body.condition, "fasthealer") {
        (11.0, 15.0)
    } else if has_trait(&body.condition, "slowhealer") {
        (20.0, 32.0)
    } else {
        (15.0, 20.0)
    };
    let wound = body.part_mut(part);
    wound.deep_wound_time = (min + (max - min) * random_unit(rng)) * severity;
    mark_deep_wound(wound);
    wound.bleeding_time = generated_bleeding_time(wound, part, severity, rng);
}
