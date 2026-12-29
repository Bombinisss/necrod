//! Server-owned flight recovery and stock 10 Hz projectile stepping.
use super::{effect_delivery::EffectRecipient, topology::projectile::ProjectileWorld, Game};
use nec_game::thrown::Collision;

mod remote;
pub(super) mod placement;

// The optional corpse ID identifies reanimated players across runtime ID
// reassignment. Ordinary zombies do not yet have a durable identity.
type ZombieVictim = (i16, u64, Option<i16>, Option<u64>);
type SavedBlastSquare = (u8, (i32, i32, i32), bool, bool);

#[derive(serde::Serialize, serde::Deserialize)]
struct InstantEffectAudience {
    negotiated: Vec<EffectRecipient>,
    stock: Vec<EffectRecipient>,
}

fn instant_effect_audience_key(item: i32) -> nec_persist::Key {
    nec_persist::Key::Meta(format!("throw:effect-audience:{item}"))
}

fn placed_trap_event(object: i32, cycle: u64) -> String {
    // The durable topology ID changes when the same item is placed again.
    format!("trap:placed:{object}:{cycle}")
}

fn projectile_corpse_prefix(item: i32, placement: i32, cycle: u64) -> String {
    format!("throw:injury-corpse:{item}:{placement}:{cycle}:")
}

fn projectile_corpse_key(item: i32, placement: i32, cycle: u64, index: usize) -> nec_persist::Key {
    nec_persist::Key::Meta(format!("{}{index}", projectile_corpse_prefix(item, placement, cycle)))
}

fn save_blast_plan(plan: &[(nec_game::thrown::BlastMode, nec_game::thrown::BlastSquare)]) -> Vec<SavedBlastSquare> {
    plan.iter().map(|(mode, square)| {
        let mode = match mode {
            nec_game::thrown::BlastMode::Explosion => 0,
            nec_game::thrown::BlastMode::Fire => 1,
            nec_game::thrown::BlastMode::Smoke => 2,
        };
        (mode, square.at, square.ignite, square.burn)
    }).collect()
}

fn load_blast_plan(bytes: &[u8]) -> Result<Vec<(nec_game::thrown::BlastMode, nec_game::thrown::BlastSquare)>, &'static str> {
    let saved: Vec<SavedBlastSquare> = serde_json::from_slice(bytes).map_err(|_| "invalid blast plan")?;
    saved.into_iter().map(|(mode, at, ignite, burn)| {
        let mode = match mode {
            0 => nec_game::thrown::BlastMode::Explosion,
            1 => nec_game::thrown::BlastMode::Fire,
            2 => nec_game::thrown::BlastMode::Smoke,
            _ => return Err("invalid blast mode"),
        };
        Ok((mode, nec_game::thrown::BlastSquare { at, ignite, burn }))
    }).collect()
}

fn decode_zombie_victims(bytes: &[u8]) -> Result<(u64, Vec<ZombieVictim>), &'static str> {
    if let Ok(snapshot)=serde_json::from_slice(bytes) { return Ok(snapshot); }
    if let Ok((session,legacy))=serde_json::from_slice::<(u64,Vec<(i16,u64,Option<i16>)>)>(bytes) {
        return Ok((session,legacy.into_iter().map(|(id,generation,source)| (id,generation,source,None)).collect()));
    }
    let (session,legacy): (u64,Vec<(i16,u64)>)=serde_json::from_slice(bytes).map_err(|_| "invalid zombie snapshot")?;
    Ok((session,legacy.into_iter().map(|(id,generation)| (id,generation,None,None)).collect()))
}

impl Game {
    /// Stock checks every moving object; these are the entity classes Necrod
    /// currently keeps in the gameplay world. Other moving-object coverage
    /// and loaded-area parity still need verification before enabling sensors.
    fn projectile_sensor_detects(&self, at: (i32, i32, i32), radius: i32) -> bool {
        let check = |position, invisible| nec_game::thrown::sensor_detects(at, radius, position, invisible,
            |source, target| self.heat_line_clear(source, target));
        if self.positions.iter().any(|(&id, &(x, y, z))| !self.dead.contains(&id) && check([x, y, z], self.player_invisible(id))) { return true; }
        for (id, x, y) in self.zombies.near(at.0 as f32 + 0.5, at.1 as f32 + 0.5, radius.max(0) as f32) {
            if let Some(packet) = self.zombies.packet(id) {
                if check([x, y, f32::from(packet.z.unwrap_or(0))], false) { return true; }
            }
        }
        if self.sensor_animal_positions().any(|position| check(position, false)) { return true; }
        if self.sensor_vehicle_positions().any(|position| check(position, false)) { return true; }
        self.projectile_flights.as_ref().is_some_and(|ledger| ledger.moving().any(|flight| check(flight.projectile.position, false)))
    }

