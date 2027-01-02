use super::{Game, Target};
use nec_game::body_damage::{BodyHealth, Outcome, Part};
use nec_game::condition::{
    self, Activity, Exertion, LoadInjury, REFERENCE_BODY_UPDATES_PER_SECOND,
    REFERENCE_UPDATE_MULTIPLIER,
};
use nec_game::inventory::{Inventory, WORLD_AGE_KEY};
use nec_game::scripts::ItemScript;
use nec_persist::StoreWrite;
use nec_proto::health::{injuries, perk_level, Condition, SavedProfile, ENDURANCE, ZOMBIE_INFECTION};
use nec_proto::item::ItemRecord;
use nec_proto::lifecycle::AttackCollisionCheck;
use nec_proto::{PacketType, PlayerCharacter};
mod corpse_sickness;
mod contact;
pub(super) use contact::Contact;
mod panic_sight;
pub(super) use panic_sight::ZombieSight;

pub(super) mod armor;
pub(super) mod fitness;
pub(super) mod thermal;
pub(super) use armor::wear_visual;

/// One in-flight collision cost. Independent packets may change other
/// fields (for example attack heat), so never replace the whole body.
pub(super) struct PendingExertion {
    player: i16,
    melee: Option<i32>,
    endurance: f32,
    effect: ExertionEffect,
    result: nec_persist::ProfileCommit,
    misses: std::collections::VecDeque<AttackCollisionCheck>,
}

enum ExertionEffect {
    Collision {
        stiffness: [f32; nec_proto::player::BODY_PART_COUNT],
        shove: Option<(f32, f32)>,
    },
    Shove { strength: f32, keep_bonus: bool },
}

impl PendingExertion {
    fn can_follow_with_shove(&self) -> bool {
        self.misses.is_empty()
            && matches!(self.effect, ExertionEffect::Collision { shove: None, .. })
    }

    // Bound the deferred work even if storage stops. At capacity, use the
    // ordinary synchronous ordering path rather than dropping a cost.
    fn can_queue(&self, player: i16, attack: &AttackCollisionCheck) -> bool {
        matches!(self.effect, ExertionEffect::Collision { shove: None, .. })
            && self.player == player && self.melee == Some(attack.weapon)
            && attack.hit_count == 0 && self.misses.len() < 8
    }
}

impl Game {
    fn resolve_exertion(&mut self, wait: bool) -> bool {
        use std::sync::mpsc::TryRecvError;
        let Some(cost) = &self.pending_exertion else { return false };
        let result = if wait {
            cost.result.recv().ok()
        } else {
            match cost.result.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => None,
                Err(TryRecvError::Empty) => return true,
            }
        };
        let mut cost = self.pending_exertion.take().unwrap();
        match result {
            Some(Ok(())) => {
                if let Some(body) = self.bodies.get_mut(&cost.player) {
                    body.condition.stats[ENDURANCE] = cost.endurance;
                    match cost.effect {
                        ExertionEffect::Collision { stiffness, .. } => {
                            for (part, value) in body.condition.body.parts.iter_mut().zip(stiffness) {
                                part.stiffness = value;
                            }
                        }
                        ExertionEffect::Shove { strength, keep_bonus } => {
                            body.condition.strength_xp = strength;
                            if !keep_bonus {
                                body.condition.book_bonuses.remove("Strength");
                            }
                        }
                    }
                }
            }
            Some(Err(error)) => eprintln!("saving collision exertion: {error}"),
            None => eprintln!("profile writer stopped during collision"),
        }
        // Compute each cost against the last committed condition. If the
        // previous write failed, the next attempt must not reapply it.
        if let ExertionEffect::Collision { shove: Some((points, contact)), .. } = cost.effect {
            debug_assert!(cost.misses.is_empty());
            self.commit_zombie_shove(cost.player, points, contact);
            return self.pending_exertion.is_some();
        }
        while let Some(attack) = cost.misses.pop_front() {
            self.start_exertion(cost.player, attack);
            if let Some(next) = &mut self.pending_exertion {
                next.misses = cost.misses;
                return true;
            }
        }
        false
    }

    pub(crate) fn exertion_pending(&mut self) -> bool {
        self.resolve_exertion(false)
    }

    pub(crate) fn finish_exertion(&mut self) {
        while self.resolve_exertion(true) {}
    }

    /// Keep processing independent traffic in normal delivery order. A melee
    /// square event has no victim, ammo debit or condition payload. It was
    /// relayed even when saving the swing cost failed. A single zombie
    /// shove can queue its cost. Damaging hits and other dependent actions
    /// must see the resolved body.
    pub(crate) fn before_game_packet(&mut self, player: i16, kind: PacketType, payload: &[u8]) {
        use nec_proto::lifecycle::{HitTarget, PlayerHit};
        use nec_proto::player_state::PlayerLocomotionState;
        use nec_proto::zombie::PlayerPosition;
        // After a kill, both clients can report the death sound while
        // the attacker's skin is saving. A removed zombie has no owner,
        // so sound_source will discard the cue regardless of that save.
        if self.pending_contact.is_some() && kind == PacketType::PlaySound
            && matches!(payload, [3, hi, lo, ..] if !self.zombies.contains(i16::from_be_bytes([*hi, *lo])))
        {
            return;
        }
        if self.pending_contact.is_some() && !self.independent_of_contact(player, kind, payload) {
            self.resolve_world_writes(true);
            self.advance_received_clock();
        }
        // Zombie requests copy the current simulation packets. World noise
        // queues a pulse and radio routing only changes voice channels.
        // None of these handlers depends on a pending inventory or body save.
        if matches!(kind, PacketType::ZombieSimulationUnreliable
            | PacketType::ZombieSimulationReliable | PacketType::ZombieRequest
            | PacketType::WorldSoundPacket
            | PacketType::SyncRadioData)
        {
            return;
        }
        // Stock clients periodically probe vehicle relevance even on
        // foot. Only the exact 0x4000 mask is a read-only range check.
        let range_probe = || nec_proto::vehicle::request(payload)
            .is_ok_and(|requests| requests.iter().all(|&(_, mask)| mask == nec_proto::vehicle::PASSENGERS));
        if self.pending_appliances.is_some() || self.pending_publication.is_some() || self.pending_animal.is_some() {
            let filling_body = self.pending_publication.as_ref().is_some_and(|p| p.corpse_fill);
            // Only handlers independent of the pending world update can run here.
            // A movement that settles fire can kill a player and move items.
            let independent = match kind {
                // A zero-contact swing queues only a profile cost behind
                // the loot write. No loot, item allocation or victim state
                // is used by a matching melee square relay. Let the usual
                // exertion checks below enforce the actor and queue limit.
                PacketType::AttackCollisionCheck if filling_body => {
                    AttackCollisionCheck::decode(payload).is_ok_and(|attack| attack.hit_count == 0)
                }
                PacketType::PlayerHit if filling_body => self.pending_exertion.as_ref().is_some_and(|cost| {
                    cost.player == player && cost.melee.is_some() && PlayerHit::decode(payload)
                        .is_ok_and(|hit| Some(hit.weapon) == cost.melee
                            && matches!(hit.entries.as_slice(), [entry] if matches!(entry.target, HitTarget::Square(_))))
                }),
                PacketType::SyncIsoObject => self.independent_door_report(player, payload),
                PacketType::VehicleRequest => range_probe(),
                // A stock player can leave aim and enter idle in one datagram
                // while opening a body. Neither updates the inventory. Keep
                // falls, climbing, dragging and other state effects ordered.
                PacketType::State if self.pending_publication.is_some() => {
                    PlayerLocomotionState::decode(payload).is_ok_and(|s| {
                        (s.idle && s.entering) || (s.aiming == Some(false) && !s.entering)
                    })
                }
                PacketType::PlayerUpdateReliable | PacketType::PlayerUpdateUnreliable => {
                    PlayerPosition::decode_animation(payload).is_ok_and(|(pos, _, _, _)| {
                        let mover = u8::try_from(pos.player).ok()
                            .and_then(|slot| self.local_player(player, slot)).unwrap_or(player);
                        !self.player_on_fire(mover)
                    })
                }
                _ => false,
            };
            if !independent {
                self.resolve_world_writes(true);
                self.advance_received_clock();
            }
        }
        let Some(cost) = &self.pending_exertion else { return };
        let independent = match kind {
            // Thump only identifies an animation target. Actual damage
            // has a separate packet and its own persistence boundary.
            PacketType::PlaySound | PacketType::ZombieStagger | PacketType::Thump => true,
            // ZombieFallPacket only changes an existing corpse. A live
            // zombie can send this immediately after a harmless shove.
            PacketType::ZombieFall => nec_proto::zombie::decode_fall(payload)
                .is_ok_and(|(id, _)| !self.corpse_expiry.has_zombie_body(id)),
            PacketType::SyncClothing => self.repeats_worn_items(player, payload),
            // Stains only read the inventory. The same ordered writer
            // serializes their publication behind the collision profile.
            PacketType::SyncVisuals => cost.player == player && cost.can_follow_with_shove()
                && cost.melee.is_some() && payload.starts_with(&[0, 0]),
            // A lone zombie can shake a door without damaging it. The
            // topology handler waits before any actual damage instead.
            PacketType::ZombieHitThumpable => true,
            // The object handler can recognize a repeat of a saved door.
            // It waits before processing any other state change.
            PacketType::SyncIsoObject => true,
            PacketType::VehicleRequest => range_probe(),
            // A swipe animation is separate from the collision. Other State
            // variants include landings, which can write a new profile.
            PacketType::State => PlayerLocomotionState::decode(payload).is_ok_and(|s| s.swiping),
            // Only classify here. Admission still precedes queue insertion.
            PacketType::AttackCollisionCheck => AttackCollisionCheck::decode(payload)
                .is_ok_and(|attack| cost.can_queue(player, &attack)),
            PacketType::PlayerUpdateReliable | PacketType::PlayerUpdateUnreliable => {
                self.connection_owner(cost.player) != self.connection_owner(player)
                    || PlayerPosition::decode_animation(payload).is_ok_and(|(pos, flags, _, _)| {
                        let previous = self.latest_player_motion.get(&cost.player)
                            .and_then(|motion| PlayerPosition::movement_flags(motion).ok())
                            .unwrap_or(0);
                        let mover = u8::try_from(pos.player).ok()
                            .and_then(|slot| self.local_player(player, slot)).unwrap_or(player);
                        // Fractional drift while aiming does not enter a new
                        // fire square. Keep floor, running and seat changes
                        // ordered and still validate the full motion normally.
                        mover == cost.player && self.wire_player_is(mover, pos.player)
                            && (previous ^ flags) & PlayerPosition::RUNNING == 0
                            && self.seated_position(mover).is_none()
                            && self.positions.get(&mover).is_some_and(|&(x, y, z)| {
                                z == pos.z && x.floor() == pos.x.floor() && y.floor() == pos.y.floor()
                                    && ((x == pos.x && y == pos.y) || !self.player_on_fire(mover))
                            })
                    })
            }
            PacketType::PlayerHit if player == cost.player && cost.melee.is_some() => {
                PlayerHit::decode(payload).is_ok_and(|swing| {
                    if Some(swing.weapon) != cost.melee {
                        return false;
                    }
                    if matches!(swing.entries.as_slice(), [entry] if matches!(entry.target, HitTarget::Square(_))) {
                        return true;
                    }
                    // A standing bare-hand shove only relays the animation.
                    // Queue its profile cost after the swing, including when
                    // stock appends the ground square to the same packet.
                    cost.can_follow_with_shove() && swing.weapon == 0
                        && swing.entries.iter().all(|e| e.standing_shove && e.weapon == 0)
                        && matches!(swing.entries.as_slice(), [z] | [z, _]
                            if matches!(z.target, HitTarget::Zombie { .. }) && !z.hits.is_empty())
                        && swing.entries.get(1).is_none_or(|e| matches!(e.target, HitTarget::Square(_)))
                })
            }
            _ => false,
        };
        if !independent {
            self.finish_exertion();
            self.advance_received_clock();
        }
    }
}

struct MeleeWeaponStats {
    minimum: f32,
    maximum: f32,
    range: f32,
    critical_multiplier: f32,
}

struct SpikeRetaliation {
    body: BodyHealth,
    armor: armor::Armor,
    penetrations: usize,
    hit_sounds: Vec<String>,
}

fn weapon_damage_bounds(
    script: &ItemScript,
    tail: Option<&nec_proto::tails::WeaponTail>,
    sharpness_multiplier: f32,
) -> (f32, f32) {
    let weapon = &script.weapon;
    let minimum = tail.map_or(weapon.min_damage.unwrap_or(0.4), |tail| tail.min_damage);
    let raw_maximum = tail.map_or(weapon.max_damage.unwrap_or(1.5), |tail| tail.max_damage);
    let maximum = if raw_maximum > minimum {
        minimum + (raw_maximum - minimum) * sharpness_multiplier
    } else {
        raw_maximum
    };
    (minimum, maximum)
}

fn melee_weapon_stats(script: &ItemScript, record: Option<&ItemRecord>) -> MeleeWeaponStats {
    let tail = record.and_then(ItemRecord::weapon);
    let sharpness_multiplier = weapon_sharpness_multiplier(script, record);
    let (minimum, maximum) = weapon_damage_bounds(script, tail.as_ref(), sharpness_multiplier);
    let weapon = &script.weapon;
    MeleeWeaponStats {
        minimum,
        maximum,
        range: tail.as_ref().map_or(weapon.max_range.unwrap_or(1.0), |tail| tail.max_range),
        critical_multiplier: weapon.critical_damage_multiplier.unwrap_or(2.0)
            * sharpness_multiplier,
    }
}

pub(super) fn weapon_sharpness_multiplier(script: &ItemScript, record: Option<&ItemRecord>) -> f32 {
    script.sharpness.map_or(1.0, |authored| {
        let sharpness = record
            .and_then(ItemRecord::weapon_attributes)
            .and_then(|attributes| attributes.into_iter().find(|&(key, _)| key == 0))
            .map_or(authored, |(_, bytes)| f32::from_be_bytes(bytes));
        (sharpness + 1.0) / 2.0
    })
}

pub(super) fn combat_fatigue(condition: &Condition, script: &ItemScript) -> f32 {
    let fitness = usize::from(perk_level(condition.fitness_xp, true));
    let fitness_factor = [
        1.0, 0.95, 0.92, 0.89, 0.87, 0.85, 0.83, 0.81, 0.79, 0.77, 0.75,
    ];
    let skilled = [
        ("base:blunt", "Blunt"),
        ("base:axe", "Axe"),
        ("base:spear", "Spear"),
    ]
    .into_iter()
    .any(|(category, skill)| {
        script
            .weapon_skill_categories
            .iter()
            .any(|tag| tag == category)
            && perk_level(
                condition
                    .other_skill_xp
                    .get(skill)
                    .copied()
                    .unwrap_or_default(),
                false,
            ) >= 8
    });
    fitness_factor[fitness] * if skilled { 0.8 } else { 1.0 }
}

impl Game {
    pub(crate) fn load_experience(&mut self, media: Option<&std::path::Path>, sandbox: Option<&str>) {
        self.experience = nec_game::experience::Rules::load(media, sandbox);
    }

    pub(crate) fn copy_creation_experience(&self, player: i16, character: &mut PlayerCharacter) {
        character.condition = self.bodies[&player].condition.clone();
        character.descriptor = self.descriptors[&player].clone();
        self.restore_craft_knowledge(player, character);
        let profession = nec_proto::survivor_desc_profession(&character.descriptor);
        character.add_recipe_knowledge(
            self.experience
                .granted_recipes(
                    profession.as_deref(),
                    &self.bodies[&player].condition.traits,
                )
                .map(str::to_owned),
            [],
        );
    }

    pub(super) fn award_xp(
        &self,
        player: i16,
        condition: &mut nec_proto::health::Condition,
        skill: &str,
        base: f32,
    ) {
        let descriptor = self.descriptors.get(&player).map_or(&[][..], Vec::as_slice);
        self.experience.award_for_descriptor(condition, descriptor, skill, base);
    }

    pub(super) fn on_climb_state(
        &mut self,
        player: i16,
        edge: nec_proto::player_state::ClimbEdge,
        climb: nec_proto::player_state::Climb,
        entering: bool,
        position: [f32; 3],
        payload: &[u8],
    ) -> bool {
        use nec_proto::player_state::Climb;

        if !self.health_sync.contains_key(&player)
            || self.seated_position(player).is_some()
            || (position[2] - edge.z as f32).abs() > 1.0
        {
            return false;
        }
        let wall = matches!(climb, Climb::Wall { .. });
        let kind = match climb {
            Climb::Fence { sheet_rope: true, .. } => super::ActiveClimbKind::RopeEdge(edge),
            _ => super::ActiveClimbKind::Edge { edge, wall },
        };
        let active = self.active_climbs.get(&player);
        let tile = if entering { edge.start } else { edge.end };
        if (position[0] - tile[0] as f32 - 0.5).abs() > 2.0
            || (position[1] - tile[1] as f32 - 0.5).abs() > 2.0
            || if entering {
                active.is_some()
            } else {
                !wall || !active.is_some_and(|active| active.kind == kind)
            }
        {
            return false;
        }

        let Some(mut body) = self.bodies.get(&player).cloned() else {
            return false;
        };
        if entering {
            let duration = match climb {
                Climb::Wall { struggle: true, .. } => 1700.0,
                Climb::Wall { .. } => 1200.0,
                Climb::Fence { run: true, .. } => 300.0,
                Climb::Fence { sprint: true, .. } => 700.0,
                Climb::Fence { .. } => 0.0,
            };
            let endurance = &mut body.condition.stats[nec_proto::health::ENDURANCE];
            *endurance = (*endurance - self.health_rules.climb_endurance_cost(duration)).max(0.0);
        } else if let Climb::Wall { strain, .. } = climb {
            // IsoGameCharacter scales the float by 2.5 before applying the
            // double-valued sandbox factor. The client already applied game speed.
            let stiffness = (f64::from(strain * 2.5) * self.sandbox.muscle_strain_factor) as f32;
            for part in [
                Part::HandL,
                Part::HandR,
                Part::ForeArmL,
                Part::ForeArmR,
                Part::UpperArmL,
                Part::UpperArmR,
            ] {
                let part = body.part_mut(part);
                part.stiffness = (part.stiffness + stiffness).min(100.0);
            }
        }
        if !self
            .profile_write(player, &body)
            .is_some_and(|write| self.inventory.store_mut().commit(&[write]).is_ok())
        {
            return false;
        }
        self.bodies.insert(player, body);
        if entering {
            self.active_climbs.insert(
                player,
                super::ActiveClimb {
                    kind,
                    enter: payload.to_vec(),
                },
            );
        } else {
            self.active_climbs.remove(&player);
            self.active_window_actions.remove(&player);
        }
        self.send_damage(player);
        true
    }

    pub(crate) fn on_stepped_on_glass(&mut self, owner: i16, payload: &[u8]) {
        let Ok(bytes) = <[u8; 2]>::try_from(payload) else { return };
        let Ok(slot) = u8::try_from(i16::from_be_bytes(bytes)) else { return };
        let Some(player) = self.local_player(owner, slot) else { return };
        self.apply_foot_glass(player, false);
    }

    fn check_glass_underfoot(&mut self, player: i16) {
        let Some(&(x, y, z)) = self.positions.get(&player) else { return };
        let square = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        if self.object_rows(square).iter().any(|o| matches!(o.form,
            super::topology::Form::Fixture { class: nec_proto::map_object::CLASS_BROKEN_GLASS, .. }
        )) {
            self.apply_foot_glass(player, true);
        }
    }

    fn apply_foot_glass(&mut self, player: i16, underfoot: bool) {
        if !self.health_sync.contains_key(&player) || self.dead.contains(&player)
            || self.player_god_mode(player) || self.seated_position(player).is_some()
            || self.has_intact_shoes(player)
        {
            return;
        }
        let Some(body) = self.bodies.get(&player) else { return };
        if body.condition.body.parts.iter().zip(Part::ALL)
            .filter(|(_, location)| matches!(location, Part::FootL | Part::FootR))
            .all(|(p, _)| p.deep_wounded && p.glass)
        {
            return;
        }
        let mut body = body.clone();
        let mut rng = self.bite_rng.clone();
        let foot = if rng.below(2) == 0 { Part::FootL } else { Part::FootR };
        if !foot_glass_wound(&mut body, foot, self.sandbox.injury_severity, &mut rng) {
            // Consume the foot choice even when the selected foot already has glass.
            self.bite_rng = rng;
            return;
        }
        if self.profile_write(player, &body)
            .is_some_and(|write| self.inventory.store_mut().commit(&[write]).is_ok())
        {
            self.bodies.insert(player, body);
            self.bite_rng = rng;
            if underfoot {
                self.emit_character_voice(player, "PainFromGlassCut");
            }
            self.sync_injury(player);
        }
    }

    pub(super) fn apply_window_climb_wound(&mut self, player: i16) -> bool {
        let Some(mut body) = self.bodies.get(&player).cloned() else {
            return false;
        };
        let mut rng = self.bite_rng.clone();
        window_glass_wound(&mut body, self.sandbox.injury_severity, &mut rng);
        if !self.profile_write(player, &body)
            .is_some_and(|write| self.inventory.store_mut().commit(&[write]).is_ok())
        {
            return false;
        }
        let dead = body.overall() <= 0.0;
        self.bodies.insert(player, body);
        self.bite_rng = rng;
        self.sync_injury(player);
        if dead {
            self.kill_player_by(player, (-1, 0), 0.0);
        }
        !dead
    }

    pub(crate) fn on_attack_collision(&mut self, player: i16, payload: &[u8]) {
        let Ok(attack) = AttackCollisionCheck::decode(payload) else {
            return;
        };
        if let Some(cost) = &mut self.pending_exertion {
            if cost.can_queue(player, &attack) {
                if self.slots.get(&player) == Some(&attack.slot) {
                    cost.misses.push_back(attack);
                }
                return;
            }
            self.finish_exertion();
        }
        self.start_exertion(player, attack);
    }

    fn start_exertion(&mut self, player: i16, attack: AttackCollisionCheck) {
        if self.slots.get(&player) != Some(&attack.slot)
            || !self.health_sync.contains_key(&player)
            || self.dead.contains(&player)
        {
            return;
        }
        let Some(mut body) = self.bodies.get(&player).cloned() else {
            return;
        };
        let (primary, secondary) = self.hands.get(&player).copied().unwrap_or((-1, -1));
        let Some((record, registry)) = self.combat_weapon_record(player, attack.weapon) else {
            return;
        };
        let catalog = self.inventory.catalog();
        let info = catalog.info(registry).unwrap();
        let bare_hands = record.is_none();
        let script = &info.script;
        let weapon = &script.weapon;
        let aimed_firearm = weapon.aimed_firearm;
        let skill = |name| {
            perk_level(
                body.condition
                    .other_skill_xp
                    .get(name)
                    .copied()
                    .unwrap_or_default(),
                false,
            )
        };
        let category = |name| {
            script
                .weapon_skill_categories
                .iter()
                .any(|value| value == name)
        };
        let strength = f32::from(perk_level(body.condition.strength_xp, true));
        let strength_mod = (15.0 - strength) / 10.0;
        let weapon_skill = [
            ("base:axe", "Axe"),
            ("base:longblade", "LongBlade"),
            ("base:spear", "Spear"),
            ("base:smallblade", "SmallBlade"),
            ("base:smallblunt", "SmallBlunt"),
        ]
        .into_iter()
        .find_map(|(tag, name)| category(tag).then_some(name))
        .unwrap_or(if weapon.ranged { "Aiming" } else { "Blunt" });
        let strain_mod =
            (1.0 - 0.075 * f32::from(skill(weapon_skill))) * weapon.strain_modifier.unwrap_or(1.0);
        let aiming = f32::from(skill("Aiming"));
        let weight = record.as_ref().map_or(script.weight, |item| {
            catalog.weapon_actual_weight(script, item)
        });
        let two_handed = !bare_hands && primary == attack.weapon && secondary == attack.weapon;
        let one_hand_penalty = |weight| {
            if weapon.two_handed && !two_handed {
                weight / 1.5 / 10.0
            } else {
                0.0
            }
        };
        let use_endurance = weapon.use_endurance.unwrap_or(true);
        let endurance_mod = weapon.endurance_mod.unwrap_or(1.0);
        let stats_before = body.condition.stats[ENDURANCE];
        if use_endurance {
            let asthma = if condition::has_trait(&body.condition, "asthmatic") {
                1.2
            } else {
                1.0
            };
            let effective_weight = weight.max(1.0);
            let cost = (effective_weight
                * 0.18
                * combat_fatigue(&body.condition, script)
                * endurance_mod
                * 0.3
                + one_hand_penalty(effective_weight))
                * 0.04
                * asthma;
            body.condition.stats[ENDURANCE] = (stats_before - cost).clamp(0.0, 1.0);
        }

        const RIGHT_ARM: [Part; 3] = [Part::HandR, Part::ForeArmR, Part::UpperArmR];
        const LEFT_ARM: [Part; 3] = [Part::HandL, Part::ForeArmL, Part::UpperArmL];
        let strain_factor = self.sandbox.muscle_strain_factor as f32;
        let mut stiffness_changed = false;
        let mut add_strain = |parts: &[Part], value: f32| {
            for &part in parts {
                let stiffness = &mut body.part_mut(part).stiffness;
                let updated = (*stiffness + value).clamp(0.0, 100.0);
                stiffness_changed |= updated != *stiffness;
                *stiffness = updated;
            }
        };
        if strain_factor > 0.0 {
            if attack.shove && attack.aim_at_floor {
                add_strain(
                    &[Part::UpperLegR, Part::LowerLegR, Part::FootR],
                    0.3 * strength_mod * 2.5 * strain_factor,
                );
            } else if attack.shove {
                let value = 0.15 * strength_mod * 2.5 * strain_factor;
                add_strain(&RIGHT_ARM, value);
                add_strain(&LEFT_ARM, value);
            } else if aimed_firearm {
                let tail = record.as_ref().and_then(|item| item.weapon());
                let recoil = tail
                    .as_ref()
                    .map_or(weapon.recoil_delay.unwrap_or_default(), |tail| {
                        tail.recoil_delay
                    });
                let occupied_offhand =
                    primary == attack.weapon && secondary >= 0 && secondary != attack.weapon;
                let recoil = (recoil as f32
                    * (1.0 - aiming / 40.0)
                    * (1.0 - (-10.0 + strength * 2.0) / 40.0)
                    * if occupied_offhand { 1.3 } else { 1.0 }) as i32;
                let auto = tail
                    .as_ref()
                    .and_then(|tail| tail.fire_mode.as_deref())
                    .or(weapon.fire_mode.as_deref())
                    .is_some_and(|mode| mode.eq_ignore_ascii_case("Auto"));
                let value = recoil.max(0) as f32
                    * 0.05
                    * strain_mod
                    * strength_mod
                    * strain_factor
                    * if auto { 0.5 } else { 1.0 };
                add_strain(
                    &RIGHT_ARM[..if secondary == attack.weapon { 3 } else { 2 }],
                    value,
                );
                if secondary == attack.weapon {
                    add_strain(&LEFT_ARM[..2], value * 0.1);
                }
            } else if use_endurance && !weapon.ranged && !bare_hands && primary == attack.weapon {
                let both_arms = weapon.two_handed && two_handed;
                let value = (weight * 0.15 * endurance_mod * 0.3 + one_hand_penalty(weight))
                    * 4.0
                    * (attack.hit_count.max(1) as f32 + 1.0)
                    * strength_mod
                    * strain_mod
                    * if both_arms { 0.5 } else { 1.0 };
                let value = value * 0.65 * 2.5 * strain_factor;
                add_strain(&RIGHT_ARM, value);
                if both_arms {
                    add_strain(&LEFT_ARM, value);
                }
            }
        }
        let endurance_changed = body.condition.stats[ENDURANCE] != stats_before;
        if !(endurance_changed || stiffness_changed) {
            return;
        }
        let melee = (!weapon.ranged && !aimed_firearm).then_some(attack.weapon);
        let Some(write) = self.profile_write(player, &body) else { return };
        // Stock applies the cost on collision. Only the normal condition and
        // damage clocks publish these changes, after any intervening recovery.
        match self.inventory.store_mut().commit_profile(write) {
            Ok(None) => { self.bodies.insert(player, body); }
            Ok(Some(result)) => {
                self.pending_exertion = Some(PendingExertion {
                    player,
                    melee,
                    endurance: body.condition.stats[ENDURANCE],
                    effect: ExertionEffect::Collision {
                        stiffness: body.condition.body.parts.each_ref().map(|part| part.stiffness),
                        shove: None,
                    },
                    result,
                    misses: Default::default(),
                });
            }
            Err(error) => eprintln!("saving collision exertion: {error}"),
        }
    }

    pub(crate) fn resume_profile(
        &mut self,
        online_id: i16,
        username: &str,
        slot: u8,
    ) -> Option<PlayerCharacter> {
        // Existing inventory-only worlds keep their original character creation path.
        let record = self
            .inventory
            .store()
            .get(&Inventory::player_profile_key(username, slot))?;
        let saved = SavedProfile::decode(&record)
            .inspect_err(|error| {
                eprintln!("could not read profile {username:?} slot {slot}: {error}");
            })
            .ok()?;
        let inventory = self
            .prepare_character(
                online_id,
                username,
                slot,
                &[],
                &saved.descriptor,
                &saved.condition.traits,
            )
            .inspect_err(|error| eprintln!("could not restore profile inventory: {error:?}"))
            .ok()?;
        // prepare_character initializes creation boosts. A returning player
        // already has the authoritative map, including a valid empty map.
        // The separate legacy construction record predates that information.
        if self.legacy_woodwork(online_id).is_none() {
            self.descriptors.insert(online_id, saved.descriptor.clone());
        }
        let profession = nec_proto::survivor_desc_profession(&saved.descriptor);
        // Old profiles cannot distinguish starting traits from traits gained later.
        match self.profile_craft_knowledge(online_id, profession.as_deref(), &[], &saved.condition, true) {
            Ok(writes) if !writes.is_empty() => {
                if let Err(error) = self.inventory.store_mut().commit(&writes) {
                    eprintln!(
                        "could not initialize recipe grants for profile {username:?}: {error}"
                    );
                }
            }
            Ok(_) => (),
            Err(error) => {
                eprintln!("could not initialize recipe grants for profile {username:?}: {error:?}")
            }
        }
        let owned = |id| {
            if inventory.inventory.items.iter().any(|item| item.id() == id) {
                id
            } else {
                -1
            }
        };
        let hands = (owned(saved.hands.0), owned(saved.hands.1));
        self.hands.insert(online_id, hands);
        self.restore_attachment_links(online_id, &inventory.inventory.items);
        let mut character = PlayerCharacter::new(
            saved.position,
            username,
            self.descriptors[&online_id].clone(),
        )
            .with_inventory(&inventory.inventory)
            .with_hands(&inventory.inventory, hands)
            .with_worn(inventory.worn)
            .with_visual(saved.visual);
        if let Some(manual) = self.read_generator_manual(online_id) {
            character = character.with_recipe_book("Generator", manual);
        }
        self.restore_craft_knowledge(online_id, &mut character);
        character.preferences = self.saved_player_preferences(online_id).unwrap_or_default();
        self.set_visual(online_id, character.visual.clone());
        character.condition = saved.condition;
        nec_game::thermal::initialize(&mut character.condition);
        character.on_fire = saved.on_fire;
        character.extra_info_flags = self.restore_admin_overrides(online_id, saved.admin_overrides);
        character.self_cheats = self.restore_self_cheats(online_id, saved.self_cheats);
        if self.player_unlimited_endurance(online_id) {
            character.condition.stats[ENDURANCE] = 1.0;
        }
        self.bodies.insert(
            online_id,
            BodyHealth {
                condition: character.condition.clone(),
                on_fire: character.on_fire,
            },
        );
        Some(character)
    }

    pub(super) fn profile_write(&self, player: i16, body: &BodyHealth) -> Option<StoreWrite> {
        let hands = self.hands.get(&player).copied().unwrap_or((-1, -1));
        self.profile_write_with_hands(player, body, hands)
    }

    pub(super) fn profile_write_with_hands(
        &self,
        player: i16,
        body: &BodyHealth,
        hands: (i32, i32),
    ) -> Option<StoreWrite> {
        self.profile_write_with_visual(player, body, hands, None)
    }

    pub(super) fn profile_write_with_visual(
        &self,
        player: i16,
        body: &BodyHealth,
        hands: (i32, i32),
        visual: Option<&[u8]>,
    ) -> Option<StoreWrite> {
        let profile = SavedProfile {
            self_cheats: self.saved_self_cheats(player),
            admin_overrides: self.saved_admin_overrides(player),
            position: *self.positions.get(&player)?,
            hands,
            on_fire: body.on_fire,
            descriptor: self.descriptors.get(&player)?.clone(),
            visual: visual
                .or_else(|| self.visuals.get(&player).map(Vec::as_slice))
                .map(<[u8]>::to_vec)
                .unwrap_or_else(nec_proto::player::default_human_visual),
            condition: body.condition.clone(),
        };
        Some(StoreWrite::put(
            self.inventory.loaded_player_profile_key(player)?,
            profile.encode(),
        ))
    }

    pub(super) fn save_profile(&mut self, player: i16) {
        if !self.health_sync.contains_key(&player) || self.dead.contains(&player) {
            return;
        }
        self.settle_load_injuries(player, 0, None);
        self.commit_ready_profile(player, false);
    }

