//! Stock 10 Hz server projectile movement. World collision and trap effects are
//! supplied by the caller so the projectile can use the authoritative map.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Projectile {
    pub position: [f32; 3],
    pub velocity: [f32; 3],
}

/// Durable ownership and motion state for an item in flight. The item leaves
/// the player's inventory in the same store transaction that writes this record.
#[derive(Debug, Clone, PartialEq)]
pub struct FlightRecord {
    pub owner: String,
    pub slot: i16,
    pub item: nec_proto::item::ItemRecord,
    pub projectile: Projectile,
    pub ticks: u32,
    pub impact: Option<Collision>,
}

impl FlightRecord {
    pub fn key(&self) -> nec_persist::Key {
        nec_persist::Key::Meta(format!("throw:flight:{}", self.item.id()))
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = b"THR2".to_vec();
        out.extend((self.owner.len() as i16).to_be_bytes());
        out.extend(self.owner.as_bytes());
        out.extend(self.slot.to_be_bytes());
        out.extend((self.item.as_bytes().len() as u32).to_be_bytes());
        out.extend(self.item.as_bytes());
        for value in self
            .projectile
            .position
            .into_iter()
            .chain(self.projectile.velocity)
        {
            out.extend(value.to_be_bytes());
        }
        out.extend(self.ticks.to_be_bytes());
        out.push(match self.impact {
            None => 0,
            Some(Collision::WallX) => 1,
            Some(Collision::WallY) => 2,
            Some(Collision::Ground) => 3,
            Some(Collision::Character) => 4,
            Some(Collision::Timed) => 5,
        });
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, nec_proto::DecodeError> {
        let mut r = nec_proto::Reader::new(bytes);
        let version = r.take(4)?;
        if version != b"THR1" && version != b"THR2" {
            return Err(nec_proto::DecodeError::BadItem("throw record version"));
        }
        let owner = r.utf()?;
        let slot = r.i16()?;
        let len = usize::try_from(r.i32()?)
            .map_err(|_| nec_proto::DecodeError::BadItem("throw item length"))?;
        let item = nec_proto::item::ItemRecord::from_bytes(r.take(len)?.to_vec())?;
        let position = [r.f32()?, r.f32()?, r.f32()?];
        let velocity = [r.f32()?, r.f32()?, r.f32()?];
        let ticks = r.i32()? as u32;
        let impact = if version == b"THR2" {
            match r.u8()? {
                0 => None,
                1 => Some(Collision::WallX),
                2 => Some(Collision::WallY),
                3 => Some(Collision::Ground),
                4 => Some(Collision::Character),
                5 => Some(Collision::Timed),
                _ => return Err(nec_proto::DecodeError::BadItem("throw collision")),
            }
        } else {
            None
        };
        if owner.is_empty() || slot < 0 || !position.into_iter().chain(velocity).all(f32::is_finite)
        {
            return Err(nec_proto::DecodeError::BadItem("throw record fields"));
        }
        r.finish()?;
        Ok(Self {
            owner,
            slot,
            item,
            projectile: Projectile { position, velocity },
            ticks,
            impact,
        })
    }
}

/// Durable projectiles; records with an impact are held until their effect is
/// committed, so recovery cannot accidentally advance or consume them twice.
#[derive(Default)]
pub struct FlightLedger {
    flights: std::collections::BTreeMap<i32, FlightRecord>,
}

impl FlightLedger {
    pub fn load(store: &dyn nec_persist::Store) -> std::io::Result<Self> {
        let mut flights = std::collections::BTreeMap::new();
        for (name, bytes) in store.meta_entries("throw:flight:")? {
            let record = FlightRecord::decode(&bytes).map_err(|error| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{name}: {error:?}"),
                )
            })?;
            if record.key() != nec_persist::Key::Meta(name)
                || flights.insert(record.item.id(), record).is_some()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "invalid projectile identity",
                ));
            }
        }
        Ok(Self { flights })
    }

    pub fn get(&self, item: i32) -> Option<&FlightRecord> {
        self.flights.get(&item)
    }

    /// Publish a new flight in memory only after inventory removal and its
    /// durable record commit. A rejected launch leaves both owners unchanged.
    pub fn launch(
        &mut self,
        inventory: &mut crate::inventory::Inventory,
        player: i16,
        flight: FlightRecord,
        records: Vec<nec_persist::StoreWrite>,
    ) -> Result<(), crate::inventory::Reject> {
        if self.flights.contains_key(&flight.item.id()) || flight.ticks != 0 || flight.impact.is_some() {
            return Err(crate::inventory::Reject::Unsupported("invalid initial flight"));
        }
        inventory.begin_player_throw(player, &flight, records)?;
        self.flights.insert(flight.item.id(), flight);
        Ok(())
    }

    /// Inventory placement enters the trap lifecycle without a moving projectile.
    /// The square, placement link and hand profile are part of the same commit.
    pub fn place(
        &mut self,
        inventory: &mut crate::inventory::Inventory,
        player: i16,
        flight: FlightRecord,
        records: Vec<nec_persist::StoreWrite>,
    ) -> Result<(), crate::inventory::Reject> {
        if self.flights.contains_key(&flight.item.id()) || flight.ticks != 0
            || flight.impact != Some(Collision::Ground) || flight.projectile.velocity != [0.0; 3]
        {
            return Err(crate::inventory::Reject::Unsupported("invalid direct placement"));
        }
        inventory.begin_player_throw(player, &flight, records)?;
        self.flights.insert(flight.item.id(), flight);
        Ok(())
    }

    pub fn pending(&self) -> impl Iterator<Item = &FlightRecord> {
        self.flights.values().filter(|flight| flight.impact.is_some())
    }

    pub fn moving(&self) -> impl Iterator<Item = &FlightRecord> {
        self.flights.values().filter(|flight| flight.impact.is_none())
    }

    /// Forget a pending flight after its deletion was committed atomically
    /// with another subsystem's durable state.
    pub fn forget_committed(&mut self, item: i32) -> bool {
        if self.flights.get(&item).is_some_and(|flight| flight.impact.is_some()) {
            self.flights.remove(&item);
            true
        } else { false }
    }

    /// Restore one staged flight to its pre-tick state when its impact cannot
    /// yet be resolved; other flights in the batch may still advance.
    pub fn defer(&mut self, previous: &Self, item: i32, writes: &mut Vec<nec_persist::StoreWrite>) {
        if let Some(old) = previous.flights.get(&item) {
            self.flights.insert(item, old.clone());
            writes.retain(|write| write.key != old.key());
        }
    }

    /// Commit already-staged impact effects and remove the flight together.
    /// The caller publishes only after this succeeds.
    pub fn resolve(
        &mut self,
        store: &mut dyn nec_persist::Store,
        item: i32,
        mut effects: Vec<nec_persist::StoreWrite>,
    ) -> std::io::Result<()> {
        let flight = self
            .flights
            .get(&item)
            .filter(|flight| flight.impact.is_some())
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "no pending impact")
            })?;
        effects.push(nec_persist::StoreWrite::delete(flight.key()));
        store.commit(&effects)?;
        self.flights.remove(&item);
        Ok(())
    }

    /// Advance and persist one 10 Hz tick atomically. The caller supplies the
    /// stock projectile-specific decision to stop or bounce on collision, or
    /// trigger when a fuse expires without a collision.
    pub fn advance(
        &mut self,
        store: &mut dyn nec_persist::Store,
        world: &impl CollisionWorld,
        stop: impl Fn(&FlightRecord, Option<Collision>) -> Option<Collision>,
    ) -> std::io::Result<()> {
        let (next, writes) = self.plan_advance(world, stop);
        if !writes.is_empty() {
            store.commit(&writes)?;
        }
        *self = next;
        Ok(())
    }

    /// Stage a tick against immutable world state; install the returned ledger
    /// only after committing all returned writes.
    pub fn plan_advance(
        &self,
        world: &impl CollisionWorld,
        stop: impl Fn(&FlightRecord, Option<Collision>) -> Option<Collision>,
    ) -> (Self, Vec<nec_persist::StoreWrite>) {
        let mut next = self.flights.clone();
        let mut writes = Vec::new();
        for flight in next.values_mut().filter(|flight| flight.impact.is_none()) {
            let collision = flight.projectile.advance_with_collision(world);
            flight.ticks = flight.ticks.saturating_add(1);
            flight.impact = stop(flight, collision);
            writes.push(nec_persist::StoreWrite::put(flight.key(), flight.encode()));
        }
        (Self { flights: next }, writes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collision {
    WallX,
    WallY,
    Ground,
    Character,
    Timed,
}

/// `IsoTrap.explosion` makes a separate burn roll for every body part of a
/// non-zombie victim. `setBurned` overwrites the duration and wash state.
pub fn apply_explosion_burns(
    body: &mut crate::body_damage::BodyHealth,
    chance: i32,
    severity: u8,
    rng: &mut crate::loot::Rng,
) -> usize {
    let scale = match severity { 1 => 0.5, 3 => 1.5, _ => 1.0 };
    let mut count = 0;
    for part in crate::body_damage::Part::ALL {
        if (rng.below(100) as i32) < chance {
            let wound = body.part_mut(part);
            wound.burn_time = (50.0 + rng.below(1 << 20) as f32 * (50.0 / (1 << 20) as f32)) * scale;
            wound.need_burn_wash = true;
            wound.last_burn_wash = 0.0;
            count += 1;
        }
    }
    count
}

/// Stock `IsoTrap.explosion` chooses this hit strength before dispatching to
/// the target's own consequences; player, zombie and animal outcomes differ.
pub fn explosion_hit_strength(power: i32, extra: f32, unit_roll: f32) -> f32 {
    let base = power.min(100) as f32 / 20.0;
    base + base * unit_roll.clamp(0.0, 1.0) + extra
}

/// `IsoAnimal.hitConsequences` calls AnimalData.getHealthLoss(0.025).
pub fn animal_explosion_health_loss(hit: f32, base: f32, resistance: Option<f32>, time_multiplier: f32, ultra_speed_exempt: bool) -> f32 {
    let factor = resistance.map_or(base, |allele| {
        let debug = if ultra_speed_exempt && time_multiplier > 50.0 { (1000.0 - time_multiplier).abs() / 1000.0 } else { 1.0 };
        base * (1.5 - allele) / 0.025 * debug
    });
    hit * factor
}

/// Collision checks use the game's live topology. `None` denotes a clear
/// segment; callers decide what to do when a map square is unavailable.
pub trait CollisionWorld {
    fn collision(&self, from: [f32; 3], to: [f32; 3]) -> Option<Collision>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlastMode {
    Explosion,
    Fire,
    Smoke,
}

/// Stock creates a trap at impact even for an instant explosion. Some traps
/// remain world objects because they are delayed, reusable, or have duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrapDisposition {
    pub instant: bool,
    pub place_in_world: bool,
}

/// The placed trap's countdown is distinct from the projectile fuse.
/// Stock GameTimer performs at most one decrement per update and resets its
/// clock to the current world age rather than catching up missed intervals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrapCountdown {
    pub remaining: i32,
    pub last_world_age: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountdownEvent {
    Tick(i32),
    Armed,
    Detonate,
}

impl TrapCountdown {
    pub fn update(&mut self, world_age: f64, day_length_minutes: f64, sensor_range: i32) -> Option<CountdownEvent> {
        if self.remaining <= 0 || !self.last_world_age.is_finite() || !world_age.is_finite() || !day_length_minutes.is_finite() || day_length_minutes <= 0.0 {
            return None;
        }
        let period = 24.0 / (60.0 * day_length_minutes);
        if world_age - self.last_world_age <= period { return None; }
        self.last_world_age = world_age;
        self.remaining -= 1;
        Some(if self.remaining > 0 { CountdownEvent::Tick(self.remaining) }
            else if sensor_range > 0 { CountdownEvent::Armed }
            else { CountdownEvent::Detonate })
    }
}

/// The stock placed-trap sensor tests moving-object position against the
/// square center, same floor, invisibility and clear line of sight.
pub fn sensor_detects(
    at: (i32, i32, i32), radius: i32, position: [f32; 3], invisible: bool,
    mut line_clear: impl FnMut((i32, i32, i32), (i32, i32, i32)) -> bool,
) -> bool {
    if radius <= 0 || invisible || !position.into_iter().all(f32::is_finite) { return false; }
    let target = (position[0].floor() as i32, position[1].floor() as i32, position[2].floor() as i32);
    if target.2 != at.2 { return false; }
    let dx = position[0] - (at.0 as f32 + 0.5);
    let dy = position[1] - (at.1 as f32 + 0.5);
    dx * dx + dy * dy <= (radius as f32) * (radius as f32) && line_clear(at, target)
}

/// Stock trap duration is in minutes at the default 60-minute day setting.
/// Clamp a saved future start to the current world age before comparing.
pub fn trap_duration_expired(start: &mut f64, world_age: f64, duration: i32, day_minutes: f64) -> bool {
    if !start.is_finite() || !world_age.is_finite() || !day_minutes.is_finite() || day_minutes <= 0.0 { return false; }
    *start = start.min(world_age);
    world_age - *start > f64::from(duration) / day_minutes
}

/// Stock IsoTrap.triggerRemote scans a half-open box, with integer half-range
/// vertically and floors clamped to [-32, 32). It does not use radial distance.
pub fn remote_trap_in_range(player: (i32, i32, i32), trap: (i32, i32, i32), range: i32) -> bool {
    if range <= 0 { return false; }
    let (px, py, pz) = (i64::from(player.0), i64::from(player.1), i64::from(player.2));
    let range = i64::from(range);
    let (x, y, z) = (i64::from(trap.0), i64::from(trap.1), i64::from(trap.2));
    (px - range..px + range).contains(&x)
        && (py - range..py + range).contains(&y)
        && ((pz - range / 2).max(-32)..(pz + range / 2).min(32)).contains(&z)
}

pub fn trap_disposition(weapon: &crate::scripts::ThrowableScript, remote_control_id: i32) -> TrapDisposition {
    let instant = weapon.explosion_timer.unwrap_or(0) <= 0
        && weapon.sensor_range.unwrap_or(0) <= 0
        && remote_control_id == -1 && !weapon.remote;
    TrapDisposition {
        instant,
        place_in_world: !instant || weapon.reusable || weapon.explosion_duration.unwrap_or(0) > 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlastSquare {
    pub at: (i32, i32, i32),
    pub ignite: bool,
    pub burn: bool,
}

/// Stock visits a radius-capped circle in x-major order, skipping blocked and
/// non-PvP-zone squares. Explosion mode uses a second independent burn roll.
pub fn blast_squares(
    center: (i32, i32, i32),
    radius: i32,
    chance: i32,
    mode: BlastMode,
    mut allowed: impl FnMut((i32, i32, i32)) -> bool,
    rng: &mut crate::loot::Rng,
) -> Vec<BlastSquare> {
    let radius = radius.clamp(0, 15);
    let mut result = Vec::new();
    for dx in -radius..=radius {
        for dy in -radius..=radius {
            if dx * dx + dy * dy > radius * radius {
                continue;
            }
            let at = (center.0 + dx, center.1 + dy, center.2);
            if !allowed(at) {
                continue;
            }
            let ignite = (rng.below(100) as i32) < chance;
            let burn = mode == BlastMode::Explosion && (rng.below(100) as i32) < chance;
            result.push(BlastSquare { at, ignite, burn });
        }
    }
    result
}

/// Stock always processes the attacker; other players require PvP and at
/// least one participant's safety to be disabled.
pub fn blast_affects_player(
    is_attacker: bool,
    pvp: bool,
    target_safe: bool,
    attacker_safe: Option<bool>,
) -> bool {
    is_attacker || (pvp && (!target_safe || attacker_safe == Some(false)))
}

/// `java.util.Random`, used by IsoMolotovCocktail for deterministic item spread.
fn java_spread(item_id: i32) -> [f32; 2] {
    let mut state = ((item_id as i64 as u64) ^ 0x5deece66d) & ((1_u64 << 48) - 1);
    let mut next = || {
        state = (state.wrapping_mul(0x5deece66d).wrapping_add(11)) & ((1_u64 << 48) - 1);
        ((state >> 24) as f32 / 16_777_216.0) * 0.4 - 0.2
    };
    [next(), next()]
}

impl Projectile {
    /// The target difference is clamped independently on each horizontal axis.
    /// This constructor uses the stock deterministic explosive-item spread.
    pub fn explosive(origin: [f32; 3], target: [i32; 2], max_range: f32, item_id: i32) -> Self {
        let spread = java_spread(item_id);
        let vx = (target[0] as f32 - origin[0]).clamp(-max_range, max_range) * 0.4 + spread[0];
        let vy = (target[1] as f32 - origin[1]).clamp(-max_range, max_range) * 0.4 + spread[1];
        Self {
            position: [origin[0], origin[1], origin[2] + 0.6],
            velocity: [vx, vy, 0.0],
        }
    }

    /// IsoBall uses two independent global Rand.Next(4000) rolls rather than
    /// the item-seeded Java random used by explosive projectiles.
    pub fn ball(origin: [f32; 3], target: [i32; 2], max_range: f32, rng: &mut crate::loot::Rng) -> Self {
        let sx = rng.below(4000) as f32 / 10_000.0 - 0.2;
        let sy = rng.below(4000) as f32 / 10_000.0 - 0.2;
        Self {
            position: [origin[0], origin[1], origin[2] + 0.6],
            velocity: [
                (target[0] as f32 - origin[0]).clamp(-max_range, max_range) * 0.4 + sx,
                (target[1] as f32 - origin[1]).clamp(-max_range, max_range) * 0.4 + sy,
                0.0,
            ],
        }
    }

    /// Advance the no-collision portion of one stock dedicated-server tick.
    /// The returned segment must be collision-tested before committing position.
    pub fn advance_10hz(&mut self) -> ([f32; 3], [f32; 3]) {
        let start = self.position;
        let decay = 0.9_f32.powf(3.0);
        let old_x = self.velocity[0];
        let old_y = self.velocity[1];
        self.velocity[0] *= decay;
        self.velocity[1] *= decay;
        self.velocity[2] = (self.velocity[2] - 0.015).max(-0.02);
        self.position[0] += (old_x - self.velocity[0]) * 2.7;
        self.position[1] += (old_y - self.velocity[1]) * 2.7;
        self.position[2] += self.velocity[2] * 1.2;
        if self.velocity[0].abs() < 1.0e-4 {
            self.velocity[0] = 0.0;
        }
        if self.velocity[1].abs() < 1.0e-4 {
            self.velocity[1] = 0.0;
        }
        (start, self.position)
    }

    /// Apply stock's maximum eight swept movement substeps. Instant projectiles
    /// stop at a collision; timed explosives bounce and remain in flight.
    pub fn advance_with_collision(&mut self, world: &impl CollisionWorld) -> Option<Collision> {
        let (start, end) = self.advance_10hz();
        // IsoPhysicsObject has a hard lower-world boundary even when there is
        // no loaded square capable of reporting a floor collision.
        if end[2] < -32.0 {
            self.position[2] = -32.0;
            self.velocity[2] *= -0.5;
            return Some(Collision::Ground);
        }
        let distance = (end[0] - start[0]).hypot(end[1] - start[1]);
        let steps = (distance.ceil() as usize).clamp(1, 8);
        let mut previous = start;
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let next = [
                start[0] + (end[0] - start[0]) * t,
                start[1] + (end[1] - start[1]) * t,
                start[2] + (end[2] - start[2]) * t,
            ];
            if let Some(collision) = world.collision(previous, next) {
                self.position = previous;
                match collision {
                    Collision::WallX => self.velocity[0] *= -0.5,
                    Collision::WallY => self.velocity[1] *= -0.5,
                    Collision::Ground => {
                        self.position[2] = start[2].floor();
                        self.velocity[2] *= -0.5;
                    }
                    Collision::Character | Collision::Timed => {}
                }
                return Some(collision);
            }
            previous = next;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn trap_sensor_respects_floor_radius_invisibility_and_line_of_sight() {
        use super::sensor_detects;
        let at = (10, 20, 0);
        assert!(sensor_detects(at, 3, [13.5, 20.5, 0.0], false, |_, _| true));
        assert!(!sensor_detects(at, 3, [13.51, 20.5, 0.0], false, |_, _| true));
        assert!(!sensor_detects(at, 3, [10.5, 20.5, 1.0], false, |_, _| true));
        assert!(!sensor_detects(at, 3, [10.5, 20.5, 0.0], true, |_, _| true));
        assert!(!sensor_detects(at, 3, [10.5, 20.5, 0.0], false, |_, _| false));
        assert!(!sensor_detects(at, 3, [f32::NAN, 20.5, 0.0], false, |_, _| true));
    }

    #[test]
    fn ball_launch_uses_clamped_axes_and_stock_spread_bounds() {
        let mut rng = crate::loot::Rng::new(7);
        for _ in 0..100 {
            let ball = super::Projectile::ball([10.5, 20.5, 1.0], [100, -100], 5.0, &mut rng);
            assert_eq!(ball.position, [10.5, 20.5, 1.6]);
            assert!((1.8..2.2).contains(&ball.velocity[0]));
            assert!((-2.2..-1.8).contains(&ball.velocity[1]));
            assert_eq!(ball.velocity[2], 0.0);
        }
    }

    #[test]
    fn placed_trap_countdown_uses_stock_world_time_and_arms_sensors() {
        use super::{CountdownEvent, TrapCountdown};
        let mut clock = TrapCountdown { remaining: 2, last_world_age: 0.0 };
        let period = 24.0 / (60.0 * 60.0);
        assert_eq!(clock.update(period, 60.0, 0), None);
        assert_eq!(clock.update(period + 0.00001, 60.0, 0), Some(CountdownEvent::Tick(1)));
        // A large elapsed interval still deducts only one countdown tick.
        assert_eq!(clock.update(10.0, 60.0, 0), Some(CountdownEvent::Detonate));
        assert_eq!(clock.update(20.0, 60.0, 0), None);
        let mut sensor = TrapCountdown { remaining: 1, last_world_age: 2.0 };
        assert_eq!(sensor.update(1.0, 60.0, 3), None);
        assert_eq!(sensor.update(3.0, 60.0, 3), Some(CountdownEvent::Armed));
        assert_eq!(sensor.update(4.0, 0.0, 3), None);
    }

    #[test]
    fn stock_explosion_and_animal_resistance_damage() {
        assert_eq!(super::explosion_hit_strength(120, 2.0, 0.0), 7.0);
        assert_eq!(super::explosion_hit_strength(120, 2.0, 1.0), 12.0);
        assert_eq!(super::animal_explosion_health_loss(2.0, 0.01, None, 1.0, false), 0.02);
        assert!((super::animal_explosion_health_loss(2.0, 0.01, Some(1.0), 1.0, false) - 0.4).abs() < 0.00001);
        assert!((super::animal_explosion_health_loss(2.0, 0.01, Some(1.0), 500.0, true) - 0.2).abs() < 0.00001);
    }
    #[test]
    fn explosion_burns_are_per_part_and_use_injury_severity() {
        use crate::body_damage::{BodyHealth, Part};
        use crate::loot::Rng;
        let mut body = BodyHealth::default();
        assert_eq!(super::apply_explosion_burns(&mut body, 0, 2, &mut Rng::new(1)), 0);
        assert_eq!(super::apply_explosion_burns(&mut body, 100, 3, &mut Rng::new(1)), 17);
        for part in Part::ALL {
            let wound = body.part_mut(part);
            assert!(wound.burn_time >= 75.0 && wound.burn_time < 150.0);
            assert!(wound.need_burn_wash);
            assert_eq!(wound.last_burn_wash, 0.0);
        }
    }
    #[test]
    fn projectile_floor_and_lower_world_impacts_snap_to_stock_height() {
        use super::{Collision, CollisionWorld, Projectile};
        struct Clear;
        impl CollisionWorld for Clear {
            fn collision(&self, _: [f32; 3], _: [f32; 3]) -> Option<Collision> { None }
        }
        struct Floor;
        impl CollisionWorld for Floor {
            fn collision(&self, from: [f32; 3], to: [f32; 3]) -> Option<Collision> {
                (to[2].floor() < from[2].floor()).then_some(Collision::Ground)
            }
        }
        let mut flight = Projectile { position: [10.5, 10.5, 2.001], velocity: [0.0, 0.0, -0.02] };
        assert_eq!(flight.advance_with_collision(&Floor), Some(Collision::Ground));
        assert_eq!(flight.position[2], 2.0);
        assert!(flight.velocity[2] > 0.0);
        flight.position[2] = -31.999;
        flight.velocity[2] = -0.02;
        assert_eq!(flight.advance_with_collision(&Clear), Some(Collision::Ground));
        assert_eq!(flight.position[2], -32.0);
        assert!(flight.velocity[2] > 0.0);
    }
    #[test]
    fn impact_disposition_distinguishes_projectile_fuse_from_placed_timer() {
        use crate::scripts::ThrowableScript;
        use super::{trap_disposition, TrapDisposition};
        let mut weapon = ThrowableScript { trigger_timer: Some(50), ..Default::default() };
        assert_eq!(trap_disposition(&weapon, -1), TrapDisposition { instant: true, place_in_world: false });
        weapon.explosion_timer = Some(5);
        assert_eq!(trap_disposition(&weapon, -1), TrapDisposition { instant: false, place_in_world: true });
        weapon.explosion_timer = None;
        weapon.sensor_range = Some(1);
        assert!(!trap_disposition(&weapon, -1).instant);
        weapon.sensor_range = None;
        assert!(!trap_disposition(&weapon, 7).instant);
        weapon.remote = true;
        assert!(!trap_disposition(&weapon, -1).instant);
        weapon.remote = false;
        weapon.reusable = true;
        assert_eq!(trap_disposition(&weapon, -1), TrapDisposition { instant: true, place_in_world: true });
        weapon.reusable = false;
        weapon.explosion_duration = Some(10);
        assert!(trap_disposition(&weapon, -1).place_in_world);
    }
    use super::*;

    #[test]
    fn java_random_spread_and_axis_range_match_stock() {
        let projectile = Projectile::explosive([10.0, 20.0, 0.0], [100, -100], 5.0, 1);
        assert!((projectile.velocity[0] - 2.0923512).abs() < 1.0e-6);
        assert!((projectile.velocity[1] - -2.1598108).abs() < 1.0e-6);
        assert_eq!(projectile.position[2], 0.6);
    }

    #[test]
    fn server_tick_uses_exponential_decay_and_terminal_speed() {
        let mut p = Projectile {
            position: [0.0; 3],
            velocity: [1.0, -1.0, 0.0],
        };
        p.advance_10hz();
        assert!((p.velocity[0] - 0.729).abs() < 1.0e-6);
        assert!((p.position[0] - 0.7317).abs() < 1.0e-5);
        assert!((p.position[2] + 0.018).abs() < 1.0e-6);
        p.advance_10hz();
        assert_eq!(p.velocity[2], -0.02);
    }

    #[test]
    fn swept_motion_stops_at_wall_and_reverses_velocity() {
        struct Wall;
        impl CollisionWorld for Wall {
            fn collision(&self, from: [f32; 3], to: [f32; 3]) -> Option<Collision> {
                (from[0] < 2.0 && to[0] >= 2.0).then_some(Collision::WallX)
            }
        }
        let mut p = Projectile {
            position: [0.0, 0.0, 1.0],
            velocity: [5.0, 0.0, 0.0],
        };
        assert_eq!(p.advance_with_collision(&Wall), Some(Collision::WallX));
        assert!(p.position[0] < 2.0);
        assert!((p.velocity[0] + 5.0 * 0.729 * 0.5).abs() < 1.0e-5);
    }

    #[test]
    fn blast_circle_respects_obstacles_zones_and_stock_radius_cap() {
        let mut rng = crate::loot::Rng::new(1);
        let squares = blast_squares(
            (100, 200, 2),
            2,
            100,
            BlastMode::Explosion,
            |at| at != (100, 200, 2),
            &mut rng,
        );
        assert_eq!(squares.len(), 12);
        assert!(squares
            .iter()
            .all(|square| square.ignite && square.burn && square.at.2 == 2));
        assert_eq!(squares.first().unwrap().at, (98, 200, 2));
        assert_eq!(
            blast_squares((0, 0, 0), 99, 0, BlastMode::Fire, |_| true, &mut rng).len(),
            709
        );
    }

    #[test]
    fn blast_pvp_rules_keep_attacker_damage_and_safety_behavior() {
        assert!(blast_affects_player(true, false, true, Some(true)));
        assert!(!blast_affects_player(false, false, false, Some(false)));
        assert!(!blast_affects_player(false, true, true, Some(true)));
        assert!(!blast_affects_player(false, true, true, None));
        assert!(blast_affects_player(false, true, false, Some(true)));
        assert!(blast_affects_player(false, true, true, Some(false)));
    }
}

#[cfg(test)]
mod remote_range_tests {
    use super::remote_trap_in_range;

    #[test]
    fn audio_event_membership_matches_stock_square_enumeration() {
        // Compare the predicate to the dedicated Java nested loops,
        // including the outside shell and both ends of the map height.
        use std::collections::HashSet;
        for width in [7, 11, 15] {
            for floor in [-32, -31, -1, 0, 1, 30, 31] {
                let origin = (10760, 9419, floor);
                let mut expected = HashSet::new();
                for z in (floor - width / 2).max(-32)..(floor + width / 2).min(32) {
                    for y in origin.1 - width..origin.1 + width {
                        for x in origin.0 - width..origin.0 + width {
                            expected.insert((x, y, z));
                        }
                    }
                }
                for z in floor - width / 2 - 1..=floor + width / 2 {
                    for y in origin.1 - width - 1..=origin.1 + width {
                        for x in origin.0 - width - 1..=origin.0 + width {
                            let at = (x, y, z);
                            assert_eq!(
                                remote_trap_in_range(origin, at, width),
                                expected.contains(&at),
                                "{origin:?} {at:?} {width}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn stock_remote_box_has_asymmetric_edges_and_vertical_clamps() {
        assert!(remote_trap_in_range((100, 100, 0), (93, 93, -3), 7));
        assert!(remote_trap_in_range((100, 100, 0), (106, 106, 2), 7));
        for at in [(107,100,0),(100,107,0),(100,100,3),(92,100,0)] {
            assert!(!remote_trap_in_range((100,100,0), at, 7));
        }
        assert!(remote_trap_in_range((0,0,31), (0,0,31), 7));
        assert!(!remote_trap_in_range((0,0,31), (0,0,32), 7));
        assert!(!remote_trap_in_range((0,0,-31), (0,0,-33), 7));
        assert!(!remote_trap_in_range((0,0,0), (0,0,0), 1));
    }
}

#[cfg(test)]
mod trap_duration_tests {
    use super::trap_duration_expired;
    #[test]
    fn duration_uses_day_length_and_strict_expiry_after_rewind() {
        let mut start = 1.0;
        assert!(!trap_duration_expired(&mut start, 1.5, 30, 60.0));
        assert!(trap_duration_expired(&mut start, 1.501, 30, 60.0));
        assert!(trap_duration_expired(&mut start, 1.5, 30, 120.0));
        assert!(!trap_duration_expired(&mut start, 0.5, 30, 60.0));
        assert_eq!(start, 0.5);
        assert!(!trap_duration_expired(&mut start, 2.0, 30, 0.0));
    }
}