    /// Validate and commit a primary-hand projectile launch before publication.
    pub(super) fn launch_player_projectile(&mut self, player: i16, request: nec_proto::equip::DropHeldItems, now: u64) -> Result<(), &'static str> {
        use nec_proto::inventory::{self, ContainerId};
        use nec_proto::PacketType;
        use super::Target;
        let target = request.target.ok_or("not a throw")?;
        if request.flags != 5 || !self.wire_player_is(player, request.player)
            || self.dead.contains(&player) || self.pending_player_deaths.contains_key(&player) { return Err("invalid thrower"); }
        let (x, y, z) = *self.positions.get(&player).ok_or("thrower position unavailable")?;
        if ![x, y, z].into_iter().all(f32::is_finite) || !(-32.0..32.0).contains(&z) { return Err("invalid thrower position"); }
        let (gx, gy, gz) = request.position;
        if (x - gx as f32 - 0.5).abs() > 2.0 || (y - gy as f32 - 0.5).abs() > 2.0 || (z - f32::from(gz)).abs() > 1.0 {
            return Err("invalid throw origin");
        }
        let hands = self.hands.get(&player).copied().ok_or("thrower hands unavailable")?;
        if hands.0 < 0 { return Err("primary hand empty"); }
        let source = ContainerId::PlayerInventory { player };
        let item = self.inventory.items_in(&source).map_err(|_| "thrower inventory unavailable")?.into_iter()
            .find(|item| item.id() == hands.0).ok_or("held item unavailable")?;
        let info = self.inventory.catalog().info(item.registry_id()).ok_or("throw item missing")?;
        let physics = info.script.weapon.physics_object.as_deref().ok_or("held item is not throwable")?;
        if self.last_projectile_throw.get(&player).is_some_and(|last| now.saturating_sub(*last) < 500) {
            let origin = (x.floor() as i32, y.floor() as i32, z.floor() as i8);
            let drop = nec_proto::equip::DropHeldItems { player: request.player, position: origin, flags: 1, target: None };
            self.on_drop_held_items(player, &drop.encode());
            return if self.hands.get(&player).is_some_and(|hands| hands.0 != item.id()) { Ok(()) } else { Err("throttled throw drop failed") };
        }
        let is_ball = physics == "Base.Ball";
        if self.site((target.0, target.1, i32::from(target.2))).is_none() { return Err("throw target unavailable"); }
        let tail = item.weapon().ok_or("invalid throw weapon")?;
        if !tail.max_range.is_finite() || tail.max_range <= 0.0 { return Err("invalid throw range"); }
        let owner = self.names.get(&player).cloned().ok_or("thrower identity unavailable")?;
        let slot = *self.slots.get(&player).ok_or("thrower slot unavailable")?;
        let next = (-1, if hands.1 == hands.0 { -1 } else { hands.1 });
        let profile = self.hand_profile_write(player, next).map_err(|_| "thrower profile unavailable")?;
        let mut rng = self.bite_rng.clone();
        let projectile = if is_ball {
            nec_game::thrown::Projectile::ball([x, y, z], [target.0, target.1], tail.max_range, &mut rng)
        } else {
            nec_game::thrown::Projectile::explosive([x, y, z], [target.0, target.1], tail.max_range, item.id())
        };
        let flight = nec_game::thrown::FlightRecord { owner, slot, projectile, item: item.clone(), ticks: 0, impact: None };
        let mut ledger = self.projectile_flights.take().ok_or("projectile ledger unavailable")?;
        let result = ledger.launch(&mut self.inventory, player, flight, vec![profile]);
        self.projectile_flights = Some(ledger);
        result.map_err(|_| "projectile launch commit failed")?;
        if is_ball { self.bite_rng = rng; }
        self.last_projectile_throw.insert(player, now);
        self.push(Target::Player(player), PacketType::RemoveInventoryItemFromContainer,
            inventory::encode_remove_items(&source, &[item.id()]));
        self.transferred_attachment_links(player, &[item.id()]);
        if self.set_hotbar_aware_hands(player, next) { self.send_equip(player, Target::Near); }
        self.sync_carry_change(player);
        Ok(())
    }

    fn projectile_weapon(&self, flight: &nec_game::thrown::FlightRecord) -> Option<(nec_game::scripts::ThrowableScript, i32)> {
        let mut weapon = self.inventory.catalog().info(flight.item.registry_id())?.script.weapon.throwable.clone();
        weapon.explosion_timer = Some(flight.item.weapon()?.explosion_timer);
        Some((weapon, flight.item.remote_control_id()?))
    }
    /// Materialize a landed trap and its durable flight-to-object link in one
    /// transaction. The flight remains pending until trap lifecycle handling
    /// completes and removes it with the placed object.
    fn place_projectile_trap(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript) -> Result<(), &'static str> {
        self.commit_projectile_trap(flight, weapon, None)
    }

    fn commit_projectile_trap(&mut self, flight: &nec_game::thrown::FlightRecord,
        weapon: &nec_game::scripts::ThrowableScript, direct: Option<(i16, (i32, i32))>,
    ) -> Result<(), &'static str> {
        use super::topology::{Form, Object};
        use nec_persist::{Key, StoreWrite};
        if flight.impact.is_none() { return Err("projectile has not impacted"); }
        let marker = Key::Meta(format!("throw:placed:{}", flight.item.id()));
        if let Some(bytes) = self.inventory.store().get(&marker) {
            if direct.is_some() { return Err("trap already placed"); }
            let (at, id): ((i32, i32, i32), i32) = serde_json::from_slice(&bytes).map_err(|_| "invalid trap placement")?;
            return if self.objects_on_site(at).iter().any(|row| row.id == id && matches!(row.form, Form::Fixture { class: 19, .. })) { Ok(()) } else { Err("placed trap unavailable") };
        }
        let [x, y, z] = flight.projectile.position;
        if ![x, y, z].into_iter().all(f32::is_finite) || !(-32.0..32.0).contains(&z) { return Err("invalid trap position"); }
        let at = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let site = self.site(at).ok_or("trap square unavailable")?;
        // IsoTrap.load calls initSprite with its saved weapon, reconstructing
        // inventory-texture sprites that have no stable shared tile ID.
        let sprite = match weapon.placed_sprite.as_deref().filter(|name| !name.is_empty()) {
            Some(name) => self.map.as_ref().and_then(|map| map.tiles().sprite_id(name)).ok_or("trap sprite unavailable")?,
            None => -1,
        };
        let id = self.next_object_id().ok_or("trap identity exhausted")?;
        let mut rows = self.objects_on_site(at);
        let index = site.sprites.len() + rows.len();
        let tail = flight.item.weapon().ok_or("invalid trap weapon")?;
        let remote_control_id = flight.item.remote_control_id().ok_or("invalid trap item")?;
        let trap = nec_proto::world_item::PlacedTrap {
            sprite_id: sprite,
            placement: None,
            sensor_range: weapon.sensor_range.unwrap_or(0),
            fire_starting_chance: weapon.fire_starting_chance.unwrap_or(0),
            fire_starting_energy: weapon.fire_starting_energy.unwrap_or(0),
            fire_range: weapon.fire_range.unwrap_or(0),
            explosion_power: weapon.explosion_power.unwrap_or(0),
            explosion_range: weapon.explosion_range.unwrap_or(0),
            explosion_duration: weapon.explosion_duration.unwrap_or(0),
            explosion_start: 0.0,
            smoke_range: weapon.smoke_range.unwrap_or(0),
            noise_range: weapon.noise_range.unwrap_or(0),
            noise_duration: weapon.noise_duration.unwrap_or(0),
            noise_start: 0.0,
            extra_damage: weapon.extra_damage.unwrap_or(0.0),
            remote_control_id,
            timer: tail.explosion_timer,
            countdown_sound: weapon.countdown_sound.clone().unwrap_or_default(),
            explosion_sound: weapon.explosion_sound.clone().unwrap_or_default(),
            item: Some(flight.item.clone()), position: at,
            object_index: i32::try_from(index).map_err(|_| "trap index exhausted")?,
            is_special_object: false, is_world_object: false,
        };
        let row = Object { id, name: "IsoTrap".into(), sprite, health: 0, max_health: 0,
            form: Form::Fixture { class: 19, special: false, header: 0, body: trap.object_body() } };
        rows.push(row.clone());
        let link = serde_json::to_vec(&(at, id)).map_err(|_| "invalid trap placement")?;
        let mut writes = vec![StoreWrite::put(marker, link)];
        if let Some((actor, next)) = direct {
            writes.push(self.hand_profile_write(actor, next).map_err(|_| "missing trap profile")?);
            let mut ledger = self.projectile_flights.take().ok_or("missing trap ledger")?;
            let result = self.commit_topology_records(vec![(at, rows)], &[], writes, None,
                |inventory, records, _| ledger.place(inventory, actor, flight.clone(), records));
            self.projectile_flights = Some(ledger);
            result?;
        } else {
            self.commit_topology(at, rows, &[], writes)?;
        }
        self.projectile_trap_clocks.insert(flight.item.id(), self.world_age);
        self.tell_topology_added(at, index, &row);
        Ok(())
    }

    /// Stage one stock countdown step. A detonation is reported without
    /// consuming the last tick until blast effects can be committed with it.
    fn advance_projectile_trap(&mut self, flight: &nec_game::thrown::FlightRecord) -> Result<Option<nec_game::thrown::CountdownEvent>, &'static str> {
        use nec_game::thrown::{CountdownEvent, TrapCountdown};
        use super::topology::Form;
        let item = flight.item.id();
        let marker = nec_persist::Key::Meta(format!("throw:placed:{item}"));
        let bytes = self.inventory.store().get(&marker).ok_or("trap placement missing")?;
        let (at, id): ((i32, i32, i32), i32) = serde_json::from_slice(&bytes).map_err(|_| "invalid trap placement")?;
        let site = self.site(at).ok_or("trap square unavailable")?;
        let mut rows = self.objects_on_site(at);
        let local = rows.iter().position(|row| row.id == id).ok_or("placed trap unavailable")?;
        let row = &mut rows[local];
        let Form::Fixture { class: 19, special: false, header: 0, body } = &mut row.form else { return Err("invalid placed trap"); };
        let index = i32::try_from(site.sprites.len() + local).map_err(|_| "trap index exhausted")?;
        let wire = nec_proto::map_object::ObjectBody::Custom { class: 19, special: false, header: 0, body: body.clone() }.to_remote(row.sprite, at, index);
        let mut trap = nec_proto::world_item::PlacedTrap::decode(&wire).map_err(|_| "invalid placed trap body")?;
        if trap.item.as_ref().map(|item| item.id()) != Some(item) { return Err("trap item identity mismatch"); }
        if trap.sensor_range > 0 && trap.timer <= 0 { return Ok(Some(CountdownEvent::Armed)); }
        let last = *self.projectile_trap_clocks.entry(item).or_insert(self.world_age);
        let mut countdown = TrapCountdown { remaining: trap.timer, last_world_age: last };
        let event = countdown.update(self.world_age, self.sandbox.minutes_per_day(), trap.sensor_range);
        if event == Some(CountdownEvent::Detonate) { return Ok(event); }
        if event.is_some() {
            trap.timer = countdown.remaining;
            *body = trap.object_body();
            self.commit_topology(at, rows, &[], vec![self.world_age_write()])?;
            self.projectile_trap_clocks.insert(item, countdown.last_world_age);
        }
        Ok(event)
    }

    /// Commit the final timed countdown and its victims together. Effects
    /// remain pending for the later effect executor and may be retried.
    fn stage_timed_trap_detonation(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript) -> Result<(), &'static str> {
        use nec_persist::Key;
        let item = flight.item.id();
        let detonated = Key::Meta(format!("throw:trap-detonated:{item}"));
        if self.inventory.store().get(&detonated).is_some() { return Ok(()); }
        if self.advance_projectile_trap(flight)? != Some(nec_game::thrown::CountdownEvent::Detonate) { return Err("trap countdown not complete"); }
        self.stage_placed_trap_detonation(flight, weapon, 1)
    }

    /// Save the selected victims and transition a placed trap into detonation.
    /// An armed sensor has timer zero; a countdown bomb has one tick remaining.
    fn stage_placed_trap_detonation(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript, expected_timer: i32) -> Result<(), &'static str> {
        self.stage_trap_activation(flight,weapon,expected_timer,false,None)
    }

    fn stage_trap_activation(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript, expected_timer: i32, repeat: bool, remote_delivery: Option<(u64, &[EffectRecipient])>) -> Result<(), &'static str> {
        use nec_persist::{Key, StoreWrite};
        use super::topology::Form;
        let item = flight.item.id();
        let detonated = Key::Meta(format!("throw:trap-detonated:{item}"));
        let previous = self.inventory.store().get(&detonated).is_some();
        if previous && !repeat { return Ok(()); }
        if repeat && (!previous
            || self.inventory.store().get(&Key::Meta(format!("throw:trap-effects:{item}"))).is_none()
            || !self.pending_player_deaths.is_empty() || !self.pending_zombie_deaths.is_empty()) {
            return Err("previous trap activation incomplete");
        }
        let (at, id) = self.projectile_trap_placement(item)?;
        let site = self.site(at).ok_or("trap square unavailable")?;
        let mut rows = self.objects_on_site(at);
        let local = rows.iter().position(|row| row.id == id).ok_or("placed trap unavailable")?;
        let row = &mut rows[local];
        let Form::Fixture { class: 19, special: false, header: 0, body } = &mut row.form else { return Err("invalid placed trap"); };
        let index = i32::try_from(site.sprites.len() + local).map_err(|_| "trap index exhausted")?;
        let wire = nec_proto::map_object::ObjectBody::Custom { class: 19, special: false, header: 0, body: body.clone() }.to_remote(row.sprite, at, index);
        let mut trap = nec_proto::world_item::PlacedTrap::decode(&wire).map_err(|_| "invalid placed trap body")?;
        if trap.timer != expected_timer || trap.item.as_ref().map(|item| item.id()) != Some(item) { return Err("trap state changed"); }
        if repeat && trap.explosion_duration > 0 {
            // Stock can trigger a retained smoke trap again without extending its lifetime.
            let mut start = f64::from(trap.explosion_start);
            if !start.is_finite() || start <= 0.0 || nec_game::thrown::trap_duration_expired(
                &mut start, self.world_age, trap.explosion_duration, self.sandbox.minutes_per_day(),
            ) {
                return Ok(());
            }
        } else if repeat && !weapon.reusable {
            return Err("trap cannot repeat");
        }
        let cycle = self.projectile_cycle(item)?.checked_add(u64::from(repeat)).ok_or("trap cycle exhausted")?;
        let seed = item as u32 as u64 ^ cycle.wrapping_mul(0x9e3779b97f4a7c15);
        let (victim_writes, session) = self.projectile_victim_writes_seed(flight, weapon, self.zombie_impact_session,seed)?;
        let mut writes = if repeat { self.projectile_cleanup_writes(item)? } else { Vec::new() };
        if repeat {
            for kind in ["trap-effects", "sensor-published"] {
                writes.push(StoreWrite::delete(Key::Meta(format!("throw:{kind}:{item}"))));
            }
            if trap.explosion_duration <= 0 {
                writes.push(StoreWrite::delete(Key::Meta(format!("throw:last-noise:{item}"))));
            }
        }
        writes.extend(victim_writes);
        writes.push(StoreWrite::put(Key::Meta(format!("throw:cycle:{item}")),serde_json::to_vec(&cycle).map_err(|_| "invalid trap cycle")?));
        trap.timer = 0;
        // Stock retains these world-age timestamps in the placed object.
        // Commit them with activation so restart cannot begin a fresh duration.
        if trap.explosion_duration > 0 && trap.explosion_start == 0.0 {
            trap.explosion_start = self.world_age as f32;
        }
        if trap.noise_range > 0 && trap.noise_duration > 0 && !trap.explosion_sound.trim().is_empty() {
            trap.noise_start = self.world_age as f32;
        }
        *body = trap.object_body();
        let owner=self.names.iter().find_map(|(&id,name)| (name==&flight.owner && self.slots.get(&id)==Some(&flight.slot)).then_some(id)).unwrap_or(-1);
        let payload=nec_proto::world_item::ExplosiveTrap {position:(at.0,at.1,i8::try_from(at.2).map_err(|_| "trap floor out of range")?),item:Some((owner,flight.item.clone()))}.encode();
        writes.extend(self.placed_effect_delivery_writes(&placed_trap_event(id, cycle), &payload, remote_delivery)?);
        writes.push(StoreWrite::put(detonated, vec![1]));
        writes.push(self.world_age_write());
        self.commit_topology(at, rows, &[], writes)?;
        self.zombie_impact_session = session;
        Ok(())
    }

    /// Apply an already committed timed detonation. Stock sends the placed
    /// object and later removes it, rather than sending the instant packet.
    fn apply_timed_trap_effects(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript) -> Result<(), &'static str> {
        self.apply_placed_trap_effects(flight, weapon, None)
    }

    fn apply_placed_trap_effects(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript, ordered_activation: Option<(i32, u64)>) -> Result<(), &'static str> {
        use nec_persist::{Key, StoreWrite};
        let item = flight.item.id();
        let completed = Key::Meta(format!("throw:trap-effects:{item}"));
        if self.inventory.store().get(&completed).is_some() { return Ok(()); }
        if self.inventory.store().get(&Key::Meta(format!("throw:trap-detonated:{item}"))).is_none() { return Err("trap has not detonated"); }
        self.ignite_projectile_impact(flight, weapon)?;
        let marker = Key::Meta(format!("throw:published:{item}"));
        if self.inventory.store().get(&marker).is_none() {
            let (at, object) = self.projectile_trap_placement(item)?;
            let event = placed_trap_event(object, self.projectile_cycle(item)?);
            let radius = weapon.noise_range.unwrap_or(0);
            let radius = if radius > 0 { radius } else if weapon.explosion_sound.is_some() { 50 } else { 0 };
            let mut writes=vec![StoreWrite::put(marker,vec![1])];
            writes.extend(self.projectile_noise_write(&event, at, radius)?);
            self.inventory.store_mut().commit(&writes).map_err(|_| "trap noise commit failed")?;
            self.restore_projectile_noises();
        }
        let mut first_error = None;
        for result in [self.burn_projectile_impact(flight, weapon), self.injure_projectile_victims_for_activation(flight, ordered_activation),
            self.injure_projectile_animals(flight, weapon), self.injure_projectile_zombies(flight, weapon)] {
            if let Err(error) = result { first_error.get_or_insert(error); }
        }
        if let Some(error) = first_error { return Err(error); }
        self.inventory.store_mut().commit(&[StoreWrite::put(completed, vec![1])]).map_err(|_| "trap effects commit failed")
    }

    /// Stock sensor activation broadcasts an itemless packet 138 before the
    /// placed object is removed. This marker suppresses repeat publication.
    fn publish_sensor_trigger(&mut self, flight: &nec_game::thrown::FlightRecord) -> Result<(), &'static str> {
        use nec_persist::{Key, StoreWrite};
        let item = flight.item.id();
        if self.inventory.store().get(&Key::Meta(format!("throw:trap-detonated:{item}"))).is_none() { return Err("sensor has not detonated"); }
        let marker = Key::Meta(format!("throw:sensor-published:{item}"));
        if self.inventory.store().get(&marker).is_some() { return Ok(()); }
        let [x, y, z] = flight.projectile.position;
        if ![x, y, z].into_iter().all(f32::is_finite) || !(-32.0..32.0).contains(&z) { return Err("invalid sensor position"); }
        let position = (x.floor() as i32, y.floor() as i32, z.floor() as i8);
        self.inventory.store_mut().commit(&[StoreWrite::put(marker, vec![1])]).map_err(|_| "sensor publication commit failed")?;
        let packet = nec_proto::world_item::ExplosiveTrap { position, item: None }.encode();
        self.push(super::Target::Near, nec_proto::PacketType::AddExplosiveTrap, packet);
        Ok(())
    }

    fn advance_trap_duration(&mut self, flight: &nec_game::thrown::FlightRecord) -> Result<bool, &'static str> {
        let item = flight.item.id();
        let (at, id) = self.projectile_trap_placement(item)?;
        let site = self.site(at).ok_or("trap square unavailable")?;
        let mut rows = self.objects_on_site(at);
        let local = rows.iter().position(|row| row.id == id).ok_or("placed trap unavailable")?;
        let row = &mut rows[local];
        let super::topology::Form::Fixture { class: 19, special: false, header: 0, body } = &mut row.form else { return Err("invalid placed trap"); };
        let wire = nec_proto::map_object::ObjectBody::Custom { class: 19, special: false, header: 0, body: body.clone() }
            .to_remote(row.sprite,at,(site.sprites.len()+local) as i32);
        let mut trap = nec_proto::world_item::PlacedTrap::decode(&wire).map_err(|_| "invalid trap body")?;
        if trap.item.as_ref().map(|item| item.id()) != Some(flight.item.id()) { return Err("trap identity changed"); }
        let mut start = f64::from(trap.explosion_start);
        let expired = trap.explosion_duration > 0 && nec_game::thrown::trap_duration_expired(&mut start,self.world_age,trap.explosion_duration,self.sandbox.minutes_per_day());
        let mut noise_start = f64::from(trap.noise_start);
        let noise_expired = trap.noise_start > 0.0 && nec_game::thrown::trap_duration_expired(
            &mut noise_start,self.world_age,trap.noise_duration,self.sandbox.minutes_per_day());
        let next_noise_start = if noise_expired { 0.0 } else { noise_start as f32 };
        if start as f32 != trap.explosion_start || next_noise_start != trap.noise_start {
            trap.explosion_start = start as f32;
            trap.noise_start = next_noise_start;
            *body = trap.object_body();
            self.commit_topology(at,rows,&[],vec![self.world_age_write()])?;
        }
        if !expired {
            self.refresh_trap_smoke_area(at,trap.smoke_range)?;
            if trap.noise_start > 0.0 && trap.noise_range > 0 {
                let mut noise_start = f64::from(trap.noise_start);
                if !nec_game::thrown::trap_duration_expired(&mut noise_start,self.world_age,trap.noise_duration,self.sandbox.minutes_per_day()) {
                    let key = nec_persist::Key::Meta(format!("throw:last-noise:{item}"));
                    let last: f64 = match self.inventory.store().get(&key) {
                        Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| "invalid trap noise clock")?,
                        None => 0.0,
                    };
                    if !last.is_finite() { return Err("invalid trap noise clock"); }
                    let rewound = last > self.world_age;
                    let last = last.min(self.world_age);
                    if rewound || self.world_age - last > 1.0 / self.sandbox.minutes_per_day() {
                        let bytes = serde_json::to_vec(&self.world_age).map_err(|_| "invalid trap noise time")?;
                        let mut writes=vec![nec_persist::StoreWrite::put(key,bytes)];
                        if !rewound {
                            let event = placed_trap_event(id, self.projectile_cycle(item)?);
                            writes.extend(self.projectile_noise_pulse_write(&event, self.world_age.to_bits(), at, trap.noise_range)?);
                        }
                        self.inventory.store_mut().commit(&writes).map_err(|_| "trap noise clock save failed")?;
                        if !rewound { self.restore_projectile_noises(); }
                    }
                }
            }
        }
        Ok(expired)
    }

    /// Remove a disposable placed trap with its flight and recovery records.
    fn cleanup_timed_trap(&mut self, flight: &nec_game::thrown::FlightRecord) -> Result<(), &'static str> {
        use nec_persist::{Key, StoreWrite};
        let item = flight.item.id();
        if self.inventory.store().get(&Key::Meta(format!("throw:trap-effects:{item}"))).is_none() { return Err("trap effects pending"); }
        let weapon = &self.inventory.catalog().info(flight.item.registry_id()).ok_or("weapon missing")?.script.weapon.throwable;
        if weapon.reusable && weapon.explosion_duration.unwrap_or(0) <= 0 {
            self.advance_trap_duration(flight)?;
            return Ok(());
        }
        if weapon.explosion_duration.unwrap_or(0) > 0 && !self.advance_trap_duration(flight)? { return Ok(()); }
        if self.projectile_flights.as_ref().and_then(|ledger| ledger.get(item)).is_none_or(|saved| saved.impact.is_none()) { return Err("pending flight unavailable"); }
        if !self.pending_player_deaths.is_empty() || !self.pending_zombie_deaths.is_empty() { return Err("corpse save pending"); }
        let link_key = Key::Meta(format!("throw:placed:{item}"));
        let bytes = self.inventory.store().get(&link_key).ok_or("trap placement missing")?;
        let (at, id): ((i32, i32, i32), i32) = serde_json::from_slice(&bytes).map_err(|_| "invalid trap placement")?;
        let site = self.site(at).ok_or("trap square unavailable")?;
        let mut rows = self.objects_on_site(at);
        let local = rows.iter().position(|row| row.id == id).ok_or("placed trap unavailable")?;
        let index = site.sprites.len() + local;
        rows.remove(local);
        let mut writes = self.projectile_cleanup_writes(item)?;
        writes.push(StoreWrite::delete(link_key));
        writes.push(StoreWrite::delete(Key::Meta(format!("throw:trap-detonated:{item}"))));
        writes.push(StoreWrite::delete(Key::Meta(format!("throw:trap-effects:{item}"))));
        writes.push(StoreWrite::delete(Key::Meta(format!("throw:sensor-published:{item}"))));
        writes.push(StoreWrite::delete(Key::Meta(format!("throw:last-noise:{item}"))));
        writes.push(StoreWrite::delete(Key::Meta(format!("throw:cycle:{item}"))));
        writes.push(StoreWrite::delete(flight.key()));
        self.commit_topology(at, rows, &[], writes)?;
        let removed = self.projectile_flights.as_mut().expect("checked ledger").forget_committed(item);
        debug_assert!(removed);
        self.projectile_trap_clocks.remove(&item);
        self.tell_topology_removed(at, index);
        Ok(())
    }

    fn projectile_countdown_sound(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript, remaining: i32) {
        let triggered = self.inventory.catalog().info(flight.item.registry_id()).is_some_and(|info| info.full_type.ends_with("Triggered"));
        if triggered {
            let sound = weapon.countdown_sound.as_deref().filter(|sound| !sound.trim().is_empty())
                .unwrap_or(if remaining == 1 { "TrapTimerExpired" } else { "TrapTimerLoop" });
            let [x, y, z] = flight.projectile.position;
            self.emit_world_audio((x.floor() as i32, y.floor() as i32, z.floor() as i32), sound);
        }
    }

    fn tick_timed_projectile_trap(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript) -> Result<(), &'static str> {
        let item = flight.item.id();
        let detonated = nec_persist::Key::Meta(format!("throw:trap-detonated:{item}"));
        if self.inventory.store().get(&detonated).is_none() {
            self.place_projectile_trap(flight, weapon)?;
            match self.advance_projectile_trap(flight)? {
                Some(nec_game::thrown::CountdownEvent::Detonate) => self.stage_timed_trap_detonation(flight, weapon)?,
                Some(nec_game::thrown::CountdownEvent::Tick(remaining)) => {
                    self.projectile_countdown_sound(flight, weapon, remaining);
                    return Ok(());
                }
                _ => return Ok(()),
            }
        }
        self.apply_timed_trap_effects(flight, weapon)?;
        self.cleanup_timed_trap(flight)
    }

    fn tick_sensor_projectile_trap(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript, sensor_due: bool) -> Result<(), &'static str> {
        let marker = nec_persist::Key::Meta(format!("throw:trap-detonated:{}", flight.item.id()));
        let completed = nec_persist::Key::Meta(format!("throw:trap-effects:{}",flight.item.id()));
        if weapon.reusable && sensor_due && self.inventory.store().get(&completed).is_some() {
            let [x,y,z] = flight.projectile.position;
            if self.projectile_sensor_detects((x.floor() as i32,y.floor() as i32,z.floor() as i32),weapon.sensor_range.unwrap_or(0)) {
                self.stage_trap_activation(flight,weapon,0,true,None)?;
            }
        }
        if self.inventory.store().get(&marker).is_none() {
            self.place_projectile_trap(flight, weapon)?;
            match self.advance_projectile_trap(flight)? {
                Some(nec_game::thrown::CountdownEvent::Armed) if sensor_due => {},
                Some(nec_game::thrown::CountdownEvent::Tick(remaining)) => {
                    self.projectile_countdown_sound(flight, weapon, remaining);
                    return Ok(());
                }
                _ => return Ok(()),
            }
            let [x, y, z] = flight.projectile.position;
            if ![x, y, z].into_iter().all(f32::is_finite) { return Err("invalid sensor position"); }
            let at = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
            if !self.projectile_sensor_detects(at, weapon.sensor_range.unwrap_or(0)) { return Ok(()); }
            self.stage_placed_trap_detonation(flight, weapon, 0)?;
        }
        self.publish_sensor_trigger(flight)?;
        self.apply_timed_trap_effects(flight, weapon)?;
        self.cleanup_timed_trap(flight)
    }

    /// Retire pending hits when the exact victim dies by any cause. The
    /// caller commits these records together with the corpse and raised state.
    pub(super) fn projectile_zombie_death_writes(&self, zombie: i16) -> Result<Vec<nec_persist::StoreWrite>, &'static str> {
        let incarnation = self.zombies.incarnation(zombie).ok_or("zombie unavailable")?;
        let source = self.reanimations.source_of(zombie);
        let entries = self.inventory.store().meta_entries("throw:zombie-victims:").map_err(|_| "cannot read projectile zombie victims")?;
        let mut writes = Vec::new();
        for (key, bytes) in entries {
            let item = key.strip_prefix("throw:zombie-victims:").and_then(|s| s.parse::<i32>().ok()).ok_or("invalid zombie snapshot key")?;
            let (session, victims) = decode_zombie_victims(&bytes)?;
            for (id, generation, saved_source, durable) in victims {
                let same_runtime = self.zombie_impact_session == Some(session) && id == zombie && generation == incarnation;
                let same_raised = source.is_some() && source == saved_source;
                let same_ordinary = durable.is_some() && durable == self.zombies.ordinary_identity(zombie);
                if same_runtime || same_raised || same_ordinary {
                    let marker = nec_persist::Key::Meta(format!("throw:zombie-injury:{item}:{session}:{id}:{generation}"));
                    if self.inventory.store().get(&marker).is_none() {
                        writes.push(nec_persist::StoreWrite::put(marker, vec![1]));
                    }
                }
            }
        }
        Ok(writes)
    }
    /// Retire unprocessed impacts for the dying character in the same commit
    /// that deletes its profile, so a replacement in the slot cannot inherit them.
    pub(super) fn projectile_death_writes(&self, player: i16) -> Result<Vec<nec_persist::StoreWrite>, &'static str> {
        let entries = self.inventory.store().meta_entries("throw:victims:").map_err(|_| "cannot read projectile victims")?;
        if entries.is_empty() { return Ok(Vec::new()); }
        let name = self.names.get(&player).ok_or("missing dying player name")?;
        let slot = self.slots.get(&player).ok_or("missing dying player slot")?;
        let mut writes = Vec::new();
        for (key, bytes) in entries {
            let Some(item) = key.strip_prefix("throw:victims:").and_then(|s| s.parse::<i32>().ok()) else { return Err("invalid projectile victim key"); };
            let victims: Vec<(String, i16)> = serde_json::from_slice(&bytes).map_err(|_| "invalid projectile victim snapshot")?;
            for (index, (victim, victim_slot)) in victims.iter().enumerate() {
                if victim == name && victim_slot == slot {
                    writes.push(nec_persist::StoreWrite::put(nec_persist::Key::Meta(format!("throw:injury:{item}:{index}")), vec![1]));
                    if let Ok((_, placement)) = self.projectile_trap_placement(item) {
                        let corpse = projectile_corpse_key(item, placement, self.projectile_cycle(item)?, index);
                        if self.inventory.store().get(&corpse).is_some() {
                            writes.push(nec_persist::StoreWrite::delete(corpse));
                        }
                    }
                }
            }
        }
        Ok(writes)
    }

    pub(super) fn prepare_trap_pickup(&self, actor: i16, request: &nec_proto::timed_action::TimedRequest) -> Result<(i32,i32), &'static str> {
        use nec_proto::timed_action::{arguments,Argument};
        let args = arguments(&request.arguments).map_err(|_| "invalid trap pickup arguments")?;
        if !matches!(Argument::named(&args,"character"),Some(Argument::Player(id,0)) if self.wire_player_is(actor,*id)) { return Err("invalid trap taker"); }
        let Some(Argument::Object(object)) = Argument::named(&args,"trap") else { return Err("missing trap object"); };
        let at = (object.x,object.y,i32::from(object.z));
        if !self.near_site(actor,at,2.0) { return Err("trap out of reach"); }
        let (_,row) = self.dynamic_object(at,i32::from(object.index)).ok_or("trap unavailable")?;
        if !matches!(row.form,super::topology::Form::Fixture { class: 19,.. }) { return Err("not a trap"); }
        let ledger = self.projectile_flights.as_ref().ok_or("trap ledger unavailable")?;
        ledger.pending().find_map(|flight| {
            let bytes = self.inventory.store().get(&nec_persist::Key::Meta(format!("throw:placed:{}",flight.item.id())))?;
            let saved: ((i32,i32,i32),i32) = serde_json::from_slice(&bytes).ok()?;
            (saved == (at,row.id)).then_some((flight.item.id(),row.id))
        }).ok_or("trap item unavailable")
    }

    pub(super) fn complete_trap_pickup(&mut self, actor: i16, item: i32, object: i32) -> Result<(), &'static str> {
        let bytes = self.inventory.store().get(&nec_persist::Key::Meta(format!("throw:placed:{item}"))).ok_or("trap placement missing")?;
        let (_,current): ((i32,i32,i32),i32) = serde_json::from_slice(&bytes).map_err(|_| "invalid trap placement")?;
        if current != object { return Err("trap placement changed"); }
        self.pickup_projectile_trap(actor,item)
    }

    /// Transfer a retained trap item and remove all projectile ownership in one
    /// transaction. Timed-action admission is connected separately.
    pub(super) fn pickup_projectile_trap(&mut self, actor: i16, item: i32) -> Result<(), &'static str> {
        use nec_persist::{Key,StoreWrite};
        let flight = self.projectile_flights.as_ref().and_then(|ledger| ledger.get(item)).cloned().ok_or("trap flight missing")?;
        if self.dead.contains(&actor) || self.pending_player_deaths.contains_key(&actor) { return Err("invalid trap taker"); }
        let key = Key::Meta(format!("throw:placed:{item}"));
        let bytes = self.inventory.store().get(&key).ok_or("trap placement missing")?;
        let (at,id): ((i32,i32,i32),i32) = serde_json::from_slice(&bytes).map_err(|_| "invalid trap placement")?;
        if !self.near_site(actor,at,2.0) { return Err("trap out of reach"); }
        if self.inventory.store().get(&Key::Meta(format!("throw:trap-detonated:{item}"))).is_some()
            && (self.inventory.store().get(&Key::Meta(format!("throw:trap-effects:{item}"))).is_none()
                || self.remote_activation_in_progress(item, id)?) { return Err("trap effects pending"); }
        let site = self.site(at).ok_or("trap square unavailable")?;
        let mut rows = self.objects_on_site(at);
        let local = rows.iter().position(|row| row.id == id && matches!(row.form,super::topology::Form::Fixture { class: 19,.. })).ok_or("trap unavailable")?;
        let index = site.sprites.len()+local;
        rows.remove(local);
        let edits = vec![nec_game::inventory::ItemEdit { container: nec_proto::inventory::ContainerId::PlayerInventory { player: actor }, remove: None, insert: Some(flight.item.clone()) }];
        let mut writes = self.projectile_cleanup_writes(item)?;
        writes.push(StoreWrite::delete(key));
        writes.push(StoreWrite::delete(flight.key()));
        for kind in ["trap-detonated","trap-effects","sensor-published","last-noise","cycle"] {
            writes.push(StoreWrite::delete(Key::Meta(format!("throw:{kind}:{item}"))));
        }
        self.commit_topology(at,rows,&edits,writes)?;
        self.projectile_flights.as_mut().expect("checked ledger").forget_committed(item);
        self.projectile_trap_clocks.remove(&item);
        self.tell_topology_removed(at,index);
        self.publish_item_edits(actor,edits);
        self.sync_carry_change(actor);
        Ok(())
    }

    fn projectile_trap_placement(&self, item: i32) -> Result<((i32, i32, i32), i32), &'static str> {
        let key = nec_persist::Key::Meta(format!("throw:placed:{item}"));
        let link = self.inventory.store().get(&key).ok_or("trap placement missing")?;
        serde_json::from_slice(&link).map_err(|_| "invalid trap placement")
    }

    pub(super) fn projectile_cycle(&self, item: i32) -> Result<u64, &'static str> {
        match self.inventory.store().get(&nec_persist::Key::Meta(format!("throw:cycle:{item}"))) {
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| "invalid trap cycle"),
            None => Ok(0),
        }
    }

    fn projectile_random_seed(&self, item: i32) -> Result<u64, &'static str> {
        Ok(item as u32 as u64 ^ self.projectile_cycle(item)?.wrapping_mul(0x9e3779b97f4a7c15))
    }

    /// Snapshot victims at detonation, not when a timed projectile lands.
    /// The caller commits the returned records with the relevant transition.
    fn projectile_victim_writes(&self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript, session: Option<u64>) -> Result<(Vec<nec_persist::StoreWrite>, Option<u64>), &'static str> {
        self.projectile_victim_writes_seed(flight,weapon,session,self.projectile_random_seed(flight.item.id())?)
    }

    fn projectile_victim_writes_seed(&self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript, session: Option<u64>, seed: u64) -> Result<(Vec<nec_persist::StoreWrite>, Option<u64>), &'static str> {
        use nec_persist::{Key, StoreWrite};
        let [x, y, z] = flight.projectile.position;
        let center = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        if self.site(center).is_none() { return Err("impact square unavailable"); }
        let mut rng = nec_game::loot::Rng::new(seed ^ 0xa9b7_31d5);
        let plan = self.plan_blast_squares(center, weapon, &mut rng);
        let animal_victims = self.projectile_animal_victims(&plan)?;
        let squares: Vec<_> = plan.iter().filter_map(|(mode, square)| (*mode == nec_game::thrown::BlastMode::Explosion).then_some(square.at)).collect();
        let zombies = self.zombies.in_blast_squares(&squares);
        let mut writes = vec![StoreWrite::put(Key::Meta(format!("throw:plan:{}", flight.item.id())),
            serde_json::to_vec(&save_blast_plan(&plan)).map_err(|_| "invalid blast plan")?)];
        let mut session = session;
        if !zombies.is_empty() {
            let epoch = match session {
                Some(epoch) => epoch,
                None => {
                    let key = Key::Meta("throw:zombie-session".into());
                    let previous = match self.inventory.store().get(&key) {
                        Some(bytes) => u64::from_be_bytes(bytes.as_slice().try_into().map_err(|_| "invalid zombie session")?),
                        None => 0,
                    };
                    let epoch = previous.checked_add(1).ok_or("zombie session exhausted")?;
                    writes.push(StoreWrite::put(key, epoch.to_be_bytes().to_vec()));
                    session = Some(epoch);
                    epoch
                }
            };
            let victims: Vec<_> = zombies.into_iter().filter_map(|id| self.zombies.incarnation(id).map(|incarnation| (id, incarnation, self.reanimations.source_of(id), self.zombies.ordinary_identity(id)))).collect();
            writes.push(StoreWrite::put(Key::Meta(format!("throw:zombie-victims:{}", flight.item.id())), serde_json::to_vec(&(epoch, victims)).map_err(|_| "invalid zombie identities")?));
        }
        writes.push(StoreWrite::put(Key::Meta(format!("throw:animal-victims:{}", flight.item.id())), serde_json::to_vec(&animal_victims).map_err(|_| "invalid animal identities")?));
        let attacker = self.names.iter().find_map(|(&id, name)| (name == &flight.owner && self.slots.get(&id) == Some(&flight.slot)).then_some(id));
        let attacker_safe = attacker.map(|id| self.safety_state(id).enabled);
        let mut victims: Vec<(String, i16)> = self.positions.iter().filter_map(|(&id, &(px, py, pz))| {
            let at = (px.floor() as i32, py.floor() as i32, pz.floor() as i32);
            let eligible_square = plan.iter().any(|(mode, square)| *mode == nec_game::thrown::BlastMode::Explosion && square.at == at);
            let allowed = nec_game::thrown::blast_affects_player(attacker == Some(id), self.health_rules.pvp, self.safety_state(id).enabled, attacker_safe);
            if !eligible_square || !allowed || self.dead.contains(&id) { return None; }
            Some((self.names.get(&id)?.clone(), *self.slots.get(&id)?))
        }).collect();
        victims.sort();
        writes.push(StoreWrite::put(Key::Meta(format!("throw:victims:{}", flight.item.id())), serde_json::to_vec(&victims).map_err(|_| "invalid player identities")?));
        Ok((writes, session))
    }
    fn instant_effect_audience(&self) -> InstantEffectAudience {
        let stock = self.positions.keys().filter_map(|&actor| {
            if self.effect_delivery.ready.contains(&actor) {
                return None;
            }
            self.effect_recipient(actor).map(|(name, slot)| (name.to_owned(), slot))
        }).collect();
        InstantEffectAudience { negotiated: self.negotiated_effect_recipients(), stock }
    }

    fn advance_projectile_flights(&mut self) -> bool {
        let Some(ledger) = self.projectile_flights.as_ref() else { return false; };
        // Keep the map immutable during collision planning and persist through
        // the inventory store only after the complete step has been staged.
        let catalog = self.inventory.catalog();
        let world = ProjectileWorld(self);
        let (mut next, mut writes) = ledger.plan_advance(&world, |flight, collision| {
            if catalog.info(flight.item.registry_id()).and_then(|info| info.script.weapon.physics_object.as_deref()) == Some("Base.Ball") {
                return collision.filter(|collision| matches!(collision, Collision::Ground | Collision::WallX | Collision::WallY));
            }
            let timer = catalog.info(flight.item.registry_id())
                .and_then(|info| info.script.weapon.throwable.trigger_timer).unwrap_or(0);
            if timer > 0 {
                (u64::from(flight.ticks) * 3 >= timer as u64).then_some(Collision::Timed)
            } else { collision }
        });
        let new_impacts: Vec<_> = next.pending().filter(|flight| ledger.get(flight.item.id()).is_some_and(|old| old.impact.is_none())).cloned().collect();
        let mut session = self.zombie_impact_session;
        for flight in &new_impacts {
            if catalog.info(flight.item.registry_id()).and_then(|info| info.script.weapon.physics_object.as_deref()) == Some("Base.Ball") { continue; }
            let Some((weapon, remote)) = self.projectile_weapon(flight) else {
                next.defer(ledger, flight.item.id(), &mut writes);
                continue;
            };
            // Delayed and sensor traps select victims when they detonate, not
            // when the projectile lands.
            let disposition = nec_game::thrown::trap_disposition(&weapon, remote);
            if !disposition.instant { continue; }
            let planned = self.projectile_victim_writes(flight, &weapon, session).and_then(|(mut victim_writes, session)| {
                // Capture the audience at impact. Publication may have to
                // wait for ignition to commit or resume in a new process.
                if !disposition.place_in_world {
                    let audience = serde_json::to_vec(&self.instant_effect_audience()).map_err(|_| "invalid effect audience")?;
                    victim_writes.push(nec_persist::StoreWrite::put(instant_effect_audience_key(flight.item.id()), audience));
                }
                Ok((victim_writes, session))
            });
            match planned {
                Ok((victim_writes, next_session)) => {
                    writes.extend(victim_writes);
                    session = next_session;
                }
                Err(_) => next.defer(ledger, flight.item.id(), &mut writes),
            }
        }
        if !writes.is_empty() && self.inventory.store_mut().commit(&writes).is_err() {
            eprintln!("projectile step commit failed; retaining previous flight state");
            return false;
        }
        self.zombie_impact_session = session;
        self.projectile_flights = Some(next);
        true
    }

    pub(super) fn tick_projectiles(&mut self, now: u64) {
        if now < self.next_projectile_ms || self.shutdown_requested {
            return;
        }
        if self.advance_projectile_flights() {
            // Dedicated physics uses a fixed 10 Hz step. Carry ordinary
            // scheduling jitter forward instead of adding it to every step.
            // Skip missed deadlines after a stall without replaying impacts.
            let elapsed = (now - self.next_projectile_ms) / 100 + 1;
            self.next_projectile_ms = self.next_projectile_ms.saturating_add(elapsed.saturating_mul(100));
            let sensor_due = now >= self.next_projectile_sensor_ms;
            if sensor_due {
                let elapsed_intervals = (now - self.next_projectile_sensor_ms) / 1000 + 1;
                self.next_projectile_sensor_ms = self.next_projectile_sensor_ms.saturating_add(elapsed_intervals.saturating_mul(1000));
            }
            let remote_queue = self.retry_remote_traps();
            let pending: Vec<_> = self.projectile_flights.as_ref().unwrap().pending().cloned().collect();
            for flight in pending {
                if self.inventory.catalog().info(flight.item.registry_id()).and_then(|info| info.script.weapon.physics_object.as_deref()) == Some("Base.Ball") {
                    if let Err(error) = self.settle_projectile_ball(&flight) { eprintln!("projectile ball pending: {error}"); }
                    continue;
                }
                let Some((weapon, remote)) = self.projectile_weapon(&flight) else { continue; };
                // Delayed/sensor/remote trap placement has its own lifecycle.
                let disposition = nec_game::thrown::trap_disposition(&weapon, remote);
                if disposition.instant && disposition.place_in_world {
                    let result = self.place_projectile_trap(&flight,&weapon)
                        .and_then(|()| self.stage_placed_trap_detonation(&flight,&weapon,0))
                        .and_then(|()| self.apply_timed_trap_effects(&flight,&weapon))
                        .and_then(|()| self.cleanup_timed_trap(&flight));
                    if let Err(error) = result { eprintln!("duration projectile trap pending: {error}"); }
                    continue;
                }
                if !disposition.instant {
                    if remote != -1 || weapon.remote {
                        let Some(remote_queue) = remote_queue.as_ref() else { continue; };
                        let item = flight.item.id();
                        if let Some(queued_cycle) = self.remote_queued_cycle(remote_queue, item) {
                            // The queued cycle owns activation. A previous completed cycle
                            // can still refresh its effects or expire while the queue waits.
                            if self.projectile_cycle(item).ok().and_then(|cycle| cycle.checked_add(1)) == Some(queued_cycle)
                                && self.inventory.store().get(&nec_persist::Key::Meta(format!("throw:trap-effects:{item}"))).is_some()
                            {
                                if let Err(error) = self.cleanup_timed_trap(&flight) { eprintln!("remote trap duration pending: {error}"); }
                            }
                            continue;
                        }
                        let detonated = nec_persist::Key::Meta(format!("throw:trap-detonated:{}", flight.item.id()));
                        let result = if self.inventory.store().get(&detonated).is_some() {
                            self.apply_timed_trap_effects(&flight, &weapon).and_then(|()| self.cleanup_timed_trap(&flight))
                        } else if weapon.explosion_timer.unwrap_or(0) > 0 {
                            self.tick_timed_projectile_trap(&flight, &weapon)
                        } else { self.place_projectile_trap(&flight, &weapon) };
                        if let Err(error) = result { eprintln!("remote projectile trap pending: {error}"); }
                        continue;
                    }
                    if weapon.sensor_range.unwrap_or(0) > 0 {
                        if let Err(error) = self.tick_sensor_projectile_trap(&flight, &weapon, sensor_due) {
                            eprintln!("sensor projectile trap pending: {error}");
                        }
                        continue;
                    }
                    if weapon.explosion_timer.unwrap_or(0) <= 0 { continue; }
                    if let Err(error) = self.tick_timed_projectile_trap(&flight, &weapon) {
                        eprintln!("timed projectile trap pending: {error}");
                    }
                    continue;
                }
                if let Err(error) = self.ignite_projectile_impact(&flight, &weapon) {
                    eprintln!("projectile ignition pending: {error}");
                    continue;
                }
                let mut complete = true;
                if let Err(error) = self.publish_projectile_impact(&flight, &weapon) {
                    eprintln!("projectile impact publication pending: {error}");
                    complete = false;
                }
                if let Err(error) = self.burn_projectile_impact(&flight, &weapon) {
                    eprintln!("projectile square burn pending: {error}");
                    complete = false;
                }
                if let Err(error) = self.injure_projectile_victims(&flight) {
                    eprintln!("projectile victim injury pending: {error}");
                    complete = false;
                }
                if let Err(error) = self.injure_projectile_animals(&flight, &weapon) {
                    eprintln!("projectile animal injury pending: {error}");
                    complete = false;
                }
                if let Err(error) = self.injure_projectile_zombies(&flight, &weapon) {
                    eprintln!("projectile zombie injury pending: {error}");
                    complete = false;
                }
                // Reusable or duration-based traps must first gain their own
                // durable lifecycle. Pending deaths may still depend on the
                // saved victim records during corpse recovery.
                if complete && !disposition.place_in_world && self.pending_player_deaths.is_empty() && self.pending_zombie_deaths.is_empty() {
                    if let Err(error) = self.cleanup_projectile_impact(flight.item.id()) {
                        eprintln!("projectile cleanup pending: {error}");
                    }
                }
            }
        }
    }

    fn settle_projectile_ball(&mut self, flight: &nec_game::thrown::FlightRecord) -> Result<(), &'static str> {
        if !matches!(flight.impact, Some(Collision::Ground | Collision::WallX | Collision::WallY)) { return Err("ball has not landed"); }
        let item = flight.item.id();
        let ledger = self.projectile_flights.as_mut().ok_or("ball flight unavailable")?;
        if ledger.get(item) != Some(flight) { return Err("ball flight unavailable"); }
        let [x, y, z] = flight.projectile.position;
        if ![x, y, z].into_iter().all(f32::is_finite) || !(-32.0..32.0).contains(&z) { return Err("invalid ball position"); }
        // IsoBall.Fall adds the ball only for the local owner. A dedicated
        // server emits noise but never creates a second, persistent item.
        ledger.resolve(self.inventory.store_mut(), item, Vec::new()).map_err(|_| "ball landing commit failed")?;
        self.emit_ball_impact_noise((x.floor() as i32, y.floor() as i32, 0));
        Ok(())
    }

    fn cleanup_projectile_impact(&mut self, item: i32) -> Result<(), &'static str> {
        let writes = self.projectile_cleanup_writes(item)?;
        let mut ledger = self.projectile_flights.take().ok_or("projectile ledger unavailable")?;
        let result = ledger.resolve(self.inventory.store_mut(), item, writes).map_err(|_| "projectile cleanup commit failed");
        self.projectile_flights = Some(ledger);
        result
    }

    fn projectile_cleanup_writes(&self, item: i32) -> Result<Vec<nec_persist::StoreWrite>, &'static str> {
        use nec_persist::{Key, StoreWrite};
        let mut writes = Vec::new();
        for kind in ["victims", "animal-victims", "zombie-victims", "plan", "ignition", "published"] {
            writes.push(StoreWrite::delete(Key::Meta(format!("throw:{kind}:{item}"))));
        }
        for kind in ["injury", "injury-corpse", "animal-injury", "zombie-injury", "burn"] {
            let prefix = format!("throw:{kind}:{item}:");
            let entries = self.inventory.store().meta_entries(&prefix).map_err(|_| "cannot read projectile markers")?;
            writes.extend(entries.into_iter().map(|(key, _)| StoreWrite::delete(Key::Meta(key))));
        }
        Ok(writes)
    }

    fn injure_projectile_zombies(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript) -> Result<(), &'static str> {
        let key = nec_persist::Key::Meta(format!("throw:zombie-victims:{}", flight.item.id()));
        let Some(bytes) = self.inventory.store().get(&key) else { return Ok(()); };
        let (session, victims) = decode_zombie_victims(&bytes)?;
        let owner = self.names.iter().find_map(|(&id, name)| (name == &flight.owner && self.slots.get(&id) == Some(&flight.slot)).then_some(id)).unwrap_or(-1);
        let mut first_error = None;
        for (original_id, incarnation, source, durable) in victims {
            let result = (|| -> Result<(), &'static str> {
                let marker = nec_persist::Key::Meta(format!("throw:zombie-injury:{}:{session}:{original_id}:{incarnation}", flight.item.id()));
                if self.inventory.store().get(&marker).is_some() { return Ok(()); }
                let id = if let Some(identity)=durable {
                    self.zombies.ordinary_online_id(identity).ok_or("original ordinary zombie unavailable")?
                } else if self.zombie_impact_session == Some(session) && self.zombies.incarnation(original_id) == Some(incarnation) {
                    original_id
                } else {
                    source.and_then(|source| self.reanimations.raised_for_source(source)).ok_or("original zombie unavailable")?
                };
                if self.zombie_death_pending(id) { return Err("zombie corpse commit pending"); }
                let health = self.zombies.health(id).ok_or("zombie unavailable")?;
                let mut rng = nec_game::loot::Rng::new(self.projectile_random_seed(flight.item.id())? ^ (original_id as u16 as u64).rotate_left(19));
                let unit = rng.below(1 << 20) as f32 / (1 << 20) as f32;
                let damage = nec_game::thrown::explosion_hit_strength(weapon.explosion_power.unwrap_or(0), weapon.extra_damage.unwrap_or(0.0), unit).max(0.0);
                if damage < health {
                    let mut writes = vec![nec_persist::StoreWrite::put(marker, vec![1])];
                    let next = if source.is_some() {
                        let mut packet = self.zombies.packet(id).ok_or("zombie unavailable")?.clone();
                        packet.health = (((health - damage) * nec_proto::zombie::HEALTH_SCALE) as i16).max(1);
                        let next = self.reanimations.with_packet(id, packet).ok_or("raised zombie unavailable")?;
                        writes.push(next.write());
                        Some(next)
                    } else {
                        if let Some(write)=self.ordinary_zombie_health_write(id,health-damage)? { writes.push(write); }
                        None
                    };
                    self.inventory.store_mut().commit(&writes).map_err(|_| "zombie injury commit failed")?;
                    self.zombies.take_health(id, damage);
                    if let Some(next) = next { self.reanimations = next; }
                } else {
                    // Corpse creation owns the fatal transition. Leave the live
                    // health untouched until it commits, including when no corpse
                    // square is available or the store requests a retry.
                    let packet = self.zombies.packet(id).ok_or("zombie unavailable")?;
                    let state = self.zombies.zombie(id).ok_or("zombie unavailable")?;
                    let at = (state.x, state.y, packet.z.unwrap_or(0));
                    self.zombie_died_with_records(id, at, owner, 0.0, vec![nec_persist::StoreWrite::put(marker.clone(), vec![1])]);
                    if self.zombie_death_pending(id) { return Err("zombie corpse commit pending"); }
                    if self.inventory.store().get(&marker).is_none() { return Err("zombie corpse square unavailable"); }
                }
                Ok(())
            })();
            if let Err(error) = result { first_error.get_or_insert(error); }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub(super) fn injure_projectile_animals(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript) -> Result<(), &'static str> {
        let key = nec_persist::Key::Meta(format!("throw:animal-victims:{}", flight.item.id()));
        let bytes = self.inventory.store().get(&key).ok_or("animal victim snapshot missing")?;
        let (victims, mut first_error): (Vec<(i32, Option<f32>)>, Option<&'static str>) = match serde_json::from_slice(&bytes) {
            Ok(victims) => (victims, None),
            Err(_) => {
                let legacy: Vec<i32> = serde_json::from_slice(&bytes).map_err(|_| "invalid animal victim snapshot")?;
                let mut victims = Vec::new();
                let mut first_error = None;
                for id in legacy {
                    let marker = nec_persist::Key::Meta(format!("throw:animal-injury:{}:{id}", flight.item.id()));
                    if self.inventory.store().get(&marker).is_some() {
                        victims.push((id, None));
                        continue;
                    }
                    match self.projectile_animal_resistance(id) {
                        Ok(resistance) => victims.push((id, resistance)),
                        Err(error) => { first_error.get_or_insert(error); }
                    }
                }
                // Retain the original snapshot until every victim can be
                // migrated; completed victims have their own durable markers.
                if first_error.is_none() {
                    self.inventory.store_mut().commit(&[nec_persist::StoreWrite::put(key, serde_json::to_vec(&victims).map_err(|_| "invalid animal snapshot")?)]).map_err(|_| "animal snapshot migration failed")?;
                }
                (victims, first_error)
            }
        };
        let owner = self.names.iter().find_map(|(&id, name)| (name == &flight.owner && self.slots.get(&id) == Some(&flight.slot)).then_some(id)).unwrap_or(-1);
        for (id, resistance) in victims {
            let mut rng = nec_game::loot::Rng::new(self.projectile_random_seed(flight.item.id())? ^ (id as u32 as u64).rotate_left(23));
            let unit = rng.below(1 << 20) as f32 / (1 << 20) as f32;
            let hit = nec_game::thrown::explosion_hit_strength(weapon.explosion_power.unwrap_or(0), weapon.extra_damage.unwrap_or(0.0), unit);
            if let Err(error) = self.commit_projectile_animal_damage(id, flight.item.id(), owner, hit, resistance, self.animal_speed().0, self.animal_speed_exemption()) {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn publish_projectile_impact(&mut self, flight: &nec_game::thrown::FlightRecord, weapon: &nec_game::scripts::ThrowableScript) -> Result<(), &'static str> {
        if flight.impact.is_none() { return Err("projectile has not impacted"); }
        let marker = nec_persist::Key::Meta(format!("throw:published:{}", flight.item.id()));
        if self.inventory.store().get(&marker).is_some() { return Ok(()); }
        let [x, y, z] = flight.projectile.position;
        let at = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let z = i8::try_from(at.2).map_err(|_| "impact z out of range")?;
        let owner = self.names.iter().find_map(|(&id, name)| (name == &flight.owner && self.slots.get(&id) == Some(&flight.slot)).then_some(id)).unwrap_or(-1);
        let packet = nec_proto::world_item::ExplosiveTrap { position: (at.0, at.1, z), item: Some((owner, flight.item.clone())) }.encode();
        let impact = format!("{}:{}", flight.item.id(), self.projectile_cycle(flight.item.id())?);
        let audience_key = instant_effect_audience_key(flight.item.id());
        let saved_audience = self.inventory.store().get(&audience_key).map(|bytes| {
            serde_json::from_slice::<InstantEffectAudience>(&bytes).map_err(|_| "invalid effect audience")
        }).transpose()?;
        let mut audience = self.negotiated_effect_recipients();
        if let Some(saved) = &saved_audience {
            // An original stock recipient may finish negotiating before
            // publication. Send that recipient the guarded notification.
            audience.retain(|recipient| saved.stock.contains(recipient));
            audience.extend(saved.negotiated.iter().cloned());
            audience.sort_unstable();
            audience.dedup();
        }
        let mut writes = self.instant_effect_delivery_writes(&format!("throw:{impact}"), &packet, &audience)?;
        let radius=weapon.noise_range.unwrap_or(0);
        let radius=if radius>0 {radius} else if weapon.explosion_sound.is_some() {50} else {0};
        writes.extend(self.projectile_noise_write(&impact, at, radius)?);
        writes.push(nec_persist::StoreWrite::put(marker,vec![1]));
        if saved_audience.is_some() {
            writes.push(nec_persist::StoreWrite::delete(audience_key));
        }
        self.inventory.store_mut().commit(&writes).map_err(|_| "impact publication commit failed")?;
        // Negotiated clients receive the saved, deduplicated visual command.
        // Preserve the stock path for other currently joined recipients.
        let recipients: Vec<_> = self.positions.keys().copied().filter(|&actor| {
            !self.effect_delivery.ready.contains(&actor) && saved_audience.as_ref().is_none_or(|saved| {
                self.effect_recipient(actor).is_some_and(|(name, slot)| {
                    saved.stock.iter().any(|(owner, saved_slot)| owner == name && *saved_slot == slot)
                })
            })
        }).collect();
        for actor in recipients { self.push(super::Target::Player(actor),nec_proto::PacketType::AddExplosiveTrap,packet.clone()); }
        self.restore_projectile_noises();
        Ok(())
    }

    fn injure_projectile_victims(&mut self, flight: &nec_game::thrown::FlightRecord) -> Result<(), &'static str> {
        self.injure_projectile_victims_for_activation(flight, None)
    }

    fn injure_projectile_victims_for_activation(&mut self, flight: &nec_game::thrown::FlightRecord, ordered_activation: Option<(i32, u64)>) -> Result<(), &'static str> {
        let key = nec_persist::Key::Meta(format!("throw:victims:{}", flight.item.id()));
        let bytes = self.inventory.store().get(&key).ok_or("victim snapshot missing")?;
        let victims: Vec<(String, i16)> = serde_json::from_slice(&bytes).map_err(|_| "invalid victim snapshot")?;
        let weapon = self.inventory.catalog().info(flight.item.registry_id()).ok_or("weapon missing")?.script.weapon.clone();
        let mut offline = false;
        for (index, (name, slot)) in victims.iter().enumerate() {
            let marker = nec_persist::Key::Meta(format!("throw:injury:{}:{}", flight.item.id(), index));
            if self.inventory.store().get(&marker).is_some() { continue; }
            let Some(player) = self.names.iter().find_map(|(&id, current)|
                (current == name && self.slots.get(&id) == Some(slot)).then_some(id)) else {
                offline = true;
                continue;
            };
            let mut body = self.bodies.get(&player).cloned().ok_or("victim body unavailable")?;
            let mut armor = super::health::armor::Armor::read(self, player);
            let mut rng = nec_game::loot::Rng::new(self.projectile_random_seed(flight.item.id())? ^ (index as u64).wrapping_mul(0x9e3779b97f4a7c15));
            let part = nec_game::body_damage::Part::ALL[rng.below(17) as usize];
            let garments = self.garments.get(&player).map_or(&[][..], Vec::as_slice);
            let defense = nec_game::body_damage::clothing_defense(garments, part, !weapon.blunt);
            if (rng.below(100) as f32) >= defense {
                if let Some(armor) = &mut armor { armor.add_hole(self.inventory.catalog(), part, &mut rng); }
                let min = weapon.min_damage.unwrap_or(0.1);
                let max = weapon.max_damage.unwrap_or(0.2).max(min);
                let roll = rng.below(1 << 20) as f32 / (1 << 20) as f32;
                let region = match part { nec_game::body_damage::Part::Head | nec_game::body_damage::Part::Neck => 4.0, nec_game::body_damage::Part::TorsoUpper => 2.0, _ => 1.0 };
                let modifier = if weapon.ranged { self.health_rules.pvp_firearm } else { self.health_rules.pvp_melee };
                body.add_damage(part, (min + roll * (max - min)) * 15.0 * modifier * region);
                super::health::weapon_wound(&mut body, part, !weapon.aimed_firearm, weapon.blunt, self.sandbox.injury_severity, &mut rng);
            } else if let Some(armor) = &mut armor { armor.blocked_hit(self.inventory.catalog(), part, &mut rng); }
            nec_game::thrown::apply_explosion_burns(&mut body, weapon.throwable.fire_starting_chance.unwrap_or(0), self.sandbox.injury_severity, &mut rng);
            let hands = self.hands.get(&player).copied().unwrap_or((-1, -1));
            let profile = self.profile_write_with_visual(player, &body, hands, armor.as_ref().map(|armor| armor.skin.as_slice())).ok_or("victim profile unavailable")?;
            let fatal = body.overall() <= 0.0;
            let mut records = vec![profile, nec_persist::StoreWrite::put(marker, vec![1])];
            if let Some((placement, cycle)) = ordered_activation.filter(|_| fatal) {
                let corpse = projectile_corpse_key(flight.item.id(), placement, cycle, index);
                records.push(nec_persist::StoreWrite::put(corpse, vec![1]));
            }
            if let Some(armor) = &armor {
                armor.commit(self, player, records).map_err(|_| "victim injury commit failed")?;
            } else {
                self.inventory.store_mut().commit(&records).map_err(|_| "victim injury commit failed")?;
            }
            self.bodies.insert(player, body);
            if let Some(armor) = armor.filter(|armor| armor.changed()) { armor.publish(self, player); }
            if fatal { self.kill_player_by(player, (-1, 0), 0.0); } else { self.sync_injury(player); }
        }
        if offline { Err("victim offline") } else { Ok(()) }
    }

    pub(super) fn burn_projectile_impact(
        &mut self,
        flight: &nec_game::thrown::FlightRecord,
        weapon: &nec_game::scripts::ThrowableScript,
    ) -> Result<(), &'static str> {
        if weapon.explosion_power.unwrap_or(0) <= 0 { return Ok(()); }
        let key = nec_persist::Key::Meta(format!("throw:ignition:{}", flight.item.id()));
        let saved = self.inventory.store().get(&key).ok_or("impact ignition plan missing")?;
        let plan: Vec<(u8, (i32, i32, i32), bool, bool)> = serde_json::from_slice(&saved).map_err(|_| "invalid impact plan")?;
        for (mode, at, _, burn) in plan {
            if mode != 0 || !burn { continue; }
            let marker = nec_persist::Key::Meta(format!("throw:burn:{}:{},{},{}", flight.item.id(), at.0, at.1, at.2));
            if self.inventory.store().get(&marker).is_some() { continue; }
            self.burn_impact_square(at, vec![nec_persist::StoreWrite::put(marker, vec![1])])?;
        }
        Ok(())
    }

    pub(super) fn ignite_projectile_impact(
        &mut self,
        flight: &nec_game::thrown::FlightRecord,
        weapon: &nec_game::scripts::ThrowableScript,
    ) -> Result<(), &'static str> {
        if flight.impact.is_none() { return Err("projectile has not impacted"); }
        let marker = nec_persist::Key::Meta(format!("throw:ignition:{}", flight.item.id()));
        if self.inventory.store().get(&marker).is_some() { return Ok(()); }
        let [x, y, z] = flight.projectile.position;
        let at = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        if self.site(at).is_none() { return Err("impact square unavailable"); }
        let plan = if let Some(bytes) = self.inventory.store().get(&nec_persist::Key::Meta(format!("throw:plan:{}", flight.item.id()))) {
            load_blast_plan(&bytes)?
        } else {
            // Pending impacts created before plans were stored use the old
            // recovery path; their original topology cannot be reconstructed.
            let mut rng = nec_game::loot::Rng::new(flight.item.id() as u32 as u64 ^ 0xa9b7_31d5);
            self.plan_blast_squares(at, weapon, &mut rng)
        };
        // Preserve the independent burn rolls for the remaining effect stages.
        let saved = save_blast_plan(&plan);
        let bytes = serde_json::to_vec(&saved).map_err(|_| "invalid blast plan")?;
        self.commit_blast_ignition(&plan, weapon.fire_starting_energy.unwrap_or(0),
            vec![nec_persist::StoreWrite::put(marker, bytes)])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::thrown::{FlightRecord, Projectile};
    use nec_persist::{Key, StoreWrite};

    #[test]
    fn carried_remote_controller_triggers_linked_traps_placed_by_another_player() {
        use nec_proto::{inventory::ContainerId, table::{Command, Value}};

        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        for (id, name) in [(1, "thrower"), (2, "carrier")] {
            let desc = nec_proto::default_survivor_desc(name, "");
            game.prepare_character(id, name, 0, &[], &desc, &[]).unwrap();
            game.player_ready(id, (10755.5, 9413.5, 0.0));
        }
        let bag = game.inventory.catalog().lookup("Base.Bag_Schoolbag").unwrap();
        let mut container = ContainerId::PlayerInventory { player: 2 };
        for id in [900, 901] {
            let item = game.inventory.build_item(bag, id).unwrap();
            game.inventory.insert_item(&container, item).unwrap();
            container = ContainerId::InventoryContainer { player: 2, world_item_id: id };
        }
        let controller = game.inventory.catalog().lookup("Base.RemoteCraftedV2").unwrap();
        let controller = game.inventory.build_item(controller, 902).unwrap().with_remote_control_id(42).unwrap();
        game.inventory.insert_item(&container, controller).unwrap();

        for (id, item_type, x) in [
            (100, "Base.PipeBombRemote", 10747.5),
            (101, "Base.SmokeBombRemote", 10747.5),
            (102, "Base.PipeBombRemote", 10766.5),
        ] {
            let registry = game.inventory.catalog().lookup(item_type).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap().with_remote_control_id(42).unwrap();
            let flight = FlightRecord { owner: "thrower".into(), slot: 0, item,
                projectile: Projectile { position: [x, 9413.5, 0.0], velocity: [0.0; 3] },
                ticks: 1, impact: Some(Collision::Ground) };
            let (weapon, _) = game.projectile_weapon(&flight).unwrap();
            game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
            game.place_projectile_trap(&flight, &weapon).unwrap();
        }
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.effect_epoch().unwrap();
        game.effect_delivery.ready.insert(2);
        let started = 12.5;
        game.world_age = started;
        let command = |range| {
            let mut payload = vec![0];
            payload.extend(Command { slot: 0, module: "object".into(), verb: "triggerRemote".into(), args: vec![
                (Value::Text("id".into()), Value::Number(42.0)),
                (Value::Text("range".into()), Value::Number(range)),
            ] }.encode_server());
            payload
        };
        let marked = |game: &Game, id| game.inventory.store().get(&Key::Meta(format!("throw:trap-detonated:{id}"))).is_some();
        game.on_client_command(1, &command(11.0));
        game.on_client_command(2, &command(15.0));
        assert!([100, 101, 102].into_iter().all(|id| !marked(&game, id)));
        game.on_client_command(2, &command(11.0));
        assert!(game.projectile_trap_placement(100).is_err());
        assert!(marked(&game, 101));
        assert!(!marked(&game, 102));

        let (at, object) = game.projectile_trap_placement(101).unwrap();
        let smoke_clocks = |game: &Game| {
            let rows = game.objects_on_site(at);
            let row = rows.iter().find(|row| row.id == object).unwrap();
            let wire = row.body(None).to_remote(row.sprite, at, 0);
            let trap = nec_proto::world_item::PlacedTrap::decode(&wire).unwrap();
            (trap.explosion_start, trap.noise_start)
        };
        let event_keys = |game: &Game| {
            game.inventory.store().meta_entries("effect:pending:").unwrap().into_iter()
                .map(|(_, record)| serde_json::from_slice::<serde_json::Value>(&record).unwrap()["event"].as_str().unwrap().to_owned())
                .filter(|event| event.starts_with(&format!("trap:placed:{object}:")))
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(smoke_clocks(&game), (started as f32, started as f32));
        assert_eq!(event_keys(&game), [placed_trap_event(object, 0)].into());
        game.tick_projectiles(100);
        let day_minutes = game.sandbox.minutes_per_day();
        game.world_age = started + 5.0 / day_minutes;
        game.on_client_command(2, &command(11.0));
        assert_eq!(game.projectile_cycle(101).unwrap(), 1);
        assert_eq!(smoke_clocks(&game), (started as f32, game.world_age as f32));
        assert_eq!(event_keys(&game), [placed_trap_event(object, 0), placed_trap_event(object, 1)].into());
        game.tick_projectiles(200);

        game.world_age = started + 11.0 / day_minutes;
        game.on_client_command(2, &command(11.0));
        assert_eq!(game.projectile_cycle(101).unwrap(), 1);
        game.tick_projectiles(300);
        assert!(game.projectile_trap_placement(101).is_err());
    }

    #[test]
    fn remote_command_selects_all_linked_placed_traps_and_retries_failure() {
        use nec_proto::table::{Command, Value};
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let desc = nec_proto::default_survivor_desc("bob", "");
        game.prepare_character(1, "bob", 0, &[], &desc, &[]).unwrap();
        game.player_ready(1, (10755.5, 9413.5, 0.0));
        let registry = game.inventory.catalog().lookup("Base.RemoteCraftedV1").unwrap();
        let controller = game.inventory.build_item(registry, 900).unwrap().with_remote_control_id(42).unwrap();
        game.inventory.insert_item(&nec_proto::inventory::ContainerId::PlayerInventory { player: 1 }, controller).unwrap();
        let registry = game.inventory.catalog().lookup("Base.PipeBombRemote").unwrap();
        let weapon = game.inventory.catalog().info(registry).unwrap().script.weapon.throwable.clone();
        for (id, pairing, x) in [(100,42,10755.5),(101,42,10755.5),(102,43,10755.5),(103,42,10762.5)] {
            let item = game.inventory.build_item(registry, id).unwrap().with_remote_control_id(pairing).unwrap();
            let flight = FlightRecord { owner: "bob".into(), slot: 0, item,
                projectile: Projectile { position: [x,9413.5,0.0], velocity: [0.0;3] }, ticks: 1, impact: Some(Collision::Ground) };
            game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(),flight.encode())]).unwrap();
            game.place_projectile_trap(&flight,&weapon).unwrap();
        }
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        let command = |range| Command { slot: 0, module: "object".into(), verb: "triggerRemote".into(), args: vec![
            (Value::Text("id".into()),Value::Number(42.0)),
            (Value::Text("range".into()),Value::Number(range)),
        ] };
        let marked = |game: &Game, id| game.inventory.store().get(&Key::Meta(format!("throw:trap-detonated:{id}"))).is_some();
        game.on_remote_trap_command(1,&command(15.0));
        assert!(!marked(&game,100));
        fail();
        game.on_remote_trap_command(1,&command(7.0));
        assert!(!marked(&game,100) && !marked(&game,101));
        assert!(game.projectile_trap_placement(100).is_ok() && game.projectile_trap_placement(101).is_ok());
        game.on_remote_trap_command(1,&command(7.0));
        assert!(!marked(&game,102) && !marked(&game,103));
        assert!(game.projectile_trap_placement(100).is_err() && game.projectile_trap_placement(101).is_err());
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.resume_profile(1, "bob", 0).unwrap();
        game.player_ready(1, (10755.5, 9413.5, 0.0));
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        for id in [100,101] {
            assert!(game.projectile_flights.as_ref().unwrap().get(id).is_none(), "activated flight {id} remains");
            assert!(game.inventory.store().get(&Key::Meta(format!("throw:placed:{id}"))).is_none());
        }
        for id in [102,103] {
            assert!(game.projectile_flights.as_ref().unwrap().get(id).is_some());
        }
        let registry = game.inventory.catalog().lookup("Base.NoiseTrapRemote").unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: game.inventory.build_item(registry,200).unwrap().with_remote_control_id(42).unwrap(),
            projectile: Projectile { position: [10755.5,9413.5,0.0], velocity: [0.0;3] }, ticks: 1, impact: Some(Collision::Ground) };
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(),flight.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(300);
        let placement = Key::Meta("throw:placed:200".into());
        let link = game.inventory.store().get(&placement).unwrap();
        game.on_remote_trap_command(1,&command(7.0));
        game.tick_projectiles(400);
        assert_eq!(game.projectile_cycle(200).unwrap(),0);
        assert!(game.inventory.store().get(&Key::Meta("throw:trap-effects:200".into())).is_some());
        game.on_remote_trap_command(1,&command(7.0));
        assert_eq!(game.projectile_cycle(200).unwrap(),1);
        game.tick_projectiles(500);
        assert!(game.inventory.store().get(&Key::Meta("throw:trap-effects:200".into())).is_some());
        assert_eq!(game.inventory.store().get(&placement),Some(link.clone()));
        assert!(game.projectile_flights.as_ref().unwrap().get(200).is_some());
        let root = nec_proto::inventory::ContainerId::PlayerInventory { player: 1 };
        fail();
        assert!(game.pickup_projectile_trap(1,200).is_err());
        assert_eq!(game.inventory.store().get(&placement),Some(link.clone()));
        assert!(game.projectile_flights.as_ref().unwrap().get(200).is_some());
        assert!(!game.inventory.items_in(&root).unwrap().iter().any(|item| item.id()==200));
        let (at,object): ((i32,i32,i32),i32) = serde_json::from_slice(&link).unwrap();
        let rows = game.objects_on_site(at);
        let local = rows.iter().position(|row| row.id==object).unwrap();
        let index = (game.site(at).unwrap().sprites.len()+local) as i16;
        assert_eq!(game.complete_trap_pickup(1,200,object+1),Err("trap placement changed"));
        assert!(game.inventory.store().get(&placement).is_some());
        let mut packet = vec![77,1,0,0];
        nec_proto::services::put_utf(&mut packet,"ISTakeTrap");
        nec_proto::services::put_utf(&mut packet,"");
        packet.extend(2i32.to_be_bytes());
        packet.push(1); nec_proto::services::put_utf(&mut packet,"character");
        packet.extend([8,0,0,0]);
        packet.push(1); nec_proto::services::put_utf(&mut packet,"trap");
        packet.extend([7,1]); packet.extend(index.to_be_bytes());
        packet.extend(at.0.to_be_bytes()); packet.extend(at.1.to_be_bytes()); packet.push(at.2 as u8);
        game.outbox.clear();
        game.on_net_timed_action("127.0.0.1:1".parse().unwrap(),1,&packet);
        let accepted = game.outbox.iter().find(|out| out.kind==nec_proto::PacketType::NetTimedAction).unwrap();
        let duration = nec_proto::timed_action::NetTimedAction::decode(&accepted.payload).unwrap().duration.unwrap();
        // This fixture's prior explosion injuries can apply physiology scaling.
        assert!(duration >= 1000 && duration < 2000);
        assert!(game.inventory.store().get(&placement).is_some());
        let cancel = nec_proto::timed_action::NetTimedAction::reject(77,0).encode();
        game.on_net_timed_action("127.0.0.1:1".parse().unwrap(),1,&cancel);
        game.skew_ms += duration as u64 + 1;
        game.tick();
        assert!(game.inventory.store().get(&placement).is_some());
        assert!(!game.inventory.items_in(&root).unwrap().iter().any(|item| item.id()==200));
        packet[0]=78;
        game.on_net_timed_action("127.0.0.1:1".parse().unwrap(),1,&packet);
        game.positions.insert(1,(10775.5,9413.5,0.0));
        game.skew_ms += 2001;
        game.tick();
        assert!(game.inventory.store().get(&placement).is_some());
        assert!(!game.inventory.items_in(&root).unwrap().iter().any(|item| item.id()==200));
        game.positions.insert(1,(10755.5,9413.5,0.0));
        let desc = nec_proto::default_survivor_desc("observer", "");
        game.prepare_character(2,"observer",0,&[],&desc,&[]).unwrap();
        game.player_ready(2,(10755.5,9413.5,0.0));
        let observer_root = nec_proto::inventory::ContainerId::PlayerInventory { player: 2 };
        packet[0]=79;
        game.on_net_timed_action("127.0.0.1:1".parse().unwrap(),1,&packet);
        packet[0]=80;
        game.on_net_timed_action("127.0.0.1:2".parse().unwrap(),2,&packet);
        assert!(game.timed.iter().any(|action| action.online_id==1 && matches!(action.effect,super::super::Effect::TakeTrap(_))));
        assert!(game.timed.iter().any(|action| action.online_id==2 && matches!(action.effect,super::super::Effect::TakeTrap(_))));
        game.skew_ms += 2001;
        game.tick();
        assert!(game.inventory.store().get(&placement).is_none());
        assert!(game.projectile_flights.as_ref().unwrap().get(200).is_none());
        let all: Vec<_> = [root.clone(),observer_root.clone()].iter().flat_map(|root| game.inventory.items_in(root).unwrap()).filter(|item| item.id()==200).collect();
        assert_eq!(all,vec![flight.item]);
        assert!(game.pickup_projectile_trap(2,200).is_err());
        assert!(game.pickup_projectile_trap(1,200).is_err());
        let mut game = Game::new(game.inventory);
        for (id,name) in [(1,"bob"),(2,"observer")] {
            game.resume_profile(id,name,0).unwrap();
            game.player_ready(id,(10755.5,9413.5,0.0));
        }
        let copies: usize = [root,observer_root].iter().map(|root| game.inventory.items_in(root).unwrap().iter().filter(|item| item.id()==200).count()).sum();
        assert_eq!(copies,1);
    }

    #[test]
    fn rethrown_trap_activation_gets_a_new_effect_identity_after_restart() {
        use nec_proto::equip::DropHeldItems;
        use nec_proto::inventory::ContainerId;
        use nec_proto::table::{Command, Value};
        use nec_proto::world_item::PlacedTrap;

        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-rethrow-{}.db", std::process::id()));
        let open_game = || {
            let store = nec_persist::SqliteStore::open(&path).unwrap();
            let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(store));
            let mut game = Game::new(data.inventory(store, 29));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            (game, fail_next)
        };
        let (mut game, fail_next) = open_game();
        let desc = nec_proto::default_survivor_desc("bob", "");
        game.prepare_character(1, "bob", 0, &[], &desc, &[]).unwrap();
        game.player_ready(1, (10755.5, 9413.5, 0.0));
        game.effect_delivery.ready.insert(1);
        let epoch = game.effect_epoch().unwrap();

        let source = ContainerId::PlayerInventory { player: 1 };
        let controller = game.inventory.catalog().lookup("Base.RemoteCraftedV1").unwrap();
        let controller = game.inventory.build_item(controller, 900).unwrap().with_remote_control_id(42).unwrap();
        game.inventory.insert_item(&source, controller).unwrap();
        let trap = game.inventory.catalog().lookup("Base.NoiseTrapRemote").unwrap();
        let trap = game.inventory.build_item(trap, 200).unwrap().with_remote_control_id(42).unwrap();
        game.inventory.insert_item(&source, trap.clone()).unwrap();

        let placement = Key::Meta("throw:placed:200".into());
        let throw_and_place = |game: &mut Game, now| {
            game.hands.insert(1, (trap.id(), -1));
            let request = DropHeldItems {
                player: 0, position: (10755, 9413, 0), flags: 5, target: Some((10756, 9413, 0)),
            };
            game.launch_player_projectile(1, request, now).unwrap();
            for tick in 0..100 {
                game.tick_projectiles(now + tick * 100);
                if let Some(bytes) = game.inventory.store().get(&placement) {
                    let (at, object): ((i32, i32, i32), i32) = serde_json::from_slice(&bytes).unwrap();
                    let wire = game.outbox.iter().rev()
                        .filter(|packet| packet.kind == nec_proto::PacketType::AddItemToMap)
                        .find_map(|packet| PlacedTrap::decode(&packet.payload).ok())
                        .expect("live trap add");
                    assert_eq!(wire.placement, Some(object));
                    assert_eq!(wire.item.as_ref(), Some(&trap));
                    let (wx, wy) = (at.0.div_euclid(8), at.1.div_euclid(8));
                    let terrain = data.world.chunk(wx, wy).unwrap();
                    let dynamic = game.dynamic_chunk_objects(wx, wy, &terrain);
                    let (pos, sprite, body) = dynamic.iter().find(|(_, _, body)| body.class_id() == 19).unwrap();
                    assert_eq!((i32::from(pos.x), i32::from(pos.y), pos.z), (at.0.rem_euclid(8), at.1.rem_euclid(8), at.2));
                    assert_eq!(PlacedTrap::decode(&body.to_remote(*sprite, at, pos.index as i32)).unwrap(), wire);
                    let raw = nec_world::ChunkLookup::Chunk(terrain);
                    let (blob, _) = data.chunk_blob_with_dynamic((wx, wy), &raw, &[], &[], &[], &dynamic, &[], &[]);
                    let remote = wire.encode();
                    let saved_object = &remote[..remote.len() - 18];
                    assert!(blob.windows(saved_object.len()).any(|window| window == saved_object));
                    return (at, object, now + (tick + 1) * 100);
                }
            }
            panic!("reusable trap never landed");
        };
        let trigger = Command { slot: 0, module: "object".into(), verb: "triggerRemote".into(), args: vec![
            (Value::Text("id".into()), Value::Number(42.0)),
            (Value::Text("range".into()), Value::Number(7.0)),
        ] };
        let pending = |game: &Game| game.inventory.store().meta_entries("effect:pending:").unwrap();
        let offers = |game: &mut Game| {
            let wall = pending(game).iter().map(|(_, bytes)| {
                serde_json::from_slice::<serde_json::Value>(bytes).unwrap()["created"].as_u64().unwrap()
            }).max().unwrap();
            game.outbox.clear();
            game.deliver_effects_at(wall).unwrap();
            game.outbox.iter().map(|out| {
                assert_eq!(out.kind, nec_proto::PacketType::ClientCommand);
                let mut bytes = vec![0];
                bytes.extend(&out.payload);
                let command = Command::decode(&bytes).unwrap();
                assert_eq!(command.verb, "PlacedV1");
                let event = Value::get(&command.args, "event").unwrap().as_text().unwrap().to_owned();
                (event, command.args)
            }).collect::<std::collections::HashMap<_, _>>()
        };
        let expect_offer = |offers: &std::collections::HashMap<String, nec_proto::table::Table>,
                            object, cycle, noise_start: Option<f64>| {
            let args = &offers[&placed_trap_event(object, cycle)];
            assert_eq!(Value::get(args, "placement"), Some(&Value::Number(f64::from(object))));
            assert_eq!(Value::get(args, "present"), Some(&Value::Bool(noise_start.is_some())));
            assert_eq!(Value::get(args, "noiseStart").cloned(), noise_start.map(Value::Number));
        };
        let saved_noise = |game: &Game, object, cycle| {
            game.inventory.store().get(&Key::Meta(format!("projectile-noise:trap:placed:{object}:{cycle}")))
        };
        let detonation = Key::Meta("throw:trap-detonated:200".into());

        game.world_age = 12.5;
        let (first_at, first_object, now) = throw_and_place(&mut game, 1000);
        game.on_remote_trap_command(1, &trigger);
        game.tick_projectiles(now);
        let first = pending(&game);
        assert_eq!(first.len(), 1);
        assert!(saved_noise(&game, first_object, 0).is_some());
        game.world_age += 0.125;
        expect_offer(&offers(&mut game), first_object, 0, Some(12.5));
        fail_next();
        assert!(game.pickup_projectile_trap(1, trap.id()).is_err());
        assert!(game.inventory.store().get(&placement).is_some());
        assert!(game.inventory.store().get(&detonation).is_some());
        assert_eq!(pending(&game), first);
        expect_offer(&offers(&mut game), first_object, 0, Some(12.5));
        game.pickup_projectile_trap(1, trap.id()).unwrap();
        assert!(game.inventory.store().get(&placement).is_none());
        assert_eq!(pending(&game), first);
        expect_offer(&offers(&mut game), first_object, 0, None);
        drop(game);

        let (mut game, fail_next) = open_game();
        game.resume_profile(1, "bob", 0).unwrap();
        game.player_ready(1, (10755.5, 9413.5, 0.0));
        game.effect_delivery.ready.insert(1);
        assert_eq!(game.effect_epoch().unwrap(), epoch);
        assert!(game.inventory.items_in(&source).unwrap().contains(&trap));
        game.world_age = 13.0;
        let (second_at, second_object, now) = throw_and_place(&mut game, 1000);
        assert_eq!(first_at, second_at);
        assert_ne!(first_object, second_object);
        fail_next();
        game.on_remote_trap_command(1, &trigger);
        assert!(game.inventory.store().get(&detonation).is_none());
        assert_eq!(pending(&game), first);
        expect_offer(&offers(&mut game), first_object, 0, None);
        game.on_remote_trap_command(1, &trigger);
        let second = pending(&game);
        assert_eq!(second.len(), 2);
        assert!(second.contains(&first[0]));
        game.tick_projectiles(now);
        assert_eq!(pending(&game), second);
        assert!(saved_noise(&game, second_object, 0).is_some());
        let second_offers = offers(&mut game);
        expect_offer(&second_offers, first_object, 0, None);
        expect_offer(&second_offers, second_object, 0, Some(13.0));
        game.world_age = 13.125;
        game.on_remote_trap_command(1, &trigger);
        game.tick_projectiles(now + 100);
        let third = pending(&game);
        assert_eq!(third.len(), 3);
        assert!(second.iter().all(|entry| third.contains(entry)));
        assert!(saved_noise(&game, second_object, 1).is_some());
        let third_offers = offers(&mut game);
        expect_offer(&third_offers, first_object, 0, None);
        expect_offer(&third_offers, second_object, 0, None);
        expect_offer(&third_offers, second_object, 1, Some(13.125));

        drop(game);
        let (mut game, _) = open_game();
        game.resume_profile(9, "bob", 0).unwrap();
        game.player_ready(9, (10755.5, 9413.5, 0.0));
        game.effect_delivery.ready.insert(9);
        let restored = offers(&mut game);
        expect_offer(&restored, second_object, 1, Some(13.125));
        assert!(game.outbox.iter().all(|out| out.target == crate::game::Target::Player(9)));
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reusable_projectile_noise_trap_retains_object_after_activation() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media,"Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()),29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.world_age = 12.5;
        let registry = game.inventory.catalog().lookup("Base.NoiseTrap").unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0, item: game.inventory.build_item(registry,12345).unwrap(),
            projectile: Projectile { position: [10755.5,9413.5,0.0], velocity: [0.0;3] }, ticks: 1, impact: Some(Collision::Ground) };
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(),flight.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        assert!(game.inventory.store().get(&Key::Meta("throw:trap-effects:12345".into())).is_some());
        game.world_age += 1.0;
        game.tick_projectiles(200);
        assert!(game.projectile_flights.as_ref().unwrap().get(12345).is_some());
        assert!(game.inventory.store().get(&Key::Meta("throw:placed:12345".into())).is_some());
    }

    #[test]
    fn duration_projectile_trap_remains_until_expiry() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media,"Muldraugh, KY").unwrap();
        let (store,fail) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store,29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.world_age = 12.5;
        let registry = game.inventory.catalog().lookup("Base.SmokeBomb").unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0, item: game.inventory.build_item(registry,12345).unwrap(),
            projectile: Projectile { position: [10755.5,9413.5,0.0], velocity: [0.0;3] }, ticks: 1, impact: Some(Collision::Ground) };
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(),flight.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        assert!(game.projectile_flights.as_ref().unwrap().get(12345).is_some());
        assert!(game.inventory.store().get(&Key::Meta("throw:trap-effects:12345".into())).is_some());
        let noise_key = Key::Meta("throw:last-noise:12345".into());
        assert!(game.inventory.store().get(&noise_key).is_some());
        game.world_age = 12.4;
        game.tick_projectiles(200);
        let clock: f64 = serde_json::from_slice(&game.inventory.store().get(&noise_key).unwrap()).unwrap();
        assert_eq!(clock,12.4);
        let before=game.inventory.store().meta_entries("projectile-noise:").unwrap().len();
        game.world_age = 12.42;
        fail();
        game.tick_projectiles(300);
        let clock: f64 = serde_json::from_slice(&game.inventory.store().get(&noise_key).unwrap()).unwrap();
        assert_eq!(clock,12.4);
        assert_eq!(game.inventory.store().meta_entries("projectile-noise:").unwrap().len(),before);
        game.tick_projectiles(400);
        let clock: f64 = serde_json::from_slice(&game.inventory.store().get(&noise_key).unwrap()).unwrap();
        assert_eq!(clock,12.42);
        assert_eq!(game.inventory.store().meta_entries("projectile-noise:").unwrap().len(),before+1);
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.world_age = 12.7;
        fail();
        game.tick_projectiles(200);
        assert!(game.projectile_flights.as_ref().unwrap().get(12345).is_some());
        assert!(game.inventory.store().get(&Key::Meta("throw:placed:12345".into())).is_some());
        game.tick_projectiles(300);
        assert!(game.projectile_flights.as_ref().unwrap().get(12345).is_none());
        assert!(game.inventory.store().get(&noise_key).is_none());
        assert!(game.inventory.store().get(&Key::Meta("throw:placed:12345".into())).is_none());
    }

    #[test]
    fn saved_sensor_flight_arms_and_waits_for_shared_detection_tick() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let registry = game.inventory.catalog().lookup("Base.PipeBombSensorV1").unwrap();
        let item = game.inventory.build_item(registry, 12345).unwrap();
        let mut tail = item.weapon().unwrap();
        tail.explosion_timer = 1;
        let flight = FlightRecord { owner: "bob".into(), slot: 0, item: item.with_weapon(&tail).unwrap(),
            projectile: Projectile { position: [10755.5, 9413.5, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        assert!(game.inventory.store().get(&Key::Meta("throw:placed:12345".into())).is_some());
        game.world_age += 1.0;
        game.tick_projectiles(200);
        assert_eq!(game.advance_projectile_trap(&flight).unwrap(), Some(nec_game::thrown::CountdownEvent::Armed));
        game.tick_projectiles(1150);
        assert_eq!(game.next_projectile_sensor_ms, 2000);
        game.names.insert(1, "bob".into());
        game.slots.insert(1, 0);
        game.positions.insert(1, (10755.5, 9413.5, 0.0));
        game.tick_projectiles(1900);
        assert!(game.inventory.store().get(&Key::Meta("throw:trap-detonated:12345".into())).is_none());
        game.tick_projectiles(2000);
        assert!(game.outbox.iter().any(|p| p.kind == nec_proto::PacketType::AddExplosiveTrap));
    }

    #[test]
    fn armed_sensor_detonation_saves_victims_atomically() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let registry = game.inventory.catalog().lookup("Base.PipeBombSensorV1").unwrap();
        let mut weapon = game.inventory.catalog().info(registry).unwrap().script.weapon.throwable.clone();
        weapon.explosion_duration = Some(10);
        weapon.noise_range = Some(10);
        weapon.noise_duration = Some(30);
        weapon.explosion_sound = Some("TrapSound".into());
        game.world_age = 12.5;
        let item = game.inventory.build_item(registry, 12345).unwrap();
        let mut tail = item.weapon().unwrap();
        tail.explosion_timer = 0;
        let flight = FlightRecord { owner: "bob".into(), slot: 0, item: item.with_weapon(&tail).unwrap(),
            projectile: Projectile { position: [10755.5, 9413.5, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        game.place_projectile_trap(&flight, &weapon).unwrap();
        game.names.insert(1, "bob".into());
        game.slots.insert(1, 0);
        game.positions.insert(1, (10755.5, 9413.5, 0.0));
        assert!(game.projectile_sensor_detects((10755, 9413, 0), 3));
        game.effect_epoch().unwrap();
        game.effect_delivery.ready.insert(1);
        let marker = Key::Meta("throw:trap-detonated:12345".into());
        let victims = Key::Meta("throw:victims:12345".into());
        fail_next();
        assert!(game.stage_placed_trap_detonation(&flight, &weapon, 0).is_err());
        assert!(game.inventory.store().get(&marker).is_none());
        assert!(game.inventory.store().get(&victims).is_none());
        assert!(game.inventory.store().meta_entries("effect:pending:").unwrap().is_empty());
        game.stage_placed_trap_detonation(&flight, &weapon, 0).unwrap();
        let snapshot = game.inventory.store().get(&victims).unwrap();
        assert_eq!(game.inventory.store().meta_entries("effect:pending:").unwrap().len(),1);
        let placed_rows = game.objects_on_site((10755, 9413, 0));
        let row = placed_rows.iter().find(|row| row.name == "IsoTrap").unwrap();
        let super::super::topology::Form::Fixture { body, .. } = &row.form else { panic!("trap fixture"); };
        let wire = nec_proto::map_object::ObjectBody::Custom { class: 19, special: false, header: 0, body: body.clone() }
            .to_remote(row.sprite, (10755,9413,0), 0);
        let trap = nec_proto::world_item::PlacedTrap::decode(&wire).unwrap();
        assert_eq!(trap.explosion_start, 12.5);
        assert_eq!(trap.noise_start, 12.5);
        game.outbox.clear();
        fail_next();
        assert!(game.publish_sensor_trigger(&flight).is_err());
        assert!(game.outbox.is_empty());
        game.publish_sensor_trigger(&flight).unwrap();
        let packets: Vec<_> = game.outbox.iter().filter(|p| p.kind == nec_proto::PacketType::AddExplosiveTrap).collect();
        assert_eq!(packets.len(), 1);
        let decoded = nec_proto::world_item::ExplosiveTrap::decode(&packets[0].payload).unwrap();
        assert_eq!(decoded.position, (10755, 9413, 0));
        assert!(decoded.item.is_none());
        game.publish_sensor_trigger(&flight).unwrap();
        assert_eq!(game.outbox.iter().filter(|p| p.kind == nec_proto::PacketType::AddExplosiveTrap).count(), 1);
        game.positions.clear();
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.stage_placed_trap_detonation(&flight, &weapon, 0).unwrap();
        assert_eq!(game.inventory.store().get(&victims), Some(snapshot.clone()));
        game.outbox.clear();
        game.publish_sensor_trigger(&flight).unwrap();
        assert!(game.outbox.is_empty());
        weapon.reusable = true;
        assert!(game.stage_trap_activation(&flight,&weapon,0,true,None).is_err());
        let completed = Key::Meta("throw:trap-effects:12345".into());
        game.inventory.store_mut().commit(&[StoreWrite::put(completed.clone(),vec![1])]).unwrap();
        fail_next();
        assert!(game.stage_trap_activation(&flight,&weapon,0,true,None).is_err());
        assert!(game.inventory.store().get(&completed).is_some());
        assert_eq!(game.inventory.store().get(&victims),Some(snapshot));
        assert_eq!(game.projectile_cycle(12345).unwrap(),0);
        let old_seed = game.projectile_random_seed(12345).unwrap();
        game.stage_trap_activation(&flight,&weapon,0,true,None).unwrap();
        assert_eq!(game.projectile_cycle(12345).unwrap(),1);
        assert_ne!(game.projectile_random_seed(12345).unwrap(),old_seed);
        game.stage_placed_trap_detonation(&flight,&weapon,0).unwrap();
        assert_eq!(game.projectile_cycle(12345).unwrap(),1);
        assert!(game.inventory.store().get(&completed).is_none());
        let next: Vec<(String,i16)> = serde_json::from_slice(&game.inventory.store().get(&victims).unwrap()).unwrap();
        assert!(next.is_empty());
    }

    #[test]
    fn sensor_checks_player_and_zombie_positions_on_same_floor() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let at = (10755, 9413, 0);
        assert!(!game.projectile_sensor_detects(at, 3));
        game.positions.insert(1, (10755.5, 9413.5, 1.0));
        assert!(!game.projectile_sensor_detects(at, 3));
        game.positions.insert(1, (10755.5, 9413.5, 0.0));
        assert!(game.projectile_sensor_detects(at, 3));
        game.positions.clear();
        let mut zombie = nec_proto::zombie::ZombiePacket::new(7, 10755.5, 9413.5);
        zombie.z = Some(1);
        game.zombies.insert(zombie.clone());
        assert!(!game.projectile_sensor_detects(at, 3));
        game.zombies.kill(7);
        zombie.z = Some(0);
        game.zombies.insert(zombie);
        assert!(game.projectile_sensor_detects(at, 3));
        game.zombies.kill(7);
        let other = FlightRecord { owner: "bob".into(), slot: 0, item: nec_proto::item::ItemRecord::plain(1, 55),
            projectile: Projectile { position: [10755.5, 9413.5, 0.0], velocity: [0.0; 3] }, ticks: 0, impact: None };
        game.inventory.store_mut().commit(&[StoreWrite::put(other.key(), other.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        assert!(game.projectile_sensor_detects(at, 3));
    }

    fn ball_game(store: Box<dyn nec_persist::Store>) -> Game {
        use nec_game::{inventory::{Inventory, ItemCatalog}, loot::LootTables, scripts::{ItemScript, ScriptCatalog, ScriptName}};
        let mut script = ItemScript::default();
        script.kind = "weapon".into();
        script.weapon.physics_object = Some("Base.Ball".into());
        let scripts = ScriptCatalog { items: vec![ScriptName { module: "Test".into(), name: "Ball".into() }], item_scripts: vec![script], ..Default::default() };
        Game::new(Inventory::new(Box::new(nec_game::fixtures::FakeMap), store, ItemCatalog::from_scripts(&scripts), LootTables::default(), 1))
    }

    #[test]
    fn ball_flight_leaves_floor_placement_to_the_local_owner() {
        use nec_proto::inventory::ContainerId;
        let mut game = ball_game(Box::new(nec_persist::MemoryStore::new()));
        game.positions.insert(1, (10.5, 10.5, 0.0));
        game.positions.insert(2, (10.5, 13.5, 0.0));
        let item = game.inventory.build_item(0, 12345).unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0, item: item.clone(),
            projectile: Projectile { position: [11.5, 10.5, 0.0], velocity: [0.0; 3] }, ticks: 2, impact: Some(Collision::Ground) };
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        let floor = ContainerId::Floor { x: 11, y: 10, z: 0, squares: vec![] };
        assert!(!game.inventory.items_in(&floor).unwrap().contains(&item));
        assert!(game.inventory.store().get(&flight.key()).is_none());
        assert!(!game.outbox.iter().any(|packet| packet.kind == nec_proto::PacketType::AddItemToMap));
        assert!(game.projectile_flights.as_ref().unwrap().get(item.id()).is_none());
        assert!(!game.outbox.iter().any(|packet| packet.kind == nec_proto::PacketType::AddExplosiveTrap));
        assert!(game.inventory.store().get(&Key::Meta("throw:plan:12345".into())).is_none());
        game.tick_sounds(100);
        game.tick_sounds(250);
        let sounds: Vec<_> = game.outbox.iter()
            .filter(|packet| packet.kind == nec_proto::PacketType::WorldSoundPacket)
            .collect();
        assert_eq!(sounds.len(), 2);
        for id in [1, 2] {
            let sound = sounds.iter().find(|packet| packet.target == crate::game::Target::Player(id)).unwrap();
            // Stock packet 180 after the three position fields.
            assert_eq!(&sound.payload[12..], &[
                0, 0, 2, 88, 0, 0, 2, 88, 0, 0, 0, 0, 0, 63, 128, 0, 0,
                0, 0, 0, 1, 255, 255, 0,
            ]);
        }
    }

    #[test]
    fn landed_ball_retries_retirement_without_publishing_a_copy_across_restart() {
        use nec_proto::inventory::ContainerId;
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = ball_game(store);
        let item = game.inventory.build_item(0, 12345).unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0, item: item.clone(),
            projectile: Projectile { position: [11.5, 10.5, 0.0], velocity: [0.0; 3] }, ticks: 2, impact: Some(Collision::WallX) };
        let floor = ContainerId::Floor { x: 11, y: 10, z: 0, squares: vec![] };
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.outbox.clear();
        fail_next();
        assert!(game.settle_projectile_ball(&flight).is_err());
        assert!(!game.inventory.items_in(&floor).unwrap().contains(&item));
        assert!(game.inventory.store().get(&flight.key()).is_some());
        assert!(game.outbox.is_empty());
        let mut game = Game::new(game.inventory);
        game.settle_projectile_ball(&flight).unwrap();
        assert!(!game.inventory.items_in(&floor).unwrap().contains(&item));
        assert!(game.outbox.is_empty());
        assert!(game.inventory.store().get(&flight.key()).is_none());
        assert!(game.settle_projectile_ball(&flight).is_err());
        let mut game = Game::new(game.inventory);
        assert!(!game.inventory.items_in(&floor).unwrap().contains(&item));
        assert!(game.projectile_flights.as_ref().unwrap().get(item.id()).is_none());
    }

    #[test]
    fn throw_launch_validates_and_moves_owned_item_atomically() {
        use nec_proto::equip::DropHeldItems;
        use nec_proto::inventory::ContainerId;
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        game.set_world(data.world.clone());
        game.load_attachment_locations(Some(&media));
        let desc = nec_proto::default_survivor_desc("bob", "");
        game.prepare_character(1, "bob", 0, &[], &desc, &[]).unwrap();
        game.player_ready(1, (10755.5, 9413.5, 0.0));
        let observer = nec_proto::default_survivor_desc("observer", "");
        game.prepare_character(2, "observer", 0, &[], &observer, &[]).unwrap();
        game.player_ready(2, (10756.5, 9413.5, 0.0));
        game.remote_players.insert((2, 1));
        let registry = game.inventory.catalog().lookup("Base.PipeBomb").unwrap();
        let item = game.inventory.build_item(registry, 12345).unwrap()
            .with_attachment(&nec_proto::item::ItemAttachment { slot: 1, slot_type: "Belt".into(), model: "Rifle On Back".into() }).unwrap();
        let source = ContainerId::PlayerInventory { player: 1 };
        game.inventory.insert_item(&source, item.clone()).unwrap();
        game.hands.insert(1, (item.id(), item.id()));
        game.player_attachments.insert(1, vec![("Rifle On Back".into(), item.id())]);
        let request = DropHeldItems { player: 0, position: (10755, 9413, 0), flags: 5, target: Some((10756, 9413, 0)) };
        let wrong = DropHeldItems { player: 99, ..request };
        assert!(game.launch_player_projectile(1, wrong, 1000).is_err());
        game.outbox.clear();
        fail_next();
        game.on_drop_held_items(1,&request.encode());
        assert_eq!(game.hands.get(&1), Some(&(item.id(), item.id())));
        assert!(game.inventory.items_in(&source).unwrap().contains(&item));
        assert!(game.projectile_flights.as_ref().unwrap().get(item.id()).is_none());
        assert_eq!(game.player_attachments.get(&1).unwrap().len(), 1);
        assert!(game.outbox.is_empty());
        game.launch_player_projectile(1, request, 1000).unwrap();
        assert_eq!(game.hands.get(&1), Some(&(-1, -1)));
        assert!(!game.inventory.items_in(&source).unwrap().contains(&item));
        let flight = game.projectile_flights.as_ref().unwrap().get(item.id()).unwrap();
        assert_eq!(flight.item, item);
        assert_eq!(flight.owner, "bob");
        assert!(game.player_attachments.get(&1).unwrap().is_empty());
        assert!(game.outbox.iter().any(|packet| packet.kind == nec_proto::PacketType::GameCharacterAttachedItem));
        assert!(game.inventory.store().get(&flight.key()).is_some());
        let second = game.inventory.build_item(registry, 12346).unwrap();
        game.inventory.insert_item(&source, second.clone()).unwrap();
        game.hands.insert(1, (second.id(), -1));
        fail_next();
        assert_eq!(game.launch_player_projectile(1, request, 1200), Err("throttled throw drop failed"));
        assert!(game.inventory.items_in(&source).unwrap().contains(&second));
        game.launch_player_projectile(1, request, 1200).unwrap();
        assert!(!game.inventory.items_in(&source).unwrap().contains(&second));
        assert!(game.projectile_flights.as_ref().unwrap().get(second.id()).is_none());
        let floor = ContainerId::Floor { x: 10755, y: 9413, z: 0, squares: vec![] };
        assert!(game.inventory.items_in(&floor).unwrap().contains(&second));
        let third = game.inventory.build_item(registry, 12347).unwrap();
        game.inventory.insert_item(&source, third.clone()).unwrap();
        game.hands.insert(1, (third.id(), -1));
        game.skew_ms += 2000;
        game.on_drop_held_items(1,&request.encode());
        assert!(game.projectile_flights.as_ref().unwrap().get(third.id()).is_some());
        assert!(!game.inventory.items_in(&source).unwrap().contains(&third));
        let mut game = Game::new(game.inventory);
        assert_eq!(game.projectile_flights.as_ref().unwrap().get(item.id()).unwrap().item, item);
        assert_eq!(game.projectile_flights.as_ref().unwrap().get(third.id()).unwrap().item, third);
        assert!(game.inventory.items_in(&floor).unwrap().contains(&second));
        assert!(game.resume_profile(3, "bob", 0).is_some());
        game.player_ready(3, (10755.5, 9413.5, 0.0));
        assert_eq!(game.hands.get(&3), Some(&(-1, -1)));
        assert!(!game.inventory.items_in(&ContainerId::PlayerInventory { player: 3 }).unwrap().iter().any(|saved| saved.id() == item.id()));
    }

    #[test]
    fn detonation_plan_survives_restart_and_does_not_replan_effects() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(1, 12345),
            projectile: Projectile { position: [10755.5, 9413.5, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        let original = nec_game::scripts::ThrowableScript { explosion_range: Some(1), explosion_power: Some(10), ..Default::default() };
        let (writes, _) = game.projectile_victim_writes(&flight, &original, None).unwrap();
        game.inventory.store_mut().commit(&writes).unwrap();
        let plan_key = Key::Meta("throw:plan:12345".into());
        let planned = game.inventory.store().get(&plan_key).unwrap();
        assert!(!load_blast_plan(&planned).unwrap().is_empty());
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        // A replan with this changed range would be empty.
        game.ignite_projectile_impact(&flight, &Default::default()).unwrap();
        assert_eq!(game.inventory.store().get(&Key::Meta("throw:ignition:12345".into())), Some(planned));
        let other = FlightRecord { item: nec_proto::item::ItemRecord::plain(1, 12346), ..flight };
        game.inventory.store_mut().commit(&[StoreWrite::put(Key::Meta("throw:plan:12346".into()), b"[[9,[1,2,0],false,false]]".to_vec())]).unwrap();
        assert!(game.ignite_projectile_impact(&other, &Default::default()).is_err());
        assert!(game.inventory.store().get(&Key::Meta("throw:ignition:12346".into())).is_none());
    }

    #[test]
    fn game_loop_places_and_detonates_simple_timed_trap() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let registry = game.inventory.catalog().lookup("Base.PipeBombTriggered").unwrap();
        let item = game.inventory.build_item(registry, 12345).unwrap();
        let mut tail = item.weapon().unwrap();
        tail.explosion_timer = 1;
        let flight = FlightRecord { owner: "bob".into(), slot: 0, item: item.with_weapon(&tail).unwrap(),
            projectile: Projectile { position: [10755.5, 9413.5, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        let at = (10755, 9413, 0);
        let before = game.objects_on_site(at).len();
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        assert_eq!(game.objects_on_site(at).len(), before + 1);
        assert!(game.projectile_flights.as_ref().unwrap().get(12345).is_some());
        game.world_age += 24.0 / (60.0 * game.sandbox.minutes_per_day()) + 0.00001;
        game.tick_projectiles(200);
        assert_eq!(game.objects_on_site(at).len(), before);
        assert!(game.projectile_flights.as_ref().unwrap().get(12345).is_none());
        assert!(!game.outbox.iter().any(|event| event.kind == nec_proto::PacketType::AddExplosiveTrap));
    }

    #[test]
    fn timed_trap_effects_and_removal_retry_atomically() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let registry = game.inventory.catalog().lookup("Base.PipeBombTriggered").unwrap();
        let weapon = game.inventory.catalog().info(registry).unwrap().script.weapon.throwable.clone();
        let item = game.inventory.build_item(registry, 12345).unwrap();
        let mut tail = item.weapon().unwrap();
        tail.explosion_timer = 1;
        let flight = FlightRecord { owner: "bob".into(), slot: 0, item: item.with_weapon(&tail).unwrap(),
            projectile: Projectile { position: [10755.5, 9413.5, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        let at = (10755, 9413, 0);
        let initial = game.objects_on_site(at).len();
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.place_projectile_trap(&flight, &weapon).unwrap();
        assert!(game.cleanup_timed_trap(&flight).is_err());
        game.world_age += 24.0 / (60.0 * game.sandbox.minutes_per_day()) + 0.00001;
        game.stage_timed_trap_detonation(&flight, &weapon).unwrap();
        fail_next();
        assert!(game.apply_timed_trap_effects(&flight, &weapon).is_err());
        assert!(game.inventory.store().get(&Key::Meta("throw:trap-effects:12345".into())).is_none());
        game.apply_timed_trap_effects(&flight, &weapon).unwrap();
        game.apply_timed_trap_effects(&flight, &weapon).unwrap();
        assert!(!game.outbox.iter().any(|packet| packet.kind == nec_proto::PacketType::AddExplosiveTrap));
        fail_next();
        assert!(game.cleanup_timed_trap(&flight).is_err());
        assert_eq!(game.objects_on_site(at).len(), initial + 1);
        assert!(game.projectile_flights.as_ref().unwrap().get(12345).is_some());
        game.cleanup_timed_trap(&flight).unwrap();
        assert_eq!(game.objects_on_site(at).len(), initial);
        assert!(game.projectile_flights.as_ref().unwrap().get(12345).is_none());
        assert!(game.inventory.store().get(&flight.key()).is_none());
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        assert_eq!(game.objects_on_site(at).len(), initial);
        assert!(game.projectile_flights.as_ref().unwrap().get(12345).is_none());
    }

    #[test]
    fn landed_timed_trap_placement_is_atomic_and_survives_reload() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let registry = game.inventory.catalog().lookup("Base.PipeBombTriggered").unwrap();
        let weapon = game.inventory.catalog().info(registry).unwrap().script.weapon.throwable.clone();
        let item = game.inventory.build_item(registry, 12345).unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0, item: item.clone(),
            projectile: Projectile { position: [10755.5, 9413.5, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        let at = (10755, 9413, 0);
        let initial = game.objects_on_site(at).len();
        let key = Key::Meta("throw:placed:12345".into());
        fail_next();
        assert!(game.place_projectile_trap(&flight, &weapon).is_err());
        assert_eq!(game.objects_on_site(at).len(), initial);
        assert!(game.inventory.store().get(&key).is_none());
        game.place_projectile_trap(&flight, &weapon).unwrap();
        let rows = game.objects_on_site(at);
        assert_eq!(rows.len(), initial + 1);
        let row = rows.last().unwrap();
        let super::super::topology::Form::Fixture { class, special, header, body } = &row.form else { panic!("not a fixture") };
        assert_eq!((*class, *special, *header), (19, false, 0));
        let wire = nec_proto::map_object::ObjectBody::Custom { class: *class, special: *special, header: *header, body: body.clone() }
            .to_remote(row.sprite, at, (game.site(at).unwrap().sprites.len() + initial) as i32);
        let trap = nec_proto::world_item::PlacedTrap::decode(&wire).unwrap();
        assert_eq!(trap.item, Some(item));
        assert_eq!((trap.timer, trap.explosion_power, trap.explosion_range), (10, 90, 7));
        game.place_projectile_trap(&flight, &weapon).unwrap();
        assert_eq!(game.objects_on_site(at).len(), initial + 1);
        let period = 24.0 / (60.0 * game.sandbox.minutes_per_day());
        game.world_age += period + 0.00001;
        fail_next();
        assert!(game.advance_projectile_trap(&flight).is_err());
        assert_eq!(game.advance_projectile_trap(&flight).unwrap(), Some(nec_game::thrown::CountdownEvent::Tick(9)));
        assert_eq!(game.advance_projectile_trap(&flight).unwrap(), None);
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.place_projectile_trap(&flight, &weapon).unwrap();
        assert_eq!(game.objects_on_site(at).len(), initial + 1);
        // Stock resets the per-object GameTimer when loading a trap.
        assert_eq!(game.advance_projectile_trap(&flight).unwrap(), None);
        game.world_age += period + 0.00001;
        assert_eq!(game.advance_projectile_trap(&flight).unwrap(), Some(nec_game::thrown::CountdownEvent::Tick(8)));
        for remaining in (1..8).rev() {
            game.world_age += period + 0.00001;
            assert_eq!(game.advance_projectile_trap(&flight).unwrap(), Some(nec_game::thrown::CountdownEvent::Tick(remaining)));
        }
        game.world_age += period + 0.00001;
        assert_eq!(game.advance_projectile_trap(&flight).unwrap(), Some(nec_game::thrown::CountdownEvent::Detonate));
        assert_eq!(game.advance_projectile_trap(&flight).unwrap(), Some(nec_game::thrown::CountdownEvent::Detonate));
        // The final tick remains durable until the detonation transaction is wired.
        let row = game.objects_on_site(at).last().unwrap().clone();
        let super::super::topology::Form::Fixture { class, special, header, body } = row.form else { panic!("not a fixture") };
        let wire = nec_proto::map_object::ObjectBody::Custom { class, special, header, body }.to_remote(row.sprite, at, 0);
        assert_eq!(nec_proto::world_item::PlacedTrap::decode(&wire).unwrap().timer, 1);
        game.names.insert(1, "bob".into());
        game.slots.insert(1, 0);
        game.positions.insert(1, (10755.5, 9413.5, 0.0));
        let detonated = Key::Meta("throw:trap-detonated:12345".into());
        let victims = Key::Meta("throw:victims:12345".into());
        fail_next();
        assert!(game.stage_timed_trap_detonation(&flight, &weapon).is_err());
        assert!(game.inventory.store().get(&detonated).is_none());
        assert!(game.inventory.store().get(&victims).is_none());
        game.stage_timed_trap_detonation(&flight, &weapon).unwrap();
        assert_eq!(game.inventory.store().get(&detonated), Some(vec![1]));
        let chosen = game.inventory.store().get(&victims).unwrap();
        let decoded: Vec<(String, i16)> = serde_json::from_slice(&chosen).unwrap();
        assert_eq!(decoded, [("bob".into(), 0)]);
        game.positions.insert(1, (0.0, 0.0, 0.0));
        game.stage_timed_trap_detonation(&flight, &weapon).unwrap();
        assert_eq!(game.inventory.store().get(&victims), Some(chosen.clone()));
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.stage_timed_trap_detonation(&flight, &weapon).unwrap();
        assert_eq!(game.inventory.store().get(&victims), Some(chosen));
    }

    #[test]
    fn impact_cleanup_is_atomic_and_keeps_other_item_records() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(1, 10),
            projectile: Projectile { position: [1.0, 2.0, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        let own = Key::Meta("throw:injury:10:0".into());
        let plan = Key::Meta("throw:plan:10".into());
        let other = Key::Meta("throw:injury:100:0".into());
        let session = Key::Meta("throw:zombie-session".into());
        game.inventory.store_mut().commit(&[
            StoreWrite::put(flight.key(), flight.encode()),
            StoreWrite::put(own.clone(), vec![1]),
            StoreWrite::put(plan.clone(), b"[]".to_vec()),
            StoreWrite::put(other.clone(), vec![1]),
            StoreWrite::put(session.clone(), vec![4]),
        ]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        fail_next();
        assert!(game.cleanup_projectile_impact(10).is_err());
        assert!(game.projectile_flights.as_ref().unwrap().get(10).is_some());
        assert!(game.inventory.store().get(&flight.key()).is_some());
        assert!(game.inventory.store().get(&own).is_some());
        assert!(game.inventory.store().get(&plan).is_some());
        game.cleanup_projectile_impact(10).unwrap();
        assert!(game.projectile_flights.as_ref().unwrap().get(10).is_none());
        assert!(game.inventory.store().get(&flight.key()).is_none());
        assert!(game.inventory.store().get(&own).is_none());
        assert!(game.inventory.store().get(&plan).is_none());
        assert_eq!(game.inventory.store().get(&other), Some(vec![1]));
        assert_eq!(game.inventory.store().get(&session), Some(vec![4]));
        let game = Game::new(game.inventory);
        assert!(game.projectile_flights.as_ref().unwrap().get(10).is_none());
        assert_eq!(game.inventory.store().get(&other), Some(vec![1]));
    }

    #[test]
    fn zombie_death_retires_all_matching_impacts_with_corpse() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        game.zombie_impact_session = Some(4);
        game.zombies.insert(nec_proto::zombie::ZombiePacket::new(7, 1.0, 2.0));
        let matching = serde_json::to_vec(&(4u64, vec![(7i16, 1u64, None::<i16>)])).unwrap();
        let stale = serde_json::to_vec(&(3u64, vec![(7i16, 1u64, None::<i16>)])).unwrap();
        game.inventory.store_mut().commit(&[
            StoreWrite::put(Key::Meta("throw:zombie-victims:10".into()), matching.clone()),
            StoreWrite::put(Key::Meta("throw:zombie-victims:11".into()), matching),
            StoreWrite::put(Key::Meta("throw:zombie-victims:12".into()), stale),
        ]).unwrap();
        let marker = |item, session| Key::Meta(format!("throw:zombie-injury:{item}:{session}:7:1"));
        fail_next();
        game.zombie_died(7, (1.0, 2.0, 0), -1, 0.0);
        assert!(game.zombie_death_pending(7));
        assert!(game.inventory.store().get(&marker(10, 4)).is_none());
        assert!(game.inventory.store().get(&marker(11, 4)).is_none());
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 0);
        game.skew_ms += super::super::CORPSE_SAVE_RETRY_MS;
        game.tick();
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
        assert_eq!(game.inventory.store().get(&marker(10, 4)), Some(vec![1]));
        assert_eq!(game.inventory.store().get(&marker(11, 4)), Some(vec![1]));
        assert!(game.inventory.store().get(&marker(12, 3)).is_none());
        let game = Game::new(game.inventory);
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
        assert_eq!(game.inventory.store().get(&marker(10, 4)), Some(vec![1]));
        assert_eq!(game.inventory.store().get(&marker(11, 4)), Some(vec![1]));
    }

    #[test]
    fn unavailable_zombie_does_not_block_other_impact_victims() {
        let mut game = super::super::tests::game();
        game.zombie_impact_session = Some(4);
        let mut zombie = nec_proto::zombie::ZombiePacket::new(8, 1.0, 2.0);
        zombie.health = 1000;
        game.zombies.insert(zombie);
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(1, 12345),
            projectile: Projectile { position: [1.0, 2.0, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        let victims = vec![(7i16, 1u64, None::<i16>), (8, 1, None)];
        game.inventory.store_mut().commit(&[StoreWrite::put(Key::Meta("throw:zombie-victims:12345".into()), serde_json::to_vec(&(4u64, victims)).unwrap())]).unwrap();
        let before = game.zombies.health(8).unwrap();
        let weapon = nec_game::scripts::ThrowableScript { explosion_power: Some(1), ..Default::default() };
        assert!(game.injure_projectile_zombies(&flight, &weapon).is_err());
        let after = game.zombies.health(8).unwrap();
        assert!(after < before);
        assert!(game.inventory.store().get(&Key::Meta("throw:zombie-injury:12345:4:7:1".into())).is_none());
        assert!(game.inventory.store().get(&Key::Meta("throw:zombie-injury:12345:4:8:1".into())).is_some());
        assert!(game.injure_projectile_zombies(&flight, &weapon).is_err());
        assert_eq!(game.zombies.health(8), Some(after));
    }

    #[test]
    fn reanimated_zombie_impact_survives_restart_and_id_reassignment() {
        use nec_proto::reanimation::{self, Entity, Entry, Origin, Phase};
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut inventory = data.inventory(store, 29);
        let mut packet = nec_proto::zombie::ZombiePacket::new(9, 1.0, 2.0);
        packet.health = 2000;
        let entity = Entity { outfit_slot: 1, packet, inventory: nec_proto::item::ItemContainerData::new("inventorymale", 12), links: [vec![], vec![]] };
        let entry = Entry { origin: Origin { position: [1.0, 2.0, 0.0], angle: 0.0, deadline: 0.0, female: false, visual: vec![] }, phase: Phase::Raised(Box::new(entity)) };
        let entries = std::collections::BTreeMap::from([(42i16, entry)]);
        inventory.store_mut().commit(&[StoreWrite::put(Key::Meta("m6:reanimated_players".into()), reanimation::encode(&entries))]).unwrap();
        let mut game = Game::new(inventory);
        let original = game.reanimations.raised_for_source(42).unwrap();
        let incarnation = game.zombies.incarnation(original).unwrap();
        let saved = game.reanimations.with_packet(original, game.zombies.packet(original).unwrap().clone()).unwrap();
        game.inventory.store_mut().commit(&[saved.write()]).unwrap();
        game.reanimations = saved;
        game.zombie_impact_session = Some(4);
        let flight = FlightRecord { owner: "bob".into(), slot: 0, item: nec_proto::item::ItemRecord::plain(1, 12345),
            projectile: Projectile { position: [1.0, 2.0, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        let victims = Key::Meta("throw:zombie-victims:12345".into());
        let marker = Key::Meta(format!("throw:zombie-injury:12345:4:{original}:{incarnation}"));
        game.inventory.store_mut().commit(&[StoreWrite::put(victims, serde_json::to_vec(&(4u64, vec![(original, incarnation, Some(42i16))])).unwrap())]).unwrap();
        let weapon = nec_game::scripts::ThrowableScript { explosion_power: Some(1), ..Default::default() };
        let before = game.zombies.health(original).unwrap();
        fail_next();
        assert!(game.injure_projectile_zombies(&flight, &weapon).is_err());
        assert_eq!(game.zombies.health(original), Some(before));
        assert!(game.inventory.store().get(&marker).is_none());
        let mut game = Game::new(game.inventory);
        let restored = game.reanimations.raised_for_source(42).unwrap();
        assert_ne!(restored, original);
        game.injure_projectile_zombies(&flight, &weapon).unwrap();
        let after = game.zombies.packet(restored).unwrap().health;
        assert!(after < 2000);
        assert_eq!(game.inventory.store().get(&marker), Some(vec![1]));
        let mut game = Game::new(game.inventory);
        let restored_again = game.reanimations.raised_for_source(42).unwrap();
        assert_eq!(game.zombies.packet(restored_again).unwrap().health, after);
        game.injure_projectile_zombies(&flight, &weapon).unwrap();
        assert_eq!(game.zombies.packet(restored_again).unwrap().health, after);

        // A fatal pending impact must also find the raised player after a
        // restart, and remove its persistent raised record with the corpse.
        let mut fatal = flight.clone();
        fatal.item = nec_proto::item::ItemRecord::plain(1, 12346);
        let incarnation = game.zombies.incarnation(restored_again).unwrap();
        let saved = game.reanimations.with_packet(restored_again, game.zombies.packet(restored_again).unwrap().clone()).unwrap();
        game.inventory.store_mut().commit(&[
            saved.write(),
            StoreWrite::put(Key::Meta("throw:zombie-victims:12346".into()), serde_json::to_vec(&(5u64, vec![(restored_again, incarnation, Some(42i16))])).unwrap()),
            StoreWrite::put(Key::Meta("throw:zombie-victims:12347".into()), serde_json::to_vec(&(5u64, vec![(restored_again, incarnation, Some(42i16))])).unwrap()),
        ]).unwrap();
        let mut game = Game::new(game.inventory);
        assert_ne!(game.reanimations.raised_for_source(42), Some(restored_again));
        let fatal_weapon = nec_game::scripts::ThrowableScript { explosion_power: Some(100), ..Default::default() };
        game.injure_projectile_zombies(&fatal, &fatal_weapon).unwrap();
        assert!(game.reanimations.raised_for_source(42).is_none());
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
        let other_marker = Key::Meta(format!("throw:zombie-injury:12347:5:{restored_again}:{incarnation}"));
        assert_eq!(game.inventory.store().get(&other_marker), Some(vec![1]));
        let mut game = Game::new(game.inventory);
        assert!(game.reanimations.raised_for_source(42).is_none());
        assert_eq!(game.inventory.store().get(&other_marker), Some(vec![1]));
        game.injure_projectile_zombies(&fatal, &fatal_weapon).unwrap();
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
    }

    #[test]
    fn zombie_impact_store_failure_preserves_health_and_retries() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        game.zombie_impact_session = Some(4);
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(1, 12345),
            projectile: Projectile { position: [1.0, 2.0, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        let victims = Key::Meta("throw:zombie-victims:12345".into());
        game.inventory.store_mut().commit(&[StoreWrite::put(victims, serde_json::to_vec(&(4u64, vec![(7i16, 1u64)])).unwrap())]).unwrap();
        let mut zombie = nec_proto::zombie::ZombiePacket::new(7, 1.0, 2.0);
        zombie.health = 1;
        game.zombies.insert(zombie);
        let key=game.inventory.mint_building_key(987,false,None).unwrap();
        game.zombie_keys.insert(7,key.clone());
        let durable=game.save_ordinary_zombie(7).unwrap();
        let other=FlightRecord { item:nec_proto::item::ItemRecord::plain(1,12346),..flight.clone() };
        let snapshot=serde_json::to_vec(&(4u64,vec![(7i16,game.zombies.incarnation(7).unwrap(),None::<i16>,Some(durable))])).unwrap();
        game.inventory.store_mut().commit(&[12345,12346].map(|item|
            StoreWrite::put(Key::Meta(format!("throw:zombie-victims:{item}")),snapshot.clone()))).unwrap();
        let other_marker=Key::Meta("throw:zombie-injury:12346:4:7:1".into());
        let saved_key=Key::Meta(format!("zombie:ordinary:{durable}"));
        let before = game.zombies.health(7);
        let marker = Key::Meta("throw:zombie-injury:12345:4:7:1".into());
        let weapon = nec_game::scripts::ThrowableScript { explosion_power: Some(100), ..Default::default() };
        fail_next();
        assert!(game.injure_projectile_zombies(&flight, &weapon).is_err());
        assert_eq!(game.zombies.health(7), before);
        assert!(game.zombie_death_pending(7));
        assert!(game.injure_projectile_zombies(&other,&weapon).is_err());
        assert!(game.inventory.store().get(&other_marker).is_none());
        assert!(game.inventory.store().get(&marker).is_none());
        assert!(game.inventory.store().get(&saved_key).is_some());
        assert_eq!(game.zombie_keys.get(&7),Some(&key));
        game.skew_ms += super::super::CORPSE_SAVE_RETRY_MS;
        game.tick();
        assert!(!game.zombies.contains(7));
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
        assert_eq!(game.inventory.store().get(&marker), Some(vec![1]));
        assert!(game.inventory.store().get(&saved_key).is_none());
        assert_eq!(game.inventory.store().get(&other_marker),Some(vec![1]));
        game.injure_projectile_zombies(&other,&weapon).unwrap();
        let records=game.inventory.store().corpses_in_chunk(0,0);
        let corpse=records.iter().find(|record| record.square.x==1 && record.square.y==2).unwrap();
        let id=nec_proto::lifecycle::DeadBody::saved_id(&corpse.appearance).unwrap();
        let (_,items,_)=game.inventory.corpse_at(1,2,0,id).unwrap();
        assert_eq!(items.items.iter().filter(|item| item.id()==key.id()).count(),1);
        game.injure_projectile_zombies(&flight, &weapon).unwrap();
        assert_eq!(game.inventory.corpses_on(1, 2, 0), 1);
        let mut game=Game::new(game.inventory);
        assert_eq!(game.restore_ordinary_zombies().unwrap(),0);
        game.injure_projectile_zombies(&flight,&weapon).unwrap();
        game.injure_projectile_zombies(&other,&weapon).unwrap();
        assert_eq!(game.inventory.corpses_on(1,2,0),1);
        let (_,items,_)=game.inventory.corpse_at(1,2,0,id).unwrap();
        assert_eq!(items.items.iter().filter(|item| item.id()==key.id()).count(),1);
    }

    #[test]
    fn pending_ordinary_zombie_hit_resolves_after_online_id_remap() {
        let mut game=super::super::tests::game();
        let mut packet=nec_proto::zombie::ZombiePacket::new(7,10.0,10.0);
        packet.health=1000;
        game.zombies.insert(packet);
        let identity=game.save_ordinary_zombie(7).unwrap();
        let generation=game.zombies.incarnation(7).unwrap();
        let flight=FlightRecord { owner:"bob".into(),slot:0,item:nec_proto::item::ItemRecord::plain(1,12345),
            projectile:Projectile { position:[10.0,10.0,0.0],velocity:[0.0;3] },ticks:1,impact:Some(Collision::Ground) };
        let victims: Vec<ZombieVictim>=vec![(7,generation,None,Some(identity))];
        game.inventory.store_mut().commit(&[StoreWrite::put(Key::Meta("throw:zombie-victims:12345".into()),serde_json::to_vec(&(4u64,victims)).unwrap())]).unwrap();
        let mut game=Game::new(game.inventory);
        game.restore_ordinary_zombies().unwrap();
        assert_eq!(game.zombies.ordinary_online_id(identity),Some(0));
        let weapon=nec_game::scripts::ThrowableScript { explosion_power:Some(1),..Default::default() };
        game.injure_projectile_zombies(&flight,&weapon).unwrap();
        let health=game.zombies.health(0).unwrap();
        assert!(health<1.0);
        game.injure_projectile_zombies(&flight,&weapon).unwrap();
        assert_eq!(game.zombies.health(0),Some(health));
    }

    #[test]
    fn two_pending_blasts_preserve_independent_damage_across_restarts() {
        let mut game=super::super::tests::game();
        let mut packet=nec_proto::zombie::ZombiePacket::new(7,10.0,10.0);
        packet.health=1000;
        game.zombies.insert(packet);
        let identity=game.save_ordinary_zombie(7).unwrap();
        let generation=game.zombies.incarnation(7).unwrap();
        let victims: Vec<ZombieVictim>=vec![(7,generation,None,Some(identity))];
        let snapshot=serde_json::to_vec(&(4u64,victims)).unwrap();
        game.inventory.store_mut().commit(&[12345,12346].map(|item|
            StoreWrite::put(Key::Meta(format!("throw:zombie-victims:{item}")),snapshot.clone()))).unwrap();
        let flight=|item| FlightRecord { owner:"bob".into(),slot:0,item:nec_proto::item::ItemRecord::plain(1,item),
            projectile:Projectile { position:[10.0,10.0,0.0],velocity:[0.0;3] },ticks:1,impact:Some(Collision::Ground) };
        let weapon=nec_game::scripts::ThrowableScript { explosion_power:Some(1),..Default::default() };
        let mut game=Game::new(game.inventory);
        game.restore_ordinary_zombies().unwrap();
        game.injure_projectile_zombies(&flight(12345),&weapon).unwrap();
        let first=game.zombies.health(0).unwrap();
        assert!(first<1.0 && first>0.0);
        let mut game=Game::new(game.inventory);
        game.restore_ordinary_zombies().unwrap();
        assert_eq!(game.zombies.health(0),Some(first));
        game.injure_projectile_zombies(&flight(12345),&weapon).unwrap();
        assert_eq!(game.zombies.health(0),Some(first));
        game.injure_projectile_zombies(&flight(12346),&weapon).unwrap();
        let second=game.zombies.health(0).unwrap();
        assert!(second<first && second>0.0);
        let mut game=Game::new(game.inventory);
        game.restore_ordinary_zombies().unwrap();
        for item in [12346,12345] { game.injure_projectile_zombies(&flight(item),&weapon).unwrap(); }
        assert_eq!(game.zombies.health(0),Some(second));
    }

    #[test]
    fn zombie_impact_checks_incarnation_and_does_not_repeat_damage() {
        let mut game = super::super::tests::game();
        let mut zombie = nec_proto::zombie::ZombiePacket::new(7, 10.0, 10.0);
        zombie.health = 1000;
        game.zombies.insert(zombie.clone());
        let durable=game.save_ordinary_zombie(7).unwrap();
        game.zombie_impact_session = Some(4);
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(1, 12345),
            projectile: Projectile { position: [10.0, 10.0, 0.0], velocity: [0.0; 3] }, ticks: 1, impact: Some(Collision::Ground) };
        let key = Key::Meta("throw:zombie-victims:12345".into());
        game.inventory.store_mut().commit(&[StoreWrite::put(key.clone(), serde_json::to_vec(&(4u64, vec![(7i16, 1u64)])).unwrap())]).unwrap();
        let weapon = nec_game::scripts::ThrowableScript { explosion_power: Some(1), ..Default::default() };
        game.injure_projectile_zombies(&flight, &weapon).unwrap();
        let after = game.zombies.health(7).unwrap();
        let saved=game.inventory.store().get(&Key::Meta(format!("zombie:ordinary:{durable}"))).unwrap();
        let restored=crate::game::ordinary_zombies::SavedOrdinary::decode(&saved).unwrap();
        assert_eq!(restored.health,after);
        game.injure_projectile_zombies(&flight, &weapon).unwrap();
        assert_eq!(game.zombies.health(7), Some(after));
        game.zombies.kill(7);
        game.zombies.insert(zombie);
        let next_key = Key::Meta("throw:zombie-victims:12346".into());
        let mut next = flight.clone();
        next.item = nec_proto::item::ItemRecord::plain(1, 12346);
        game.inventory.store_mut().commit(&[StoreWrite::put(next_key, serde_json::to_vec(&(4u64, vec![(7i16, 1u64)])).unwrap())]).unwrap();
        let before = game.zombies.health(7);
        assert!(game.injure_projectile_zombies(&next, &weapon).is_err());
        assert_eq!(game.zombies.health(7), before);
    }

    #[test]
    fn impact_snapshots_distinguish_zombie_reuse_across_game_recreation() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let registry = game.inventory.catalog().lookup("Base.PipeBomb").unwrap();
        let first_item = game.inventory.build_item(registry, 100).unwrap();
        let second_item = game.inventory.build_item(registry, 101).unwrap();
        let flight = |item| FlightRecord { owner: "bob".into(), slot: 0,
            item,
            projectile: Projectile { position: [10755.5, 9413.5, 0.001], velocity: [0.0, 0.0, -0.02] }, ticks: 0, impact: None };
        game.zombies.insert(nec_proto::zombie::ZombiePacket::new(7, 10755.5, 9413.5));
        let first = flight(first_item);
        game.inventory.store_mut().commit(&[StoreWrite::put(first.key(), first.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        let key1 = Key::Meta("throw:zombie-victims:100".into());
        assert!(game.inventory.store().get(&key1).is_none());
        let session_key = Key::Meta("throw:zombie-session".into());
        let old = game.inventory.store().get(&session_key).unwrap();
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.zombies.insert(nec_proto::zombie::ZombiePacket::new(7, 10755.5, 9413.5));
        let second = flight(second_item);
        game.inventory.store_mut().commit(&[StoreWrite::put(second.key(), second.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        assert!(game.inventory.store().get(&Key::Meta("throw:zombie-victims:101".into())).is_none());
        let new = game.inventory.store().get(&session_key).unwrap();
        assert_ne!(new, old);
    }

    #[test]
    fn impact_packet_is_published_once_after_marker_commit() {
        let mut game = super::super::tests::game();
        game.player_ready(1, (10.5, 10.5, 0.0));
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(1, 12345),
            projectile: Projectile { position: [10.5, 10.5, 0.0], velocity: [0.0; 3] },
            ticks: 1, impact: Some(Collision::Ground) };
        game.outbox.clear();
        game.publish_projectile_impact(&flight, &Default::default()).unwrap();
        let packets: Vec<_> = game.outbox.iter().filter(|p| p.kind == nec_proto::PacketType::AddExplosiveTrap).collect();
        assert_eq!(packets.len(), 1);
        let decoded = nec_proto::world_item::ExplosiveTrap::decode(&packets[0].payload).unwrap();
        assert_eq!(decoded.position, (10, 10, 0));
        assert_eq!(decoded.item.unwrap().1, flight.item);
        game.outbox.clear();
        game.publish_projectile_impact(&flight, &Default::default()).unwrap();
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn impact_publication_commit_failure_sends_nothing_and_can_retry() {
        use nec_proto::PacketType;

        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        let join = |game: &mut Game, actor, name| {
            let desc = nec_proto::default_survivor_desc(name, "");
            game.prepare_character(actor, name, 0, &[], &desc, &[]).unwrap();
            game.player_ready(actor, (10.5, 10.5, 0.0));
        };
        join(&mut game, 1, "bob");
        join(&mut game, 2, "negotiating");
        join(&mut game, 3, "stock");
        game.effect_epoch().unwrap();
        game.effect_delivery.ready.insert(1);
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(1, 12345),
            projectile: Projectile { position: [10.5, 10.5, 0.0], velocity: [0.0; 3] },
            ticks: 1, impact: Some(Collision::Ground) };
        let key = instant_effect_audience_key(12345);
        let saved = serde_json::to_vec(&game.instant_effect_audience()).unwrap();
        game.inventory.store_mut().commit(&[StoreWrite::put(key.clone(), saved.clone())]).unwrap();
        join(&mut game, 4, "late-modded");
        join(&mut game, 5, "late-stock");
        game.effect_delivery.ready.extend([2, 4]);
        game.outbox.clear();
        let weapon=nec_game::scripts::ThrowableScript {noise_range:Some(50),..Default::default()};
        fail_next();
        assert!(game.publish_projectile_impact(&flight, &weapon).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.store().get(&key), Some(saved));
        assert!(game.inventory.store().meta_entries("projectile-noise:").unwrap().is_empty());
        assert!(game.inventory.store().get(&Key::Meta("throw:published:12345".into())).is_none());
        assert!(game.inventory.store().meta_entries("effect:pending:").unwrap().is_empty());

        game.publish_projectile_impact(&flight, &weapon).unwrap();
        let stock: Vec<_> = game.outbox.iter().filter(|packet| packet.kind == PacketType::AddExplosiveTrap)
            .map(|packet| packet.target).collect();
        assert_eq!(stock, [super::super::Target::Player(3)]);
        assert!(game.inventory.store().get(&key).is_none());
        assert_eq!(game.inventory.store().meta_entries("projectile-noise:").unwrap().len(), 1);

        let pending = game.inventory.store().meta_entries("effect:pending:").unwrap();
        assert_eq!(pending.len(), 2);
        let wall = serde_json::from_slice::<serde_json::Value>(&pending[0].1).unwrap()["created"].as_u64().unwrap();
        game.outbox.clear();
        game.deliver_effects_at(wall).unwrap();
        let mut recipients: Vec<_> = game.outbox.iter().map(|packet| {
            assert_eq!(packet.kind, PacketType::ClientCommand);
            let super::super::Target::Player(actor) = packet.target else { panic!("unscoped effect") };
            actor
        }).collect();
        recipients.sort_unstable();
        assert_eq!(recipients, [1, 2]);
    }

    #[test]
    fn instant_impact_reopens_across_collision_publication_and_acknowledgement() {
        use nec_proto::{table::{Command, Value}, PacketType};

        const AT: (f32, f32, f32) = (10755.5, 9413.5, 0.0);
        const OBSERVER_AT: (f32, f32, f32) = (10768.5, 9413.5, 0.0);
        const EVENT: &str = "throw:12345:0";
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-impact-reopen-{}.db", std::process::id()));
        let open = || {
            let sqlite = nec_persist::SqliteStore::open(&path).unwrap();
            let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(sqlite));
            let mut game = Game::new(data.inventory(store, 29));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            game.health_rules.pvp = true;
            (game, fail_next)
        };
        let join = |game: &mut Game, actor, name: &str, at| {
            if game.resume_profile(actor, name, 0).is_none() {
                let descriptor = nec_proto::default_survivor_desc(name, "");
                game.prepare_character(actor, name, 0, &[], &descriptor, &[]).unwrap();
            }
            game.player_ready(actor, at);
        };
        let command = |verb: &str, epoch: &str| Command {
            slot: 0,
            module: "NecrodEffects".into(),
            verb: verb.into(),
            args: vec![
                (Value::Text("epoch".into()), Value::Text(epoch.into())),
                (Value::Text("event".into()), Value::Text(EVENT.into())),
            ],
        };
        let negotiate = |game: &mut Game, actor| {
            game.on_effect_command(actor, &command("RequestV1", ""));
            let epoch = game.effect_epoch().unwrap();
            game.on_effect_command(actor, &command("ReadyV1", &epoch));
            epoch
        };
        let pending = |game: &Game| game.inventory.store().meta_entries("effect:pending:").unwrap();
        let offer = |game: &mut Game, wall| {
            game.outbox.clear();
            game.deliver_effects_at(wall).unwrap();
            let mut targets = Vec::new();
            for packet in &game.outbox {
                assert_eq!(packet.kind, PacketType::ClientCommand);
                let mut bytes = vec![0];
                bytes.extend_from_slice(&packet.payload);
                let decoded = Command::decode(&bytes).unwrap();
                assert_eq!(decoded.verb, "InstantV1");
                assert_eq!(Value::get(&decoded.args, "event").and_then(Value::as_text), Some(EVENT));
                let super::super::Target::Player(actor) = packet.target else { panic!("unscoped effect") };
                targets.push(actor);
            }
            targets.sort_unstable();
            targets
        };

        let (mut game, _) = open();
        join(&mut game, 1, "bob", AT);
        join(&mut game, 2, "observer", OBSERVER_AT);
        join(&mut game, 3, "other-victim", AT);
        let epoch = negotiate(&mut game, 1);
        assert_eq!(negotiate(&mut game, 2), epoch);
        let item = game.inventory.catalog().lookup("Base.PipeBomb").unwrap();
        let moving = FlightRecord { owner: "bob".into(), slot: 0,
            item: game.inventory.build_item(item, 12345).unwrap(),
            projectile: Projectile { position: [AT.0, AT.1, 0.001], velocity: [0.0, 0.0, -0.02] },
            ticks: 2, impact: None };
        game.inventory.store_mut().commit(&[StoreWrite::put(moving.key(), moving.encode())]).unwrap();
        drop(game);

        let (mut game, fail_next) = open();
        assert_eq!(game.projectile_flights.as_ref().unwrap().get(12345), Some(&moving));
        join(&mut game, 1, "bob", AT);
        join(&mut game, 2, "observer", OBSERVER_AT);
        join(&mut game, 3, "other-victim", AT);
        game.safety_toggles.insert(1, crate::game::PlayerSafety::Forced(false));
        negotiate(&mut game, 1);
        negotiate(&mut game, 2);
        let audience = instant_effect_audience_key(12345);
        fail_next();
        assert!(!game.advance_projectile_flights());
        assert_eq!(game.projectile_flights.as_ref().unwrap().get(12345), Some(&moving));
        assert_eq!(game.inventory.store().get(&moving.key()), Some(moving.encode()));
        assert!(game.inventory.store().get(&audience).is_none());
        assert!(game.advance_projectile_flights());
        let landed = game.projectile_flights.as_ref().unwrap().get(12345).unwrap();
        assert_eq!(landed.ticks, 3);
        assert_eq!(landed.impact, Some(Collision::Ground));
        assert!(pending(&game).is_empty());
        drop(game);

        // Bob is still negotiating. A newly joined modded or stock observer
        // must not replace either original negotiated recipient.
        let (mut game, _) = open();
        join(&mut game, 7, "bob", AT);
        join(&mut game, 8, "late-modded", AT);
        join(&mut game, 9, "late-stock", AT);
        negotiate(&mut game, 8);
        let before = game.bodies[&7].clone();
        let late = game.bodies[&8].clone();
        game.outbox.clear();
        game.tick_projectiles(100);
        assert!(game.outbox.iter().all(|packet| packet.kind != PacketType::AddExplosiveTrap));
        assert!(game.inventory.store().get(&audience).is_none());
        assert!(game.inventory.store().get(&moving.key()).is_some());
        let injured = game.bodies[&7].clone();
        assert_ne!(injured, before);
        assert_eq!(game.bodies[&8], late);
        let intents = pending(&game);
        assert_eq!(intents.len(), 2);
        let wall = intents.iter().map(|(_, bytes)| {
            serde_json::from_slice::<serde_json::Value>(bytes).unwrap()["created"].as_u64().unwrap()
        }).max().unwrap();
        drop(game);

        // Publication and injury committed before the first offer. A fresh
        // process can finish injury for the returning victim and offer visuals.
        let (mut game, fail_next) = open();
        for (actor, name, at) in [(10, "bob", AT), (11, "observer", OBSERVER_AT),
            (12, "other-victim", AT), (13, "late-modded", AT)] {
            join(&mut game, actor, name, at);
            assert_eq!(negotiate(&mut game, actor), epoch);
        }
        let other_before = game.bodies[&12].clone();
        game.tick_projectiles(100);
        assert_eq!(game.bodies[&10], injured);
        assert_ne!(game.bodies[&12], other_before);
        assert_eq!(game.bodies[&13], late);
        assert!(game.inventory.store().get(&moving.key()).is_none());
        assert_eq!(offer(&mut game, wall), vec![10, 11]);
        fail_next();
        game.on_effect_command(10, &command("AckV1", &epoch));
        assert_eq!(offer(&mut game, wall + 250), vec![10, 11]);
        game.on_effect_command(10, &command("AckV1", &epoch));
        assert_eq!(pending(&game).len(), 1);
        drop(game);

        let (mut game, _) = open();
        join(&mut game, 15, "bob", AT);
        join(&mut game, 16, "observer", OBSERVER_AT);
        negotiate(&mut game, 15);
        negotiate(&mut game, 16);
        assert_eq!(game.bodies[&15], injured);
        assert_eq!(offer(&mut game, wall + 500), vec![16]);
        game.on_effect_command(16, &command("AckV1", &epoch));
        assert!(offer(&mut game, wall + 750).is_empty());
        assert!(pending(&game).is_empty());
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn committed_fatal_injury_recreates_death_on_rejoin() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let desc = nec_proto::default_survivor_desc("bob", "");
        game.prepare_character(1, "bob", 0, &[], &desc, &[]).unwrap();
        game.player_ready(1, (10755.5, 9413.5, 0.0));
        let mut body = game.bodies.get(&1).unwrap().clone();
        for part in nec_game::body_damage::Part::ALL { body.part_mut(part).health = 0.0; }
        let profile = game.profile_write(1, &body).unwrap();
        let marker = Key::Meta("throw:injury:12345:0".into());
        let victims = Key::Meta("throw:victims:12345".into());
        game.inventory.store_mut().commit(&[profile, StoreWrite::put(victims, serde_json::to_vec(&vec![("bob", 0)]).unwrap())]).unwrap();
        // Simulate a crash after the injury commit and before corpse creation.
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        assert!(game.resume_profile(2, "bob", 0).is_some());
        fail_next();
        game.player_ready(2, (10755.5, 9413.5, 0.0));
        assert!(!game.dead.contains(&2));
        assert!(game.pending_player_deaths.contains_key(&2));
        assert!(game.inventory.store().get(&marker).is_none());
        game.pending_player_deaths.remove(&2);
        game.kill_player_by(2, (-1, 0), 0.0);
        assert!(game.dead.contains(&2));
        assert_eq!(game.inventory.store().get(&marker), Some(vec![1]));
        game.session_gone(2);
        let replacement = nec_proto::default_survivor_desc("bob", "");
        game.prepare_character(3, "bob", 0, &[], &replacement, &[]).unwrap();
        game.player_ready(3, (10755.5, 9413.5, 0.0));
        let before = game.bodies.get(&3).unwrap().clone();
        let item = game.inventory.catalog().lookup("Base.PipeBomb").unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(item, 12345),
            projectile: Projectile { position: [10755.5, 9413.5, 0.0], velocity: [0.0; 3] },
            ticks: 1, impact: Some(Collision::Ground) };
        game.injure_projectile_victims(&flight).unwrap();
        assert_eq!(game.bodies.get(&3), Some(&before));
    }

    #[test]
    fn victim_injury_commits_once_and_offline_victim_does_not_block_others() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail_next) = nec_game::fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 29));
        let desc = nec_proto::default_survivor_desc("bob", "");
        game.prepare_character(1, "bob", 0, &[], &desc, &[]).unwrap();
        game.player_ready(1, (10755.5, 9413.5, 0.0));
        let other_desc = nec_proto::default_survivor_desc("absent", "");
        game.prepare_character(3, "absent", 0, &[], &other_desc, &[]).unwrap();
        game.player_ready(3, (10755.5, 9413.5, 0.0));
        game.session_gone(3);
        // Exercise injury persistence while a real stock garment is worn.
        let mut selection_rng = nec_game::loot::Rng::new(12345_u64 ^ 0x9e3779b97f4a7c15);
        let selected_part = nec_game::body_damage::Part::ALL[selection_rng.below(17) as usize];
        let catalog = game.inventory.catalog();
        let clothing = (0..catalog.len()).filter_map(|id| {
            let id = id as i16;
            let info = catalog.info(id)?;
            (info.script.kind == "clothing" && info.script.can_have_holes && info.script.bite_defense == 0.0
                && info.script.blood_location.iter().any(|location| nec_game::body_damage::coverage(location).contains(&selected_part))).then_some(id)
        }).next().unwrap();
        let item = nec_proto::item::ItemRecord::fresh_clothing(clothing, 98765, &nec_proto::classes::ClothingTail::default());
        game.inventory.insert_item(&nec_proto::inventory::ContainerId::PlayerInventory { player: 1 }, item.clone()).unwrap();
        let name = game.inventory.catalog().info(clothing).unwrap().full_type.clone();
        game.worn_garments.insert(1, vec![super::super::worn_garment(&item, &name, "Shirt")]);
        let id = game.inventory.catalog().lookup("Base.PipeBomb").unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: game.inventory.build_item(id, 12345).unwrap(),
            projectile: Projectile { position: [10755.5, 9413.5, 0.0], velocity: [0.0; 3] },
            ticks: 1, impact: Some(Collision::Ground) };
        let key = Key::Meta("throw:victims:12345".into());
        game.inventory.store_mut().commit(&[StoreWrite::put(key, serde_json::to_vec(&vec![("absent", 0), ("bob", 0)]).unwrap())]).unwrap();
        let before = game.bodies.get(&1).unwrap().clone();
        fail_next();
        assert!(game.injure_projectile_victims(&flight).is_err());
        assert_eq!(game.bodies.get(&1), Some(&before));
        assert!(game.inventory.store().get(&Key::Meta("throw:injury:12345:1".into())).is_none());
        assert_eq!(game.inventory.player_inventory(1).unwrap().items.iter().find(|item| item.id() == 98765).unwrap(), &item);
        assert!(game.injure_projectile_victims(&flight).is_err());
        let after = game.bodies.get(&1).unwrap().clone();
        let damaged = game.inventory.player_inventory(1).unwrap().items.into_iter().find(|item| item.id() == 98765).unwrap();
        assert_eq!(damaged.visual().unwrap().arrays[2][selected_part as usize], 255);
        assert!(game.inventory.store().get(&Key::Meta("throw:injury:12345:1".into())).is_some());
        assert!(game.injure_projectile_victims(&flight).is_err());
        assert_eq!(game.bodies.get(&1), Some(&after));
        let mut game = Game::new(game.inventory);
        assert!(game.resume_profile(2, "bob", 0).is_some());
        assert_eq!(game.inventory.player_inventory(2).unwrap().items.into_iter().find(|item| item.id() == 98765).unwrap(), damaged);
        game.player_ready(2, (10755.5, 9413.5, 0.0));
        let restored = game.bodies.get(&2).unwrap().clone();
        assert_eq!(restored, after);
        assert!(game.injure_projectile_victims(&flight).is_err());
        assert_eq!(game.bodies.get(&2), Some(&restored));
        assert!(game.resume_profile(3, "absent", 0).is_some());
        game.player_ready(3, (10755.5, 9413.5, 0.0));
        assert!(game.injure_projectile_victims(&flight).is_ok());
        assert!(game.inventory.store().get(&Key::Meta("throw:injury:12345:0".into())).is_some());
        let other = game.bodies.get(&3).unwrap().clone();
        assert!(game.injure_projectile_victims(&flight).is_ok());
        assert_eq!(game.bodies.get(&3), Some(&other));
    }

    #[test]
    fn impact_victims_remain_fixed_after_movement_and_restart() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        let id = game.inventory.catalog().lookup("Base.PipeBomb").unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: game.inventory.build_item(id, 12345).unwrap(),
            projectile: Projectile { position: [10755.5, 9413.5, 0.001], velocity: [0.0, 0.0, -0.02] },
            ticks: 0, impact: None };
        game.names.insert(1, "bob".into());
        game.slots.insert(1, 0);
        game.positions.insert(1, (10755.5, 9413.5, 0.0));
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        let key = Key::Meta("throw:victims:12345".into());
        let saved = game.inventory.store().get(&key).expect("impact captures victims");
        let victims: Vec<(String, i16)> = serde_json::from_slice(&saved).unwrap();
        assert_eq!(victims, vec![("bob".into(), 0)]);
        game.positions.clear();
        game.names.clear();
        game.tick_projectiles(200);
        assert_eq!(game.inventory.store().get(&key), Some(saved.clone()));
        let game = Game::new(game.inventory);
        assert_eq!(game.inventory.store().get(&key), Some(saved));
    }

    #[test]
    fn unavailable_impact_square_preserves_previous_flight_and_no_victim_snapshot() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        let registry = game.inventory.catalog().lookup("Base.PipeBomb").unwrap();
        let flight = FlightRecord { owner: "bob".into(), slot: 0,
            item: game.inventory.build_item(registry, 12345).unwrap(),
            projectile: Projectile { position: [10.0, 10.0, -31.999], velocity: [0.0, 0.0, -0.02] },
            ticks: 0, impact: None };
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
        let other = FlightRecord { item: game.inventory.build_item(registry, 12346).unwrap(),
            projectile: Projectile { position: [10.0, 10.0, 10.0], velocity: [0.0; 3] }, ..flight.clone() };
        game.inventory.store_mut().commit(&[StoreWrite::put(other.key(), other.encode())]).unwrap();
        game.projectile_flights = Some(nec_game::thrown::FlightLedger::load(game.inventory.store()).unwrap());
        game.tick_projectiles(100);
        assert_eq!(game.projectile_flights.as_ref().unwrap().get(12345), Some(&flight));
        assert_eq!(game.projectile_flights.as_ref().unwrap().get(12346).unwrap().ticks, 1);
        assert_eq!(FlightRecord::decode(&game.inventory.store().get(&flight.key()).unwrap()).unwrap(), flight);
        assert!(game.inventory.store().get(&Key::Meta("throw:victims:12345".into())).is_none());
        assert!(game.inventory.store().get(&Key::Meta("throw:plan:12345".into())).is_none());
    }

    #[test]
    fn restored_projectile_steps_once_per_deadline_and_survives_game_recreation() {
        let mut game = super::super::tests::game();
        let flight = FlightRecord {
            owner: "bob".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(1, 12345),
            projectile: Projectile::explosive([10.0, 10.0, 20.0], [15, 10], 5.0, 12345),
            ticks: 0, impact: None,
        };
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
        let mut game = Game::new(game.inventory);
        game.tick_projectiles(99);
        assert_eq!(game.projectile_flights.as_ref().unwrap().get(12345).unwrap().ticks, 0);
        game.tick_projectiles(100);
        game.tick_projectiles(100);
        assert_eq!(game.projectile_flights.as_ref().unwrap().get(12345).unwrap().ticks, 1);
        let game = Game::new(game.inventory);
        assert_eq!(game.projectile_flights.as_ref().unwrap().get(12345).unwrap().ticks, 1);
        assert!(!game.shutdown_requested);
    }

    #[test]
    fn ball_flight_keeps_ten_hz_with_irregular_server_updates() {
        let mut game = ball_game(Box::new(nec_persist::MemoryStore::new()));
        let flight = FlightRecord {
            owner: "bob".into(), slot: 0,
            item: game.inventory.build_item(0, 12345).unwrap(),
            projectile: Projectile::ball([10.0, 10.0, 0.0], [14, 10], 7.0, &mut nec_game::loot::Rng::new(1)),
            ticks: 0, impact: None,
        };
        game.inventory.store_mut().commit(&[StoreWrite::put(flight.key(), flight.encode())]).unwrap();
        let mut game = Game::new(game.inventory);
        for now in (0..=2100).step_by(15) {
            game.tick_projectiles(now);
            let saved = game.projectile_flights.as_ref().unwrap().get(12345).unwrap();
            assert_eq!(u64::from(saved.ticks), now / 100, "at {now}ms");
        }
        game.tick_projectiles(2601);
        game.tick_projectiles(2601);
        assert_eq!(game.projectile_flights.as_ref().unwrap().get(12345).unwrap().ticks, 22);
        assert_eq!(game.next_projectile_ms, 2700);
    }

    #[test]
    fn malformed_saved_flight_requests_shutdown_instead_of_discarding_item() {
        let mut game = super::super::tests::game();
        game.inventory.store_mut().commit(&[StoreWrite::put(Key::Meta("throw:flight:1".into()), vec![0])]).unwrap();
        let game = Game::new(game.inventory);
        assert!(game.shutdown_requested);
        assert_eq!(game.inventory.store().get(&Key::Meta("throw:flight:1".into())), Some(vec![0]));
    }
}