    fn commit_ready_profile(&mut self, player: i16, joining: bool) -> bool {
        let Some(writes) = self.ready_profile_writes(player, joining) else {
            return false;
        };
        if let Err(error) = self.inventory.store_mut().commit(&writes) {
            eprintln!("could not save profile of player {player}: {error}");
            return false;
        }
        true
    }

    fn ready_profile_writes(&self, player: i16, joining: bool) -> Option<Vec<StoreWrite>> {
        self.ready_profile_writes_for(player, joining, self.bodies.get(&player)?)
    }

    fn ready_profile_writes_for(
        &self, player: i16, joining: bool, body: &BodyHealth,
    ) -> Option<Vec<StoreWrite>> {
        let write = self.profile_write(player, body)?;
        let profession = self
            .descriptors
            .get(&player)
            .and_then(|descriptor| nec_proto::survivor_desc_profession(descriptor));
        let existing_profile = self
            .inventory
            .loaded_player_profile_key(player)
            .is_some_and(|key| self.inventory.store().get(&key).is_some());
        let traits = if existing_profile {
            &[][..]
        } else {
            body.condition.traits.as_slice()
        };
        let mut writes = match self.profile_craft_knowledge(
            player, profession.as_deref(), traits, &body.condition, joining,
        ) {
            Ok(writes) => writes,
            Err(error) => {
                eprintln!("could not stage recipe grants for player {player}: {error:?}");
                return None;
            }
        };
        writes.push(write);
        if joining {
            writes.extend(self.local_alias_write(player));
            writes.extend(self.spawn_building_disarm(player));
            self.stage_spawn_building_exploration(player, &mut writes);
        }
        Some(writes)
    }

    pub(crate) fn player_ready(&mut self, player: i16, position: (f32, f32, f32)) -> bool {
        let Some(body) = self.bodies.get(&player) else {
            return false;
        };
        let already_ready = self.health_sync.contains_key(&player);
        self.positions.insert(player, position);
        if body.overall() <= 0.0 {
            self.kill_player_by(player, (-1, 0), 0.0);
            return false;
        }
        if !self.commit_ready_profile(player, !already_ready) {
            if !already_ready {
                self.positions.remove(&player);
            }
            return false;
        }
        if !already_ready {
            self.editor_alarm_consumed((position.0.floor() as i32, position.1.floor() as i32, position.2.floor() as i32));
            self.clear_registered_spawn_building(player, position);
            self.light_updates.insert(player);
        }
        let now = self.now_ms();
        // Keep stock shared clocks at stock capacities. Larger worlds retain
        // the three intervals and message order, but spread periodic work
        // across connection slots. Joining and event-triggered writes stay
        // immediate. Repeating ready must never postpone a pending sample.
        let deadlines = self.health_sync.get(&player).copied().unwrap_or_else(|| {
            if self.max_players() > 254 {
                extended_sync_deadlines(self.connection_owner(player), now)
            } else {
                self.health_sync.values().next().copied().unwrap_or_else(|| {
                    [500, 1_000, 2_000].map(|period| now - now % period + period)
                })
            }
        });
        self.health_sync.insert(player, deadlines);
        self.start_thermal_clock(player, now);
        self.start_player_fire_clock(player);
        self.settle_load_injuries(player, 0, None);
        self.migrate_build_xp(player);
        if !already_ready {
            self.observe_initial_skills(player);
            self.start_validation(player, now);
        }
        self.send_health(player);
        self.send_condition(player);
        self.send_damage(player);
        if self.bodies[&player].condition.fitness != Default::default() {
            self.sync_fitness(player);
        }
        true
    }

    // The caller has staged the new flags in this gameplay turn. Save the
    // body and both sets of flags in the same profile before any relay.
    pub(super) fn commit_power_profile(
        &mut self,
        player: i16,
        heal: bool,
        refill_endurance: bool,
    ) -> bool {
        if self.dead.contains(&player) || !self.health_sync.contains_key(&player) {
            return true;
        }
        let Some(mut next) = self.bodies.get(&player).cloned() else {
            return false;
        };
        // A previously sampled carrying injury precedes this power change.
        // Retry it in the same write so it cannot reappear after healing.
        for injury in self.pending_load_injuries.get(&player).into_iter().flatten() {
            injury.apply(&mut next);
        }
        let stop_fire = heal && next.on_fire;
        if heal {
            next.condition.restore_full_health();
            next.on_fire = false;
        }
        if refill_endurance {
            next.condition.stats[nec_proto::health::ENDURANCE] = 1.0;
        }
        let Some(writes) = self.ready_profile_writes_for(player, false, &next) else {
            return false;
        };
        if let Err(error) = self.inventory.store_mut().commit(&writes) {
            eprintln!("could not save powers for player {player}: {error}");
            return false;
        }
        self.pending_load_injuries.remove(&player);
        self.bodies.insert(player, next);
        if stop_fire {
            self.publish_player_fire(player, true);
        }
        if heal {
            self.corpse_sickness_rates.remove(&player);
            self.send_health(player);
            self.send_damage(player);
        }
        if heal || refill_endurance {
            self.send_condition(player);
        }
        true
    }

    fn send_health(&mut self, player: i16) {
        if let Some(body) = self.bodies.get(&player) {
            self.push(
                Target::Player(player),
                PacketType::PlayerHealth,
                body.condition.body.player_health(player),
            );
        }
    }

    pub(super) fn on_set_weight(&mut self, actor: i16, command: &nec_proto::table::Command) {
        use nec_game::condition::{WeightProgress, REFERENCE_UPDATE_MULTIPLIER};
        use nec_proto::table::Value;
        if !self.has_capability(actor, "CanModifyPlayerStatsInThePlayerStatsUI") {
            return;
        }
        let Some(id) = command.integer("id").and_then(|id| i16::try_from(id).ok()) else {
            return;
        };
        let Some(Value::Number(weight)) = Value::get(&command.args, "weight") else {
            return;
        };
        // ISPlayerStatsUI accepts decimal values from 30 through 130.
        if !(30.0..=130.0).contains(weight) || self.dead.contains(&id) || !self.positions.contains_key(&id) {
            return;
        }
        let Some(body) = self.bodies.get_mut(&id) else { return };
        self.weight_progress.entry(id)
            .or_insert_with(|| WeightProgress::new(body.condition.nutrition[4]))
            .set_weight(body, *weight, REFERENCE_UPDATE_MULTIPLIER);
        let stats = body.condition.player_stats(id);
        self.push(Target::Player(id), PacketType::PlayerStats, stats);
    }

    pub(super) fn send_condition(&mut self, player: i16) {
        if let Some(body) = self.bodies.get(&player) {
            let stats = body.condition.player_stats(player);
            let effects = body.condition.player_effects(player);
            let xp = body.condition.player_xp(player);
            self.push(Target::Player(player), PacketType::PlayerStats, stats);
            self.push(Target::Player(player), PacketType::PlayerEffects, effects);
            self.push(Target::Player(player), PacketType::PlayerXp, xp);
        }
    }

    fn send_damage(&mut self, player: i16) -> bool {
        if let Some((capacity, load)) = self.player_carry(player) {
            let body = &self.bodies[&player];
            let rate = self.corpse_sickness_rates.get(&player).copied().unwrap_or_default();
            let damage = body.condition.body.player_damage(player, capacity, rate);
            let bag_speed = self.bag_speed_modifier(player);
            let speeds = self.movement_speeds_with_bag(player, load, bag_speed);
            let speed_class = thermal_speed_class(body);
            let previous_speed_class = self
                .thermal_players
                .get_mut(&player)
                .and_then(|track| track.reported_speed_class.replace(speed_class));
            self.reported_carry.insert(player, (capacity, load));
            let previous = self.reported_movement.insert(player, (bag_speed, speeds));
            if previous_speed_class.is_some_and(|old| old != speed_class) {
                let stats = body.condition.player_stats(player);
                self.push(Target::Player(player), PacketType::PlayerStats, stats);
            }
            self.push(
                Target::Player(player),
                PacketType::PlayerInjuries,
                injuries(player, speeds),
            );
            self.push(Target::Player(player), PacketType::PlayerDamage, damage);
            let speed_changed = previous.is_none_or(|(_, previous_speeds)| previous_speeds != speeds);
            if speed_changed {
                self.sync_observer_injuries(player);
            }
            speed_changed
        } else {
            false
        }
    }

    /// Stock syncDamage still publishes the final injury when the hit is fatal.
    /// Normal carry sampling excludes zero-health players. Keep the last load
    /// class for this final movement update without re-enabling carry actions.
    pub(super) fn sync_fatal_vehicle_injury(&mut self, player: i16) {
        if !self.health_sync.contains_key(&player) {
            return;
        }
        let body = &self.bodies[&player];
        let rate = self.corpse_sickness_rates.get(&player).copied().unwrap_or_default();
        let damage = body.condition.body.player_damage(player, condition::carry_capacity(body), rate);
        let load = self.reported_carry.get(&player).map_or(0, |&(_, load)| load);
        let speeds = self.movement_speeds_with_bag(player, load, self.bag_speed_modifier(player));
        self.push(Target::Player(player), PacketType::PlayerInjuries, injuries(player, speeds));
        self.push(Target::Player(player), PacketType::PlayerDamage, damage);
    }

    pub(super) fn sync_injury(&mut self, player: i16) {
        if self.health_sync.contains_key(&player) {
            let speed_changed = self.send_damage(player);
            self.send_health(player);
            if !speed_changed {
                self.sync_observer_injuries(player);
            }
        }
    }

    pub(super) fn publish_wash_visuals(&mut self, player: i16) {
        let Some(armor) = armor::Armor::read(self, player) else {
            return;
        };
        armor.publish(self, player);
    }

    /// BodyDamage.Update skips UpdateStrength while God Mode is effective.
    /// IsoGameCharacter starts at 8 on each join, then holds the last capacity
    /// calculated outside God Mode. Unlimited Carry only masks the load.
    pub(super) fn live_carry_capacity(&self, player: i16, body: &BodyHealth) -> i32 {
        if self.player_god_mode(player) {
            self.reported_carry.get(&player).map_or(8, |&(capacity, _)| capacity)
        } else {
            condition::carry_capacity(body)
        }
    }

    fn player_carry(&self, player: i16) -> Option<(i32, u8)> {
        self.player_carry_sample(player)
            .map(|(capacity, load, _)| (capacity, load))
    }

    pub(super) fn player_carry_sample(&self, player: i16) -> Option<(i32, u8, f32)> {
        let body = self.bodies.get(&player)?;
        if self.dead.contains(&player)
            || self.pending_player_deaths.contains_key(&player)
            || body.overall() <= 0.0
        {
            return None;
        }
        let capacity = self.live_carry_capacity(player, body);
        if self.player_unlimited_carry(player) {
            return Some((capacity, 0, 0.0));
        }
        let hands = self.hands.get(&player).copied().unwrap_or((-1, -1));
        let worn = self.worn_garments.get(&player);
        let weight = self.inventory.player_carry_weight(
            player,
            |item| {
                item == hands.0
                    || item == hands.1
                    || worn.is_some_and(|garments| {
                        garments.iter().any(|garment| garment.item_id == item)
                    })
            },
            self.health_rules.equipped_carry_multiplier,
        );
        Some((capacity, condition::load_level(weight, capacity), weight))
    }

    pub(super) fn sync_carry_change(&mut self, player: i16) {
        if self.health_sync.contains_key(&player)
            && self.player_carry(player).is_some_and(|(capacity, load)| {
                self.reported_carry.get(&player) != Some(&(capacity, load))
                    || self.reported_movement.get(&player).map(|state| state.0)
                        != Some(self.bag_speed_modifier(player))
            })
        {
            self.send_damage(player);
        }
    }

    fn sync_observer_injuries(&mut self, player: i16) {
        let observers: Vec<_> = self
            .remote_players
            .iter()
            .filter_map(|&(viewer, subject)| (player == subject).then_some(viewer))
            .collect();
        for viewer in observers {
            self.send_observer_injuries(viewer, player);
        }
    }

    pub(super) fn tick_condition_sync(&mut self, now: u64) {
        // UpdateLimit advances from the scheduled time. Reset only after
        // more than three periods have elapsed since the previous boundary.
        let next = |due: u64, period: u64| {
            if now.saturating_sub(due) > 2 * period {
                now.saturating_add(period)
            } else {
                due.saturating_add(period)
            }
        };
        let mut snapshots = Vec::new();
        let players: Vec<_> = self.health_sync.keys().copied().collect();
        for player in players {
            let Some(&[health, condition, damage]) = self.health_sync.get(&player) else {
                continue;
            };
            // IsoPlayer.updateFootInjuries also runs without an entry packet.
            if now >= condition {
                self.sync_skill_unlocks(player);
            }
            self.check_glass_underfoot(player);
            // NetworkPlayerManager publishes damage, stats/XP, then health
            // when the timers coincide. syncDamage sends movement first.
            if now >= damage {
                self.health_sync.get_mut(&player).unwrap()[2] = next(damage, 2_000);
                if !self.dead.contains(&player) {
                    self.settle_load_injuries(player, 0, None);
                    if let Some(writes) = self.ready_profile_writes(player, false) {
                        snapshots.extend(writes);
                    }
                }
                self.send_damage(player);
            }
            if now >= condition {
                self.health_sync.get_mut(&player).unwrap()[1] = next(condition, 1_000);
                self.send_condition(player);
            }
            if now >= health {
                self.health_sync.get_mut(&player).unwrap()[0] = next(health, 500);
                self.send_health(player);
            }
        }
        if !snapshots.is_empty() {
            if let Err(error) = self.inventory.store_mut().schedule_snapshot(snapshots) {
                eprintln!("could not save periodic player profiles: {error}");
            }
        }
    }
}

// Use a coprime stride across compact primary IDs. Guests keep the
// same phase as the connection even when their IDs are non-adjacent.
fn extended_sync_deadlines(owner: i16, now: u64) -> [u64; 3] {
    let slot = u64::from(owner as u16);
    let offset = (slot * 17 % 40) * 50;
    [500, 1_000, 2_000].map(|period| {
        let until = period - (now % period + period - offset % period) % period;
        now.saturating_add(until)
    })
}

fn apply_generator_exhaust(body: &mut BodyHealth, speed: f32) {
    let mult = nec_game::condition::REFERENCE_UPDATE_MULTIPLIER * speed / 1.6;
    let fatigue = &mut body.condition.stats[nec_proto::health::FATIGUE];
    let exhausted = *fatigue > 0.8;
    *fatigue = (*fatigue + 0.0001 * mult).min(1.0);
    if exhausted {
        body.add_damage(Part::Head, 0.1 * mult);
    }
    body.add_damage(Part::TorsoUpper, 0.1 * mult);
}

fn adrenaline_panic_level(body: &BodyHealth) -> u8 {
    let panic = condition::panic_level(body.condition.stats[nec_proto::health::PANIC]);
    if panic >= 3 && condition::has_trait(&body.condition, "AdrenalineJunkie") {
        panic
    } else {
        0
    }
}

fn tree_movement_factor(size: u8, profession: Option<&str>) -> f32 {
    let occupation_modifier = match profession {
        Some("parkranger") => 1.5,
        Some("lumberjack") => 1.2,
        _ => 1.0,
    };
    let size_modifier = match size {
        1 | 2 => 0.8,
        3 | 4 => 0.5,
        _ => 1.0,
    };
    size_modifier * occupation_modifier
}

fn injury_speeds(body: &BodyHealth, load: u8, footwear: f32, bag_speed: f32, terrain: f32) -> [f32; 5] {
    use nec_proto::health::BodyPart;
    let endurance = f32::from(condition::endurance_level(
        body.condition.stats[nec_proto::health::ENDURANCE],
    ));
    let mut sides = [0.0f32; 2];
    for (index, wound) in body.condition.body.parts[10..].iter().enumerate() {
        if wound.bullet {
            sides[index % 2] += 1.0;
            continue;
        }
        let foot = index >= 5;
        // Stock uses the leg divisors for the groin as well.
        let [scratch, cut, burn, deep] = if foot {
            [35.0, 45.0, 10.0, 15.0]
        } else {
            [45.0, 55.0, 15.0, 20.0]
        };
        let fracture = |wound: &BodyPart| {
            let base: f32 = if wound.fracture_time > 20.0 {
                1.0
            } else if wound.fracture_time > 10.0 {
                0.7
            } else {
                0.4
            };
            if wound.splint_factor > 0.0 {
                (base - 0.2 - wound.splint_factor / 10.0).max(0.0)
            } else {
                base
            }
        };
        let mut injury = 0.0;
        if foot
            && (wound.burn_time > 5.0
                || wound.stitch_time > 0.0
                || wound.bite_time > 0.0
                || wound.deep_wounded
                || wound.splint
                || wound.fracture_time > 0.0
                || wound.glass)
        {
            injury = if wound.stitch_time > 0.0 { 0.7 } else { 1.0 };
            if wound.bandaged {
                injury *= 0.7;
            }
        }
        if wound.scratch_time > 2.0
            || wound.cut_time > 5.0
            || wound.burn_time > 0.0
            || wound.deep_wound_time > 0.0
            || wound.splint
            || wound.fracture_time > 0.0
            || wound.bite_time > 0.0
        {
            injury += wound.scratch_time / scratch
                + wound.cut_time / cut
                + wound.burn_time / burn
                + wound.deep_wound_time / deep
                + wound.bite_time / 20.0;
            if wound.bandaged {
                injury *= 0.5;
            }
        }
        if wound.fracture_time > 0.0 {
            injury = fracture(wound);
        }
        sides[index % 2] += injury;
    }
    let injury = if sides[0] > sides[1] { -1.0 } else { 1.0 } * (sides[0] + sides[1]);
    let mut base: f32 = 0.8 - endurance * 0.15 - f32::from(load) * 0.15;
    let panic = adrenaline_panic_level(body);
    if panic > 0 {
        base += f32::from(panic + 1) / 20.0;
    }
    let parts = &body.condition.body.parts;
    for wound in &parts[Part::TorsoUpper as usize..=Part::Neck as usize] {
        if wound.bitten
            || wound.scratched
            || wound.deep_wounded
            || wound.bleeding
            || wound.bite_time > 0.0
            || wound.scratch_time > 0.0
            || wound.cut_time > 0.0
            || wound.fracture_time > 0.0
            || wound.bullet
            || wound.burn_time > 0.0
        {
            base -= 0.1;
        }
        if wound.bandaged {
            base += 0.05;
        }
    }
    let upper_leg = &parts[Part::UpperLegL as usize];
    let additional_pain = upper_leg.additional_pain + upper_leg.stiffness / 3.5;
    base -= (additional_pain - 20.0).max(0.0) / 100.0;
    base -= terrain;
    let full_speed = footwear + bag_speed;
    base *= 1.0 - (1.0 - full_speed).abs() / 2.0;
    let temperature =
        nec_game::thermal::TemperatureLevels::from_condition(&body.condition).movement();
    let walk = if injury.abs() > 0.1 {
        base
    } else {
        base * footwear
    };
    let walk = walk.min(1.0) * temperature;
    let sprinting = perk_level(
        body.condition
            .other_skill_xp
            .get("Sprinting")
            .copied()
            .unwrap_or_default(),
        false,
    );
    let run = ((base - 0.15) * full_speed + f32::from(sprinting) / 20.0 - (injury / 1.5).abs())
        .min(1.0)
        * temperature;
    let idle = 0.01 + endurance * 0.25;
    [idle, 1.0, injury, walk, run]
}

fn thermal_speed_class(body: &BodyHealth) -> usize {
    let levels = nec_game::thermal::TemperatureLevels::from_condition(&body.condition);
    levels.cold.max(levels.heat).saturating_sub(1)
}

pub(super) fn record_zombie_wound(
    body: &mut BodyHealth,
    part: Part,
    outcome: Outcome,
    transmission: u8,
    mortality: u8,
    severity: u8,
    rng: &mut nec_game::loot::Rng,
) {
    use nec_game::condition::{has_trait, random_unit};
    let fast = has_trait(&body.condition, "fasthealer");
    let slow = has_trait(&body.condition, "slowhealer");
    let severity = match severity {
        1 => 0.5,
        3 => 1.5,
        _ => 1.0,
    };
    let wound = body.part_mut(part);
    wound.bandaged = false;
    wound.stitched = false;
    wound.bandage_life = 0.0;
    wound.alcoholic_bandage = false;
    wound.bandage_type.clear();
    let mut roll = |min: f32, max: f32| min + random_unit(rng) * (max - min);
    let (bleed, chance) = match outcome {
        Outcome::Scratch => {
            wound.scratched = true;
            wound.scratch_time = if fast {
                roll(4.0, 10.0)
            } else if slow {
                roll(15.0, 25.0)
            } else {
                roll(7.0, 15.0)
            } * severity;
            (roll(wound.scratch_time * 0.3, wound.scratch_time * 0.6), 7)
        }
        Outcome::Laceration => {
            wound.cut = true;
            wound.cut_time = if fast {
                roll(5.0, 10.0)
            } else if slow {
                roll(20.0, 30.0)
            } else {
                roll(10.0, 20.0)
            } * severity;
            (roll(wound.cut_time * 0.7, wound.cut_time), 25)
        }
        Outcome::Bite => {
            wound.bitten = true;
            wound.bite_time = roll(50.0, 80.0);
            wound.infected_wound = true;
            (roll(7.5, 15.0), 100)
        }
        _ => return,
    };
    wound.bleeding = true;
    wound.bleeding_stemmed = false;
    wound.cauterized = false;
    wound.bleeding_time += bleed * severity * part.bleeding_modifier();
    if transmission != 4
        && (transmission != 2 || outcome == Outcome::Bite)
        && rng.below(100) < chance
    {
        wound.infected |= mortality != 7;
        wound.fake_infected |= mortality == 7;
        if wound.infected {
            body.condition.stats[ZOMBIE_INFECTION] =
                body.condition.stats[ZOMBIE_INFECTION].max(0.001);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WorldStart {
    year: u8,
    pub(super) month: u8,
    day: u8,
    time: u8,
    legacy_dawn: bool,
}

impl WorldStart {
    pub(super) const DEFAULT: Self = Self { year: 1, month: 7, day: 9, time: 2, legacy_dawn: false };

    fn hour(self) -> u8 {
        [7, 9, 12, 14, 17, 21, 0, 2, 5][usize::from(self.time - 1)]
    }

    fn uses_previous_dawn(self) -> bool {
        self.hour() <= 7 && !self.legacy_dawn
    }

    pub(super) fn initial_age(self) -> f64 {
        // Stock increments nights on the first update from exactly 07:00.
        if self.hour() == 7 && !self.legacy_dawn {
            return 24.0;
        }
        // GameTime.getWorldAgeHours counts from 07:00, even on a
        // new world created before dawn with zero nights survived.
        f64::from((self.hour() + 17) % 24)
    }
}

fn saved_world_age(inventory: &Inventory) -> Option<f64> {
    inventory
        .store()
        .meta(WORLD_AGE_KEY)
        .and_then(|bytes| bytes.try_into().ok().map(f64::from_be_bytes))
        .filter(|value| value.is_finite() && *value >= 0.0)
}

pub(super) fn load_world_age(inventory: &Inventory) -> f64 {
    saved_world_age(inventory).unwrap_or(2.0)
}

impl Game {
    pub(super) fn world_age_write(&self) -> StoreWrite {
        let age = saved_world_age(&self.inventory)
            .map_or(self.world_age, |saved| saved.max(self.world_age));
        StoreWrite::put(
            nec_persist::Key::Meta(WORLD_AGE_KEY.into()),
            age.to_be_bytes().to_vec(),
        )
    }

    pub(super) fn sample_carried_food_clock(&mut self) {
        self.inventory
            .set_food_clock(self.world_age, self.sandbox.food_rot_speed);
    }

    pub(super) fn save_world_age(&mut self) {
        let mut writes = self.checkpoint_brush_fires();
        writes.push(self.world_age_write());
        // Only a standalone clock sample may run on the snapshot writer.
        // Keep fire checkpoints and their clock in one durable transaction.
        let result = if writes.len() == 1 {
            self.inventory.store_mut().schedule_snapshot(writes)
        } else {
            self.inventory.store_mut().commit(&writes)
        };
        if let Err(error) = result {
            eprintln!("could not save world time: {error}");
        }
    }

    pub(crate) fn set_health_rules(&mut self, rules: nec_game::condition::Rules) {
        // GameServer gates fast-forward on SleepAllowed. A reload does not send
        // WakeUpPlayer to an existing sleeper or invalidate their pending wake.
        self.health_rules = rules;
    }

    pub(crate) fn load_world_start(&mut self, configured: &nec_game::population::Sandbox) -> std::io::Result<()> {
        const KEY: &str = "clock:start_v2";
        let saved = self.inventory.store().try_meta(WORLD_AGE_KEY)?.is_some();
        let start = match self.inventory.store().try_meta(KEY)?.as_deref() {
            Some(&[year @ 1..=100, month @ 1..=12, day @ 1..=31, time @ 1..=9]) =>
                WorldStart { year, month, day, time, legacy_dawn: time == 1 },
            Some(&[year @ 1..=100, month @ 1..=12, day @ 1..=31, 1, 1]) =>
                WorldStart { year, month, day, time: 1, legacy_dawn: false },
            Some(_) => return Err(std::io::Error::other("invalid saved calendar start")),
            None => {
                let origin = match self.inventory.store().try_meta("clock:start_month")?.as_deref() {
                    Some(&[month @ 1..=12]) => WorldStart { month, ..WorldStart::DEFAULT },
                    Some(_) => return Err(std::io::Error::other("invalid saved start month")),
                    None if saved => WorldStart::DEFAULT,
                    None => WorldStart {
                        year: configured.start_year.clamp(1, 100),
                        month: configured.start_month.clamp(1, 12),
                        day: configured.start_day.clamp(1, 31),
                        time: configured.start_time.clamp(1, 9),
                        legacy_dawn: false,
                    },
                };
                let mut record = vec![origin.year, origin.month, origin.day, origin.time];
                // Existing four-byte 07:00 saves started at age zero. Preserve
                // their date and every relative timer without shifting age.
                if origin.time == 1 {
                    record.push(1);
                }
                let mut writes = vec![StoreWrite::put(nec_persist::Key::Meta(KEY.into()), record)];
                if origin != WorldStart::DEFAULT {
                    writes.extend(self.rebase_fishing_clock(origin)?);
                }
                self.inventory.store_mut().commit(&writes)?;
                origin
            }
        };
        self.start = start;
        if !saved {
            self.world_age = start.initial_age();
        }
        Ok(())
    }

    pub(crate) fn clock(&self) -> nec_proto::join::GameClock {
        self.clock_at(self.world_age)
    }

    pub(crate) fn network_clock(&self) -> nec_proto::join::GameClock {
        let mut clock = self.clock();
        // GameTime.update also runs on clients. An exact 07:00 snapshot
        // would count the already credited night again on their next tick.
        if clock.time_of_day == 7.0 {
            clock.time_of_day = 7.0_f32.next_up();
            clock.last_time_of_day = clock.time_of_day;
        }
        clock
    }

    pub(crate) fn clock_at(&self, age: f64) -> nec_proto::join::GameClock {
        use nec_proto::join::GameClock;
        let nights = (age / 24.0).floor() as i32;
        let hour = ((age + 7.0) % 24.0) as f32;
        let mut clock = GameClock {
            time_of_day: hour,
            last_time_of_day: hour,
            nights_survived: nights,
            year: 1992 + i32::from(self.start.year),
            month: i32::from(self.start.month) - 1,
            day: i32::from(self.start.day) - 1,
            ..GameClock::START
        };
        let mut days = nights + i32::from(hour < 7.0) - i32::from(self.start.uses_previous_dawn());
        while days > 0 {
            let month_days = match clock.month {
                1 if clock.year % 4 == 0 && (clock.year % 100 != 0 || clock.year % 400 == 0) => 29,
                1 => 28,
                3 | 5 | 8 | 10 => 30,
                _ => 31,
            };
            let remainder = (month_days - clock.day).max(1);
            if days < remainder {
                clock.day += days;
                break;
            }
            days -= remainder;
            clock.day = 0;
            clock.month += 1;
            if clock.month == 12 {
                clock.month = 0;
                clock.year += 1;
            }
        }
        clock
    }

    pub(super) fn calendar_ms(&self, age: f64) -> i64 {
        Self::calendar_ms_from(age, self.start)
    }

    pub(super) fn world_calendar_ms(age: f64) -> i64 {
        Self::calendar_ms_from(age, WorldStart::DEFAULT)
    }

    pub(super) fn calendar_ms_from(age: f64, start: WorldStart) -> i64 {
        use chrono::{Local, NaiveDate, TimeDelta, TimeZone};
        // GameTime passes its zero-based `day` directly into GregorianCalendar's date.
        let initial = NaiveDate::from_ymd_opt(1992 + i32::from(start.year), u32::from(start.month), 1)
            .and_then(|date| date.and_hms_opt(7, 0, 0))
            .expect("valid stock calendar start")
            + TimeDelta::days(i64::from(start.day) - 2 - i64::from(start.uses_previous_dawn()));
        let elapsed = TimeDelta::minutes((age * 60.0).floor() as i64);
        let local = initial.checked_add_signed(elapsed).unwrap_or(initial);
        Local
            .from_local_datetime(&local)
            .latest()
            // Java rolls a clock time in the daylight-saving gap forward.
            .or_else(|| {
                Local
                    .from_local_datetime(&(local + TimeDelta::hours(1)))
                    .latest()
            })
            .map_or_else(
                || local.and_utc().timestamp_millis(),
                |date| date.timestamp_millis(),
            )
    }

    fn all_living_players_asleep(&self) -> bool {
        if !self.health_rules.sleep_allowed {
            return false;
        }
        let mut living = self
            .positions
            .keys()
            .filter(|id| !self.dead.contains(id) && !self.pending_player_deaths.contains_key(id));
        let asleep = |&id| self.bodies.get(&id).is_some_and(|body| body.condition.asleep);
        living.next().is_some_and(asleep) && living.all(asleep)
    }

    pub(super) fn simulation_speed(&self, fast_forward: bool) -> f64 {
        if fast_forward {
            self.time_speed * self.sleep_fast_forward_multiplier() / (30.0 / self.sandbox.minutes_per_day())
        } else {
            self.time_speed
        }
    }

    pub(super) fn advance_condition(&mut self, now: u64) {
        let elapsed = now.saturating_sub(self.last_condition_ms);
        self.last_condition_ms = now;
        if self.health_rules.pause_empty
            && self.positions.is_empty()
            && !self.reanimations.has_dead_players()
        {
            // Stock drops fast-forward when the last living player leaves.
            // The join clock starts at normal speed, so a returning sleeper
            // needs a new transition even before the next periodic sync.
            self.clock_fast_forward = false;
            return;
        }
        if elapsed == 0 {
            return;
        }
        let fast_forward = self.all_living_players_asleep();
        let minutes_per_day = self.sandbox.minutes_per_day();
        let speed = self.simulation_speed(fast_forward);
        // Stock EntitySimulation: one tick per 100 ms of scaled time, 2.4 game seconds per tick,
        // independent of DayLength; `speed` already carries the sleep-only 30/minutesPerDay term.
        self.drying_clock += 24.0 * elapsed as f64 / 1_000.0 * speed;
        let hours = 24.0 * elapsed as f64 * speed / (minutes_per_day * 60_000.0);
        let previous_world_age = self.world_age;
        self.world_age += hours;
        if let Some(map) = &self.map {
            map.set_growth_tick(self.erosion_time()[2]);
        }
        let fitness_clock = ((previous_world_age * 6.0).floor() != (self.world_age * 6.0).floor())
            .then(|| self.calendar_ms(self.world_age));
        self.advance_vehicle_cabins();
        self.sample_carried_food_clock();
        // Stock tests the severe load roll once per body update. Never let packet
        // frequency change the number of roll opportunities within a time interval.
        let body_updates = |ms: u64| ms.saturating_mul(REFERENCE_BODY_UPDATES_PER_SECOND) / 1_000;
        let body_updates = body_updates(now) - body_updates(now - elapsed);
        let owners: Vec<_> = self.health_sync.keys().copied().collect();
        let thermal_weather = (!owners.is_empty()).then(|| self.thermal_weather());
        let sight_distance = (body_updates > 0 && !owners.is_empty() && !self.zombies.is_empty())
            .then(|| self.zombie_sight_distance());
        // Geometry is unchanged during the player loop. Drop it before
        // the next update so door, fire and construction edits take effect.
        let mut vision = super::topology::VisionSquares::default();
        let mut corpse_squares = std::collections::HashMap::new();
        let mut deaths = Vec::new();
        for player in owners {
            if self.dead.contains(&player) || self.pending_player_deaths.contains_key(&player) {
                continue;
            }
            if body_updates > 0 && self.bodies.get(&player).is_some_and(|body| {
                body.condition.stats[nec_proto::health::THIRST] > 0.1
            }) {
                // A failed transaction leaves both the need and the water intact for retry.
                let _ = self.auto_drink(player, self.player_motion_flags(player));
            }
            let Some((capacity, load, weight)) = self.player_carry_sample(player) else {
                if self.bodies.contains_key(&player) {
                    deaths.push(player);
                }
                continue;
            };
            let exertion = self.player_exertion(player, load);
            let moving = matches!(exertion.activity, Activity::Walk | Activity::Run | Activity::Sprint);
            let prior_movement = self.player_aim_movement.get(&player).copied().unwrap_or_default();
            let duration = nec_game::firearm_aim::movement_duration(
                prior_movement, moving, elapsed as f32 * 0.048 * speed as f32,
            );
            if duration > 0.0 {
                self.player_aim_movement.insert(player, duration);
            } else if prior_movement > 0.0 {
                self.player_aim_movement.remove(&player);
            }
            let climbing = match self.active_climbs.get(&player).map(|climb| climb.kind) {
                Some(super::ActiveClimbKind::Vertical(direction)) => Some(direction),
                _ => None,
            };
            if let Some(weather) = thermal_weather {
                self.advance_thermal(
                    player,
                    now,
                    weather,
                    exertion,
                    weight / capacity.max(1) as f32,
                    speed as f32,
                );
            }
            let injury = (load >= 3
                && body_updates > 0
                && !matches!(exertion.activity, Activity::Seated | Activity::Asleep)
                && !exertion.god_mode
                && self.bodies[&player].overall() > 75.0)
                .then(|| {
                    LoadInjury::new(
                        load,
                        REFERENCE_UPDATE_MULTIPLIER * speed as f32,
                        self.sandbox.muscle_strain_factor,
                    )
                });
            let wound_clothing = if body_updates > 0
                && self.bodies[&player]
                    .condition
                    .body
                    .parts
                    .iter()
                    .any(condition::wound_can_infect)
            {
                armor::Armor::read(self, player).map_or_else(Default::default, |armor| {
                    armor.wound_clothing(self.inventory.catalog())
                })
            } else {
                Default::default()
            };
            if body_updates > 0 {
                if !exertion.god_mode && self.exposed_to_generator(player) {
                    for _ in 0..body_updates {
                        self.advance_scba(player, 1, speed as f32);
                        if !self.protected_from_exhaust(player, speed as f32) {
                            apply_generator_exhaust(self.bodies.get_mut(&player).unwrap(), speed as f32);
                        }
                    }
                } else {
                    self.advance_scba(player, body_updates, speed as f32);
                }
            }
            let newly_visible_zombies = if body_updates > 0 {
                self.sample_zombie_sight(player, exertion.activity, sight_distance, &mut vision)
            } else {
                0
            };
            let corpse_sickness_rate = if body_updates > 0 && !exertion.god_mode {
                self.sample_corpse_sickness(player, body_updates, &mut corpse_squares)
            } else {
                if exertion.god_mode {
                    self.corpse_sickness_rates.remove(&player);
                }
                0.0
            };
            let Some(body) = self.bodies.get_mut(&player) else {
                continue;
            };
            let previous_adrenaline = adrenaline_panic_level(body);
            let previous_panic = body.condition.stats[nec_proto::health::PANIC];
            condition::progress(
                body,
                hours,
                elapsed as f32 * 0.024 * speed as f32,
                &self.sandbox,
                &self.health_rules,
                Exertion {
                    body_updates,
                    wound_clothing,
                    corpse_sickness_rate,
                    newly_visible_zombies,
                    ..exertion
                },
                &mut self.bite_rng,
            );
            if let Some(direction) = climbing {
                let strength = nec_proto::health::perk_level(body.condition.strength_xp, true);
                let fitness = nec_proto::health::perk_level(body.condition.fitness_xp, true);
                let nimble = nec_proto::health::perk_level(
                    *body.condition.other_skill_xp.get("Nimble").unwrap_or(&0.0),
                    false,
                );
                let skill = (15.0
                    - (f32::from(nimble) + 2.0 * f32::from(strength.max(fitness))) / 3.0)
                    / 10.0;
                let factor = match direction {
                    nec_proto::player_state::VerticalClimb::Up => 0.02,
                    nec_proto::player_state::VerticalClimb::Down => 0.007,
                };
                let strain = factor
                    * (f32::from(load) + 1.0)
                    * skill
                    * 0.3
                    * 2.5
                    * self.sandbox.muscle_strain_factor as f32
                    * body_updates as f32
                    * REFERENCE_UPDATE_MULTIPLIER
                    * speed as f32;
                for part in [
                    Part::HandL,
                    Part::HandR,
                    Part::ForeArmL,
                    Part::ForeArmR,
                    Part::UpperArmL,
                    Part::UpperArmR,
                ] {
                    let part = body.part_mut(part);
                    part.stiffness = (part.stiffness + strain).min(100.0);
                }
            }
            if let Some(calendar) = fitness_clock {
                nec_game::fitness::advance(body, previous_world_age, self.world_age, calendar);
            }
            if self.sandbox.nutrition && !exertion.god_mode {
                let world_seconds = (hours * 3600.0) as f32;
                // A successful corpse grapple carries the stationary swipe
                // cost. Ordinary relayed swipes and walking use their own rates.
                let modifier = if exertion.dragging_corpse && matches!(exertion.activity, Activity::Rest) {
                    8.0
                } else {
                    1.0
                };
                condition::spend_nutrition(
                    &mut body.condition,
                    world_seconds,
                    exertion.activity,
                    modifier,
                );
                self.weight_progress
                    .entry(player)
                    .or_insert_with(|| condition::WeightProgress::new(body.condition.nutrition[4]))
                    .advance(
                        body,
                        world_seconds,
                        elapsed as f32 * 0.024 * speed as f32,
                        body_updates,
                    );
            }
            self.settle_load_injuries(player, body_updates, injury);
            let body = &self.bodies[&player];
            if body.overall() <= 0.0 {
                deaths.push(player);
            } else {
                let updated = if self.live_carry_capacity(player, body) != capacity {
                    self.player_carry(player).unwrap_or((capacity, load))
                } else {
                    (capacity, load)
                };
                let temperature_changed = self.thermal_players.get(&player).is_some_and(|track| {
                    track.reported_speed_class != Some(thermal_speed_class(body))
                });
                let adrenaline_changed = adrenaline_panic_level(body) != previous_adrenaline;
                let sighting_raised_panic = newly_visible_zombies > 0
                    && body.condition.stats[nec_proto::health::PANIC] > previous_panic;
                if self.reported_carry.get(&player) != Some(&updated)
                    || self.reported_movement.get(&player).map(|state| state.0)
                        != Some(self.bag_speed_modifier(player))
                    || temperature_changed
                    || adrenaline_changed
                {
                    self.send_damage(player);
                }
                if adrenaline_changed || sighting_raised_panic {
                    self.send_condition(player);
                }
            }
        }
        for player in deaths {
            self.kill_player_by(player, (-1, 0), 0.0);
        }
        if now >= self.next_world_save_ms {
            self.next_world_save_ms = now + 2_000;
            self.save_world_age();
            self.checkpoint_reanimated();
        }
        let fast_forward = fast_forward && self.all_living_players_asleep();
        // Keep clients' fast-forward clocks in sync without sending on every datagram.
        let sync_interval = if fast_forward { 100 } else { 10_000 };
        if fast_forward != self.clock_fast_forward
            || now / sync_interval != (now - elapsed) / sync_interval
        {
            self.clock_fast_forward = fast_forward;
            let clock = self.network_clock();
            let payload = nec_proto::join::encode_sync_clock(
                fast_forward,
                clock.time_of_day,
                clock.nights_survived,
            );
            for player in self.health_sync.keys().copied().collect::<Vec<_>>() {
                self.push(
                    Target::Player(player),
                    PacketType::SyncClock,
                    payload.clone(),
                );
            }
        }
    }

    fn settle_load_injuries(&mut self, player: i16, updates: u64, injury: Option<LoadInjury>) {
        let mut queued = self
            .pending_load_injuries
            .remove(&player)
            .unwrap_or_default();
        if queued.is_empty() && injury.is_none() {
            return;
        }
        let Some(mut body) = self.bodies.get(&player).cloned() else {
            return;
        };
        // Retry previously sampled events without rerolling or restoring over unrelated health changes.
        for event in &queued {
            event.apply(&mut body);
        }
        if let Some(event) = injury {
            for _ in 0..updates {
                if body.overall() <= 75.0 {
                    break;
                }
                if self.load_rng.below(10) == 0 {
                    event.apply(&mut body);
                    queued.push(event);
                }
            }
        }
        if queued.is_empty() {
            return;
        }
        if self
            .profile_write(player, &body)
            .is_some_and(|write| self.inventory.store_mut().commit(&[write]).is_ok())
        {
            self.bodies.insert(player, body);
        } else {
            self.pending_load_injuries.insert(player, queued);
        }
    }

    fn player_motion_flags(&self, player: i16) -> i16 {
        self.latest_player_motion
            .get(&player)
            .and_then(|payload| nec_proto::zombie::PlayerPosition::movement_flags(payload).ok())
            .unwrap_or(0)
    }

    fn player_exertion(&self, player: i16, load: u8) -> Exertion {
        use nec_proto::zombie::PlayerPosition;
        let flags = self.player_motion_flags(player);
        let in_vehicle = self.seated_position(player).is_some();
        let activity = if self.bodies.get(&player).is_some_and(|body| body.condition.asleep) {
            Activity::Asleep
        } else if self.player_seating.contains_key(&player) || in_vehicle {
            Activity::Seated
        } else if flags & PlayerPosition::DEFERRED_MOVEMENT == 0 {
            Activity::Rest
        } else if flags & PlayerPosition::SPRINTING != 0 {
            Activity::Sprint
        } else if flags & PlayerPosition::RUNNING != 0 {
            Activity::Run
        } else {
            Activity::Walk
        };
        let clothing_discomfort = self
            .worn_garments
            .get(&player)
            .filter(|_| {
                self.bodies
                    .get(&player)
                    .is_some_and(|body| !condition::has_trait(&body.condition, "Desensitized"))
            })
            .map_or(0.0, |worn| {
                self.inventory.worn_discomfort(player, self.sandbox.discomfort_factor, |id| {
                    worn.iter().any(|item| item.item_id == id)
                })
            });
        Exertion {
            activity,
            load,
            sneaking: flags & PlayerPosition::SNEAKING != 0,
            god_mode: self.player_god_mode(player),
            unlimited_endurance: self.player_unlimited_endurance(player),
            body_updates: 0,
            single_update_multiplier: REFERENCE_UPDATE_MULTIPLIER * self.time_speed as f32,
            in_vehicle,
            clothing_discomfort,
            dragging_corpse: self.corpse_drags.contains_key(&player),
            corpse_sickness_rate: 0.0,
            newly_visible_zombies: 0,
            wound_clothing: Default::default(),
        }
    }

    pub(super) fn footwear_speed_modifier(&self, player: i16) -> f32 {
        if self.has_intact_shoes(player) { 1.0 } else { 0.85 }
    }

    fn has_intact_shoes(&self, player: i16) -> bool {
        let shoes = self.worn_garments.get(&player).and_then(|worn| {
            worn.iter().find(|item| {
                item.location
                    .rsplit(':')
                    .next()
                    .is_some_and(|location| location.eq_ignore_ascii_case("Shoes"))
            })
        });
        shoes.and_then(|item| self.inventory.worn_item_condition(player, item.item_id))
            .is_some_and(|condition| condition > 0)
    }

    fn bag_speed_modifier(&self, player: i16) -> f32 {
        let hands = self.hands.get(&player).copied().unwrap_or((-1, -1));
        let worn = self.worn_garments.get(&player);
        let condition = &self.bodies[&player].condition;
        let organized = if condition::has_trait(condition, "organized") {
            Some(true)
        } else if condition::has_trait(condition, "disorganized") {
            Some(false)
        } else {
            None
        };
        self.inventory.bag_speed_modifier(
            player,
            |id| {
                u8::from(hands.0 == id)
                    + u8::from(hands.1 == id)
                    + u8::from(worn.is_some_and(|items| items.iter().any(|item| item.item_id == id)))
            },
            organized,
        )
    }

    fn movement_speeds(&self, player: i16, load: u8) -> [f32; 5] {
        self.movement_speeds_with_bag(player, load, self.bag_speed_modifier(player))
    }

    fn movement_speeds_with_bag(&self, player: i16, load: u8, bag_speed: f32) -> [f32; 5] {
        let (ground_penalty, tree_factor) = self.terrain_movement(player);
        let mut speeds = injury_speeds(
            &self.bodies[&player],
            load,
            self.footwear_speed_modifier(player),
            bag_speed,
            ground_penalty,
        );
        speeds[3] *= tree_factor;
        speeds[4] *= tree_factor;
        speeds
    }

    fn terrain_movement(&self, player: i16) -> (f32, f32) {
        let Some(at @ (x, y, z)) = self.positions.get(&player).and_then(|&(x, y, z)| {
            super::topology::position_square([x, y, z])
        }) else {
            return (0.0, 1.0);
        };
        let Some(map) = &self.map else { return (0.0, 1.0) };
        let Some(square) = self.site(at) else { return (0.0, 1.0) };
        let tiles = map.tiles();
        let ground_penalty = tiles.natural_floor_sand(&square.sprites)
            .filter(|_| square.room.is_none() && !self.thermal_enclosure([x, y, z]).roof
                && !self.built_roof_above(at))
            .map_or(0.0, |sand| self.wet_ground() * 0.25 + if sand { 0.05 } else { 0.0 });
        let tree_factor = tiles.movement_tree(&square.sprites).map_or(1.0, |tree| {
            let profession = self.descriptors.get(&player)
                .and_then(|desc| nec_proto::survivor_desc_profession(desc));
            tree_movement_factor(tree.size, profession.as_deref())
        });
        (ground_penalty, tree_factor)
    }

    pub(super) fn send_observer_injuries(&mut self, observer: i16, subject: i16) {
        if self.health_sync.contains_key(&subject) {
            let Some((_, load)) = self.player_carry(subject) else {
                return;
            };
            self.outbox.push(super::Outgoing {
                target: Target::Player(observer),
                kind: PacketType::PlayerInjuries,
                payload: injuries(subject, self.movement_speeds(subject, load)),
                ordered_with_profile: true,
            });
        }
    }

    pub(super) fn combat_weapon_record(&mut self, actor: i16, id: i32) -> Option<(Option<ItemRecord>, i16)> {
        let (record, registry) = if id == 0 || id == -1 {
            (None, self.inventory.catalog().lookup("Base.BareHands")?)
        } else {
            let record = self
                .inventory
                .player_inventory(actor)?
                .items
                .into_iter()
                .find(|item| item.id() == id)?;
            let registry = record.registry_id();
            (Some(record), registry)
        };
        let item = self.inventory.catalog().info(registry)?;
        (item.script.kind == "weapon" || item.full_type == "Base.BareHands")
            .then_some((record, registry))
    }

    fn player_weapon_info(
        &mut self,
        actor: i16,
        id: i32,
    ) -> Option<&nec_game::inventory::ItemInfo> {
        let (_, registry) = self.combat_weapon_record(actor, id)?;
        self.inventory.catalog().info(registry)
    }

    pub(super) fn player_weapon(
        &mut self,
        actor: i16,
        id: i32,
    ) -> Option<nec_game::scripts::WeaponScript> {
        Some(self.player_weapon_info(actor, id)?.script.weapon.clone())
    }

    fn firearm_aim_delay(&self, actor: i16, id: i32, aiming_time: f32, body: &Condition, level: u8) -> f32 {
        let rack_start = self.timed.iter().find_map(|action| {
            if action.online_id == actor {
                if let super::Effect::Firearm(job) = &action.effect {
                    return job.rack_start(id);
                }
            }
            None
        });
        self.firearm_aim_state(actor, id, aiming_time, body, level, rack_start, self.now_ms()).delay
    }

    fn firearm_aim_state(
        &self, actor: i16, id: i32, aiming_time: f32, body: &Condition, level: u8,
        rack_start: Option<u64>, now: u64,
    ) -> nec_game::firearm_aim::AimRecovery {
        use nec_game::firearm_aim::AimRecovery;
        let dexterity = if condition::has_trait(body, "dextrous") {
            0.8
        } else if condition::has_trait(body, "allthumbs") {
            1.2
        } else {
            1.0
        };
        let vehicle = if self.seated_position(actor).is_some() { 1.5 } else { 1.0 };
        let initial_delay = aiming_time * dexterity * vehicle;
        let Some((_, start, recovery)) = self.player_aiming_since.get(&actor)
            .filter(|(weapon, _, _)| *weapon == id)
        else {
            return AimRecovery { delay: initial_delay, recoil: 0.0 };
        };
        let rack_start = rack_start.unwrap_or(now).clamp((*start).min(now), now);
        let marksman = condition::has_trait(body, "marksman");
        recovery.unwrap_or(AimRecovery { delay: initial_delay, recoil: 0.0 })
            .advance(rack_start.saturating_sub(*start), level, marksman, false)
            .advance(now - rack_start, level, marksman, true)
    }

    pub(super) fn settle_firearm_rack(&mut self, actor: i16, rack_start: u64, now: u64) {
        let Some(&(id, _, _)) = self.player_aiming_since.get(&actor) else { return };
        let Some((Some(record), _)) = self.combat_weapon_record(actor, id) else { return };
        let (Some(tail), Some(body)) = (record.weapon(), self.bodies.get(&actor)) else { return };
        let body = &body.condition;
        let level = perk_level(body.other_skill_xp.get("Aiming").copied().unwrap_or_default(), false);
        let recovery = self.firearm_aim_state(actor, id, tail.aiming_time as f32, body, level, Some(rack_start), now);
        self.player_aiming_since.insert(actor, (id, now, Some(recovery)));
    }

    pub(super) fn record_firearm_recoil(&mut self, actor: i16, id: i32) {
        use nec_game::firearm_aim::AimRecovery;
        if !self.player_aiming_since.get(&actor).is_some_and(|(weapon, _, _)| *weapon == id) {
            return;
        }
        let Some((Some(record), registry)) = self.combat_weapon_record(actor, id) else { return };
        let Some(info) = self.inventory.catalog().info(registry) else { return };
        if !info.script.weapon.aimed_firearm || !info.script.weapon.ranged {
            return;
        }
        let (Some(tail), Some(body)) = (record.weapon(), self.bodies.get(&actor)) else { return };
        let body = &body.condition;
        let level = perk_level(body.other_skill_xp.get("Aiming").copied().unwrap_or_default(), false);
        let strength = f32::from(perk_level(body.strength_xp, true));
        let offhand = self.hands.get(&actor)
            .is_some_and(|&(primary, secondary)| primary == id && secondary >= 0 && secondary != id);
        let recoil = tail.recoil_delay as f32 * (1.0 - f32::from(level) / 40.0)
            * (1.0 - (strength * 2.0 - 10.0) / 40.0)
            * if offhand { 1.3 } else { 1.0 };
        let aiming_time = tail.aiming_time as f32;
        let delay = self.firearm_aim_delay(actor, id, aiming_time, body, level);
        let recovery = AimRecovery::after_shot(delay, aiming_time, recoil.trunc().max(0.0));
        self.player_aiming_since.insert(actor, (id, self.now_ms(), Some(recovery)));
    }

    pub(super) fn firearm_pvp_hit_chance(&mut self, actor: i16, target: i16, id: i32) -> Option<u8> {
        let position = self.positions.get(&target).copied()?;
        self.firearm_target_chance(actor, Some(target), position, id)
    }

    pub(super) fn firearm_target_chance(
        &mut self, actor: i16, player: Option<i16>, position: (f32, f32, f32), id: i32,
    ) -> Option<u8> {
        use nec_game::firearm_aim::HitChance;
        use nec_proto::health::{FATIGUE, INTOXICATION, PANIC};
        use nec_proto::zombie::PlayerPosition;

        let (record, registry) = self.combat_weapon_record(actor, id)?;
        let (tx, ty, tz) = position;
        let window_angle = self.firearm_window_angle(actor, [tx, ty]);
        let seat_weight = if window_angle.is_some_and(|(angle, _)| (-0.7..=-0.1).contains(&angle)) {
            self.firearm_seat_weight(actor)
        } else {
            0.0
        };
        let catalog = self.inventory.catalog();
        let script = &catalog.info(registry)?.script.weapon;
        if !script.aimed_firearm || !script.ranged {
            return None;
        }
        let tail = record?.weapon()?;
        let body = &self.bodies.get(&actor)?.condition;
        let (ax, ay, az) = self.positions.get(&actor).copied()?;
        let distance = (tx - ax).hypot(ty - ay).hypot(3.0 * (tz.floor() - az.floor()));
        let level = perk_level(body.other_skill_xp.get("Aiming").copied().unwrap_or_default(), false);
        let aiming = f32::from(level);
        let trait_active = |name| condition::has_trait(body, name);
        let marksman = trait_active("marksman");
        let aiming_delay = self.firearm_aim_delay(actor, id, tail.aiming_time as f32, body, level);
        let sight = tail.attachments.iter()
            .filter_map(|part| catalog.info(part.registry_id()))
            .find(|part| part.script.tags.iter().any(|tag| tag == "base:optics"));
        let (min, max) = sight.map_or((tail.min_sight_range, tail.max_sight_range), |part| {
                (part.script.weapon.min_sight_range.unwrap_or(2.0),
                    part.script.weapon.max_sight_range.unwrap_or(6.0))
            });
        let min = min * (1.0 - aiming / 30.0);
        let worn = self.worn_garments.get(&actor);
        let (vision, visual_aid) = self.inventory.worn_vision(actor, |id| {
            worn.is_some_and(|garments| garments.iter().any(|garment| garment.item_id == id))
        });
        let max = if trait_active("shortsighted") && !visual_aid {
            min
        } else {
            max * (1.0 + aiming / 30.0) * if trait_active("eagleeyed") { 1.2 } else { 1.0 }
        };
        let headgear_penalty = if self.sandbox.firearm_headgear_effect {
            100.0 - 100.0 * vision
        } else {
            0.0
        };
        let flags = player.map_or(0, |id| self.player_motion_flags(id));
        let target_penalty = if let Some((speed, ..)) = player.and_then(|id| self.firearm_seat_motion(id)) {
            speed * 2.0
        } else {
            nec_game::firearm_aim::target_movement_penalty(flags)
        };
        let mut shooter_penalty = 0.0;
        if let Some((speed, driver, driving)) = self.firearm_seat_motion(actor) {
            if driving && script.two_handed {
                return Some(0);
            }
            shooter_penalty = speed * if driver { 3.0 } else { 2.0 };
            if let Some((facing, backwards)) = window_angle {
                if facing > -0.1 {
                    return Some(0);
                }
                if facing > -0.7 {
                    let weight = self.player_carry_sample(actor).map_or(0.0, |(_, _, weight)| weight);
                    let mut maximum = -0.1 - weight * 0.01
                        - seat_weight * if script.two_handed { 0.05 } else { 0.025 };
                    if driver {
                        maximum -= 0.15;
                    }
                    if backwards {
                        maximum -= if script.two_handed { 0.15 } else { 0.1 };
                    }
                    let aim_penalty = (40.0 * (1.0 - (facing - 0.1) / -0.8)).clamp(0.0, 40.0);
                    shooter_penalty += aim_penalty
                        * if script.two_handed { 1.5 } else { 1.0 }
                        * if backwards { 1.5 } else { 1.0 }
                        * if facing <= maximum { 1.0 } else { 3.0 };
                }
            }
        }
        let levels = |value, thresholds: [f32; 4]| {
            thresholds.into_iter().filter(|&threshold| value > threshold).count() as f32
        };
        let stats = &body.stats;
        let moodle_penalty = (levels(stats[PANIC], [6.0, 30.0, 65.0, 80.0])
            + f32::from(condition::stress_level(body))
            + levels(stats[INTOXICATION], [10.0, 30.0, 50.0, 70.0]))
            * (4.0 + distance * 0.5)
            + (levels(stats[FATIGUE], [0.6, 0.7, 0.8, 0.9])
                + f32::from(condition::endurance_level(stats[ENDURANCE]))) * 2.5;
        let arm_pain: f32 = body.body.parts[..6].iter()
            .map(|wound| condition::wound_pain(wound, self.sandbox.injury_severity)).sum();
        let nimble = perk_level(body.other_skill_xp.get("Nimble").copied().unwrap_or_default(), false);
        let movement_penalty = nec_game::firearm_aim::shooter_movement_penalty(
            self.player_aim_movement.get(&actor).copied().unwrap_or_default(),
            level, nimble, distance,
        );
        let at = (tx.floor() as i32, ty.floor() as i32, tz.floor() as i32);
        let enclosure = self.thermal_enclosure([at.0, at.1, at.2]);
        let outdoors = enclosure.known_square && !enclosure.room && !enclosure.roof
            && !self.built_roof_above(at);
        let weather_penalty = if outdoors {
            let thermal_sight = sight.is_some_and(|part| {
                part.script.tags.iter().any(|tag| tag == "base:thermal")
            });
            nec_game::firearm_aim::outdoor_weather_penalty(
                self.firearm_weather(), distance, aiming, marksman,
                trait_active("outdoorsman"), thermal_sight,
            ) * self.sandbox.firearm_weather_multiplier
        } else {
            0.0
        };
        Some(HitChance {
            weapon_chance: tail.hit_chance,
            aiming_level: level,
            aiming_perk_bonus: script.aiming_perk_hit_chance_modifier,
            marksman,
            distance,
            target_prone: flags & PlayerPosition::ON_FLOOR != 0,
            aiming_delay,
            sight_range: [min, max],
            direct_penalty: target_penalty + shooter_penalty,
            combined_penalty: moodle_penalty * self.sandbox.firearm_moodle_multiplier
                + weather_penalty + arm_pain * 0.1 + headgear_penalty + movement_penalty,
        }.percent())
    }

    pub(super) fn player_weapon_door_damage(&mut self, actor: i16, id: i32) -> Option<i32> {
        let (record, registry) = self.combat_weapon_record(actor, id)?;
        let script = &self.inventory.catalog().info(registry)?.script;
        let damage = script.weapon.door_damage.unwrap_or(1);
        Some(if damage < 1 {
            0
        } else {
            (damage as f32 * weapon_sharpness_multiplier(script, record.as_ref())).max(1.0) as i32
        })
    }

    pub(super) fn player_weapon_pierces_transparent_wall(&mut self, actor: i16, id: i32) -> bool {
        self.player_weapon_info(actor, id).is_some_and(|item| {
            let weapon = &item.script.weapon;
            let swing = weapon.swing_animation.as_deref().unwrap_or_default();
            weapon.aimed_firearm
                || swing.eq_ignore_ascii_case("Stab")
                || (weapon.two_handed
                    && !weapon.ranged
                    && swing.eq_ignore_ascii_case("Spear")
                    && !item.script.tags.iter().any(|tag| tag == "base:nofencestab"))
        })
    }

    pub(super) fn player_weapon_door_hit_sound(&mut self, actor: i16, id: i32) -> Option<String> {
        let weapon = &self.player_weapon_info(actor, id)?.script.weapon;
        Some(weapon.door_hit_sound.as_deref().unwrap_or("BaseballBatHit").to_owned())
    }

    pub(super) fn player_melee_contact(
        &mut self,
        actor: i16,
        target: i16,
        entry: &nec_proto::lifecycle::PlayerHitEntry,
        first_hit: usize,
    ) -> (f32, Vec<Part>) {
        let Some((impact, locations)) = self.roll_character_contact(actor, target, entry, first_hit) else {
            return (0.0, Vec::new());
        };
        // A living IsoPlayer's character health is distinct from its BodyDamage health.
        (self.melee_contact_endurance(actor, &impact, 1.0, 0), locations)
    }

    // IsoAnimal extends IsoPlayer. Use the same weapon and condition calculations
    // without borrowing a human character's armor or motion by numeric animal id.
    pub(super) fn roll_character_contact(
        &mut self,
        actor: i16,
        target: i16,
        entry: &nec_proto::lifecycle::PlayerHitEntry,
        first_hit: usize,
    ) -> Option<(nec_proto::lifecycle::PlayerHitEntry, Vec<Part>)> {
        let animal = matches!(entry.target, nec_proto::lifecycle::HitTarget::Animal(_));
        use nec_proto::health::{FATIGUE, PANIC};

        let Some((record, registry)) = self.combat_weapon_record(actor, entry.weapon) else {
            return None;
        };
        let weapon = &self
            .inventory
            .catalog()
            .info(registry)
            .unwrap()
            .script
            .weapon;
        if !weapon.melee && !(animal && weapon.ranged) {
            return None;
        }
        let armor = if animal { None } else { armor::Armor::read(self, target) };
        let shoes = entry
            .stomp
            .then(|| {
                let id = self
                    .worn_garments
                    .get(&actor)?
                    .iter()
                    .find(|item| {
                        item.location
                            .rsplit(':')
                            .next()
                            .is_some_and(|location| location.eq_ignore_ascii_case("shoes"))
                    })?
                    .item_id;
                let inventory = self.inventory.player_inventory(actor)?;
                let item = inventory.items.iter().find(|item| item.id() == id)?;
                self.inventory
                    .catalog()
                    .info(item.registry_id())
                    .map(|info| info.script.stomp_power.unwrap_or(1.0))
            })
            .flatten();
        let catalog = self.inventory.catalog();
        let script = &catalog.info(registry).unwrap().script;
        let weapon = &script.weapon;
        let Some(body) = self.bodies.get(&actor) else {
            return None;
        };
        let (ax, ay, _) = self.positions.get(&actor).copied()?;
        let (tx, ty, facing_angle) = if animal {
            let ([x, y, _], angle) = self.animal_combat_pose(target)?;
            (x, y, Some(angle))
        } else {
            let &(x, y, _) = self.positions.get(&target)?;
            let angle = self.latest_player_motion.get(&target)
                .and_then(|motion| nec_proto::zombie::PlayerPosition::facing_angle(motion).ok());
            (x, y, angle)
        };
        let stats = &body.condition;
        let skill = |name| {
            perk_level(
                stats.other_skill_xp.get(name).copied().unwrap_or_default(),
                false,
            )
        };
        let has_category = |tag| {
            script
                .weapon_skill_categories
                .iter()
                .any(|category| category == tag)
        };
        let damage_rank = [
            ("base:blunt", "Blunt"),
            ("base:axe", "Axe"),
            ("base:spear", "Spear"),
        ]
        .into_iter()
        .filter(|&(tag, _)| has_category(tag))
        .find_map(|(_, name)| (skill(name) >= 3).then(|| skill(name)))
        .unwrap_or_default();
        let damage_mod = if damage_rank >= 7 {
            1.2
        } else if damage_rank >= 3 {
            1.1
        } else {
            1.0
        };
        let mut weapon_level = if has_category("base:axe") {
            i32::from(skill("Axe"))
        } else {
            -1
        };
        for (tag, name) in [
            ("base:spear", "Spear"),
            ("base:smallblade", "SmallBlade"),
            ("base:longblade", "LongBlade"),
            ("base:blunt", "Blunt"),
            ("base:smallblunt", "SmallBlunt"),
        ] {
            if has_category(tag) {
                weapon_level += i32::from(skill(name));
            }
        }
        let effective = melee_weapon_stats(script, record.as_ref());
        let minimum = effective.minimum;
        let maximum = effective.maximum.max(minimum);
        let strength = f32::from(perk_level(stats.strength_xp, true));
        let one_handed =
            weapon.two_handed && self.hands.get(&actor) != Some(&(entry.weapon, entry.weapon));
        let pain_parts = if entry.stomp {
            &stats.body.parts[11..]
        } else {
            &stats.body.parts[..6]
        };
        let pain: f32 = pain_parts
            .iter()
            .map(|part| condition::wound_pain(part, self.sandbox.injury_severity))
            .sum();
        let moodle_scale = [1.0, 0.5, 0.2, 0.1, 0.05];
        let levels =
            |value, thresholds: [f32; 4]| thresholds.into_iter().filter(|&t| value > t).count();
        let panic = levels(stats.stats[PANIC], [6.0, 30.0, 65.0, 80.0]);
        let stress = usize::from(condition::stress_level(stats));
        let tired = levels(stats.stats[FATIGUE], [0.6, 0.7, 0.8, 0.9]);
        let mut range = 2.0 * (tx - ax).hypot(ty - ay) / effective.range.max(0.01);
        if range < 0.3 {
            range = 1.0;
        }
        if animal && weapon.range_falloff {
            range = 2.0;
        } else if animal && weapon.ranged {
            range = 1.0;
        }
        let garments = if animal { &[][..] } else {
            self.garments.get(&target).map_or(&[][..], Vec::as_slice)
        };
        let (dx, dy) = (tx - ax, ty - ay);
        let facing_modifier = facing_angle
            .map_or(1.0, |angle| {
                if dx * angle.cos() + dy * angle.sin() > -0.3 * dx.hypot(dy) {
                    1.5
                } else {
                    1.0
                }
            });
        let trait_modifier: f32 = stats
            .traits
            .iter()
            .map(|name| match name.rsplit(':').next() {
                Some("underweight") => 0.8,
                Some("very underweight") => 0.6,
                Some("emaciated") => 0.4,
                _ => 1.0,
            })
            .product();
        let critical_multiplier = effective.critical_multiplier;
        let mut impact = entry.clone();
        let mut locations = Vec::with_capacity(entry.hits.len());
        let prone_floor = entry.aim_at_floor && matches!(
            entry.target,
            nec_proto::lifecycle::HitTarget::Player { character_flags, .. }
                if character_flags & 0x20 != 0
        );
        for (index, hit) in impact.hits.iter_mut().enumerate() {
            if animal {
                hit.remove_knife = false;
                hit.ignore_damage = entry.standing_shove || entry.stomp || hit.is_miss;
                if hit.is_miss {
                    hit.damage = 0.0;
                    continue;
                }
            }
            if animal || entry.aim_at_floor && !prone_floor {
                hit.hit_head = 0;
                hit.hit_legs = false;
            }
            let roll = condition::random_unit(&mut self.melee_impact_rng);
            let mut damage =
                (minimum + (maximum - minimum) * roll) * damage_mod * (0.75 + 0.05 * strength);
            if one_handed && maximum > minimum {
                damage -= minimum;
            }
            damage *= trait_modifier
                / ((pain / 10.0).clamp(1.0, 30.0) * (first_hit + index + 1) as f32 * 0.5);
            damage -= (if panic > 1 { panic } else { 0 } + if stress > 1 { stress } else { 0 })
                as f32
                * 0.1;
            if damage < 0.0 {
                damage = 0.1;
            }
            if entry.stomp {
                damage = (0.7 + 0.3 * roll + 0.2 * strength) * shoes.unwrap_or(0.5);
            }
            if animal && weapon.ranged {
                damage = minimum + (maximum - minimum) * roll;
            }
            let parts = if hit.hit_head > 0 {
                &Part::ALL[8..10]
            } else if hit.hit_legs {
                &Part::ALL[10..]
            } else {
                &Part::ALL[..10]
            };
            let part = parts[self.melee_impact_rng.below(parts.len() as u32) as usize];
            locations.push(part);
            let scratch = armor.as_ref().map_or_else(
                || nec_game::body_damage::clothing_defense(garments, part, false),
                |armor| armor.blunt_defense(catalog, part),
            );
            let bite = armor.as_ref().map_or_else(
                || nec_game::body_damage::clothing_defense(garments, part, true),
                |armor| armor.blade_defense(catalog, part),
            );
            let location = if hit.hit_head > 0 {
                3.0
            } else if hit.hit_legs {
                0.05
            } else {
                1.0
            };
            let facing = if hit.ignore_damage || entry.standing_shove {
                1.0
            } else {
                facing_modifier
            };
            let grip = if one_handed { 0.5 } else { 1.0 };
            let critical = if entry.critical && !hit.ignore_damage {
                critical_multiplier.max(2.0)
            } else {
                1.0
            };
            let floor = if !weapon.ranged && entry.aim_at_floor && !entry.stomp && !hit.ignore_damage {
                critical_multiplier.max(5.0)
            } else {
                1.0
            };
            let defense = ((scratch * 0.5 + bite) * self.sandbox.zombie_armor_factor)
                .min(f32::from(self.sandbox.zombie_max_defense));
            let scaled = if animal && weapon.ranged {
                damage
            } else {
                damage * moodle_scale[usize::from(condition::endurance_level(stats.stats[ENDURANCE]))]
                    * moodle_scale[tired]
            };
            hit.damage = scaled
                * location
                * (1.0 - defense / 100.0)
                * range
                * facing
                * 0.4
                * (0.3 + 0.1 * weapon_level.clamp(0, 10) as f32)
                * critical
                * floor
                * grip;
        }
        Some((impact, locations))
    }

    pub(super) fn melee_contact_endurance(
        &mut self,
        actor: i16,
        entry: &nec_proto::lifecycle::PlayerHitEntry,
        mut target_health: f32,
        target_flags: i16,
    ) -> f32 {
        let Some((record, registry)) = self.combat_weapon_record(actor, entry.weapon) else {
            return 0.0;
        };
        let Some(body) = self.bodies.get(&actor) else {
            return 0.0;
        };
        let catalog = self.inventory.catalog();
        let script = &catalog.info(registry).unwrap().script;
        let weapon = &script.weapon;
        if !weapon.melee || !weapon.use_endurance.unwrap_or(true) {
            return 0.0;
        }
        let weight = record.as_ref().map_or(script.weight, |item| {
            catalog.weapon_actual_weight(script, item)
        });
        let grip_penalty =
            if weapon.two_handed && self.hands.get(&actor) != Some(&(entry.weapon, entry.weapon)) {
                weight / 1.5 / 10.0
            } else {
                0.0
            };
        let base = (weight
            * 0.28
            * combat_fatigue(&body.condition, script)
            * weapon.endurance_mod.unwrap_or(1.0)
            * 0.3
            + grip_penalty)
            * 0.04;
        let base = base * if entry.stomp { 2.0 } else { 1.0 };
        let maximum = melee_weapon_stats(script, record.as_ref()).maximum;
        // Stock checks health after Hit. The shooter applies zombie damage locally,
        // while the animal callback leaves the shooter's animal health unchanged.
        let local_damage = matches!(entry.target, nec_proto::lifecycle::HitTarget::Zombie { .. });
        let mut cost = 0.0;
        for hit in &entry.hits {
            if local_damage && !entry.standing_shove && !hit.ignore_damage {
                target_health =
                    (target_health - hit.damage * super::MELEE_DAMAGE_MULTIPLIER).max(0.0);
            }
            let scale = if hit.damage <= 0.0 {
                1.0
            } else if target_flags & 2 != 0 {
                0.2
            } else if maximum > 0.0 {
                (hit.damage.min(target_health) / maximum).min(1.0)
            } else if target_health > 0.0 {
                1.0
            } else {
                0.0
            };
            cost += base * scale;
        }
        cost
    }

    pub(super) fn spend_authored_door_endurance(&mut self, actor: i16, hits: usize) {
        let Some(body) = self.bodies.get(&actor) else { return };
        let fitness = usize::from(perk_level(body.condition.fitness_xp, true));
        let per_hit = [
            0.01, 0.007, 0.0065, 0.006, 0.005, 0.004,
            0.0035, 0.003, 0.0025, 0.002, 0.0,
        ][fitness];
        let jogger = if self.player_has_trait(actor, "jogger") { 0.9 } else { 1.0 };
        let thirty_fps_multiplier = REFERENCE_UPDATE_MULTIPLIER / 1.6;
        let cost = hits as f32 * per_hit * thirty_fps_multiplier * jogger;
        if self.apply_combat_stats(actor, cost, 0) {
            let stats = self.bodies[&actor].condition.player_stats(actor);
            self.push(Target::Player(actor), PacketType::PlayerStats, stats);
        }
    }

    // Hit.process applies stress relief once per kill, even when the hit
    // costs no endurance. Both changes use the next regular stats update.
    pub(super) fn apply_combat_stats(&mut self, actor: i16, cost: f32, kills: usize) -> bool {
        use nec_proto::health::STRESS;
        if (cost <= 0.0 && kills == 0) || !self.health_sync.contains_key(&actor) {
            return false;
        }
        let Some(mut body) = self.bodies.get(&actor).cloned() else {
            return false;
        };
        let stats = &mut body.condition.stats;
        let before = (stats[ENDURANCE], stats[STRESS]);
        stats[ENDURANCE] = (stats[ENDURANCE] - cost.max(0.0)).max(0.0);
        stats[STRESS] = (stats[STRESS] - 0.02 * kills as f32).max(0.0);
        if (stats[ENDURANCE], stats[STRESS]) == before
            || !self
                .profile_write(actor, &body)
                .is_some_and(|write| self.inventory.store_mut().commit(&[write]).is_ok())
        {
            return false;
        }
        self.bodies.insert(actor, body);
        true
    }

    fn attacking_spikes_from_behind(
        &self,
        actor: i16,
        target: i16,
        entry: &nec_proto::lifecycle::PlayerHitEntry,
    ) -> bool {
        use nec_proto::lifecycle::{HitTarget, combat_fall_on_front};
        if entry.aim_at_floor {
            return matches!(entry.target, HitTarget::Player { character_flags, .. }
                if combat_fall_on_front(character_flags));
        }
        self.positions.get(&actor).is_some_and(|&(x, y, _)| self.behind_player((x, y), target))
    }

    pub(super) fn behind_player(&self, (ax, ay): (f32, f32), target: i16) -> bool {
        use nec_proto::zombie::PlayerPosition;
        let Some(&(tx, ty, _)) = self.positions.get(&target) else { return false };
        let Some(angle) = self
            .latest_player_motion
            .get(&target)
            .and_then(|motion| PlayerPosition::facing_angle(motion).ok())
        else {
            return false;
        };
        let (dx, dy) = (tx - ax, ty - ay);
        dx * angle.cos() + dy * angle.sin() > 0.6 * dx.hypot(dy)
    }

    // A single standing shove has no later contact that needs the intermediate
    // strength level. Persist its XP and endurance together, including recipe grants.
    pub(super) fn commit_zombie_shove(&mut self, actor: i16, points: f32, cost: f32) {
        if !self.health_sync.contains_key(&actor) || self.dead.contains(&actor) {
            return;
        }
        if let Some(pending) = &mut self.pending_exertion {
            if pending.player == actor && pending.can_follow_with_shove() {
                if let ExertionEffect::Collision { shove, .. } = &mut pending.effect {
                    *shove = Some((points, cost));
                    return;
                }
            }
            self.finish_exertion();
        }
        self.settle_load_injuries(actor, 0, None);
        let Some(mut body) = self.bodies.get(&actor).cloned() else { return };
        self.experience.award(&mut body.condition, None, "Strength", points);
        let endurance = &mut body.condition.stats[ENDURANCE];
        *endurance = (*endurance - cost.max(0.0)).max(0.0);
        let Some(writes) = self.ready_profile_writes_for(actor, false, &body) else { return };
        let result = if writes.len() == 1 {
            self.inventory.store_mut().commit_profile(writes.into_iter().next().unwrap())
        } else {
            self.inventory.store_mut().commit(&writes).map(|_| None)
        };
        match result {
            Ok(None) => { self.bodies.insert(actor, body); }
            Ok(Some(result)) => {
                self.pending_exertion = Some(PendingExertion {
                    player: actor,
                    melee: None,
                    endurance: body.condition.stats[ENDURANCE],
                    effect: ExertionEffect::Shove {
                        strength: body.condition.strength_xp,
                        keep_bonus: body.condition.book_bonuses.contains_key("Strength"),
                    },
                    result,
                    misses: Default::default(),
                });
            }
            Err(error) => eprintln!("could not save shove of player {actor}: {error}"),
        }
    }

    pub(super) fn award_strength(&mut self, actor: i16, points: f32) {
        if points <= 0.0 || !self.health_sync.contains_key(&actor) {
            return;
        }
        if let Some(owner) = self.bodies.get_mut(&actor) {
            self.experience
                .award(&mut owner.condition, None, "Strength", points);
            self.save_profile(actor);
        }
    }

    pub(super) fn award_ranged_hit_xp(
        &mut self,
        actor: i16,
        weapon_id: i32,
        entries: &[&nec_proto::lifecycle::PlayerHitEntry],
    ) {
        use nec_proto::lifecycle::HitTarget;

        if !self.health_sync.contains_key(&actor) || self.dead.contains(&actor) {
            return;
        }
        let hits = entries
            .iter()
            .filter(|entry| {
                !entry.standing_shove
                    && !entry.stomp
                    && matches!(
                        entry.target,
                        HitTarget::Player { .. } | HitTarget::Zombie { .. } | HitTarget::Animal(_)
                    )
            })
            .flat_map(|entry| &entry.hits)
            // Stock can retain a damaging zombie miss but skips OnWeaponHitXp.
            .filter(|hit| !hit.is_miss && !hit.ignore_damage)
            .count();
        if hits == 0 {
            return;
        }
        let Some(item) = self.player_weapon_info(actor, weapon_id) else {
            return;
        };
        let weapon = &item.script.weapon;
        if !weapon.ranged {
            return;
        }
        // Stock resets its shotgun XP flag once per PlayerHit, across all targets.
        let awards = if weapon.range_falloff { 1 } else { hits };
        let Some(mut body) = self.bodies.get(&actor).cloned() else {
            return;
        };
        let xp = |body: &BodyHealth| {
            body.condition.other_skill_xp.get("Aiming").copied().unwrap_or_default()
        };
        let before = xp(&body);
        for _ in 0..awards {
            let raw = if nec_proto::health::perk_level(xp(&body), false) < 5 {
                2.7
            } else {
                1.0
            };
            self.award_xp(actor, &mut body.condition, "Aiming", raw);
        }
        if xp(&body) == before {
            return;
        }
        let Some(write) = self.profile_write(actor, &body) else {
            return;
        };
        if self.inventory.store_mut().commit(&[write]).is_ok() {
            let payload = body.condition.player_xp(actor);
            self.bodies.insert(actor, body);
            self.push(Target::Player(actor), PacketType::PlayerXp, payload);
        }
    }

    pub(super) fn hit_player(
        &mut self,
        actor: i16,
        target: i16,
        entry: &nec_proto::lifecycle::PlayerHitEntry,
        impact_locations: &[Part],
    ) {
        use nec_game::condition::random_unit;
        let reaction_only = entry.player_reaction_only();
        let ignored_hits = entry.hits.iter().filter(|hit| reaction_only || hit.ignore_damage).count();
        self.award_strength(actor, ignored_hits as f32 * 2.0);
        let Some((record, registry)) = self.combat_weapon_record(actor, entry.weapon) else {
            return;
        };
        let Some(item) = self.inventory.catalog().info(registry) else {
            return;
        };
        let tail = record.as_ref().and_then(ItemRecord::weapon);
        let sharpness = weapon_sharpness_multiplier(&item.script, record.as_ref());
        let (min, max) = weapon_damage_bounds(&item.script, tail.as_ref(), sharpness);
        let (min, max) = (min.min(max), min.max(max));
        let handguard = item.script.tags.iter().any(|tag| tag == "base:handguard");
        let weapon = item.script.weapon.clone();
        let knife = weapon.swing_animation.as_deref()
            .is_some_and(|swing| swing.eq_ignore_ascii_case("Stab"));
        let (primary, secondary) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let primary_exposed = (knife || entry.standing_shove)
            && (primary < 0 || self.player_weapon_info(actor, primary).is_some());
        let secondary_exposed = entry.standing_shove
            && (secondary < 0 || self.player_weapon_info(actor, secondary).is_some());
        let Some(mut next) = self.bodies.get(&target).cloned() else {
            return;
        };
        let mut angle = 0.0;
        let mut penetrations = 0;
        let mut armor = armor::Armor::read(self, target);
        let can_contact_spikes = knife || entry.standing_shove || entry.stomp;
        let from_behind = can_contact_spikes && self.attacking_spikes_from_behind(actor, target, entry);
        let mut spikes = Vec::new();
        let mut hit_sounds = Vec::new();
        let blunt = weapon.blunt;
        let mut rng = self.bite_rng.clone();
        let mut visual_rng = rng.clone();
        if let Some(armor) = armor.as_mut().filter(|_| can_contact_spikes) {
            let catalog = self.inventory.catalog();
            // CombatManager checks the impact location even on a reaction-only shove.
            // BodyDamage uses a separate location and defense roll for actual wounds.
            for &part in impact_locations {
                if !armor.spiked(catalog, part, from_behind) {
                    continue;
                }
                let start = spikes.len();
                if entry.stomp {
                    spikes.push(Part::FootR);
                } else {
                    if primary_exposed {
                        spikes.push(Part::HandR);
                    }
                    if secondary_exposed {
                        spikes.push(Part::HandL);
                    }
                }
                for _ in start..spikes.len() {
                    armor.stain_spikes(
                        catalog, part, self.sandbox.clothing_degradation, 5, &mut visual_rng,
                    );
                }
            }
        }
        for hit in entry.hits.iter().filter(|hit| !reaction_only && !hit.ignore_damage) {
            // Stock chooses a wound location independently of projectile placement.
            let part = Part::ALL[rng.below(Part::ALL.len() as u32) as usize];
            let garments = self.garments.get(&target).map_or(&[][..], Vec::as_slice);
            let catalog = self.inventory.catalog();
            if let Some(sound) = armor.as_ref().and_then(|armor| armor.hit_sound(catalog, part, weapon.aimed_firearm)) {
                hit_sounds.push(sound.to_owned());
            }
            let defense = match (&armor, weapon.aimed_firearm, blunt) {
                (Some(armor), true, _) => armor.defense(catalog, part),
                (Some(armor), false, true) => armor.blunt_defense(catalog, part),
                (Some(armor), false, false) => armor.blade_defense(catalog, part),
                (None, true, _) => nec_game::body_damage::clothing_bullet_defense(garments, part),
                (None, false, _) => nec_game::body_damage::clothing_defense(garments, part, !blunt),
            };
            // Stock compares an integer roll with the fractional clothing defense.
            if (rng.below(100) as f32) < defense {
                if let Some(armor) = &mut armor {
                    if knife && !handguard && armor.spiked(self.inventory.catalog(), part, from_behind) {
                        spikes.push(Part::HandR);
                        armor.stain_spikes(
                            catalog, part, self.sandbox.clothing_degradation, 5, &mut visual_rng,
                        );
                    }
                    armor.blocked_hit(self.inventory.catalog(), part, &mut rng);
                }
                continue;
            }
            if let Some(armor) = &mut armor {
                armor.add_hole(self.inventory.catalog(), part, &mut rng);
                if ((knife && primary_exposed) || entry.stomp) && armor.spiked(catalog, part, from_behind) {
                    spikes.push(if entry.stomp { Part::FootR } else { Part::HandR });
                    armor.stain_spikes(
                        catalog, part, self.sandbox.clothing_degradation, 5, &mut visual_rng,
                    );
                }
            }
            // Stock BodyDamage.DamageFromWeapon rolls victim health from the weapon.
            // StompPower and Strength affect CombatManager's separate impact value.
            let damage = if min == max { min } else { min + random_unit(&mut rng) * (max - min) };
            let region_multiplier = match part {
                Part::Head | Part::Neck => 4.0,
                Part::TorsoUpper => 2.0,
                _ => 1.0,
            };
            let pvp = if weapon.ranged {
                self.health_rules.pvp_firearm
            } else {
                self.health_rules.pvp_melee
            };
            next.add_damage(part, damage * 15.0 * pvp * region_multiplier);
            weapon_wound(
                &mut next,
                part,
                !weapon.aimed_firearm,
                blunt,
                self.sandbox.injury_severity,
                &mut rng,
            );
            penetrations += 1;
            angle = hit.direction.1.atan2(hit.direction.0);
        }
        let changed = penetrations != 0;
        let recoil = self.resolve_armor_spikes(actor, &spikes, &mut rng);
        let wear_changed = armor.as_ref().is_some_and(armor::Armor::changed);
        if !changed && !wear_changed && recoil.is_none() {
            self.bite_rng = rng;
            for sound in hit_sounds {
                self.emit_character_audio(target, &sound);
            }
            return;
        }
        let dead = next.overall() <= 0.0;
        if let Some(armor) = &armor {
            let hands = self.hands.get(&target).copied().unwrap_or((-1, -1));
            let mut records: Vec<_> = self
                .profile_write_with_visual(target, &next, hands, Some(&armor.skin))
                .into_iter()
                .collect();
            let saved = if let Some(recoil) = &recoil {
                let hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
                records.extend(self.profile_write_with_visual(
                    actor, &recoil.body, hands, Some(&recoil.armor.skin),
                ));
                let edits: Vec<_> = armor.item_edits(target)
                    .chain(recoil.armor.item_edits(actor)).collect();
                self.inventory.apply_item_edits(&edits, records)
            } else if wear_changed {
                armor.commit(self, target, records)
            } else {
                self.inventory.apply_item_edits(&[], records)
            };
            if let Err(error) = saved {
                eprintln!("could not commit weapon hit on player {target}: {error:?}");
                return;
            }
        }
        self.bite_rng = rng;
        if changed {
            if let Some(&(x, y, z)) = self.positions.get(&target) {
                // Stock DamageFromWeapon deposits three floor marks per penetrating hit.
                self.save_impact_floor_blood(&vec![[x, y, z]; penetrations * 3]);
            }
        }
        for sound in hit_sounds {
            self.emit_character_audio(target, &sound);
        }
        self.bodies.insert(target, next);
        if let Some(recoil) = recoil {
            let attacker_dead = recoil.body.overall() <= 0.0;
            self.bodies.insert(actor, recoil.body);
            if recoil.penetrations > 0 {
                if let Some(&(x, y, z)) = self.positions.get(&actor) {
                    self.save_impact_floor_blood(&vec![[x, y, z]; recoil.penetrations * 3]);
                }
                self.sync_injury(actor);
            }
            for sound in recoil.hit_sounds {
                self.emit_character_audio(actor, &sound);
            }
            if recoil.armor.changed() {
                recoil.armor.apply_committed(self, actor);
                recoil.armor.publish(self, actor);
            }
            if let Some(armor) = armor.as_ref().filter(|_| wear_changed) {
                armor.apply_committed(self, target);
            }
            if attacker_dead {
                self.kill_player_by(actor, (target, super::CHARACTER_PLAYER), 0.0);
            }
        }
        if let Some(armor) = armor {
            if changed {
                self.sync_injury(target);
            }
            if wear_changed {
                armor.publish(self, target);
            }
            if dead {
                self.kill_player_by(target, (actor, super::CHARACTER_PLAYER), angle);
            }
            return;
        }
        if dead {
            self.kill_player_by(target, (actor, super::CHARACTER_PLAYER), angle);
        } else {
            self.save_profile(target);
            self.sync_injury(target);
        }
    }

    fn resolve_armor_spikes(
        &mut self,
        actor: i16,
        parts: &[Part],
        rng: &mut nec_game::loot::Rng,
    ) -> Option<SpikeRetaliation> {
        if parts.is_empty() {
            return None;
        }
        let catalog = self.inventory.catalog();
        let registry = catalog.lookup("Base.IcePick")?;
        let weapon = catalog.info(registry)?.script.weapon.clone();
        let mut body = self.bodies.get(&actor)?.clone();
        let mut armor = armor::Armor::read(self, actor)?;
        let mut penetrations = 0;
        let mut hit_sounds = Vec::new();
        for &part in parts {
            let catalog = self.inventory.catalog();
            if let Some(sound) = armor.hit_sound(catalog, part, false) {
                hit_sounds.push(sound.to_owned());
            }
            if (rng.below(100) as f32) < armor.blade_defense(catalog, part) {
                armor.blocked_hit(catalog, part, rng);
                continue;
            }
            armor.add_hole(catalog, part, rng);
            let min = weapon.min_damage.unwrap_or_default();
            let max = weapon.max_damage.unwrap_or(min).max(min);
            let damage = min + condition::random_unit(rng) * (max - min);
            body.add_damage(part, damage * 15.0 * self.health_rules.pvp_melee);
            weapon_wound(&mut body, part, true, false, self.sandbox.injury_severity, rng);
            penetrations += 1;
            if body.overall() <= 0.0 {
                break;
            }
        }
        (penetrations > 0 || armor.changed() || !hit_sounds.is_empty()).then_some(SpikeRetaliation {
            body,
            armor,
            penetrations,
            hit_sounds,
        })
    }
}

// BodyPart.generateDeepShardWound has no initial impact damage for a footstep.
fn foot_glass_wound(body: &mut BodyHealth, foot: Part, severity: u8, rng: &mut nec_game::loot::Rng) -> bool {
    use super::medical::{generated_bleeding_time, mark_deep_wound};
    use nec_game::condition::{has_trait, random_unit};

    let (min, max) = if has_trait(&body.condition, "fasthealer") {
        (11.0, 15.0)
    } else if has_trait(&body.condition, "slowhealer") {
        (20.0, 32.0)
    } else {
        (15.0, 20.0)
    };
    let severity = match severity {
        1 => 0.5,
        3 => 1.5,
        _ => 1.0,
    };
    let wound = body.part_mut(foot);
    if wound.deep_wounded && wound.glass {
        return false;
    }
    wound.deep_wound_time = (min + (max - min) * random_unit(rng)) * severity;
    wound.glass = true;
    mark_deep_wound(wound);
    wound.bleeding_time = generated_bleeding_time(wound, foot, severity, rng);
    true
}

pub(super) fn window_glass_wound(body: &mut BodyHealth, severity: u8, rng: &mut nec_game::loot::Rng) -> Part {
    use super::medical::{expose_wound, generated_bleeding_time, mark_deep_wound, remove_stitch};
    use nec_game::condition::{has_trait, random_unit};

    let location = Part::ALL[rng.below(4) as usize];
    body.add_damage(location, 10.0);
    let severity = match severity {
        1 => 0.5,
        3 => 1.5,
        _ => 1.0,
    };
    let shard = rng.below(7) == 0;
    let (min, max) = match (
        shard,
        has_trait(&body.condition, "fasthealer"),
        has_trait(&body.condition, "slowhealer"),
    ) {
        (true, true, _) => (11.0, 15.0),
        (true, _, true) => (20.0, 32.0),
        (true, _, _) => (15.0, 20.0),
        (false, true, _) => (5.0, 10.0),
        (false, _, true) => (20.0, 30.0),
        _ => (12.0, 20.0),
    };
    let wound = body.part_mut(location);
    expose_wound(wound);
    if wound.stitched {
        remove_stitch(wound, rng);
    }
    let duration = (min + (max - min) * random_unit(rng)) * severity;
    if shard {
        wound.deep_wound_time = duration;
        wound.glass = true;
        mark_deep_wound(wound);
    } else {
        wound.scratch_time = duration;
        wound.scratched = true;
    }
    wound.bleeding_time = generated_bleeding_time(wound, location, severity, rng);
    wound.bleeding = wound.bleeding_time > 0.0;
    location
}

pub(super) fn glass_pickup_wound(body: &mut BodyHealth, severity: u8, rng: &mut nec_game::loot::Rng) {
    use super::medical::{expose_wound, remove_stitch};
    use nec_game::condition::{has_trait, random_unit};

    let location = Part::ALL[rng.below(2) as usize];
    let (min, max) = if has_trait(&body.condition, "fasthealer") {
        (4.0, 10.0)
    } else if has_trait(&body.condition, "slowhealer") {
        (15.0, 25.0)
    } else {
        (7.0, 15.0)
    };
    let severity = match severity {
        1 => 0.5,
        3 => 1.5,
        _ => 1.0,
    };
    let wound = body.part_mut(location);
    if wound.stitched {
        remove_stitch(wound, rng);
    }
    expose_wound(wound);
    wound.scratched = true;
    wound.scratch_time = (min + (max - min) * random_unit(rng)) * severity;
    if rng.below(5) == 0 {
        wound.glass = true;
    }
}

pub(super) fn weapon_wound(
    body: &mut BodyHealth,
    part: Part,
    melee: bool,
    blunt: bool,
    severity: u8,
    rng: &mut nec_game::loot::Rng,
) {
    use super::medical::generated_bleeding_time;
    let severity = match severity {
        1 => 0.5,
        3 => 1.5,
        _ => 1.0,
    };
    if !melee {
        let wound = body.part_mut(part);
        wound.bullet = true;
        wound.bleeding_time = generated_bleeding_time(wound, part, severity, rng);
        if !wound.bandaged {
            wound.bleeding = wound.bleeding_time > 0.0;
        }
        let pain = &mut body.condition.stats[nec_proto::health::PAIN];
        *pain = (*pain + 25.0 * part.pain_modifier()).min(100.0);
        return;
    }
    contact_wound(body, part, blunt, None, severity, rng);
}

pub(super) fn contact_wound(
    body: &mut BodyHealth,
    part: Part,
    blunt: bool,
    animal_laceration: Option<bool>,
    severity: f32,
    rng: &mut nec_game::loot::Rng,
) {
    use super::medical::{expose_wound, generated_bleeding_time, mark_deep_wound, remove_stitch};
    use nec_game::condition::{has_trait, random_unit};
    let [scratch, cut, deep] = if has_trait(&body.condition, "fasthealer") {
        [(4.0, 10.0), (5.0, 10.0), (11.0, 15.0)]
    } else if has_trait(&body.condition, "slowhealer") {
        [(15.0, 25.0), (20.0, 30.0), (20.0, 32.0)]
    } else {
        [(7.0, 15.0), (10.0, 20.0), (15.0, 20.0)]
    };
    let wound = body.part_mut(part);
    let duration = |(min, max): (f32, f32), rng: &mut nec_game::loot::Rng| {
        (min + (max - min) * random_unit(rng)) * severity
    };
    if animal_laceration.unwrap_or(!blunt) && rng.below(6) == 0 {
        wound.deep_wound_time = duration(deep, rng);
        mark_deep_wound(wound);
        wound.bleeding_time = generated_bleeding_time(wound, part, severity, rng);
    } else {
        let is_cut = animal_laceration.unwrap_or(true) && rng.below(if blunt { 4 } else { 3 }) == 0;
        if animal_laceration.is_some() && !is_cut && rng.below(2) != 0 {
            let pain = &mut body.condition.stats[nec_proto::health::PAIN];
            *pain = (*pain + 18.0 * part.pain_modifier()).min(100.0);
            return;
        }
        if wound.stitched {
            remove_stitch(wound, rng);
        }
        expose_wound(wound);
        wound.plantain = 0.0;
        wound.comfrey = 0.0;
        wound.garlic = 0.0;
        if is_cut {
            wound.cut = true;
            wound.cut_time = duration(cut, rng);
            wound.bleeding_time = generated_bleeding_time(wound, part, severity, rng);
            wound.bleeding = wound.bleeding_time > 0.0;
        } else {
            // DamageFromWeapon uses setScratched(..., true), which leaves the bleeding timer alone.
            wound.scratched = true;
            wound.scratch_time = duration(scratch, rng);
        }
    }
    let initial_pain = if blunt { 14.0 } else { 18.0 };
    let pain = &mut body.condition.stats[nec_proto::health::PAIN];
    *pain = (*pain + initial_pain * part.pain_modifier()).min(100.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{
        fixtures::{self, FakeMap},
        inventory::ItemCatalog,
        loot::LootTables,
        scripts::{ItemScript, ScriptCatalog, ScriptName},
    };
    use nec_persist::{MemoryStore, SqliteStore, Store};
    use nec_proto::{
        inventory::ContainerId,
        lifecycle::{PlayerDeath, DEAD_BODY_TYPE},
        timed_action::NetTimedAction,
    };

    #[test]
    fn stock_sawblade_weapons_have_no_sharpness_or_sharpening_tag() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let inventory = inventory(Box::new(MemoryStore::new()), catalog);
        for name in [
            "Axe_Sawblade_Hatchet", "Axe_Sawblade", "BaseballBat_Metal_Sawblade",
            "BaseballBat_Sawblade", "FieldHockeyStick_Sawblade", "LongHandle_Sawblade",
            "ShortBat_Sawblade", "TableLeg_Sawblade", "Cudgel_Sawblade", "Plank_Sawblade",
            "KitchenKnife",
        ] {
            let id = inventory.catalog().lookup(&format!("Base.{name}")).unwrap();
            let item = inventory.build_item(id, 71).unwrap();
            let script = &inventory.catalog().info(id).unwrap().script;
            let control = name == "KitchenKnife";
            assert_eq!(script.sharpness.is_some(), control, "{name}");
            assert_eq!(script.tags.iter().any(|tag| tag == "base:sharpenable"), control, "{name}");
            let worn = item.with_weapon_attributes(&[(0, 0.0f32.to_be_bytes())]).unwrap();
            assert_eq!(weapon_sharpness_multiplier(script, Some(&worn)),
                if control { 0.5 } else { 1.0 }, "{name}");
        }
    }

    #[test]
    fn melee_impact_uses_saved_weapon_bounds_and_sharpness() {
        let script = ItemScript {
            sharpness: Some(1.0),
            weapon: nec_game::scripts::WeaponScript {
                critical_damage_multiplier: Some(4.0),
                ..Default::default()
            },
            ..Default::default()
        };
        let tail = nec_proto::tails::WeaponTail {
            min_damage: 0.5,
            max_damage: 1.5,
            max_range: 1.25,
            ..Default::default()
        };
        let weapon = ItemRecord::fresh_weapon(1, 23, &tail)
            .with_weapon_attributes(&[(0, 0.0f32.to_be_bytes())])
            .unwrap();
        let stats = melee_weapon_stats(&script, Some(&weapon));
        assert_eq!(stats.minimum, 0.5);
        assert_eq!(stats.maximum, 1.0);
        assert_eq!(stats.range, 1.25);
        assert_eq!(stats.critical_multiplier, 2.0);
    }

    #[test]
    fn live_missed_swings_charge_once_and_relay_thumps_before_disk_unlock() {
        let dir = std::env::temp_dir().join(format!("necrod-live-swing-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("save.db");
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let store = SqliteStore::open_server(&path).unwrap();
        let mut game = Game::new(data.inventory(Box::new(store), 1));
        player(&mut game, 1, "runner", (10.5, 10.5, 0.0));
        player(&mut game, 2, "other", (12.5, 10.5, 0.0));
        game.zombies.insert(nec_proto::zombie::ZombiePacket::new(7, 11.0, 10.5));
        game.tick();
        let hammer = game.inventory.catalog().lookup("Base.Hammer").unwrap();
        let item = game.inventory.build_item(hammer, 25).unwrap();
        game.inventory.insert_item(&ContainerId::PlayerInventory { player: 1 }, item).unwrap();
        game.hands.insert(1, (25, -1));
        game.save_profile(1);
        game.inventory.store_mut().flush().unwrap();
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let initial = game.inventory.store().get(&key).unwrap();
        let mut disk = rusqlite::Connection::open(&path).unwrap();
        let lock = disk.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        let mut miss = [0; 12];
        miss[2..6].copy_from_slice(&25i32.to_be_bytes());
        let thump = [0, 7, 3, 1, 0, 1, 0, 0, 0, 10, 0, 0, 0, 11, 0];
        for _ in 0..2 {
            game.outbox.clear();
            let before = game.bodies[&1].condition.stats[ENDURANCE];
            game.on_attack_collision(1, &miss);
            assert!(!game.exertion_pending());
            let applied = game.bodies[&1].condition.clone();
            assert!(applied.stats[ENDURANCE] < before);
            game.before_game_packet(2, PacketType::Thump, &thump);
            game.on_zombie_reaction(PacketType::Thump, 2, &thump);
            for id in [1, 2] {
                assert_eq!(game.outbox.iter().filter(|m| m.kind == PacketType::Thump
                    && m.target == Target::Player(id) && m.payload == thump).count(), 1);
            }
            let ram = game.inventory.store().get(&key).unwrap();
            assert_eq!(SavedProfile::decode(&ram).unwrap().condition, applied);
            assert_eq!(lock.query_row("SELECT value FROM meta WHERE name='profile:0:runner'",
                [], |r| r.get::<_, Vec<u8>>(0)).unwrap(), initial);
        }
        let final_profile = game.inventory.store().get(&key);
        lock.rollback().unwrap();
        game.inventory.store_mut().flush().unwrap();
        drop(disk);
        drop(game);
        assert_eq!(SqliteStore::open_server(&path).unwrap().get(&key), final_profile);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn locked_exertion_keeps_independent_relays_live_and_rejects_failed_costs() {
        use nec_proto::zombie::{ZombiePacket, ZombieSimulation};
        let path = std::env::temp_dir().join(format!("necrod-exertion-{}.db", std::process::id()));
        assert!(!path.exists());
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let store = SqliteStore::open_writer_fixture(&path).unwrap();
        let mut game = Game::new(data.inventory(Box::new(store), 1));
        player(&mut game, 1, "runner", (10.5, 10.5, 0.0));
        player(&mut game, 2, "other", (30.5, 10.5, 0.0));
        let mut zombie = ZombiePacket::new(7, 11.0, 10.5);
        zombie.health = 1500;
        game.zombies.insert(zombie.clone());
        game.tick();
        game.finish_exertion();
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let saved = game.inventory.store().get(&key).unwrap();
        let (wake, ready) = std::sync::mpsc::channel();
        game.inventory.store_mut().set_commit_wakeup(std::sync::Arc::new(move || {
            let _ = wake.send(());
        }));
        game.outbox.clear();
        let mut other = rusqlite::Connection::open(&path).unwrap();
        let lock = other.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        let mut action = [0; 12];
        action[11] = 2;
        game.sandbox.muscle_strain_factor = 0.7;
        let before = game.bodies[&1].condition.clone();
        game.on_attack_collision(1, &action);
        assert!(game.exertion_pending());
        let mut stomp = action;
        stomp[11] = 3;
        let mut wrong_slot = stomp;
        wrong_slot[1] = 1;
        for request in [&wrong_slot, &stomp] {
            game.before_game_packet(1, PacketType::AttackCollisionCheck, request);
            game.on_attack_collision(1, request);
        }
        let pending = game.pending_exertion.as_ref().unwrap();
        assert_eq!(pending.misses.len(), 1);
        let mut landed = AttackCollisionCheck::decode(&action).unwrap();
        assert!(!pending.can_queue(2, &landed));
        landed.hit_count = 1;
        assert!(!pending.can_queue(1, &landed));
        landed.hit_count = 0;
        landed.weapon = 1234;
        assert!(!pending.can_queue(1, &landed));
        for _ in 1..8 {
            game.on_attack_collision(1, &stomp);
        }
        let pending = game.pending_exertion.as_ref().unwrap();
        assert_eq!(pending.misses.len(), 8);
        assert!(!pending.can_queue(1, &AttackCollisionCheck::decode(&stomp).unwrap()));
        assert_eq!(game.bodies[&1].condition, before);
        assert_eq!(game.zombies.owner_of(7), Some(1));
        zombie.x = 11.5;
        let update = ZombieSimulation(vec![zombie]).encode();
        let kind = PacketType::ZombieSimulationUnreliable;
        game.before_game_packet(1, kind, &update);
        game.on_zombie_packet(kind, 1, &update);
        // The native melee sequence interleaves zombie noise, voice metadata,
        // stationary facing updates and the swing sound with those relays.
        for kind in [PacketType::WorldSoundPacket, PacketType::SyncRadioData, PacketType::PlaySound] {
            game.before_game_packet(1, kind, &[]);
        }
        let thump = [0, 7, 3, 1, 0, 1, 0, 0, 0, 10, 0, 0, 0, 11, 0];
        game.before_game_packet(2, PacketType::Thump, &thump);
        game.on_zombie_reaction(PacketType::Thump, 2, &thump);
        assert_eq!(game.outbox.iter().filter(|m| m.kind == PacketType::Thump
            && m.payload == thump).count(), 2);
        assert!(game.exertion_pending());
        assert!(ready.try_recv().is_err());
        // The echo still comes from the server. An invalid slot, a
        // removal or a truncated list must not bypass the ordering fence.
        let current = game.worn_garments.get(&1).map_or(&[][..], Vec::as_slice);
        let echo = nec_proto::equip::encode_sync_clothing(0, current);
        assert!(game.repeats_worn_items(1, &echo));
        assert!(!game.repeats_worn_items(1, &echo[..echo.len()-1]));
        let mut wrong_slot = echo.clone();
        wrong_slot[1] = 3;
        assert!(!game.repeats_worn_items(1, &wrong_slot));
        game.before_game_packet(1, PacketType::SyncClothing, &echo);
        game.on_sync_clothing(1, &echo);
        assert!(game.exertion_pending());
        assert_eq!(game.outbox.last().unwrap().kind, PacketType::SyncClothing);
        // Each client checks the same three nearby cars during a swing.
        let probe = [0, 3, 0, 3, 64, 0, 0, 2, 64, 0, 0, 1, 64, 0];
        for actor in [1, 2] {
            game.before_game_packet(actor, PacketType::VehicleRequest, &probe);
            game.on_vehicle_packet(actor, PacketType::VehicleRequest, &probe, 100);
            assert!(game.exertion_pending());
        }
        let mut motion = [0; 34];
        motion[3..7].copy_from_slice(&10.5f32.to_be_bytes());
        motion[7..11].copy_from_slice(&10.5f32.to_be_bytes());
        let kind = PacketType::PlayerUpdateReliable;
        game.before_game_packet(1, kind, &motion);
        game.on_player_motion(kind, 1, &motion);
        assert!(game.outbox.iter().any(|p| p.kind == kind && p.target == Target::Player(2)));
        motion[3..7].copy_from_slice(&30.6f32.to_be_bytes());
        game.before_game_packet(2, kind, &motion);
        game.on_player_motion(kind, 2, &motion);
        assert!(game.outbox.iter().any(|p| p.kind == PacketType::ZombieSynchronizationUnreliable
            && p.target == Target::Player(2)));
        assert!(game.outbox.iter().any(|p| p.kind == kind && p.target == Target::Player(1)));
        assert!(game.exertion_pending());
        assert_eq!(game.bodies[&1].condition, before);
        assert_eq!(lock.query_row("SELECT value FROM meta WHERE name='profile:0:runner'",
            [], |r| r.get::<_, Vec<u8>>(0)).unwrap(), saved);
        lock.rollback().unwrap();
        ready.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
        game.finish_exertion();
        let committed = game.bodies[&1].condition.clone();
        assert!(committed.stats[ENDURANCE] < before.stats[ENDURANCE]);
        let arm = Part::ForeArmR as usize;
        let foot = Part::FootR as usize;
        assert!((committed.body.parts[arm].stiffness - 0.2625).abs() < 1e-5);
        assert!((committed.body.parts[foot].stiffness - 8.0 * 0.525).abs() < 1e-5);
        let saved = game.inventory.store().get(&key).unwrap();
        assert_eq!(SavedProfile::decode(&saved).unwrap().condition, committed);
        other.execute_batch(
            "CREATE TRIGGER reject_cost BEFORE INSERT ON meta WHEN NEW.name='profile:0:runner'
             BEGIN SELECT RAISE(ABORT, 'rejected exertion'); END;"
        ).unwrap();
        game.on_attack_collision(1, &action);
        // Reading the profile waits for rejection without consuming the
        // gameplay result. The queued stomp should still succeed on quit.
        assert_eq!(game.inventory.store().get(&key).unwrap(), saved);
        assert_eq!(game.bodies[&1].condition, committed);
        game.on_attack_collision(1, &stomp);
        assert_eq!(game.pending_exertion.as_ref().unwrap().misses.len(), 1);
        other.execute_batch("DROP TRIGGER reject_cost").unwrap();
        game.session_gone(1);
        assert!(!game.exertion_pending());
        // A mixed request advances the condition clock. Exercise it
        // separately from the exact per-swing costs above.
        game.on_attack_collision(2, &action);
        assert!(game.pending_exertion.is_some());
        let mut mixed = probe;
        mixed[13] = 1; // Last car requests a full update as well.
        game.before_game_packet(2, PacketType::VehicleRequest, &mixed);
        assert!(game.pending_exertion.is_none());
        drop(game);
        drop(other);
        let reopened = SqliteStore::open(&path).unwrap();
        let restored = SavedProfile::decode(&reopened.get(&key).unwrap()).unwrap();
        assert!(restored.condition.stats[ENDURANCE] < committed.stats[ENDURANCE]);
        assert_eq!(restored.condition.body.parts[arm].stiffness, committed.body.parts[arm].stiffness);
        assert!((restored.condition.body.parts[foot].stiffness - 9.0 * 0.525).abs() < 1e-5);
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn unarmed_exertion_is_saved_immediately_and_published_on_periodic_ticks() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), catalog));
        player(&mut game, 1, "runner", (10.5, 10.5, 0.0));
        game.health_sync.insert(1, [500, 1000, 2000]);
        game.sandbox.muscle_strain_factor = 0.7;
        game.outbox.clear();
        let mut action = [0; 12];
        action[11] = 2; // standing shove
        game.on_attack_collision(1, &action);
        action[11] = 3; // floor stomp
        game.on_attack_collision(1, &action);
        let condition = &game.bodies[&1].condition;
        assert!(condition.stats[ENDURANCE] < 1.0);
        for (part, expected) in [
            (Part::ForeArmL, 0.2625), (Part::ForeArmR, 0.2625),
            (Part::FootL, 0.0), (Part::FootR, 0.525),
        ] {
            assert!((condition.body.parts[part as usize].stiffness - expected).abs() < 1e-6);
        }
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let saved = game.inventory.store().get(&key).unwrap();
        assert_eq!(&SavedProfile::decode(&saved).unwrap().condition, condition);
        assert!(game.outbox.is_empty());
        let counts = |game: &Game| [PacketType::PlayerStats, PacketType::PlayerDamage].map(|kind| {
            game.outbox.iter().filter(|p| p.kind == kind && p.target == Target::Player(1)).count()
        });
        for (now, expected) in [(999, [0, 0]), (1000, [1, 0]), (1999, [1, 0]), (2000, [2, 1])] {
            game.tick_condition_sync(now);
            assert_eq!(counts(&game), expected);
        }
    }

    #[test]
    fn attack_collision_charges_misses_and_respects_the_weapon_grip() {
        let weapon = |weight, two_handed, endurance_mod| ItemScript {
            kind: "weapon".to_owned(),
            weight,
            weapon: nec_game::scripts::WeaponScript {
                two_handed,
                endurance_mod: Some(endurance_mod),
                ..Default::default()
            },
            ..Default::default()
        };
        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: ["BareHands", "BaseballBat"]
                .into_iter()
                .map(|name| ScriptName {
                    module: "Base".to_owned(),
                    name: name.to_owned(),
                })
                .collect(),
            item_scripts: vec![weapon(1.0, false, 1.7), weapon(2.0, true, 1.0)],
            ..Default::default()
        });
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), catalog));
        player(&mut game, 1, "fighter", (10.5, 10.5, 0.0));
        let bat = 25;
        let item = game.inventory.build_item(1, bat).unwrap();
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 1 }, item)
            .unwrap();
        game.hands.insert(1, (bat, bat));
        let condition = &mut game.bodies.get_mut(&1).unwrap().condition;
        condition.set_skill_level("Strength", 5);
        condition.set_skill_level("Fitness", 5);
        condition.stats[ENDURANCE] = 1.0;
        let packet = |slot: i16, weapon: i32, flags: i16| {
            [
                slot.to_be_bytes().as_slice(),
                weapon.to_be_bytes().as_slice(),
                &0i32.to_be_bytes(),
                flags.to_be_bytes().as_slice(),
            ]
            .concat()
        };
        game.on_attack_collision(1, &packet(1, bat, 0));
        game.on_attack_collision(1, &packet(0, 999, 0));
        assert_eq!(game.bodies[&1].condition.stats[ENDURANCE], 1.0);
        game.on_attack_collision(1, &packet(0, bat, 0));
        let body = &mut game.bodies.get_mut(&1).unwrap();
        assert!((body.condition.stats[ENDURANCE] - (1.0 - 0.003672)).abs() < 0.000001);
        let factor = game.sandbox.muscle_strain_factor as f32;
        let both_hands = 0.585 * factor;
        assert!((body.part_mut(Part::HandR).stiffness - both_hands).abs() < 0.000001);
        assert!((body.part_mut(Part::HandL).stiffness - both_hands).abs() < 0.000001);
        game.hands.insert(1, (bat, -1));
        game.on_attack_collision(1, &packet(0, bat, 0));
        let body = &mut game.bodies.get_mut(&1).unwrap();
        assert!(
            (body.condition.stats[ENDURANCE] - (1.0 - 0.003672 * 2.0 - 0.005333333)).abs()
                < 0.000001
        );
        assert!(
            (body.part_mut(Part::HandR).stiffness - both_hands - 2.9033334 * factor).abs()
                < 0.000001
        );
        assert!((body.part_mut(Part::HandL).stiffness - both_hands).abs() < 0.000001);
        game.on_attack_collision(1, &packet(0, 0, 3));
        let body = &mut game.bodies.get_mut(&1).unwrap();
        assert!((body.part_mut(Part::FootR).stiffness - 0.75 * factor).abs() < 0.000001);
        assert_eq!(body.part_mut(Part::FootL).stiffness, 0.0);
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let saved = game.inventory.store_mut().get(&key).unwrap();
        assert_eq!(
            SavedProfile::decode(&saved).unwrap().condition,
            game.bodies[&1].condition
        );
    }

    #[test]
    fn generator_exhaust_depletes_only_worn_filters_and_checks_scba_after_drain() {
        use nec_game::item_build::{FILTER_TYPE_KEY, TANK_TYPE_KEY, USED_DELTA_KEY};
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 417));
        game.prepare_character(1, "mask", 0, &[], &[], &[]).unwrap();
        let root = nec_proto::inventory::ContainerId::PlayerInventory { player: 1 };
        for (id, name, key, kind) in [
            (401, "Base.Hat_GasMask", FILTER_TYPE_KEY, "GasmaskFilter"),
            (402, "Base.Hat_BuildersRespirator", FILTER_TYPE_KEY, "RespiratorFilters"),
            (403, "Base.SCBA", TANK_TYPE_KEY, "OxygenTank"),
        ] {
            let reg = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(reg, id).unwrap();
            let mut fields = item.mod_data().unwrap_or_default();
            fields.insert_str(key, kind);
            fields.insert_num(USED_DELTA_KEY, 0.0000001);
            let mut item = item.with_mod_data(&fields).unwrap();
            let scba = key == TANK_TYPE_KEY;
            if scba {
                item = item.with_activated_state(true).unwrap();
            }
            game.inventory.insert_item(&root, item.clone()).unwrap();
            game.worn_garments.remove(&1);
            assert!(!game.protected_from_exhaust(1, 1.0));
            let slot = if scba { "base:scba" } else { "base:mask" };
            game.worn_garments.insert(1, vec![crate::game::worn_garment(&item, name, slot)]);
            if scba {
                game.advance_scba(1, 1, 1.0);
            } else {
                assert!(game.protected_from_exhaust(1, 1.0));
            }
            assert!(!game.protected_from_exhaust(1, 1.0));
            let inv = game.inventory.player_inventory(1).unwrap();
            let drained = inv.items.iter().find(|i| i.id() == id).unwrap();
            assert_eq!(drained.mod_data().unwrap().get_num(USED_DELTA_KEY), Some(0.0));
            assert!(!drained.activated());
        }
    }

    #[test]
    fn generator_exhaust_checks_fatigue_before_adding_it() {
        use nec_proto::health::FATIGUE;
        let mut body = BodyHealth::default();
        body.condition.stats[FATIGUE] = 0.8;
        apply_generator_exhaust(&mut body, 1.0);
        assert_eq!(body.part(Part::Head), 100.0);
        assert!((body.part(Part::TorsoUpper) - 99.7).abs() < 0.0001);
        assert!((body.condition.stats[FATIGUE] - 0.8003).abs() < 0.00001);
        apply_generator_exhaust(&mut body, 2.0);
        assert!((body.part(Part::Head) - 99.4).abs() < 0.0001);
        assert!((body.part(Part::TorsoUpper) - 99.1).abs() < 0.0001);
    }

    #[test]
    fn repeated_pellets_replace_bleeding_and_preserve_existing_treatment() {
        use nec_game::loot::Rng;
        use nec_proto::health::PAIN;

        let mut body = BodyHealth::default();
        let mut rng = Rng::new(1);
        for expected_pain in [20.0, 40.0, 60.0] {
            weapon_wound(&mut body, Part::Head, false, false, 2, &mut rng);
            let wound = body.part_mut(Part::Head);
            assert!(wound.bullet && wound.bleeding);
            assert!((5.0..10.0).contains(&wound.bleeding_time));
            assert_eq!(body.condition.stats[PAIN], expected_pain);
        }

        let wound = body.part_mut(Part::HandR);
        wound.bandaged = true;
        wound.alcoholic_bandage = true;
        wound.bandage_life = 5.0;
        wound.bandage_type = "Base.Bandage".to_owned();
        wound.scratched = true;
        wound.scratch_time = 20.0;
        weapon_wound(&mut body, Part::HandR, false, false, 1, &mut rng);
        let wound = body.part_mut(Part::HandR);
        assert!(wound.bullet && wound.bandaged && wound.alcoholic_bandage);
        assert_eq!(wound.bandage_life, 5.0);
        assert_eq!(wound.bandage_type, "Base.Bandage");
        assert!(!wound.bleeding);
        // (Scratch 6–12 plus bullet 5–10) × mild injury 0.5 × hand 0.2.
        assert!((1.1..2.2).contains(&wound.bleeding_time));
        assert_eq!(body.condition.stats[PAIN], 72.5);
    }

    #[test]
    fn melee_scratch_opens_the_bandage_without_creating_bleeding() {
        use nec_game::loot::Rng;

        let mut body = BodyHealth::default();
        let wound = body.part_mut(Part::HandR);
        wound.bandaged = true;
        wound.bandage_life = 5.0;
        wound.plantain = 1.0;
        let seed = (1..).find(|&seed| Rng::new(seed).below(4) != 0).unwrap();
        weapon_wound(&mut body, Part::HandR, true, true, 2, &mut Rng::new(seed));
        let wound = body.part_mut(Part::HandR);
        assert!(wound.scratched);
        assert!(!wound.bandaged && !wound.bleeding);
        assert_eq!(wound.plantain, 0.0);
        assert_eq!(wound.bleeding_time, 0.0);
        assert!((7.0..15.0).contains(&wound.scratch_time));
        assert_eq!(body.condition.stats[nec_proto::health::PAIN], 7.0);
    }

    #[test]
    fn fresh_melee_wounds_follow_stock_branch_rates_and_duration_ranges() {
        use nec_game::loot::Rng;

        const SAMPLES: usize = 18_000;
        for (blunt, expected_counts) in [(true, [13_500, 4_500, 0]), (false, [10_000, 5_000, 3_000])] {
            let mut rng = Rng::new(42);
            let mut counts = [0_usize; 3];
            for _ in 0..SAMPLES {
                let mut body = BodyHealth::default();
                weapon_wound(&mut body, Part::HandR, true, blunt, 2, &mut rng);
                let wound = body.part_mut(Part::HandR);
                match (wound.scratched, wound.cut, wound.deep_wounded) {
                    (true, false, false) => {
                        counts[0] += 1;
                        assert!((7.0..15.0).contains(&wound.scratch_time));
                        assert!(!wound.bleeding);
                    }
                    (false, true, false) => {
                        counts[1] += 1;
                        assert!((10.0..20.0).contains(&wound.cut_time));
                        assert!(wound.bleeding);
                    }
                    (false, false, true) => {
                        counts[2] += 1;
                        assert!((15.0..20.0).contains(&wound.deep_wound_time));
                        assert!(wound.bleeding);
                    }
                    flags => panic!("unexpected fresh wound flags {flags:?}"),
                }
            }
            for (observed, expected) in counts.into_iter().zip(expected_counts) {
                if expected == 0 {
                    assert_eq!(observed, 0, "blunt strikes cannot roll deep wounds");
                } else {
                    assert!(observed.abs_diff(expected) <= 180, "blunt={blunt}: {counts:?}");
                }
            }
        }
    }

    #[test]
    fn melee_cut_and_deep_wound_refresh_bleeding_with_stock_healer_ranges() {
        use nec_game::loot::Rng;

        let mut body = BodyHealth::default();
        body.condition.traits.push("base:slowhealer".to_owned());
        let seed = (1..).find(|&seed| Rng::new(seed).below(4) == 0).unwrap();
        for _ in 0..2 {
            weapon_wound(&mut body, Part::Head, true, true, 2, &mut Rng::new(seed));
            let wound = body.part_mut(Part::Head);
            assert!(wound.cut && wound.bleeding);
            assert!((20.0..30.0).contains(&wound.cut_time));
            assert!((14.0..30.0).contains(&wound.bleeding_time));
        }

        body.condition.traits = vec!["base:fasthealer".to_owned()];
        let seed = (1..).find(|&seed| Rng::new(seed).below(6) == 0).unwrap();
        weapon_wound(&mut body, Part::Neck, true, false, 1, &mut Rng::new(seed));
        let wound = body.part_mut(Part::Neck);
        assert!(wound.deep_wounded && wound.bleeding);
        assert!((5.5..7.5).contains(&wound.deep_wound_time));
        assert!((2.8875..5.625).contains(&wound.bleeding_time));
    }

    #[test]
    fn sandbox_calendar_start_preserves_civil_date_across_dawn_and_restart() {
        use nec_game::population::Sandbox;
        let new_game = || Game::new(inventory(Box::new(MemoryStore::new()), fixtures::catalog()));
        for (index, hour) in [7, 9, 12, 14, 17, 21, 0, 2, 5].into_iter().enumerate() {
            let config = Sandbox::parse(&format!(
                "StartYear = 4,\nStartMonth = 2,\nStartDay = 29,\nStartTime = {},", index + 1
            ));
            let mut game = new_game();
            game.load_world_start(&config).unwrap();
            let clock = game.clock();
            assert_eq!((clock.year, clock.month, clock.day), (1996, 1, 28));
            let initial_nights = i32::from(hour == 7);
            let wire = game.network_clock();
            assert_eq!(wire.nights_survived, initial_nights);
            if hour == 7 {
                assert!(wire.time_of_day > 7.0 && wire.time_of_day < 7.00001);
                assert_eq!(wire.last_time_of_day, wire.time_of_day);
            } else {
                assert_eq!(wire.time_of_day, clock.time_of_day);
            }
            assert_eq!((clock.time_of_day, clock.nights_survived), (hour as f32, initial_nights));
            let midnight = game.world_age + f64::from(24 - hour);
            let march = game.clock_at(midnight);
            assert_eq!((march.month, march.day, march.time_of_day), (2, 0, 0.0));
            game.world_age += 24.0;
            game.save_world_age();
            game.load_world_start(&Sandbox::default()).unwrap();
            let next = game.clock();
            assert_eq!((next.year, next.month, next.day, next.nights_survived), (1996, 2, 0, 1 + initial_nights));
            assert_eq!(next.time_of_day, hour as f32);
        }
        let mut game = new_game();
        game.load_world_start(&Sandbox::parse("StartYear=4, StartMonth=2, StartDay=29, StartTime=9,")).unwrap();
        let dawn = game.clock_at(24.1);
        assert_eq!((dawn.day, dawn.nights_survived), (28, 1));
        let mut legacy = new_game();
        legacy.inventory.store_mut().set_meta("clock:start_month", &[12]).unwrap();
        legacy.load_world_start(&Sandbox::default()).unwrap();
        assert_eq!((legacy.clock().year, legacy.clock().month, legacy.clock().day), (1993, 11, 8));
        legacy.inventory.store_mut().set_meta("clock:start_v2", &[4, 2, 29, 1]).unwrap();
        legacy.world_age = 24.25;
        legacy.save_world_age();
        legacy.load_world_start(&Sandbox::default()).unwrap();
        let old = legacy.clock();
        assert_eq!((old.month, old.day, old.nights_survived, old.time_of_day), (2, 0, 1, 7.25));
        legacy.inventory.store_mut().set_meta("clock:start_v2", &[1, 7, 9, 0]).unwrap();
        assert!(legacy.load_world_start(&Sandbox::default()).is_err());
    }

    #[test]
    fn start_month_drives_calendar_and_survives_sandbox_changes() {
        let sandbox = nec_game::population::Sandbox::parse("StartMonth = 1,");
        let new_game = || Game::new(inventory(Box::new(MemoryStore::new()), fixtures::catalog()));
        let mut game = new_game();
        game.load_world_start(&sandbox).unwrap();
        assert_eq!(game.clock().month, 0);
        game.load_world_start(&Default::default()).unwrap();
        game.world_age += 31.0 * 24.0;
        assert_eq!((game.clock().month, game.clock().day), (1, 8));
        let mut legacy = new_game();
        legacy.inventory.store_mut().set_meta(WORLD_AGE_KEY, &2f64.to_be_bytes()).unwrap();
        legacy.load_world_start(&sandbox).unwrap();
        assert_eq!(legacy.clock().month, 6);
    }

    fn inventory(store: Box<dyn Store>, catalog: ItemCatalog) -> Inventory {
        Inventory::new(Box::new(FakeMap), store, catalog, LootTables::default(), 42)
    }

    fn player(game: &mut Game, id: i16, name: &str, position: (f32, f32, f32)) {
        let desc = nec_proto::default_survivor_desc(name, "");
        game.prepare_character(id, name, 0, &[], &desc, &[])
            .unwrap();
        game.player_ready(id, position);
    }

    #[test]
    fn foot_glass_ranges_and_existing_shards_match_body_part_rules() {
        let mut rng = nec_game::loot::Rng::new(72);
        for (healer, low, high) in [("", 15.0, 20.0), ("fasthealer", 11.0, 15.0), ("slowhealer", 20.0, 32.0)] {
            for (severity, scale) in [(1, 0.5), (2, 1.0), (3, 1.5)] {
                let mut body = BodyHealth::default();
                body.condition.traits.push(format!("base:{healer}"));
                for foot in [Part::FootL, Part::FootR] {
                    body.part_mut(foot).bandaged = true;
                    assert!(foot_glass_wound(&mut body, foot, severity, &mut rng));
                    let wound = body.part_mut(foot);
                    assert!(wound.deep_wounded && wound.glass && wound.bleeding && !wound.bandaged);
                    let duration = wound.deep_wound_time;
                    assert!((low * scale..high * scale).contains(&duration));
                    assert!(wound.bleeding_time > 0.0);
                    assert_eq!(wound.health, 100.0);
                    assert!(!foot_glass_wound(&mut body, foot, severity, &mut rng));
                    assert_eq!(body.part_mut(foot).deep_wound_time, duration);
                    body.part_mut(foot).glass = false;
                    assert!(foot_glass_wound(&mut body, foot, severity, &mut rng));
                }
            }
        }
    }

    #[test]
    fn foot_glass_requires_owned_slot_and_committed_damage() {
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(inventory(store, fixtures::catalog()));
        player(&mut game, 1, "walker", (5.0, 5.0, 0.0));
        game.outbox.clear();
        for bad in [&[0, 1][..], &[0], &[0, 0, 0]] {
            game.on_stepped_on_glass(1, bad);
        }
        fail();
        game.on_stepped_on_glass(1, &[0, 0]);
        assert!(!game.bodies[&1].condition.body.parts.iter().any(|p| p.glass));
        assert!(game.outbox.is_empty());
        game.on_stepped_on_glass(1, &[0, 0]);
        assert_eq!(game.bodies[&1].condition.body.parts.iter().filter(|p| p.glass).count(), 1);
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::PlayerDamage && m.target == Target::Player(1)));
    }

    fn heavy_catalog() -> ItemCatalog {
        ItemCatalog::from_scripts(&ScriptCatalog {
            items: ["Sheet", "Pack", "Bottle", "Fruit", "Bandage"]
                .into_iter()
                .map(|name| ScriptName {
                    module: "Base".into(),
                    name: name.into(),
                })
                .collect(),
            item_scripts: vec![
                ItemScript {
                    weight: 2.0,
                    tags: vec!["base:lightwhenattached".into()],
                    ..Default::default()
                },
                ItemScript {
                    kind: "container".into(),
                    weight: 1.0,
                    capacity: 30,
                    ..Default::default()
                },
                ItemScript {
                    weight: 0.5,
                    fluid: Some(nec_game::scripts::FluidScript {
                        capacity: 2.0,
                        name: "Bottle".into(),
                        initial: Some(("Water".into(), 1.5)),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                ItemScript {
                    kind: "food".into(),
                    weight: 1.0,
                    food: nec_game::scripts::FoodScript {
                        hunger_change: -20.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ItemScript {
                    weight: 0.1,
                    can_bandage: true,
                    bandage_power: 4.0,
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
    }

    #[test]
    fn held_item_drop_request_checks_owner_distance_and_deduplicates_both_hands() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        game.inventory.set_ground_enabled(true);
        player(&mut game, 1, "carrier", (10.5, 10.5, 0.0));
        let container = ContainerId::PlayerInventory { player: 1 };
        let item = game.inventory.build_item(0, 100).unwrap();
        game.inventory.insert_item(&container, item).unwrap();
        game.hands.insert(1, (100, 100));
        let packet = |slot: i16, x: i32| {
            let mut out = slot.to_be_bytes().to_vec();
            out.extend(x.to_be_bytes()); out.extend(10i32.to_be_bytes()); out.extend([0, 3]); out
        };
        game.on_drop_held_items(1, &packet(5, 10));
        game.on_drop_held_items(1, &packet(0, 50));
        assert_eq!(game.hands[&1], (100, 100));
        game.on_drop_held_items(1, &packet(0, 10));
        assert_eq!(game.hands[&1], (-1, -1));
        assert!(game.inventory.items_in(&container).unwrap().is_empty());
        let floor = ContainerId::Floor { x: 10, y: 10, z: 0, squares: vec![] };
        assert_eq!(game.inventory.items_in(&floor).unwrap().len(), 1);
        game.on_drop_held_items(1, &packet(0, 10));
        assert_eq!(game.inventory.items_in(&floor).unwrap().len(), 1);
    }

    #[test]
    fn held_item_drop_uses_the_first_supporting_floor_below_the_request() {
        use crate::game::topology::{Form, Object};
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let world = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap().world;
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::MapView(world.clone())),
            Box::new(MemoryStore::new()),
            heavy_catalog(),
            LootTables::default(),
            42,
        ));
        game.inventory.set_ground_enabled(true);
        game.set_world(world.clone());
        let (x, y) = (10642i32, 10260i32);
        let ground = world.square(x, y, 0).unwrap();
        let floor_sprite = ground.sprites.iter().copied().find(|&sprite| world.tiles().is_floor(sprite)).unwrap();
        assert!(world.square(x, y, 1).is_none());
        player(&mut game, 1, "carrier", (x as f32 + 0.5, y as f32 + 0.5, 1.0));
        let inventory = ContainerId::PlayerInventory { player: 1 };
        let floor = |z| ContainerId::Floor { x, y, z, squares: vec![] };
        let mut packet = vec![0, 0];
        packet.extend(x.to_be_bytes());
        packet.extend(y.to_be_bytes());
        packet.extend([1, 1]);
        let item = game.inventory.build_item(0, 100).unwrap();
        game.inventory.insert_item(&inventory, item).unwrap();
        game.hands.insert(1, (100, -1));
        game.on_drop_held_items(1, &packet);
        assert_eq!(game.inventory.items_in(&floor(0)).unwrap()[0].id(), 100);
        assert!(game.inventory.items_in(&floor(1)).unwrap().is_empty());

        game.commit_topology((x, y, 1), vec![Object {
            id: 1,
            name: "Wooden Floor".to_owned(),
            sprite: floor_sprite,
            health: 100,
            max_health: 100,
            form: Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
        }], &[], Vec::new()).unwrap();
        let item = game.inventory.build_item(0, 101).unwrap();
        game.inventory.insert_item(&inventory, item).unwrap();
        game.hands.insert(1, (101, -1));
        let mut built_floor_drop = vec![0, 0];
        built_floor_drop.extend(x.to_be_bytes());
        built_floor_drop.extend(y.to_be_bytes());
        built_floor_drop.extend([1, 1]);
        game.on_drop_held_items(1, &built_floor_drop);
        assert_eq!(game.inventory.items_in(&floor(1)).unwrap()[0].id(), 101);
        let drop = game.outbox.iter().rev().find(|out| out.kind == PacketType::AddItemToMap).unwrap();
        let drop = nec_proto::world_item::AddItemToMap::decode(&drop.payload).unwrap();
        assert_eq!((drop.x, drop.y, drop.z, drop.object_index), (x, y, 1, 1));
        let chunk = game.inventory.floor_items_in_chunk(x.div_euclid(8), y.div_euclid(8));
        let saved = chunk.iter().flat_map(|(_, items)| items).find(|item| item.record.id() == 101).unwrap();
        assert_eq!((drop.object.xoff, drop.object.yoff, drop.object.zoff), saved.offset);
        assert!((0.1..=0.9).contains(&saved.offset.0));
        assert!((0.1..=0.9).contains(&saved.offset.1));
    }

    #[test]
    fn held_item_drop_on_installed_ramps_uses_each_segments_surface() {
        use crate::game::topology::{Form, Object};
        use nec_proto::equip::DropHeldItems;
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let world = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap().world;
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::MapView(world.clone())),
            Box::new(MemoryStore::new()),
            heavy_catalog(),
            LootTables::default(),
            42,
        ));
        game.inventory.set_ground_enabled(true);
        game.set_world(world.clone());
        player(&mut game, 1, "carrier", (10642.5, 10260.5, 1.0));
        let inventory = ContainerId::PlayerInventory { player: 1 };
        // ISBuildRampCursor uses twenty segments per direction with four
        // unused indices between runs. The stock grade is 5% per segment.
        for direction in 0..4 {
            for segment in 0..20 {
                let index = direction * 24 + segment;
                let name = format!("ramps_01_{index}");
                let sprite = world.tiles().sprite_id(&name).unwrap();
                let (x, y) = (10642 + segment, 10260 + direction);
                let id = 100 + index;
                game.commit_topology((x, y, 1), vec![Object {
                    id: 1,
                    name: name.clone(),
                    sprite,
                    health: 100,
                    max_health: 100,
                    form: Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
                }], &[], Vec::new()).unwrap();
                game.positions.insert(1, (x as f32 + 0.5, y as f32 + 0.5, 1.0));
                let item = game.inventory.build_item(0, id).unwrap();
                game.inventory.insert_item(&inventory, item).unwrap();
                game.hands.insert(1, (id, -1));
                let request = DropHeldItems {
                    player: 0, position: (x, y, 1), flags: 1, target: None,
                };
                game.outbox.clear();
                game.on_drop_held_items(1, &request.encode());
                let packet = game.outbox.iter().find(|p| p.kind == PacketType::AddItemToMap).unwrap();
                let drop = nec_proto::world_item::AddItemToMap::decode(&packet.payload).unwrap();
                assert_eq!((drop.x, drop.y, drop.z), (x, y, 1));
                let (dx, dy, dz) = (drop.object.xoff, drop.object.yoff, drop.object.zoff);
                let along = [1.0 - dy, dy, 1.0 - dx, dx][direction as usize];
                let expected = (segment as f32 + along) / 20.0;
                assert!((dz - expected).abs() < 1e-6, "{name}: {dz} != {expected}");
                let chunk = game.inventory.floor_items_in_chunk(x.div_euclid(8), y.div_euclid(8));
                let saved = chunk.iter().flat_map(|(_, items)| items)
                    .find(|item| item.record.id() == id).unwrap();
                assert_eq!(saved.offset, (dx, dy, dz));
            }
        }
    }

    #[test]
    fn light_landing_drops_helmet_at_player_offset_and_keeps_held_item() {
        use crate::game::topology::{Form, Object};
        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: ["TestHelmet", "TestHeldItem"].into_iter().map(|name| ScriptName {
                module: "Base".into(),
                name: name.into(),
            }).collect(),
            item_scripts: vec![
                ItemScript {
                    kind: "clothing".into(),
                    body_location: Some("base:hat".into()),
                    chance_to_fall: 100,
                    ..Default::default()
                },
                ItemScript::default(),
            ],
            ..Default::default()
        });
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let world = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap().world;
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::MapView(world.clone())),
            Box::new(MemoryStore::new()),
            catalog,
            LootTables::default(),
            42,
        ));
        let (x, y) = (10642i32, 10260i32);
        let ground = world.square(x, y, 0).unwrap();
        let floor = ground.sprites.iter().copied().find(|&sprite| world.tiles().is_floor(sprite)).unwrap();
        assert!(world.square(x, y, -1).is_none());
        game.set_world(world);
        game.commit_topology((x, y, -2), vec![Object {
            id: 1,
            name: "Wooden Floor".into(),
            sprite: floor,
            health: 100,
            max_health: 100,
            form: Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
        }], &[], Vec::new()).unwrap();
        let position = (x as f32 + 0.25, y as f32 + 0.75, -1.0);
        player(&mut game, 1, "carrier", position);
        player(&mut game, 2, "observer", (position.0 + 1.0, position.1 + 1.0, 0.0));
        player(&mut game, 3, "distant", (1000.5, 1000.5, 0.0));
        let container = ContainerId::PlayerInventory { player: 1 };
        for (registry, id) in [(0, 100), (1, 101)] {
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&container, item).unwrap();
        }
        game.complete_wear(1, 100).unwrap();
        game.hands.insert(1, (101, -1));
        game.outbox.clear();
        assert!(game.apply_landing(
            1, [position.0, position.1, position.2], nec_game::falling::impact_from_height(0.7), false, None,
        ));
        assert_eq!(game.hands[&1], (101, -1));
        assert!(game.worn_garments[&1].is_empty());
        let drops = game.inventory.floor_items_in_chunk(x.div_euclid(8), y.div_euclid(8));
        let (square, items) = &drops[0];
        assert_eq!(*square, (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, -2));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].record.id(), 100);
        assert_eq!(items[0].offset, (0.25, 0.75, 0.0));
        assert!(!game.outbox.iter().any(|out| matches!(out.kind,
            PacketType::AddItemToMap | PacketType::RemoveInventoryItemFromContainer)));
        let mut expected = vec![0, 0, 1];
        for coordinate in [position.0, position.1, -2.0] {
            expected.extend(coordinate.to_be_bytes());
        }
        let record = items[0].record.as_bytes();
        expected.extend((record.len() as i32).to_be_bytes());
        expected.extend_from_slice(record);
        let mut recipients = Vec::new();
        for drop in game.outbox.iter().filter(|out| out.kind == PacketType::ZombieHelmetFalling) {
            assert_eq!(drop.payload, expected);
            let Target::Player(id) = drop.target else { panic!("helmet event must be targeted") };
            recipients.push(id);
        }
        recipients.sort_unstable();
        assert_eq!(recipients, [1, 2]);
    }

    #[test]
    fn surviving_severe_landing_keeps_the_held_item_and_drops_worn_headgear() {
        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: ["TestHelmet", "TestHeldItem"].into_iter().map(|name| ScriptName {
                module: "Base".into(),
                name: name.into(),
            }).collect(),
            item_scripts: vec![
                ItemScript {
                    kind: "clothing".into(),
                    body_location: Some("base:hat".into()),
                    chance_to_fall: 60,
                    ..Default::default()
                },
                ItemScript::default(),
            ],
            ..Default::default()
        });
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), catalog));
        game.inventory.set_ground_enabled(true);
        player(&mut game, 1, "climber", (10.5, 10.5, 0.0));
        let carried = ContainerId::PlayerInventory { player: 1 };
        for (registry, id) in [(0, 100), (1, 101)] {
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&carried, item).unwrap();
        }
        game.complete_wear(1, 100).unwrap();
        game.hands.insert(1, (101, -1));
        game.outbox.clear();
        let before_visual = game.visuals.get(&1).cloned().unwrap_or_else(nec_proto::player::default_human_visual);
        game.bite_rng = nec_game::loot::Rng::new(2);
        assert!(game.apply_landing(1, [10.5, 10.5, 0.0], nec_game::falling::impact_from_height(2.5), false, None));
        assert!(game.bodies[&1].overall() > 0.0);
        assert_eq!(game.hands[&1], (101, -1));
        assert_eq!(game.inventory.items_in(&carried).unwrap()[0].id(), 101);
        let floor = ContainerId::Floor { x: 10, y: 10, z: 0, squares: vec![] };
        assert_eq!(game.inventory.items_in(&floor).unwrap()[0].id(), 100);
        assert_ne!(game.visuals[&1], before_visual);
        assert_eq!(game.resume_profile(2, "climber", 0).unwrap().visual, game.visuals[&1]);
        assert!(game.outbox.iter().any(|out| out.kind == PacketType::ZombieHelmetFalling));
        assert!(!game.outbox.iter().any(|out| out.kind == PacketType::RemoveInventoryItemFromContainer));
        assert!(!game.outbox.iter().any(|out| out.kind == PacketType::HumanVisual));
    }

    #[test]
    fn hard_landing_knee_wound_publishes_the_stock_player_voice() {
        for (already_scratched, voice) in [
            (false, "PainFromScratch"),
            (true, "PainFromLacerate"),
        ] {
            let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
            player(&mut game, 1, "climber", (10.5, 10.5, 0.0));
            player(&mut game, 2, "observer", (11.5, 10.5, 0.0));
            for part in &mut game.bodies.get_mut(&1).unwrap().condition.body.parts {
                part.scratched = already_scratched;
            }
            game.outbox.clear();
            game.bite_rng = nec_game::loot::Rng::new(4);
            assert!(game.apply_landing(
                1, [10.5, 10.5, 0.0], nec_game::falling::impact_from_height(2.0), false, None,
            ));

            let mut expected = vec![2, 0, 1]; // Player emitter and online ID.
            nec_proto::services::put_utf(&mut expected, voice);
            expected.push(2); // Vocal playback.
            let packets: Vec<_> = game.outbox.iter()
                .filter(|packet| packet.kind == PacketType::PlaySound)
                .collect();
            assert_eq!(packets.len(), 2);
            for target in [Target::Player(1), Target::Player(2)] {
                assert!(packets.iter().any(|packet| packet.target == target && packet.payload == expected));
            }
        }
    }

    #[test]
    fn landing_commits_body_and_dropped_hand_item_before_publication() {
        let (store, fail_next) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(inventory(store, heavy_catalog()));
        game.inventory.set_ground_enabled(true);
        player(&mut game, 1, "carrier", (10.5, 10.5, 0.0));
        player(&mut game, 2, "observer", (11.5, 10.5, 0.0));
        game.remote_players.insert((2, 1));
        let container = ContainerId::PlayerInventory { player: 1 };
        let item = game.inventory.build_item(0, 100).unwrap();
        game.inventory.insert_item(&container, item).unwrap();
        game.hands.insert(1, (100, 100));
        game.bite_rng = nec_game::loot::Rng::new(15);
        let before = game.bodies[&1].clone();
        game.outbox.clear();
        fail_next();
        assert!(!game.apply_landing(1, [10.5, 10.5, 0.0], nec_game::falling::impact_from_height(3.5), false, None));
        assert_eq!(game.bodies[&1], before);
        assert_eq!(game.hands[&1], (100, 100));
        assert!(game.outbox.is_empty());
        assert!(game.apply_landing(1, [10.5, 10.5, 0.0], nec_game::falling::impact_from_height(3.5), false, None));
        let floor = ContainerId::Floor { x: 10, y: 10, z: 0, squares: vec![] };
        assert_eq!(game.inventory.items_in(&floor).unwrap()[0].id(), 100);
        assert!(game.outbox.iter().any(|out| out.kind == PacketType::AddItemToMap));
        assert!(game.outbox.iter().any(|out| out.kind == PacketType::PlayerDamage && out.target == Target::Player(1)));
    }

    #[test]
    fn lethal_landing_saves_and_publishes_four_impact_blood_marks() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        let position = [10.5, 10.5, 0.0];
        player(&mut game, 1, "climber", (10.5, 10.5, 0.0));
        player(&mut game, 2, "observer", (11.5, 10.5, 0.0));
        game.bite_rng = nec_game::loot::Rng::new(15);
        game.outbox.clear();
        assert!(game.apply_landing(1, position, nec_game::falling::impact_from_height(3.5), false, None));
        let blood = game.floor_blood_splats(1, 1);
        assert_eq!(blood.len(), 4);
        assert_eq!(game.outbox.iter().filter(|out| {
            out.kind == PacketType::AddBlood && out.target == Target::Player(2)
        }).count(), 4);
        let damage = game.outbox.iter().position(|out| {
            out.kind == PacketType::PlayerDamage && out.target == Target::Player(1)
        }).unwrap();
        let death = game.outbox.iter().position(|out| {
            out.kind == PacketType::PlayerDeath && out.target == Target::Player(1)
        }).unwrap();
        assert!(damage < death);
    }

    #[test]
    fn heavy_load_mass_distinguishes_loose_and_equipped_bags_and_uses_live_contents() {
        use nec_proto::item::{BagTail, ItemAttachment, ItemContainerData, ItemRecord};
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "carrier", (60.5, 0.5, 0.0));
        let sheet = ItemRecord::fresh(0, 101);
        let bag = |id, reduction, items| {
            ItemRecord::fresh_bag(
                1,
                id,
                &BagTail {
                    container_id: id + 1000,
                    weight_reduction: reduction,
                    contents: ItemContainerData {
                        items,
                        ..ItemContainerData::new("bag", 30)
                    },
                },
            )
        };
        let inner = bag(100, 90, vec![sheet]);
        let outer = bag(102, 50, vec![inner]);
        let bottle = game.inventory.build_item(2, 103).unwrap();
        let fruit = game.inventory.build_item(3, 104).unwrap();
        let mut half = fruit.food().unwrap();
        half.hunger_change = Some(-0.1);
        let fruit = fruit.with_food(&half).unwrap();
        let attached = ItemRecord::fresh(0, 105)
            .with_attachment(&ItemAttachment {
                slot: 1,
                slot_type: "Belt".into(),
                model: "Belt Left".into(),
            })
            .unwrap();
        let container = ContainerId::PlayerInventory { player: 1 };
        for item in [outer, bottle, fruit, attached] {
            game.inventory.insert_item(&container, item).unwrap();
        }
        let weight = |game: &Game, hands: (i32, i32)| {
            game.inventory
                .player_carry_weight(1, |item| item == hands.0 || item == hands.1, 0.3)
        };
        assert!((weight(&game, (-1i32, -1i32)) - 7.1).abs() < 1e-6);
        assert!((weight(&game, (102, 102)) - 4.9).abs() < 1e-6);
        assert!((weight(&game, (105, 105)) - 7.1).abs() < 1e-6);
        game.inventory.remove_item(&container, 103).unwrap();
        assert!((weight(&game, (-1, -1)) - 5.1).abs() < 1e-6);
    }

    #[test]
    fn heavy_load_speeds_follow_the_committed_inventory_for_owner_and_observer() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "carrier", (60.5, 0.5, 0.0));
        player(&mut game, 2, "observer", (61.5, 0.5, 0.0));
        game.remote_players.insert((2, 1));
        let container = ContainerId::PlayerInventory { player: 1 };
        for id in 100..112 {
            let item = game.inventory.build_item(0, id).unwrap();
            game.inventory.insert_item(&container, item).unwrap();
        }
        let assert_speed = |game: &Game, walk: f32| {
            for recipient in [1, 2] {
                let packet = game
                    .outbox
                    .iter()
                    .find(|out| {
                        out.kind == PacketType::PlayerInjuries
                            && out.target == Target::Player(recipient)
                    })
                    .unwrap();
                assert_eq!(&packet.payload[..2], &1i16.to_be_bytes());
                let actual = f32::from_be_bytes(packet.payload[14..18].try_into().unwrap());
                assert!((actual - walk).abs() < 1e-6);
                assert_eq!(packet.ordered_with_profile, recipient == 2);
            }
        };
        game.outbox.clear();
        game.advance_condition(1);
        assert_speed(&game, 0.15725);
        assert_eq!(game.player_carry(1), Some((12, 4)));
        let mut observer_body = game.bodies[&2].condition.body.clone();
        game.outbox.clear();
        for id in 100..112 {
            game.inventory.remove_item(&container, id).unwrap();
        }
        game.advance_condition(2);
        assert_speed(&game, 0.629);
        observer_body.thermal.as_mut().unwrap().remainder_ms += 1;
        assert_eq!(game.bodies[&2].condition.body, observer_body);
    }

    #[test]
    fn thermal_threshold_updates_owner_stats_and_observer_movement() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "cold", (60.5, 0.5, 0.0));
        player(&mut game, 2, "observer", (61.5, 0.5, 0.0));
        game.remote_players.insert((2, 1));
        game.advance_condition(1);
        for (now, temperature, speed) in [(2, 34.0, 0.66), (3, 37.0, 1.0)] {
            game.outbox.clear();
            game.bodies.get_mut(&1).unwrap().condition.stats[nec_proto::health::TEMPERATURE] =
                temperature;
            game.advance_condition(now);
            let stats = game.bodies[&1].condition.player_stats(1);
            assert!(game.outbox.iter().any(|out| {
                out.kind == PacketType::PlayerStats
                    && out.target == Target::Player(1)
                    && out.payload == stats
            }));
            for recipient in [1, 2] {
                let injuries = game
                    .outbox
                    .iter()
                    .find(|out| {
                        out.kind == PacketType::PlayerInjuries
                            && out.target == Target::Player(recipient)
                    })
                    .unwrap();
                let walk = f32::from_be_bytes(injuries.payload[14..18].try_into().unwrap());
                let run = f32::from_be_bytes(injuries.payload[18..22].try_into().unwrap());
                assert!((walk - 0.629 * speed).abs() < 1e-6);
                assert!((run - 0.5015 * speed).abs() < 1e-6);
                assert_eq!(injuries.ordered_with_profile, recipient == 2);
            }
        }
    }

    #[test]
    fn grass_removal_uses_the_stock_unhappiness_multiplier() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "gardener", (60.5, 0.5, 0.0));
        let base = game.thermal_timed_scale(1, "ISRemoveGrass", 1000);
        for (unhappy, scale) in [(20.0, 1.0), (45.0, 1.25), (60.0, 1.5), (80.0, 1.75), (100.0, 2.0)] {
            game.bodies.get_mut(&1).unwrap().condition.stats[nec_proto::health::UNHAPPINESS] = unhappy;
            assert_eq!(game.thermal_timed_scale(1, "ISRemoveGrass", 1000), base * scale);
        }
    }

    #[test]
    fn thermal_timed_actions_combine_cold_hands_with_stock_duration_rules() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "cold", (60.5, 0.5, 0.0));
        let condition = &mut game.bodies.get_mut(&1).unwrap().condition;
        condition.stats[nec_proto::health::UNHAPPINESS] = 45.0;
        condition.stats[nec_proto::health::INTOXICATION] = 30.01;
        for node in &mut condition.body.thermal.as_mut().unwrap().nodes[..6] {
            node.skin = 20.0;
        }
        condition.body.parts[Part::HandL as usize].additional_pain = 45.0;
        assert_eq!(game.thermal_timed_scale(1, "ISOpenCloseWindow", 20), 1.0);
        let expected = 1.25 * 1.5 * 1.006375;
        assert!((game.thermal_timed_scale(1, "ISReadABook", 2000) - expected).abs() < 1e-6);
        assert!((game.thermal_timed_scale(1, "ISResearchRecipe", 2000) - expected).abs() < 1e-6);
        let with_hand_pain = expected * (1.0 + 45.0 / 300.0);
        assert!((game.thermal_timed_scale(1, "ISShovelAction", 2000) - with_hand_pain).abs() < 1e-6);
    }

    #[test]
    fn accelerated_heavy_load_scales_damage_and_back_strain_once_per_roll() {
        use nec_game::loot::Rng;
        for speed in [1.0, 2.0] {
            let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
            player(&mut game, 1, "carrier", (60.5, 0.5, 0.0));
            let container = ContainerId::PlayerInventory { player: 1 };
            for id in 100..112 {
                let item = game.inventory.build_item(0, id).unwrap();
                game.inventory.insert_item(&container, item).unwrap();
            }
            game.load_rng = (0..100)
                .map(Rng::new)
                .find(|rng| rng.clone().below(10) == 0)
                .unwrap();
            game.last_condition_ms = 0;
            game.time_speed = speed;
            game.advance_condition(100);
            let body = &game.bodies[&1];
            let damage = 0.792 * speed as f32;
            assert!((body.overall() - (100.0 - damage)).abs() < 0.0001);
            let strain = damage * 1.25 * game.sandbox.muscle_strain_factor as f32;
            for part in [Part::TorsoUpper, Part::TorsoLower] {
                assert!((body.condition.body.parts[part as usize].stiffness - strain).abs() < 0.0001);
            }
        }
    }

    #[test]
    fn heavy_load_health_settles_only_when_upright_and_retries_a_failed_event_once() {
        let (store, fail_next) =
            fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(inventory(store, heavy_catalog()));
        let position = (60.5, 0.5, 0.0);
        player(&mut game, 1, "carrier", position);
        let container = ContainerId::PlayerInventory { player: 1 };
        for id in 100..112 {
            let item = game.inventory.build_item(0, id).unwrap();
            game.inventory.insert_item(&container, item).unwrap();
        }
        let sitting_packet = |stage: i32| {
            let mut bytes = [position.0, position.1, position.2]
                .into_iter()
                .flat_map(f32::to_be_bytes)
                .collect::<Vec<_>>();
            bytes.extend(1i16.to_be_bytes());
            bytes.push(1);
            let state = b"zombie.ai.states.PlayerSitOnGroundState";
            bytes.extend((state.len() as u16).to_be_bytes());
            bytes.extend(state);
            bytes.push(0);
            bytes.extend([0; 8]);
            bytes.extend(stage.to_be_bytes());
            bytes
        };
        game.on_player_state(1, &sitting_packet(0));
        assert!(matches!(
            game.player_exertion(1, 4).activity,
            Activity::Seated
        ));
        game.advance_condition(1_000);
        assert_eq!(game.bodies[&1].overall(), 100.0);
        game.on_player_state(1, &sitting_packet(2));
        assert!(matches!(
            game.player_exertion(1, 4).activity,
            Activity::Rest
        ));

        use nec_game::loot::Rng;
        game.load_rng = (0..100)
            .map(Rng::new)
            .find(|rng| rng.clone().below(10) == 0)
            .unwrap();
        fail_next();
        game.advance_condition(1_100);
        assert_eq!(game.bodies[&1].overall(), 100.0);
        assert_eq!(game.pending_load_injuries[&1].len(), 1);
        game.advance_condition(1_101);
        assert!((game.bodies[&1].overall() - 99.208).abs() < 0.0001);
        assert!(!game.pending_load_injuries.contains_key(&1));
        let retained = game.bodies[&1].condition.body.clone();
        let record = game
            .inventory
            .store()
            .get(&Inventory::player_profile_key("carrier", 0))
            .unwrap();
        assert_eq!(
            SavedProfile::decode(&record).unwrap().condition.body,
            retained
        );
        game.session_gone(1);
        assert_eq!(
            game.resume_profile(2, "carrier", 0).unwrap().condition.body,
            retained
        );
        assert!(!game.player_seating.contains_key(&2));
    }

    #[test]
    fn dedicated_sleep_motion_and_wake_divide_elapsed_at_the_accepted_boundary() {
        use nec_proto::health::{ENDURANCE, FATIGUE};
        use nec_proto::zombie::PlayerPosition;
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.set_health_rules(nec_game::condition::Rules::load(&media));
        let position = (60.5, 0.5, 0.0);
        player(&mut game, 10, "sleeper", position);
        player(&mut game, 20, "observer", (61.5, 0.5, 0.0));
        game.set_relevant_range(10, 19);
        game.set_relevant_range(20, 19);
        let motion = |flags: i16| {
            let mut packet = vec![0, 0, 0]; // local slot 0, ordinary prediction
            for coordinate in [position.0, position.1, position.2].repeat(2) {
                packet.extend(coordinate.to_be_bytes());
            }
            packet.push(0); // distance
            packet.extend(flags.to_be_bytes());
            packet.extend([0, 0, 0xff, 0xff]); // animation variables, disconnect, vehicle
            packet
        };
        let send_sleep = |game: &mut Game| {
            game.on_player_motion(
                PacketType::PlayerUpdateUnreliable,
                10,
                &motion(PlayerPosition::ASLEEP),
            );
        };
        let is_asleep =
            |game: &Game| matches!(game.player_exertion(10, 0).activity, Activity::Asleep);
        let fatigue = |game: &Game| game.bodies[&10].condition.stats[FATIGUE];
        game.bodies.get_mut(&10).unwrap().condition.stats[FATIGUE] = 0.65;
        send_sleep(&mut game);
        assert!(!is_asleep(&game));
        assert_eq!(
            PlayerPosition::movement_flags(&game.latest_player_motion[&10]).unwrap(),
            0
        );
        game.advance_condition(1_000);
        let one_update = 0.0000345 * 0.3 * REFERENCE_UPDATE_MULTIPLIER
            * (30.0 / game.sandbox.minutes_per_day()) as f32;
        assert!((fatigue(&game) - one_update).abs() < 1e-6);
        game.setup_m7_options("SleepAllowed=true\nSleepNeeded=false", None, None)
            .unwrap();
        send_sleep(&mut game);
        assert!(is_asleep(&game));
        game.bodies.get_mut(&10).unwrap().condition.stats[FATIGUE] = 0.40;
        game.advance_condition(2_000);
        assert_eq!(fatigue(&game), 0.0);
        game.on_wake_up_player(10, &0i16.to_be_bytes());
        game.setup_m7_options("SleepAllowed=true\nSleepNeeded=true", None, None)
            .unwrap();
        for id in [10, 20] {
            let stats = &mut game.bodies.get_mut(&id).unwrap().condition.stats;
            stats[FATIGUE] = 0.65;
            stats[ENDURANCE] = 0.15;
        }

        game.advance_condition(12_000);
        assert!(fatigue(&game) > 0.65);
        let awake_fatigue = fatigue(&game);
        let awake_endurance = game.bodies[&10].condition.stats[ENDURANCE];
        let age = game.world_age;
        game.outbox.clear();
        send_sleep(&mut game);
        assert!(is_asleep(&game));
        assert_eq!(fatigue(&game), awake_fatigue);
        assert!(game.outbox.iter().any(|packet| {
            packet.kind == PacketType::PlayerUpdateReliable
                && packet.target == Target::Player(20)
                && PlayerPosition::decode_update_with_flags(&packet.payload).is_ok_and(
                    |(position, flags)| position.player == 10 && flags == PlayerPosition::ASLEEP,
                )
        }));
        game.on_wake_up_player(20, &10i16.to_be_bytes());
        game.on_wake_up_player(20, &0i16.to_be_bytes());
        game.on_wake_up_player(10, &10i16.to_be_bytes());
        assert!(is_asleep(&game));
        game.advance_condition(22_000);
        assert!((game.world_age - age - 24.0 * 10.0 / 5_400.0).abs() < 1e-9);
        assert!((fatigue(&game) - (awake_fatigue - 0.14 * 24.0 * 10.0 / 5_400.0)).abs() < 1e-6);
        assert!(game.bodies[&10].condition.stats[ENDURANCE] > awake_endurance);
        assert!(game.bodies[&20].condition.stats[FATIGUE] > awake_fatigue);

        game.outbox.clear();
        let asleep_fatigue = fatigue(&game);
        game.on_wake_up_player(10, &0i16.to_be_bytes());
        game.on_wake_up_player(10, &0i16.to_be_bytes());
        assert!(!is_asleep(&game));
        assert_eq!(fatigue(&game), asleep_fatigue);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::OthersOfPlayer(10));
        assert_eq!(game.outbox[0].kind, PacketType::WakeUpPlayer);
        assert_eq!(game.outbox[0].payload, 10i16.to_be_bytes());
        game.advance_condition(32_000);
        assert!(fatigue(&game) > asleep_fatigue);

        // bedpl: reliable awake motion and the local-slot wake request
        // arrived together. Stock sent one remote wake before the motion.
        send_sleep(&mut game);
        game.outbox.clear();
        game.on_player_motion(PacketType::PlayerUpdateReliable, 10, &motion(0));
        game.on_wake_up_player(10, &0i16.to_be_bytes());
        game.on_player_motion(PacketType::PlayerUpdateUnreliable, 10, &motion(0));
        assert!(!is_asleep(&game));
        let wake = game.outbox.iter().position(|p| p.kind == PacketType::WakeUpPlayer).unwrap();
        let update = game.outbox.iter().position(|p| p.kind == PacketType::PlayerUpdateReliable).unwrap();
        assert!(wake < update);
        assert_eq!(game.outbox[wake].target, Target::OthersOfPlayer(10));
        assert_eq!(game.outbox[wake].payload, 10i16.to_be_bytes());
        assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::WakeUpPlayer).count(), 1);

        send_sleep(&mut game);
        game.on_player_motion(
            PacketType::PlayerUpdateReliable,
            10,
            &motion(PlayerPosition::ASLEEP | PlayerPosition::DEFERRED_MOVEMENT),
        );
        assert!(!is_asleep(&game));
        send_sleep(&mut game);
        game.outbox.clear();
        let enabled = game.health_rules.clone();
        let mut disabled = enabled.clone();
        disabled.sleep_allowed = false;
        game.set_health_rules(disabled);
        assert!(game.outbox.is_empty());
        assert!(is_asleep(&game));
        send_sleep(&mut game);
        assert!(is_asleep(&game));
        assert_eq!(
            PlayerPosition::movement_flags(&game.latest_player_motion[&10]).unwrap(),
            PlayerPosition::ASLEEP
        );
        assert!(!game.outbox.iter().any(|p| p.kind == PacketType::WakeUpPlayer));
        game.on_wake_up_player(10, &0i16.to_be_bytes());
        assert!(!is_asleep(&game));
        send_sleep(&mut game);
        assert!(!is_asleep(&game));
        game.set_health_rules(enabled);

        send_sleep(&mut game);
        game.outbox.clear();
        game.teleport_service_player(10, position);
        assert!(!is_asleep(&game));
        assert!(game.outbox.iter().any(|packet| {
            packet.kind == PacketType::WakeUpPlayer
                && packet.target == Target::Near
                && packet.payload == 10i16.to_be_bytes()
        }));
        send_sleep(&mut game);
        game.session_gone(10);
        assert!(!game.latest_player_motion.contains_key(&10));
        game.health_rules.sleep_allowed = false;
        let saved = game.resume_profile(30, "sleeper", 0).unwrap().condition;
        assert!(saved.asleep);
        game.health_rules.sleep_allowed = true;
        game.advance_condition(92_000);
        let resumed = game.resume_profile(30, "sleeper", 0).unwrap();
        assert!(resumed.condition.asleep);
        assert_eq!(resumed.condition.stats[FATIGUE], saved.stats[FATIGUE]);
        assert!(game.player_ready(30, resumed.position));
        assert!(matches!(game.player_exertion(30, 0).activity, Activity::Asleep));
        game.advance_condition(102_000);
        assert!(game.bodies[&30].condition.stats[FATIGUE] < saved.stats[FATIGUE]);
        game.on_wake_up_player(30, &0i16.to_be_bytes());
        assert!(!game.bodies[&30].condition.asleep);
    }

    #[test]
    fn dedicated_sleep_fast_forward_starts_and_stops_with_the_last_living_sleeper() {
        use nec_proto::health::FATIGUE;
        use nec_proto::zombie::PlayerPosition;

        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        game.setup_m7_options(
            "SleepAllowed=true\nSleepNeeded=true\nFastForwardMultiplier=12.5",
            None,
            None,
        )
        .unwrap();
        let position = (60.5_f32, 0.5_f32, 0.0_f32);
        let mut motion = vec![0, 0, 0]; // slot 0, ordinary prediction
        for coordinate in [position.0, position.1, position.2].repeat(2) {
            motion.extend(coordinate.to_be_bytes());
        }
        motion.push(0);
        motion.extend(PlayerPosition::ASLEEP.to_be_bytes());
        motion.extend([0, 0, 0xff, 0xff]);
        assert!(!game.all_living_players_asleep());
        for (id, name) in [(10, "sleeper"), (20, "peer")] {
            player(&mut game, id, name, position);
            game.bodies.get_mut(&id).unwrap().condition.stats[FATIGUE] = 0.65;
        }

        let start = game.world_age;
        let sleep = |game: &mut Game, id| {
            game.on_player_motion(PacketType::PlayerUpdateReliable, id, &motion);
        };
        let sync = |game: &Game, fast| {
            let clock = game.clock();
            let expected =
                nec_proto::join::encode_sync_clock(fast, clock.time_of_day, clock.nights_survived);
            for id in [10, 20] {
                assert!(game.outbox.iter().any(|packet| {
                    packet.kind == PacketType::SyncClock
                        && packet.target == Target::Player(id)
                        && packet.payload == expected
                }));
            }
        };
        sleep(&mut game, 10);
        game.advance_condition(1_000);
        let ordinary_hour_step = 24.0 / 5_400.0;
        assert!((game.world_age - start - ordinary_hour_step).abs() < 1e-9);
        assert!(!game.clock_fast_forward);

        sleep(&mut game, 20);
        game.outbox.clear();
        game.advance_condition(2_000);
        let fast_hour_step = (24.0 / 1_800.0) * 12.5;
        assert!((game.world_age - start - ordinary_hour_step - fast_hour_step).abs() < 1e-9);
        assert!(
            (game.bodies[&20].condition.stats[FATIGUE] - (0.65 - fast_hour_step as f32 * 0.14))
                .abs()
                < 0.001
        );
        sync(&game, true);

        game.on_wake_up_player(20, &0i16.to_be_bytes());
        game.outbox.clear();
        game.advance_condition(3_000);
        assert!((game.world_age - start - fast_hour_step - 2.0 * ordinary_hour_step).abs() < 1e-9);
        // One normal second on either side of one sleeping second at the stock scale.
        let expected_drying_seconds = 24.0 * (2.0 + 12.5 / (30.0 / 90.0));
        assert!((game.drying_clock - expected_drying_seconds).abs() < 1e-9);
        sync(&game, false);

        game.dead.insert(20);
        assert!(game.all_living_players_asleep());
        let enabled = game.health_rules.clone();
        let mut disabled = enabled.clone();
        disabled.sleep_allowed = false;
        game.set_health_rules(disabled);
        assert!(!game.all_living_players_asleep());
        let before = game.world_age;
        game.advance_condition(4_000);
        assert!((game.world_age - before - ordinary_hour_step).abs() < 1e-9);
        assert!(game.bodies[&10].condition.asleep);
        game.set_health_rules(enabled);
        assert!(game.all_living_players_asleep());
        game.session_gone(10);
        assert!(!game.all_living_players_asleep());
    }

    #[test]
    fn sleep_departure_keeps_only_connected_sleepers_on_the_accelerated_clock() {
        use nec_proto::health::FATIGUE;
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        game.setup_m7_options(
            "SleepAllowed=true\nSleepNeeded=true\nFastForwardMultiplier=12.5\nPauseEmpty=true",
            None,
            None,
        )
        .unwrap();
        let position = (60.5, 0.5, 0.0);
        for (id, name) in [(10, "first"), (20, "second")] {
            player(&mut game, id, name, position);
            let condition = &mut game.bodies.get_mut(&id).unwrap().condition;
            condition.stats[FATIGUE] = 0.8;
            condition.asleep = true;
        }
        game.advance_condition(1_000);
        assert!(game.clock_fast_forward);
        let start = game.world_age;
        let saved = game.bodies[&10].condition.stats[FATIGUE];
        game.session_gone(10);
        game.outbox.clear();
        game.advance_condition(2_000);
        assert!(game.clock_fast_forward);
        assert!((game.world_age - start - 24.0 * 12.5 / 1800.0).abs() < 1e-9);
        assert!(game.bodies[&20].condition.stats[FATIGUE] < saved);
        let clocks = game.outbox.iter()
            .filter(|message| message.kind == PacketType::SyncClock)
            .map(|message| &message.target)
            .collect::<Vec<_>>();
        assert_eq!(clocks, [&Target::Player(20)]);
        game.session_gone(20);
        let empty = game.world_age;
        game.advance_condition(62_000);
        assert_eq!(game.world_age, empty);
        assert!(!game.clock_fast_forward);
        let returned = game.resume_profile(30, "first", 0).unwrap();
        assert!(returned.condition.asleep);
        assert_eq!(returned.condition.stats[FATIGUE], saved);
        assert!(game.player_ready(30, returned.position));
        game.outbox.clear();
        game.advance_condition(62_025);
        assert!(game.clock_fast_forward);
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::SyncClock && message.target == Target::Player(30)
                && message.payload.first() == Some(&1)
        }));
        game.on_wake_up_player(30, &0i16.to_be_bytes());
        game.advance_condition(62_050);
        assert!(!game.clock_fast_forward);
    }

    #[test]
    fn climb_calories_follow_replicated_movement_during_wall_and_vertical_states() {
        use crate::game::{ActiveClimb, ActiveClimbKind};
        use nec_proto::player_state::{ClimbEdge, VerticalClimb};
        use nec_proto::zombie::PlayerPosition;
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "climber", (100.5, 100.5, 0.0));
        game.sandbox.nutrition = true;
        game.sandbox.day_length = 4;
        game.bodies.get_mut(&1).unwrap().condition.nutrition = [0.0, 0.0, 0.0, 0.0, 80.0];
        let mut now = game.last_condition_ms;
        let mut segment = |game: &mut Game, milliseconds: u64, moving: bool| {
            let mut motion = vec![0, 0, 0];
            for value in [100.5_f32, 100.5, 0.0].repeat(2) {
                motion.extend(value.to_be_bytes());
            }
            motion.push(0);
            let flags = if moving { PlayerPosition::DEFERRED_MOVEMENT } else { 0 };
            motion.extend(flags.to_be_bytes());
            motion.extend([0, 0, 0xff, 0xff]);
            game.latest_player_motion.insert(1, motion);
            let before = game.bodies[&1].condition.nutrition;
            now += milliseconds;
            game.advance_condition(now);
            let after = game.bodies[&1].condition.nutrition;
            let seconds = milliseconds as f32 * 16.0 / 1000.0;
            let thermal = game.bodies[&1].condition.body.thermal.as_ref();
            let energy = nec_game::thermal::needs(thermal).energy as f32;
            let rate = if moving { 0.13 * 0.6 } else { 0.016 * energy };
            let cost = rate * seconds * (before[4] / 80.0);
            assert!((before[0] - after[0] - cost).abs() < 0.00001,
                "{milliseconds}ms moving={moving} expected {cost}, {before:?} -> {after:?}");
            assert!((before[3] - after[3] - 0.0035 * seconds).abs() < 0.00001);
        };
        // wall-success and tall-wall-struggle-retry both have two short
        // moving intervals. A failed crossing shortens the second one.
        let edge = ClimbEdge { start: [100, 100], end: [100, 101], z: 0 };
        for last in [400, 200] {
            game.active_climbs.insert(1, ActiveClimb {
                kind: ActiveClimbKind::Edge { edge, wall: true },
                enter: Vec::new(),
            });
            for (ms, moving) in [(300, false), (400, true), (1400, false), (last, true), (300, false)] {
                segment(&mut game, ms, moving);
            }
        }
        for direction in [VerticalClimb::Up, VerticalClimb::Down] {
            game.active_climbs.insert(1, ActiveClimb {
                kind: ActiveClimbKind::Vertical(direction),
                enter: Vec::new(),
            });
            segment(&mut game, 2670, false);
        }
        game.active_climbs.remove(&1);
        segment(&mut game, 1000, false);
    }

    #[test]
    fn vertical_climb_strain_and_recovery_follow_time_speed() {
        use crate::game::{ActiveClimb, ActiveClimbKind};
        use nec_proto::player_state::VerticalClimb;
        for speed in [0.0, 1.0, 2.0, 5.0] {
            for (direction, rate) in [(VerticalClimb::Up, 0.84), (VerticalClimb::Down, 0.294)] {
                let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
                player(&mut game, 1, "climber", (100.0, 100.0, 0.0));
                game.time_speed = speed;
                game.active_climbs.insert(1, ActiveClimb {
                    kind: ActiveClimbKind::Vertical(direction),
                    enter: vec![],
                });
                game.last_condition_ms = 0;
                let stiffness = |g: &Game| g.bodies[&1].condition.body.parts[Part::HandL as usize].stiffness;
                game.advance_condition(1_000);
                let peak = stiffness(&game);
                assert!((peak - rate * speed as f32).abs() < 0.0001, "{direction:?} at {speed}: {peak}");
                game.active_climbs.remove(&1);
                game.advance_condition(2_000);
                assert!((stiffness(&game) - (peak - 0.096 * speed as f32)).abs() < 0.0001);
            }
        }
    }

    #[test]
    fn vertical_climb_strain_stops_when_the_state_ends() {
        use crate::game::{ActiveClimb, ActiveClimbKind};
        use nec_proto::player_state::VerticalClimb;
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "climber", (100.0, 100.0, 0.0));
        game.active_climbs.insert(
            1,
            ActiveClimb {
                kind: ActiveClimbKind::Vertical(VerticalClimb::Up),
                enter: vec![],
            },
        );
        game.last_condition_ms = 0;
        game.advance_condition(1_000);
        let strained = game.bodies[&1].condition.body.parts[Part::HandL as usize].stiffness;
        assert!((strained - 0.84).abs() < 0.0001);
        for part in [
            Part::HandR,
            Part::ForeArmL,
            Part::ForeArmR,
            Part::UpperArmL,
            Part::UpperArmR,
        ] {
            assert!(
                (game.bodies[&1].condition.body.parts[part as usize].stiffness - strained).abs()
                    < 0.0001
            );
        }
        game.active_climbs.remove(&1);
        game.advance_condition(2_000);
        assert!(game.bodies[&1].condition.body.parts[Part::HandL as usize].stiffness <= strained);
    }

    #[test]
    fn loaded_descent_uses_stock_direction_and_load_multipliers() {
        use crate::game::{ActiveClimb, ActiveClimbKind};
        use nec_proto::{item::ItemRecord, player_state::VerticalClimb};
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "climber", (100.0, 100.0, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        for id in 1..=20 {
            game.inventory
                .insert_item(&root, ItemRecord::fresh(0, id))
                .unwrap();
        }
        assert_eq!(game.player_carry_sample(1).unwrap().1, 4);
        game.active_climbs.insert(
            1,
            ActiveClimb {
                kind: ActiveClimbKind::Vertical(VerticalClimb::Down),
                enter: vec![],
            },
        );
        game.last_condition_ms = 0;
        game.advance_condition(1_000);
        let strained = game.bodies[&1].condition.body.parts[Part::HandL as usize].stiffness;
        assert!((strained - 1.47).abs() < 0.0001);
    }

    #[test]
    fn overlapping_health_changes_follow_stock_part_samples_and_survive_rejoin() {
        use nec_game::body_damage::Part;

        // Stock BodyPart.AddDamage samples, repeated on each of the 17 wire slots.
        for part in Part::ALL {
            let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
            let position = (60.5, 0.5, 0.0);
            player(&mut game, 1, "runner", position);
            player(&mut game, 2, "observer", position);
            assert_eq!(game.bodies[&1].part(part), 100.0);
            for (loss, expected) in [(6.25, 93.75), (11.5, 82.25)] {
                let mut body = game.bodies[&1].clone();
                body.add_damage(part, loss);
                let record = game.profile_write_with_visual(1, &body, (-1, -1), None).unwrap();
                game.inventory.store_mut().commit(&[record]).unwrap();
                game.bodies.insert(1, body);
                assert_eq!(game.bodies[&1].part(part), expected);
            }
            game.session_gone(1);
            let mut resumed = Game::new(game.inventory);
            resumed.resume_profile(3, "runner", 0).unwrap();
            resumed.player_ready(3, position);
            let body = resumed.bodies.get_mut(&3).unwrap();
            for slot in Part::ALL {
                assert_eq!(body.part(slot), if slot == part { 82.25 } else { 100.0 });
            }
            body.add_damage(part, 90.0);
            assert_eq!(body.part(part), 0.0);
            resumed.resume_profile(4, "observer", 0).unwrap();
            resumed.player_ready(4, position);
            assert_eq!(resumed.bodies[&4].overall(), 100.0);
        }
    }

    #[test]
    fn thermal_steps_align_with_damage_publication_after_rejoin() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "runner", (60.5, 0.0, 0.0));
        let thermal = game.bodies.get_mut(&1).unwrap().condition.body.thermal.as_mut().unwrap();
        thermal.remainder_ms = 25;
        thermal.metabolic_rate = 5.0;
        game.last_condition_ms = 1_037;
        game.start_thermal_clock(1, 1_037);
        let mut expected = 5.0f32;
        for (now, steps) in [(2_007, 10), (4_002, 20), (6_012, 20)] {
            game.advance_condition(now);
            for _ in 0..steps {
                expected += (1.5 - expected) * (0.0004 * 4.8);
            }
            let state = game.bodies[&1].condition.body.thermal.as_ref().unwrap();
            assert!((state.metabolic_rate - expected).abs() < 1e-5);
            assert_eq!(u64::from(state.remainder_ms), now % 100);
        }
    }

    #[test]
    fn teleport_refreshes_owner_injuries_without_changing_the_periodic_schedule() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "runner", (60.5, 0.0, 0.0));
        player(&mut game, 2, "observer", (61.5, 0.0, 0.0));
        let deadlines = [500, 1_000, 2_000];
        game.health_sync.insert(1, deadlines);
        game.outbox.clear();
        assert!(game.teleport_service_player(1, (65.5, 0.0, 0.0)));
        let updates: Vec<_> = game.outbox.iter()
            .filter(|m| matches!(m.kind, PacketType::Teleport | PacketType::PlayerInjuries))
            .map(|m| (m.kind, m.target))
            .collect();
        assert_eq!(updates, [
            (PacketType::Teleport, Target::Player(1)),
            (PacketType::PlayerInjuries, Target::Player(1)),
        ]);
        assert_eq!(game.health_sync[&1], deadlines);
    }

    #[test]
    fn extended_sync_spreads_periodic_packets_without_extending_any_interval() {
        for now in [0, 49, 50, 1_999, 13_109, 80_123] {
            let mut buckets = [0u32; 40];
            for slot in 0..1_000 {
                let deadlines = extended_sync_deadlines(slot, now);
                let [health, stats, damage] = deadlines;
                assert_eq!(health % 500, damage % 500);
                assert_eq!(stats % 1_000, damage % 1_000);
                for (due, period) in deadlines.into_iter().zip([500, 1_000, 2_000]) {
                    assert!(due > now && due <= now + period);
                }
                buckets[(damage % 2_000 / 50) as usize] += 1;
            }
            assert_eq!(buckets, [25; 40]);
        }
    }

    #[test]
    fn periodic_health_packets_keep_their_phase_across_late_ticks_and_joins() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "runner", (60.5, 0.0, 0.0));
        game.health_sync.insert(1, [500, 1_000, 2_000]);
        game.tick_condition_sync(508);
        game.tick_condition_sync(1_006);
        game.tick_condition_sync(1_505);
        game.outbox.clear();
        game.tick_condition_sync(2_007);
        let owner_packets: Vec<_> = game
            .outbox
            .iter()
            .filter(|packet| packet.target == Target::Player(1))
            .map(|packet| packet.kind)
            .collect();
        assert_eq!(
            owner_packets,
            [
                PacketType::PlayerInjuries,
                PacketType::PlayerDamage,
                PacketType::PlayerStats,
                PacketType::PlayerEffects,
                PacketType::PlayerXp,
                PacketType::PlayerHealth,
            ]
        );
        player(&mut game, 2, "observer", (61.5, 0.0, 0.0));
        for id in [1, 2] {
            assert_eq!(game.health_sync[&id], [2_500, 3_000, 4_000]);
        }
        game.outbox.clear();
        game.tick_condition_sync(3_999);
        assert!(!game.outbox.iter().any(|p| p.kind == PacketType::PlayerDamage));
        game.tick_condition_sync(4_000);
        assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::PlayerDamage).count(), 2);
        game.tick_condition_sync(12_001);
        for id in [1, 2] {
            assert_eq!(game.health_sync[&id], [12_501, 13_001, 14_001]);
        }
    }

    #[test]
    fn panic_recovery_immediately_publishes_new_stats_and_movement_to_both_clients() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "runner", (60.5, 0.0, 0.0));
        player(&mut game, 2, "observer", (61.5, 0.0, 0.0));
        game.remote_players.insert((2, 1));
        game.health_sync.insert(1, [0; 3]);
        let condition = &mut game.bodies.get_mut(&1).unwrap().condition;
        condition.traits.push("base:adrenalinejunkie".into());
        condition.stats[nec_proto::health::PANIC] = 65.5;
        game.tick_condition_sync(0);
        let boosted = game.movement_speeds(1, 0);

        game.outbox.clear();
        game.advance_condition(1_000);
        let normal = game.movement_speeds(1, 0);
        assert!(normal[3] < boosted[3] && normal[4] < boosted[4]);
        for recipient in [1, 2] {
            assert!(game.outbox.iter().any(|packet| {
                packet.kind == PacketType::PlayerInjuries
                    && packet.target == Target::Player(recipient)
                    && packet.payload == injuries(1, normal)
            }));
        }
        assert!(game.outbox.iter().any(|packet| {
            packet.kind == PacketType::PlayerStats
                && packet.target == Target::Player(1)
                && packet.payload == game.bodies[&1].condition.player_stats(1)
        }));

        game.outbox.clear();
        game.tick_condition_sync(2_000);
        assert!(!game.outbox.iter().any(|packet| {
            packet.kind == PacketType::PlayerInjuries
                && packet.target == Target::Player(2)
                && packet.payload.starts_with(&1i16.to_be_bytes())
        }));
    }

    #[test]
    fn clothing_discomfort_counts_worn_gear_except_for_desensitized_players() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), catalog));
        player(&mut game, 1, "carrier", (60.5, 0.0, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        for (id, name) in [(100, "Base.Hat_CrashHelmetFULL"), (101, "Base.Bag_ChestRig_Tarp")] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
        }
        let discomfort = |game: &Game| game.player_exertion(1, 3).clothing_discomfort;
        game.sandbox.discomfort_factor = 0.8;
        assert_eq!(discomfort(&game), 0.0);
        game.complete_wear(1, 100).unwrap();
        assert!((discomfort(&game) - 0.28).abs() < 1e-6);
        game.complete_wear(1, 101).unwrap();
        assert!((discomfort(&game) - 0.33).abs() < 1e-6);
        game.sandbox.discomfort_factor = 0.0;
        assert_eq!(discomfort(&game), 0.05);
        game.sandbox.discomfort_factor = 1.0;
        assert!((discomfort(&game) - 0.40).abs() < 1e-6);
        game.bodies.get_mut(&1).unwrap().condition.traits = vec!["base:desensitized".into()];
        assert_eq!(discomfort(&game), 0.0);
        assert_eq!(game.player_exertion(1, 3).load, 3);
    }

    #[test]
    fn worn_bag_fullness_updates_movement_without_a_heavy_load_change() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), catalog));
        player(&mut game, 1, "carrier", (60.5, 0.0, 0.0));
        player(&mut game, 2, "observer", (61.5, 0.0, 0.0));
        game.remote_players.insert((2, 1));
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.Bag_GolfBag").unwrap();
        let bag = game.inventory.build_item(registry, 100).unwrap();
        game.inventory.insert_item(&root, bag).unwrap();
        game.complete_wear(1, 100).unwrap();
        assert!((game.bag_speed_modifier(1) + 0.05).abs() < 1e-6);
        let empty = game.movement_speeds(1, 0);
        let registry = game.inventory.catalog().lookup("Base.Log").unwrap();
        let log = game.inventory.build_item(registry, 101).unwrap();
        game.inventory
            .insert_item(
                &ContainerId::InventoryContainer {
                    player: 1,
                    world_item_id: 100,
                },
                log,
            )
            .unwrap();
        game.outbox.clear();
        game.sync_carry_change(1);
        assert_eq!(game.reported_carry[&1], (12, 0));
        assert!((game.bag_speed_modifier(1) + 0.0625).abs() < 1e-6);
        let filled = game.movement_speeds(1, 0);
        assert!(filled[3] < empty[3] && filled[4] < empty[4]);
        for recipient in [1, 2] {
            assert!(game.outbox.iter().any(|packet| {
                packet.kind == PacketType::PlayerInjuries
                    && packet.target == Target::Player(recipient)
                    && packet.payload == injuries(1, filled)
            }));
        }
        for (trait_id, capacity) in [("base:organized", 23.0), ("base:disorganized", 12.0)] {
            game.bodies.get_mut(&1).unwrap().condition.traits = vec![trait_id.into()];
            let expected = -0.05 * (1.0 + 9.0 / capacity / 2.0);
            assert!((game.bag_speed_modifier(1) - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn movement_uses_the_worn_shoe_condition() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
        let catalog = ItemCatalog::from_scripts(&scripts);
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), catalog));
        player(&mut game, 1, "walker", (60.5, 0.0, 0.0));
        player(&mut game, 2, "observer", (61.5, 0.0, 0.0));
        game.remote_players.insert((2, 1));
        let barefoot = game.movement_speeds(1, 0);
        assert!((barefoot[3] - 0.629).abs() < 1e-6);
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.Shoes_ArmyBoots").unwrap();
        let boot = game.inventory.build_item(registry, 100).unwrap();
        game.inventory.insert_item(&root, boot).unwrap();
        game.outbox.clear();
        game.complete_wear(1, 100).unwrap();
        let shod = game.movement_speeds(1, 0);
        assert!((shod[3] - 0.8).abs() < 1e-6);
        assert!(shod[4] > barefoot[4]);
        for recipient in [1, 2] {
            assert!(game.outbox.iter().any(|packet| {
                packet.kind == PacketType::PlayerInjuries
                    && packet.target == Target::Player(recipient)
                    && packet.payload == injuries(1, shod)
            }));
        }

        let mut boot = game.inventory.remove_item(&root, 100).unwrap();
        boot.set_condition(0).unwrap();
        game.inventory.insert_item(&root, boot).unwrap();
        assert_eq!(game.movement_speeds(1, 0), barefoot);
    }

    #[test]
    fn adrenaline_junkie_boosts_loaded_movement_at_high_and_maximum_panic() {
        use nec_proto::health::PANIC;

        let mut body = BodyHealth::default();
        body.condition.stats[PANIC] = 100.0;
        let walk_and_run = |body: &BodyHealth| {
            let [_, _, _, walk, run] = injury_speeds(body, 2, 1.0, 0.0, 0.0);
            [walk, run]
        };
        let base = walk_and_run(&body);
        body.condition.traits.push("base:adrenalinejunkie".into());
        for (panic, bonus) in [
            (65.0, 0.0),
            (65.01, 0.20),
            (80.0, 0.20),
            (80.01, 0.25),
            (30.0, 0.0),
        ] {
            body.condition.stats[PANIC] = panic;
            for (speed, normal) in walk_and_run(&body).into_iter().zip(base) {
                assert!((speed - normal - bonus).abs() < 1e-6);
            }
        }
        body.condition.stats[PANIC] = 100.0;
        assert_eq!(injury_speeds(&body, 0, 1.0, 0.0, 0.0)[3], 1.0);
    }

    #[test]
    fn upper_body_wounds_and_left_thigh_pain_reduce_base_movement_speed() {
        let mut body = BodyHealth::default();
        body.part_mut(Part::TorsoUpper).cut_time = 5.0;
        let neck = body.part_mut(Part::Neck);
        neck.scratched = true;
        neck.bandaged = true;
        body.part_mut(Part::UpperLegR).additional_pain = 50.0;
        let leg = body.part_mut(Part::UpperLegL);
        leg.additional_pain = 20.0;
        leg.stiffness = 35.0;

        let [_, _, limp, walk, run] = injury_speeds(&body, 0, 1.0, 0.0, 0.0);
        assert_eq!(limp, 0.0);
        assert!((walk - 0.55).abs() < 1e-6);
        assert!((run - 0.40).abs() < 1e-6);
    }

    #[test]
    fn tree_movement_sees_new_growth_after_reloading_world_age() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.town_plants = nec_game::town_plants::TownPlants::load(
            &media, "Muldraugh, KY", data.world.tiles(), "evhTnMzYvFoUKCDl",
        ).unwrap();
        game.town_plants.install_forest(&media, &data.world).unwrap();
        game.town_plants.install_tree_growth(&data.world).unwrap();
        game.set_world(data.world.clone());
        let mut sandbox = game.sandbox.clone();
        sandbox.erosion_days = 1;
        game.positions.insert(1, (10762.5, 9401.5, 0.0));
        for (age, tick, speed) in [(2.0, 0, 1.0), (17.0, 63, 1.0), (41.0, 163, 0.5)] {
            game.world_age = age;
            game.set_sandbox(sandbox.clone());
            assert_eq!(game.erosion_time()[2], tick);
            assert_eq!(game.terrain_movement(1).1, speed);
        }
        let sq = game.site((10762, 9401, 0)).unwrap();
        assert_eq!(sq.legacy_object_index(1), nec_world::REMOVED_GROWTH);
        game.commit_authored_object_removal(
            (10762, 9401, 0), 1, sq.legacy_object_index(1), &[], vec![], None,
        ).unwrap();
        assert_eq!(game.terrain_movement(1).1, 1.0);
    }

    #[test]
    fn tree_movement_matches_stock_sizes_and_professions() {
        for (size, profession, expected) in [
            (2, None, 0.8),
            (3, None, 0.5),
            (4, Some("parkranger"), 0.75),
            (4, Some("lumberjack"), 0.6),
            (5, None, 1.0),
            (8, Some("parkranger"), 1.5),
        ] {
            assert!((tree_movement_factor(size, profession) - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn foot_wounds_follow_stock_thresholds_dressings_and_splint_precedence() {
        use nec_proto::health::BodyPart;

        let limp = |part: BodyPart| {
            let mut body = BodyHealth::default();
            *body.part_mut(Part::FootL) = part;
            injury_speeds(&body, 0, 1.0, 0.0, 0.0)[2]
        };
        let check = |part, expected: f32| {
            let actual = limp(part);
            assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
        };
        check(
            BodyPart {
                scratch_time: 2.0,
                cut_time: 5.0,
                ..Default::default()
            },
            0.0,
        );
        check(
            BodyPart {
                scratch_time: 7.0,
                cut_time: 9.0,
                ..Default::default()
            },
            0.4,
        );
        check(
            BodyPart {
                burn_time: 5.0,
                ..Default::default()
            },
            0.5,
        );
        check(
            BodyPart {
                burn_time: 6.0,
                ..Default::default()
            },
            1.6,
        );
        check(
            BodyPart {
                burn_time: 6.0,
                bandaged: true,
                ..Default::default()
            },
            0.65,
        );
        check(
            BodyPart {
                glass: true,
                bandaged: true,
                ..Default::default()
            },
            0.7,
        );
        check(
            BodyPart {
                stitch_time: 3.0,
                bandaged: true,
                ..Default::default()
            },
            0.49,
        );
        check(
            BodyPart {
                bite_time: 4.0,
                bandaged: true,
                ..Default::default()
            },
            0.45,
        );
        check(
            BodyPart {
                deep_wounded: true,
                deep_wound_time: 3.0,
                ..Default::default()
            },
            1.2,
        );
        for (fracture_time, splint_factor, expected) in [
            (10.0, 0.0, 0.4),
            (10.01, 0.0, 0.7),
            (20.0, 2.0, 0.3),
            (20.01, 2.0, 0.6),
            (21.0, 9.0, 0.0),
        ] {
            check(
                BodyPart {
                    fracture_time,
                    splint_factor,
                    splint: splint_factor > 0.0,
                    burn_time: 6.0,
                    bandaged: true,
                    ..Default::default()
                },
                expected,
            );
        }
    }

    #[test]
    fn bilateral_limp_and_loaded_panic_use_stock_footwear_and_pain_order() {
        let mut body = BodyHealth::default();
        body.condition.traits.push("base:adrenalinejunkie".into());
        body.condition.stats[nec_proto::health::PANIC] = 81.0;
        body.condition.stats[nec_proto::health::ENDURANCE] = 0.5;
        body.part_mut(Part::TorsoLower).burn_time = 3.0;
        body.part_mut(Part::TorsoLower).bandaged = true;
        body.part_mut(Part::UpperLegL).stiffness = 70.0;
        body.part_mut(Part::UpperLegR).additional_pain = 60.0;
        body.part_mut(Part::FootR).scratch_time = 3.5;
        // 0.8 - 0.30 Endurance - 0.15 load + 0.25 panic - 0.05 dressed wound.
        let base = 0.55 * 0.925;
        let speeds = |body: &BodyHealth| injury_speeds(body, 1, 0.85, 0.0, 0.0);
        let [_, _, limp, walk, _] = speeds(&body);
        assert_eq!(limp, -0.1);
        assert!((walk - base * 0.85).abs() < 1e-6);
        // Stock alternates sides from Groin. A tie takes the positive sign.
        body.part_mut(Part::FootL).scratch_time = 3.5;
        let [_, _, limp, walk, run] = speeds(&body);
        assert_eq!(limp, 0.2);
        assert!((walk - base).abs() < 1e-6);
        assert!((run - ((base - 0.15) * 0.85 - 0.2 / 1.5)).abs() < 1e-6);
        body.part_mut(Part::UpperLegL).additional_pain = 10.0;
        assert!((speeds(&body)[3] - 0.45 * 0.925).abs() < 1e-6);
    }

    #[test]
    fn groin_wounds_use_stock_leg_injury_speed_divisors() {
        let mut body = BodyHealth::default();
        let groin = body.part_mut(Part::Groin);
        groin.scratch_time = 9.0;
        groin.cut_time = 11.0;
        groin.burn_time = 3.0;
        groin.deep_wound_time = 4.0;
        let [_, _, limp, walk, run] = injury_speeds(&body, 0, 1.0, 0.0, 0.0);
        assert!((limp + 0.8).abs() < 1e-6);
        assert!((walk - 0.8).abs() < 1e-6);
        assert!((run - (0.65 - 0.8 / 1.5)).abs() < 1e-6);

        body.part_mut(Part::Groin).bandaged = true;
        let [_, _, limp, _, run] = injury_speeds(&body, 0, 1.0, 0.0, 0.0);
        assert!((limp + 0.4).abs() < 1e-6);
        assert!((run - (0.65 - 0.4 / 1.5)).abs() < 1e-6);
    }

    #[test]
    fn sprinting_skill_offsets_run_speed_penalty_without_changing_limp() {
        let mut body = BodyHealth::default();
        body.part_mut(Part::UpperLegL).fracture_time = 5.0;
        let wounded = injury_speeds(&body, 0, 1.0, 0.0, 0.0);
        body.condition.other_skill_xp.insert(
            "Sprinting".into(),
            nec_proto::health::xp_for_perk_level(10, false),
        );
        let trained = injury_speeds(&body, 0, 1.0, 0.0, 0.0);
        assert_eq!(&trained[..4], &wounded[..4]);
        assert!((trained[4] - wounded[4] - 0.5).abs() < 1e-6);
        body.part_mut(Part::UpperLegL).fracture_time = 0.0;
        assert_eq!(injury_speeds(&body, 0, 1.0, 0.0, 0.0)[4], 1.0);
    }

    #[test]
    fn bullet_injury_overrides_other_movement_penalties_on_the_same_leg() {
        let mut body = BodyHealth::default();
        let wound = body.part_mut(Part::UpperLegL);
        wound.bullet = true;
        wound.cut_time = 30.0;
        wound.fracture_time = 10.0;
        wound.bandaged = true;
        let wound = body.part_mut(Part::UpperLegR);
        wound.fracture_time = 15.0;
        let [_, _, limp, _, run] = injury_speeds(&body, 0, 1.0, 0.0, 0.0);
        assert_eq!(limp.abs(), 1.7);
        assert!((run - (0.65 - 1.7 / 1.5)).abs() < 1e-6);
    }

    #[test]
    fn wound_pain_and_torso_stiffness_reach_the_climbing_owner() {
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        player(&mut game, 1, "climber", (8136.97, 11771.0, 0.0));
        player(&mut game, 2, "watcher", (8138.5, 11771.5, 0.0));
        let body = game.bodies.get_mut(&1).unwrap();
        let wound = body.part_mut(Part::TorsoLower);
        wound.additional_pain = 24.0;
        wound.stiffness = 35.0;
        game.advance_condition(1_000);

        game.outbox.clear();
        game.send_condition(1);
        game.sync_injury(1);
        for kind in [PacketType::PlayerStats, PacketType::PlayerDamage] {
            assert!(!game.outbox.iter().any(|packet| {
                packet.kind == kind && packet.target == Target::Player(2)
            }));
        }

        // Stock reads the stat array after the player ID, and the body parts
        // after the ID, carry capacity, and sickness. All seven parts before
        // the lower torso are unwounded and use the 93-byte base layout.
        let owner_payload = |kind| {
            &game.outbox.iter().find(|packet| {
                packet.kind == kind && packet.target == Target::Player(1)
            }).unwrap().payload
        };
        let read_float = |payload: &[u8], offset| {
            f32::from_be_bytes(payload[offset..offset + 4].try_into().unwrap())
        };
        let pain_offset = 2 + nec_proto::health::PAIN * 4;
        assert!(read_float(owner_payload(PacketType::PlayerStats), pain_offset) > 0.0);
        let lower_torso_offset = 10 + Part::TorsoLower as usize * 93;
        let damage = owner_payload(PacketType::PlayerDamage);
        let lower_torso = &game.bodies[&1].condition.body.parts[Part::TorsoLower as usize];
        assert!(lower_torso.additional_pain > 20.0);
        assert!(lower_torso.stiffness > 0.0);
        assert_eq!(
            read_float(damage, lower_torso_offset + 33),
            lower_torso.additional_pain
        );
        assert_eq!(
            read_float(damage, lower_torso_offset + 77),
            lower_torso.stiffness
        );
    }

    #[test]
    fn stock_climb_states_charge_endurance_and_wall_exit_strain_once() {
        use nec_proto::health::ENDURANCE;
        let from_capture = |hex: &str| {
            let mut result: Vec<_> = hex
                .as_bytes()
                .chunks_exact(2)
                .map(|digit| u8::from_str_radix(std::str::from_utf8(digit).unwrap(), 16).unwrap())
                .collect();
            result[12..14].copy_from_slice(&1i16.to_be_bytes());
            result
        };
        let wall_enter = from_capture(concat!(
            "45fe47c14637ec040000000000000100237a6f6d6269652e61692e7374617465732e436c696d624f76657257",
            "616c6c537461746500000000090100017a000000000001000773746172745f780000001fc8010005656e645f",
            "790000002dfc01000773746172745f790000002dfb0100087374727567676c650500010005656e645f780000",
            "001fc801000773756363657373050101000673747261696e1c00000000010003646972200000000400000001",
            "000e4576656e74436c696d6257616c6c000000000000",
        ));
        let wall_exit = from_capture(concat!(
            "45fe47ef4637f4320000000000000100237a6f6d6269652e61692e7374617465732e436c696d624f76657257",
            "616c6c537461746500000000090100017a000000000001000773746172745f780000001fc8010005656e645f",
            "790000002dfc01000773746172745f790000002dfb0100087374727567676c650500010005656e645f780000",
            "001fc801000773756363657373050101000673747261696e1c3fb6afe3010003646972200000000400000000",
            "00000002",
        ));
        let fence_enter = from_capture(concat!(
            "45fe0809463720190000000000000100247a6f6d6269652e61692e7374617465732e436c696d624f76657246",
            "656e63655374617465000000001001000372756e050101000b736f6c69645f666c6f6f7205010100076f7574",
            "636f6d650100077375636365737301000a636f6c6c696461626c6505000100017a0000000000010003646972",
            "200000000001000a707265765f737461746521001a7a6f6d6269652e61692e7374617465732e49646c655374",
            "61746501000773746172745f780000001fc1010007636f756e7465720500010005656e645f790000002dc701",
            "000773746172745f790000002dc8010007736372617463680500010005656e645f780000001fc101000f7a6f",
            "6d6269655f6f6e5f666c6f6f72050001000a73686565745f726f70650500010006737072696e740500000000",
            "01000f4576656e74436c696d6246656e6365000000000000",
        ));
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        game.set_health_rules(nec_game::condition::Rules::load(&media));
        player(&mut game, 1, "climber", (8136.97, 11771.0, 0.0));
        player(&mut game, 2, "watcher", (8138.5, 11771.5, 0.0));
        game.set_relevant_range(1, 19);
        game.set_relevant_range(2, 19);
        let endurance = |game: &Game| game.bodies[&1].condition.stats[ENDURANCE];
        let arm = |game: &mut Game| {
            game.bodies
                .get_mut(&1)
                .unwrap()
                .part_mut(Part::HandL)
                .stiffness
        };
        let initial = endurance(&game);

        // Stock applies the accumulated client value to both arms on exit.
        // A non-binary sandbox multiplier exposes premature rounding to f32.
        game.sandbox.muscle_strain_factor = 1.3;
        game.bodies.get_mut(&1).unwrap().part_mut(Part::UpperArmR).stiffness = 99.0;
        let before_wall = game.bodies[&1].condition.body.clone();
        game.on_player_state(2, &wall_enter);
        game.on_player_state(1, &wall_exit);
        assert_eq!(endurance(&game), initial);
        assert_eq!(arm(&mut game), 0.0);
        game.outbox.clear();
        game.on_player_state(1, &wall_enter);
        game.on_player_state(1, &wall_enter);
        let after_wall = endurance(&game);
        assert!(
            (after_wall - (initial - game.health_rules.climb_endurance_cost(1200.0))).abs() < 1e-6
        );
        assert_eq!(
            game.outbox
                .iter()
                .filter(
                    |packet| packet.kind == PacketType::State && packet.target == Target::Player(2)
                )
                .count(),
            1
        );
        game.on_player_state(1, &wall_exit);
        game.on_player_state(1, &wall_exit);
        let mut expected = before_wall;
        let gain = (f64::from(f32::from_bits(0x3fb6afe3) * 2.5) * 1.3) as f32;
        for part in &mut expected.parts[..6] {
            part.stiffness = (part.stiffness + gain).min(100.0);
        }
        assert_eq!(game.bodies[&1].condition.body, expected);

        let fence = (8129.0, 11720.0, 0.0);
        game.teleport_service_player(1, fence);
        game.on_player_state(1, &fence_enter);
        game.on_player_state(1, &fence_enter);
        assert!(
            (endurance(&game) - (after_wall - game.health_rules.climb_endurance_cost(300.0))).abs()
                < 1e-6
        );
        let saved = game.resume_profile(30, "climber", 0).unwrap();
        assert_eq!(saved.condition.stats[ENDURANCE], endurance(&game));
        assert_eq!(saved.condition.body.parts[0].stiffness, arm(&mut game));

        game.teleport_service_player(1, (8136.97, 11771.0, 0.0));
        let with_struggle = |mut packet: Vec<u8>| {
            let field = b"struggle\x05\x00";
            let offset = packet
                .windows(field.len())
                .position(|bytes| bytes == field)
                .unwrap();
            packet[offset + field.len() - 1] = 1;
            packet
        };
        let struggle_enter = with_struggle(wall_enter);
        let struggle_exit = with_struggle(wall_exit);
        let before_struggle = endurance(&game);
        let before_stiffness = arm(&mut game);
        game.sandbox.muscle_strain_factor = 0.0;
        let before_disabled = game.bodies[&1].condition.body.clone();
        game.on_player_state(1, &struggle_enter);
        game.on_player_state(1, &struggle_enter);
        assert!(
            (endurance(&game)
                - (before_struggle - game.health_rules.climb_endurance_cost(1700.0)).max(0.0))
                .abs()
                < 1e-6
        );
        game.on_player_state(1, &struggle_exit);
        assert!(!game.active_climbs.contains_key(&1));
        assert_eq!(arm(&mut game), before_stiffness);
        assert_eq!(game.bodies[&1].condition.body, before_disabled);
    }

    #[test]
    fn zombie_health_impact_uses_the_stock_chunk_origin_and_floor() {
        use nec_proto::zombie::ZombiePacket;

        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        game.health_rules = condition::Rules::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets"),
        );
        player(&mut game, 1, "nearby", (63.5, 7.5, 0.0));
        // Stock samples ±12 around the origin of chunk (7, 0), not
        // around the player's position in its southeast corner.
        for id in 1..=6 {
            game.zombies.insert(ZombiePacket::new(id, 44.25, 0.5));
        }
        game.zombies.insert(ZombiePacket::new(7, 69.25, 7.5));
        let mut upstairs = ZombiePacket::new(8, 63.5, 7.5);
        upstairs.z = Some(1);
        game.zombies.insert(upstairs);

        game.sandbox.zombie_health_impact = false;
        assert_eq!(game.sample_corpse_sickness(1, 1, &mut Default::default()), 0.0);
        game.sandbox.zombie_health_impact = true;
        let expected = game.health_rules.corpse_sickness_rate(
            6, game.sandbox.decaying_corpse_health_impact,
        );
        assert!(expected > 0.0);
        assert_eq!(game.sample_corpse_sickness(1, 1, &mut Default::default()), expected);
        game.positions.insert(1, (64.5, 7.5, 0.0));
        assert_eq!(game.sample_corpse_sickness(1, 1, &mut Default::default()), 0.0);
        assert!(!game.corpse_sickness_rates.contains_key(&1));
    }

    #[test]
    fn corpses_on_the_current_level_drive_sickness_and_clear_the_owner_rate_on_exit() {
        use nec_persist::{CorpseSquare, Key};
        use nec_proto::health::FOOD_SICKNESS;

        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        game.health_rules = condition::Rules::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets"),
        );
        player(&mut game, 1, "nearby", (60.5, 0.5, 0.0));
        player(&mut game, 2, "upstairs", (60.5, 0.5, 1.0));
        let writes: Vec<_> = (0..25).flat_map(|index| {
            let square = CorpseSquare { x: 60, y: 0, z: 0, index };
            [
                StoreWrite::put(Key::CorpseAppearance(square), vec![0]),
                StoreWrite::put(Key::CorpseInventory(square), vec![0]),
            ]
        }).collect();
        game.inventory.store_mut().commit(&writes).unwrap();
        game.advance_condition(1_000);
        assert!((game.bodies[&1].condition.stats[FOOD_SICKNESS] - 0.1008).abs() < 0.00001);
        assert_eq!(game.bodies[&2].condition.stats[FOOD_SICKNESS], 0.0);
        game.send_damage(1);
        let damage = game.outbox.iter().rfind(|packet| {
            packet.kind == PacketType::PlayerDamage && packet.target == Target::Player(1)
        }).unwrap();
        let rate = f32::from_be_bytes(damage.payload[6..10].try_into().unwrap());
        assert!((rate - 0.0021).abs() < 0.00001);

        game.positions.insert(1, (80.5, 0.5, 0.0));
        game.advance_condition(2_000);
        assert!((game.bodies[&1].condition.stats[FOOD_SICKNESS] - 0.0288).abs() < 0.00001);
        game.send_damage(1);
        let damage = game.outbox.iter().rfind(|packet| {
            packet.kind == PacketType::PlayerDamage && packet.target == Target::Player(1)
        }).unwrap();
        assert_eq!(&damage.payload[6..10], &0.0f32.to_be_bytes());
    }

    #[test]
    fn severe_needs_publish_the_load_capacity_and_persist_health_on_resume() {
        use nec_proto::health::{HUNGER, THIRST};
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), heavy_catalog()));
        let position = (60.5, 0.5, 0.0);
        player(&mut game, 1, "carrier", position);
        player(&mut game, 2, "observer", (61.5, 0.5, 0.0));
        game.remote_players.insert((2, 1));
        game.player_seating
            .insert(1, super::super::PlayerSeating::Ground);
        let container = ContainerId::PlayerInventory { player: 1 };
        for id in 100..107 {
            let item = game.inventory.build_item(0, id).unwrap();
            game.inventory.insert_item(&container, item).unwrap();
        }
        assert_eq!(game.player_carry(1), Some((12, 1)));
        let stats = &mut game.bodies.get_mut(&1).unwrap().condition.stats;
        stats[HUNGER] = 0.71;
        stats[THIRST] = 0.85;
        game.outbox.clear();
        game.advance_condition(1_000);
        assert_eq!(game.player_carry(1), Some((8, 4)));
        assert!((game.bodies[&1].overall() - 99.90496).abs() < 0.0001);
        assert_eq!(game.bodies[&2].overall(), 100.0);
        let damage = game
            .outbox
            .iter()
            .find(|packet| {
                packet.kind == PacketType::PlayerDamage && packet.target == Target::Player(1)
            })
            .unwrap();
        assert_eq!(&damage.payload[2..6], &8i32.to_be_bytes());
        let observer = game
            .outbox
            .iter()
            .find(|packet| {
                packet.kind == PacketType::PlayerInjuries && packet.target == Target::Player(2)
            })
            .unwrap();
        assert!(
            (f32::from_be_bytes(observer.payload[14..18].try_into().unwrap()) - 0.15725).abs() < 1e-6
        );
        let condition = game.bodies[&1].condition.clone();
        game.session_gone(1);
        assert_eq!(
            game.resume_profile(1, "carrier", 0).unwrap().condition,
            condition
        );
    }

    #[test]
    fn carry_reducers_bandage_commit_updates_patient_observer_and_examiner_and_survives_restart() {
        use nec_proto::health::SICKNESS;
        use nec_proto::timed_action::{HealthAction, HealthArgs, ItemRef, PlayerRef};

        let path =
            std::env::temp_dir().join(format!("necrod-carry-reducers-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (store, fail_next) =
            fixtures::store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
        let mut game = Game::new(inventory(store, heavy_catalog()));
        let position = (60.5, 0.5, 0.0);
        player(&mut game, 0, "patient", position);
        player(&mut game, 4, "medic", (61.5, 0.5, 0.0));
        player(&mut game, 9, "observer", (60.5, 1.5, 0.0));
        game.remote_players.insert((9, 0));
        let container = |player| ContainerId::PlayerInventory { player };
        for id in 100..108 {
            let item = game.inventory.build_item(0, id).unwrap();
            game.inventory.insert_item(&container(0), item).unwrap();
        }
        let bandage = game.inventory.build_item(4, 108).unwrap();
        game.inventory.insert_item(&container(4), bandage).unwrap();
        let patient = game.bodies.get_mut(&0).unwrap();
        patient.condition.stats[SICKNESS] = 0.51;
        patient.reduce_general_health(42.0);
        for part in [Part::HandL, Part::HandR] {
            let wound = patient.part_mut(part);
            wound.bleeding = true;
            wound.bleeding_time = 30.0;
        }
        game.save_profile(0);
        game.sync_carry_change(0);
        assert_eq!(game.player_carry(0), Some((9, 4)));
        game.on_medical_request(PacketType::RequestMedicalCheck, 4, &[0, 0, 0, 0]);
        game.on_medical_request(PacketType::AcceptMedicalCheck, 0, &[0, 0, 0, 4]);
        game.on_medical_subscription(4, &[0, 0, 0, 0, 0]);
        // SQLite setup may take longer than a view interval. Start the
        // two snapshots at subscription time, independent of disk speed.
        let subscribed = game.now_ms();
        game.tick_medical_views(subscribed);
        assert!(game.outbox.iter().any(|packet|
            packet.target == Target::Player(4) && packet.kind == PacketType::BodyDamageUpdate
        ));
        game.outbox.clear();
        let request = |actor, patient, apply: bool| {
            let patient = PlayerRef {
                id: patient,
                slot: -1,
            };
            HealthArgs {
                action: HealthAction::Bandage,
                actor: Some(PlayerRef { id: actor, slot: 0 }),
                patient: Some(patient),
                part: Some((patient, Part::HandR as u8)),
                item: apply.then(|| ItemRef {
                    container: container(actor),
                    id: 108,
                }),
                sheet: None,
                water: None,
                recipe: None,
                apply: Some(apply),
                hand_pain: false,
                percentage: None,
            }
        };
        let job = game.prepare_health_action(4, request(4, 0, true)).unwrap();
        let key = Inventory::player_profile_key("patient", 0);
        let previous_profile = game.inventory.store().get(&key).unwrap();
        fail_next();
        assert!(game.finish_health_action(4, job.clone()).is_err());
        assert_eq!(game.inventory.store().get(&key).unwrap(), previous_profile);
        assert_eq!(game.player_carry(0), Some((9, 4)));
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.items_in(&container(4)).unwrap()[0].id(), 108);

        game.finish_health_action(4, job).unwrap();
        assert_eq!(game.player_carry(0), Some((10, 3)));
        assert_eq!(game.player_carry(4), Some((12, 0)));
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::BodyPartSync
                && packet.target == Target::Player(0)));
        let capacities: Vec<_> = game
            .outbox
            .iter()
            .filter(|packet| packet.kind == PacketType::PlayerDamage)
            .map(|packet| {
                (
                    packet.target,
                    i32::from_be_bytes(packet.payload[2..6].try_into().unwrap()),
                )
            })
            .collect();
        assert_eq!(capacities, [(Target::Player(0), 10)]);
        let peer = game
            .outbox
            .iter()
            .find(|packet| {
                packet.target == Target::Player(9) && packet.kind == PacketType::PlayerInjuries
            })
            .unwrap();
        assert!((f32::from_be_bytes(peer.payload[14..18].try_into().unwrap()) - 0.2751875).abs() < 1e-6);
        game.tick_medical_views(subscribed + 500);
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.target == Target::Player(4)
                && packet.kind == PacketType::BodyDamageUpdate));

        drop(game);
        let mut game = Game::new(inventory(
            Box::new(SqliteStore::open(&path).unwrap()),
            heavy_catalog(),
        ));
        let resumed = game.resume_profile(6, "patient", 0).unwrap();
        let wound = &resumed.condition.body.parts[Part::HandR as usize];
        assert!(wound.bandaged && !wound.bleeding && wound.bleeding_time > 0.0);
        game.player_ready(6, position);
        assert_eq!(game.player_carry(6), Some((10, 3)));
        let remove = game.prepare_health_action(6, request(6, 6, false)).unwrap();
        game.finish_health_action(6, remove).unwrap();
        assert!(game.bodies[&6].condition.body.parts[Part::HandR as usize].bleeding);
        assert_eq!(game.player_carry(6), Some((9, 4)));
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn carry_reducers_overdose_suppresses_live_capacity_and_retries_the_normal_death() {
        let (store, fail_next) =
            fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(inventory(store, heavy_catalog()));
        let position = (60.5, 0.5, 0.0);
        player(&mut game, 1, "patient", position);
        let body = game.bodies.get_mut(&1).unwrap();
        body.condition.sleeping_pills = 12;
        body.condition.medication[0] = [1_000.0, 1.0];
        assert_eq!(body.overall(), 0.0);
        game.remote_players.insert((2, 1));
        game.outbox.clear();
        game.sync_carry_change(1);
        game.send_observer_injuries(2, 1);
        assert!(game.outbox.is_empty());
        fail_next();
        game.advance_condition(100);
        assert!(game.pending_player_deaths.contains_key(&1));
        game.tick_condition_sync(2_000);
        assert!(!game.outbox.iter().any(|packet| matches!(
            packet.kind,
            PacketType::PlayerDamage | PacketType::PlayerInjuries
        )));
        game.skew_ms += super::super::CORPSE_SAVE_RETRY_MS + 10;
        game.tick();
        assert!(game.dead.contains(&1));
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::PlayerDeath));
        assert_eq!(game.player_carry(1), None);
        game.session_gone(1);
        player(&mut game, 3, "patient", position);
        assert_eq!(game.player_carry(3), Some((12, 0)));
    }

    #[test]
    fn stock_remote_bandage_requires_consent_and_mutates_only_its_patient() {
        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: vec![ScriptName {
                module: "Base".into(),
                name: "Bandage".into(),
            }],
            item_scripts: vec![ItemScript {
                can_bandage: true,
                bandage_power: 4.0,
                ..Default::default()
            }],
            ..Default::default()
        });
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), catalog));
        player(&mut game, 0, "patient", (60.5, 0.5, 0.0));
        player(&mut game, 4, "medic", (61.5, 0.5, 0.0));
        player(&mut game, 9, "observer", (60.5, 1.5, 0.0));
        let wound = game.bodies.get_mut(&0).unwrap().part_mut(Part::HandR);
        wound.health = 43.0;
        wound.scratched = true;
        wound.scratch_time = 4.0;
        let medic = ContainerId::PlayerInventory { player: 4 };
        let item = game.inventory.build_item(0, 1_952_588_512).unwrap();
        game.inventory.insert_item(&medic, item.clone()).unwrap();
        // Captured stock request, frame 8755. Actor slot 0/online ID 4 treats
        // patient online ID 0's right hand using the item in the medic's inventory.
        let bytes = "01 01 00 00 00 0e 49 53 41 70 70 6c 79 42 61 6e 64 61 67 65 00 00 \
            00 00 00 05 01 00 09 63 68 61 72 61 63 74 65 72 08 00 04 00 01 00 0b 6f \
            74 68 65 72 50 6c 61 79 65 72 08 00 00 ff 01 00 04 69 74 65 6d 06 07 \
            00 00 74 62 22 e0 01 00 08 62 6f 64 79 50 61 72 74 0a 00 00 ff 00 00 00 01 \
            01 00 04 64 6f 49 74 05 01"
            .split_whitespace()
            .map(|bytes| u8::from_str_radix(bytes, 16).unwrap())
            .collect::<Vec<_>>();
        let peer = "127.0.0.1:1".parse().unwrap();
        game.outbox.clear();
        game.on_net_timed_action(peer, 4, &bytes);
        assert_eq!(
            NetTimedAction::decode(&game.outbox[0].payload).unwrap(),
            NetTimedAction::reject(1, 4)
        );
        for viewer in [4i16, 9] {
            game.on_medical_request(PacketType::RequestMedicalCheck, viewer, &[0, 0, 0, 0]);
            let mut consent = vec![0, 0];
            consent.extend(viewer.to_be_bytes());
            game.on_medical_request(PacketType::AcceptMedicalCheck, 0, &consent);
            game.on_medical_subscription(viewer, &[0, 0, 0, 0, 0]);
        }
        game.tick_medical_views(500);
        assert!(game
            .outbox
            .iter()
            .any(|event| event.target == Target::Player(4)
                && event.kind == PacketType::BodyDamageUpdate));
        assert!(game
            .outbox
            .iter()
            .any(|event| event.target == Target::Player(9)
                && event.kind == PacketType::BodyDamageUpdate));
        game.on_medical_subscription(9, &[1, 0, 0, 0, 0]);
        game.bodies.get_mut(&4).unwrap().part_mut(Part::HandL).additional_pain = 90.0;
        game.outbox.clear();
        game.on_net_timed_action(peer, 4, &bytes);
        assert_eq!(
            NetTimedAction::decode(&game.outbox[0].payload).unwrap().duration,
            Some(3_120),
        );
        game.skew_ms = 4_000;
        game.tick();
        assert!(
            game.bodies
                .get_mut(&0)
                .unwrap()
                .part_mut(Part::HandR)
                .bandaged
        );
        assert!(
            !game
                .bodies
                .get_mut(&4)
                .unwrap()
                .part_mut(Part::HandR)
                .bandaged
        );
        assert_eq!(game.bodies[&4].condition.doctor_xp, 1.25);
        assert!(game.inventory.items_in(&medic).unwrap().is_empty());
        let body = game
            .outbox
            .iter()
            .find(|event| event.kind == PacketType::BodyPartSync)
            .unwrap();
        assert_eq!(body.target, Target::Player(0));
        assert_eq!(&body.payload[..7], &[0, 0, 1, 0, 0, 0, 0xc0]);
        game.outbox.clear();
        game.tick_medical_views(5_000);
        assert_eq!(
            game.outbox
                .iter()
                .map(|event| event.target)
                .collect::<Vec<_>>(),
            [Target::Player(4)]
        );
    }

    #[test]
    fn a_stock_drink_syncs_an_intermediate_debit_then_consumes_exactly_the_requested_portion() {
        let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
            items: vec![ScriptName {
                module: "Base".into(),
                name: "WaterBottle".into(),
            }],
            item_scripts: vec![ItemScript {
                kind: "normal".into(),
                fluid: Some(nec_game::scripts::FluidScript {
                    capacity: 1.0,
                    name: "BottlePlastic".into(),
                    initial: Some(("CarbonatedWater".into(), 1.0)),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            fluids: std::collections::HashMap::from([(
                "carbonatedwater".into(),
                nec_game::scripts::FluidProperties {
                    beverage: true,
                    food: nec_game::scripts::FoodScript {
                        thirst_change: -50.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )]),
            ..Default::default()
        });
        let mut game = Game::new(inventory(Box::new(MemoryStore::new()), catalog));
        player(&mut game, 0, "patient", (60.5, 0.5, 0.0));
        game.bodies.get_mut(&0).unwrap().condition.stats[nec_proto::health::THIRST] = 0.75;
        let container = ContainerId::PlayerInventory { player: 0 };
        let bottle = game.inventory.build_item(0, 0x7f9a_9ad4).unwrap();
        game.inventory.insert_item(&container, bottle).unwrap();
        // Stock frame 3717 invokes a quarter-bottle drink.
        let hex = "02010000001249534472696e6b466c756964416374696f6e000000000003010009636861726163746572080000000100046974656d060700007f9a9ad401000a70657263656e74616765023fd0000000000000";
        let bytes: Vec<_> = hex
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        game.outbox.clear();
        game.on_net_timed_action("127.0.0.1:1".parse().unwrap(), 0, &bytes);
        assert_eq!(
            NetTimedAction::decode(&game.outbox[0].payload)
                .unwrap()
                .duration,
            Some(9200)
        );
        game.outbox.clear();
        game.skew_ms = 500;
        game.tick();
        let update = game
            .outbox
            .iter()
            .find(|packet| packet.kind == PacketType::SyncItemFields)
            .unwrap_or_else(|| {
                panic!(
                    "drink emitted {:?}, record {:x?}",
                    game.outbox
                        .iter()
                        .map(|packet| packet.kind)
                        .collect::<Vec<_>>(),
                    game.inventory.items_in(&container).unwrap()[0].as_bytes()
                )
            });
        assert_eq!(
            &update.payload[..9],
            &[0, 0, 7, 0, 0, 0x7f, 0x9a, 0x9a, 0xd4]
        );
        let volume = |game: &mut Game| {
            let records = game.inventory.items_in(&container).unwrap();
            nec_proto::fluid::FluidContainer::from_item(&records[0])
                .unwrap()
                .amount()
        };
        assert!((0.75..1.0).contains(&volume(&mut game)));
        // Emulate the last 100 ms drinkFluid pulse just before completion.
        // Jumping straight to 9500 makes a late pulse due on the completion
        // frame, where stock permits progress above 1 (covered in consumption).
        let due = game.timed[0].due_ms;
        game.tick_drink_actions(due - 20);
        assert!(volume(&mut game) > 0.75);
        game.skew_ms += due.saturating_sub(game.now_ms());
        game.tick();
        assert!((volume(&mut game) - 0.75).abs() < 0.0001);
        assert!(
            (game.bodies[&0].condition.stats[nec_proto::health::THIRST] - 0.625).abs() < 0.0001
        );
        let saved = game.resume_profile(1, "patient", 0).unwrap();
        assert!((saved.condition.stats[nec_proto::health::THIRST] - 0.625).abs() < 0.0001);
    }

    #[test]
    fn player_death_retries_with_the_original_killer_after_a_store_failure() {
        let mut fixture = fixtures::World::new();
        fixture.inventory.player_joined(2, "patient", 0);
        fixture.fail_next_store_commit();
        let mut game = Game::new(fixture.inventory);
        game.positions.insert(2, (60.5, 0.5, 0.0));
        game.kill_player_by(2, (1, super::super::CHARACTER_PLAYER), 0.2);
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.corpses_on(60, 0, 0), 0);
        game.skew_ms = super::super::CORPSE_SAVE_RETRY_MS;
        game.tick();
        game.tick();
        let deaths: Vec<_> = game
            .outbox
            .iter()
            .filter(|event| event.kind == PacketType::PlayerDeath)
            .collect();
        assert_eq!(deaths.len(), 1);
        let (death, _) = PlayerDeath::decode_with_inventory(&deaths[0].payload).unwrap();
        assert_eq!(death.killer, (1, super::super::CHARACTER_PLAYER));
        assert_eq!(death.angle, 0.2);
        assert_eq!(game.inventory.corpses_on(60, 0, 0), 1);
    }

    #[test]
    fn sqlite_resumes_pending_exercise_soreness_on_the_next_ten_minute_tick() {
        use nec_game::fitness::{advance, repeat, Exercise};

        let path = std::env::temp_dir().join(format!(
            "necrod-fitness-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let open = || {
            Game::new(inventory(
                Box::new(SqliteStore::open(&path).unwrap()),
                fixtures::catalog(),
            ))
        };
        let position = (60.5, 0.5, 0.0);
        {
            let mut game = open();
            player(&mut game, 1, "athlete", position);
            let body = game.bodies.get_mut(&1).unwrap();
            let index = Exercise::lookup("pushups").unwrap();
            repeat(
                body,
                index,
                0,
                Game::world_calendar_ms(0.0),
                &game.experience,
            );
            game.world_age = 11.999;
            advance(
                body,
                0.0,
                game.world_age,
                Game::world_calendar_ms(game.world_age),
            );
            assert_eq!(body.condition.fitness.muscles[1].delay_ticks, 1);
            game.save_profile(1);
            game.save_world_age();
        }
        {
            let mut game = open();
            let saved = game.resume_profile(2, "athlete", 0).unwrap();
            assert_eq!(saved.condition.fitness.muscles[1].delay_ticks, 1);
            assert_eq!(
                saved.condition.body.parts[Part::ForeArmL as usize].stiffness,
                0.0
            );
            assert!(game.player_ready(2, position));
            assert!(game.outbox.iter().any(|event| {
                event.target == Target::Player(2)
                    && event.kind == PacketType::SyncPlayerFields
                    && event.payload == saved.condition.fitness.player_fields(2)
            }));
            let start = game.last_condition_ms;
            game.advance_condition(start + 1_000);
            let condition = &game.bodies[&2].condition;
            assert_eq!(condition.fitness.muscles[1].amount, 0.0);
            for part in [Part::ForeArmL, Part::UpperArmR, Part::TorsoUpper] {
                assert_eq!(condition.body.parts[part as usize].stiffness, 2.5);
            }
            assert_eq!(
                condition.body.parts[Part::TorsoLower as usize].stiffness,
                0.0
            );
            game.save_profile(2);
        }
        let saved = open().resume_profile(3, "athlete", 0).unwrap();
        assert_eq!(saved.condition.fitness.muscles[1].amount, 0.0);
        assert_eq!(
            saved.condition.body.parts[Part::ForeArmL as usize].stiffness,
            2.5
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn sqlite_restores_a_living_wound_then_reanimates_the_remaining_loot_once() {
        let path =
            std::env::temp_dir().join(format!("necrod-m6-reanimation-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let open = || {
            Game::new(inventory(
                Box::new(SqliteStore::open(&path).unwrap()),
                fixtures::catalog(),
            ))
        };
        let position = (60.5, 0.5, 0.0);
        let (corpse, moved, leftover) = {
            let mut game = open();
            player(&mut game, 1, "patient", position);
            let wound = game.bodies.get_mut(&1).unwrap().part_mut(Part::Head);
            wound.health = 25.0;
            wound.bitten = true;
            wound.bite_time = 60.0;
            wound.infected = true;
            game.bodies.get_mut(&1).unwrap().condition.stats[ZOMBIE_INFECTION] = 0.001;
            let held = game.inventory.build_item(3, 500_000).unwrap();
            game.inventory
                .insert_item(&ContainerId::PlayerInventory { player: 1 }, held.clone())
                .unwrap();
            game.hands.insert(1, (held.id(), held.id()));
            game.save_profile(1);
            drop(game);
            let mut game = open();
            let resumed = game.resume_profile(2, "patient", 0).unwrap();
            assert_eq!(
                resumed.condition.body.parts[Part::Head as usize].health,
                25.0
            );
            assert!(resumed.condition.body.parts[Part::Head as usize].bitten);
            assert_eq!(resumed.position, position);
            assert_eq!(game.hands[&2], (held.id(), held.id()));
            game.player_ready(2, position);
            let source = ContainerId::PlayerInventory { player: 2 };
            let moved = game.inventory.build_item(3, 400_000).unwrap();
            let leftover = held;
            game.inventory.insert_item(&source, moved.clone()).unwrap();
            game.sandbox.reanimate = 1;
            game.kill_player(2, 7, 0.0);
            let event = game
                .outbox
                .iter()
                .find(|event| event.kind == PacketType::PlayerDeath)
                .unwrap();
            let death = PlayerDeath::decode_with_inventory(&event.payload)
                .unwrap()
                .0;
            assert!(death.reanimate_time >= 2.0);
            assert_eq!(event.target, Target::Player(2));
            let corpse = death.object_id.unwrap();
            let container = ContainerId::DeadBody {
                x: 60,
                y: 0,
                z: 0,
                index: death.index,
            };
            assert_eq!(
                game.inventory
                    .remove_item(&container, moved.id())
                    .unwrap()
                    .id(),
                moved.id()
            );
            (corpse, moved, leftover)
        };
        let zombie = {
            let mut game = open();
            assert!(game.resume_profile(1, "patient", 0).is_none());
            assert_eq!(game.inventory.corpses_on(60, 0, 0), 1);
            assert_eq!(game.zombies.len(), 0);
            game.tick();
            assert_eq!(game.inventory.corpses_on(60, 0, 0), 0);
            let [(zombie, _, _)] = game.zombies.near(60.5, 0.5, 0.1).try_into().unwrap();
            assert_eq!(
                game.zombies
                    .packet(zombie)
                    .unwrap()
                    .reanimated_body
                    .unwrap()
                    .id,
                corpse.0
            );
            let (inventory, _, _) = game.reanimations.death_item_set(zombie).unwrap();
            assert_eq!(inventory.items, std::slice::from_ref(&leftover));
            assert!(!inventory.items.iter().any(|item| item.id() == moved.id()));
            assert_eq!(&game.player_zombie_descriptors()[..2], &[0, 1]);
            zombie
        };
        {
            let mut game = open();
            let [(raised, _, _)] = game.zombies.near(60.5, 0.5, 0.1).try_into().unwrap();
            assert_ne!(raised, zombie);
            game.tick();
            assert_eq!(game.zombies.len(), 1);
            assert_eq!(game.inventory.corpses_on(60, 0, 0), 0);
            game.zombie_died(raised, (60.5, 0.5, 0), 1, 0.0);
            assert_eq!(game.inventory.corpses_on(60, 0, 0), 1);
            let body_id = game.inventory.next_corpse_id().unwrap() - 1;
            let (_, inventory, _) = game
                .inventory
                .corpse_at(60, 0, 0, (body_id, DEAD_BODY_TYPE))
                .unwrap();
            assert_eq!(inventory.items, [leftover]);
        }
        let game = open();
        assert!(game.zombies.is_empty());
        assert_eq!(game.inventory.corpses_on(60, 0, 0), 1);
        drop(game);
        std::fs::remove_file(path).unwrap();
    }
}

impl Game {
    pub(super) fn m8_player_damage(
        &mut self,
        target: i16,
        attacker: i16,
        part: Part,
        damage: f32,
        burn: bool,
    ) {
        if self.dead.contains(&target) || damage <= 0.0 {
            return;
        }
        let Some(body) = self.bodies.get_mut(&target) else {
            return;
        };
        body.add_damage(part, damage);
        if burn {
            let injury = body.part_mut(part);
            injury.burn_time = (injury.burn_time + damage).min(50.0);
        }
        if body.overall() <= 0.0 {
            self.kill_player_by(target, (attacker, u8::from(attacker >= 0)), 0.0);
        } else {
            self.save_profile(target);
            self.sync_injury(target);
        }
    }
}
