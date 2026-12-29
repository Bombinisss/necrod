//! Domestic animals select unfamiliar players under stress. Rival males
//! require a separate seasonal, connected-zone decision.
use super::{needs::Needs, Game, PacketType, Place, Record};
use crate::game::health::{armor::Armor, contact_wound};
use nec_game::body_damage::Part;

impl Game {
    fn player_distance(&self, a: &Record, player: i16) -> Option<f32> {
        let &(x, y, z) = self.positions.get(&player)?;
        if self.dead.contains(&player)
            || self.player_invisible(player)
            || self.seated_position(player).is_some()
            || a.at().2 != z.floor() as i32
            || !self.house_interaction_allowed(player, a.at().0, a.at().1)
        {
            return None;
        }
        let distance = (x - a.position[0]).hypot(y - a.position[1]);
        (distance < 10.
            && self.heat_line_clear(a.at(), (x.floor() as i32, y.floor() as i32, a.at().2)))
        .then_some(distance)
    }

    // BaseAnimalBehavior.spotted runs between husbandry updates. Sample
    // observed pairs at dedicated cadence so a brief pass counts once,
    // independently of the player's network snapshot interval.
    pub(super) fn sample_animal_proximity(&mut self, now: u64) {
        use nec_proto::zombie::PlayerPosition;
        let Some((last, age)) = self.animals.proximity_sample else {
            self.animals.proximity_sample = Some((now, self.world_age));
            return;
        };
        if now.saturating_sub(last) < 100 {
            return;
        }
        self.animals.proximity_sample = Some((now, self.world_age));
        let ticks = ((self.world_age - age) * 120. * self.sandbox.minutes_per_day() as f64)
            .clamp(0., 12.) as f32;
        if ticks == 0. {
            return;
        }
        for (&actor, known) in &self.animals.known {
            let flags = self.latest_player_motion.get(&actor)
                .and_then(|packet| PlayerPosition::movement_flags(packet).ok())
                .unwrap_or_default();
            // GameServer clears deferred movement after one second of silence.
            let running = self.animals.player_motion_ms.get(&actor)
                .is_some_and(|&seen| now.saturating_sub(seen) < 1000)
                && flags & PlayerPosition::DEFERRED_MOVEMENT != 0
                && flags & (PlayerPosition::RUNNING | PlayerPosition::SPRINTING) != 0;
            for &id in known {
                let Some(a) = self.animals.records.get(&id) else { continue };
                if a.health <= 0. || a.place != Place::Ground
                    || !self.animals.species.get(&a.kind).is_some_and(|s| !a.is_wild(s))
                    || self.animal_in_smoke(a.at())
                    || self.player_distance(a, actor).is_none()
                {
                    continue;
                }
                let accept = self.animals.acceptance.entry((id, actor))
                    .or_insert_with(|| self.craft_wear_rng.below(20000) as f32 / 1000.);
                let gain = 0.0005 + self.craft_wear_rng.below(1000) as f32 * 0.0000001;
                *accept = (*accept + gain * (1. - a.stress) * ticks).min(100.);
                if running && *accept < 70. {
                    *self.animals.running_stress.entry(id).or_default() += ticks / 1000.;
                }
            }
        }
    }

    fn resting_after_contact(&self, id: i16) -> bool {
        self.animals
            .player_cooldown
            .get(&id)
            .is_some_and(|until| *until > self.world_age)
    }

    pub(super) fn check_stressed_player(&mut self, id: i16) -> bool {
        let current = self.animals.pursuing.remove(&id);
        let source = &self.animals.records[&id];
        let species = &self.animals.species[&source.kind];
        if self.resting_after_contact(id)
            || source.is_wild(species)
            || !species.attack_if_stressed
            || self.animals.leads.contains_key(&id)
            || self.animals.flights.contains_key(&id)
            || self.animals.nursing.contains_key(&id)
        {
            return false;
        }
        let idle = self.animals.idle.get(&id).copied().unwrap_or_default();
        let player = if let Some(player) = current {
            player
        } else {
            if source.stress <= 0.8
                || self.animal_in_smoke(source.at())
                || idle.moved
                || idle.eating_at.is_some()
                || idle.grazing.is_some()
                || idle.destination.is_some()
            {
                return false;
            }
            let mut candidates: Vec<_> = self
                .positions
                .keys()
                .filter_map(|&p| self.player_distance(source, p).map(|d| (d, p)))
                .collect();
            candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let odds = 300 - (source.stress * 100.).min(100.) as u32;
            // Each observed animal step covers 0.025 world hours. Integrate
            // the dedicated server's reference 10 Hz checks over that step.
            let rolls = (self.sandbox.minutes_per_day() as f32 * 0.025 * 60. / 24. * 10.)
                .round()
                .max(1.) as u32;
            let Some((_, player)) = candidates.into_iter().find(|&(_, p)| {
                let accept = self
                    .animals
                    .acceptance
                    .entry((id, p))
                    .or_insert_with(|| self.craft_wear_rng.below(20000) as f32 / 1000.);
                *accept < 30. && (0..rolls).any(|_| self.craft_wear_rng.below(odds) == 0)
            }) else {
                return false;
            };
            player
        };
        let Some(distance) = self.player_distance(source, player) else {
            return false;
        };
        if distance > species.attack_dist {
            let (x, y, _) = self.positions[&player];
            self.animals.pursuing.insert(id, player);
            let idle = self.animals.idle.entry(id).or_default();
            idle.sitting = false;
            idle.destination = Some((x.floor() as i32, y.floor() as i32));
        } else {
            // NetworkPlayerAI accepts this action only when the animal
            // has reached its reported position. Stop travel for contact.
            self.publish_animal_attack(id);
            self.animal_contact(id, player);
        }
        true
    }

    pub(super) fn animal_contact(&mut self, id: i16, player: i16) {
        if self.resting_after_contact(id) {
            return;
        }
        let a = &self.animals.records[&id];
        let species = &self.animals.species[&a.kind];
        if a.health <= 0.
            || !matches!(a.place, Place::Ground)
            || !self
                .player_distance(a, player)
                .is_some_and(|d| d <= species.attack_dist + 0.5)
        {
            return;
        }
        let at = a.at();
        let strength = self
            .animals
            .needs
            .get(&a.id)
            .copied()
            .or_else(|| Needs::read(a, false).ok())
            .and_then(|n| n.strength)
            .unwrap_or(1.);
        let damage = species.attack_damage * strength;
        let laceration = species.laceration;
        let mut body = id.to_be_bytes().to_vec();
        nec_proto::lifecycle::write_animal_hit_player(&mut body, player, species.knockdown);
        body.push(0);
        body.extend(damage.to_be_bytes());
        self.animals.player_cooldown.insert(
            id,
            self.world_age + 1500. / (120. * self.sandbox.minutes_per_day() as f64),
        );
        self.animals.pursuing.remove(&id);
        if self.animals.rules.sound_attracts {
            self.inject_world_noise(at, 30, 25, -1, 0, false, false);
        }
        self.announce_m8_square(at, PacketType::AnimalHitPlayer, body);
        if self.player_god_mode(player) || !self.bodies.contains_key(&player) {
            return;
        }
        let part = Part::ALL[self.craft_wear_rng.below(Part::ALL.len() as u32) as usize];
        if let Some(mut armor) = Armor::read(self, player) {
            let catalog = self.inventory.catalog();
            let blocked =
                (self.craft_wear_rng.below(100) as f32) < armor.blade_defense(catalog, part);
            if blocked {
                armor.blocked_hit(catalog, part, &mut self.craft_wear_rng)
            } else {
                armor.add_hole(catalog, part, &mut self.craft_wear_rng)
            }
            if armor.changed() && armor.commit(self, player, Vec::new()).is_ok() {
                armor.publish(self, player)
            }
            if blocked {
                return;
            }
        }
        let scale = match part {
            Part::Head | Part::Neck => 4.,
            Part::TorsoUpper => 2.,
            _ => 1.,
        };
        let severity = match self.sandbox.injury_severity {
            1 => 0.5,
            3 => 1.5,
            _ => 1.,
        };
        contact_wound(
            self.bodies.get_mut(&player).unwrap(),
            part,
            false,
            Some(laceration),
            severity,
            &mut self.craft_wear_rng,
        );
        self.m8_player_damage(player, -1, part, damage * scale, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::{populate_species, tests::with_hen};

    fn ram() -> Game {
        let mut game = with_hen();
        let mut species = populate_species(&nec_game::find_media_dir().unwrap());
        let ram = species.remove("ram").unwrap();
        assert_eq!((ram.attack_damage, ram.attack_dist), (0.5, 2.));
        assert!(ram.knockdown && ram.laceration && ram.attack_if_stressed);
        game.animals.species.insert("ram".to_owned(), ram);
        let a = game.animals.records.get_mut(&1).unwrap();
        a.kind = "ram".to_owned();
        a.stress = 1.;
        game.positions.insert(1, (10.5, 10.5, 0.));
        game
    }

    #[test]
    fn nearby_motion_stresses_only_unfamiliar_observed_domestic_animals() {
        use nec_proto::zombie::PlayerPosition as Motion;
        let mut game = crate::game::animals::tests::with_hen();
        game.animals.known.entry(1).or_default().insert(1);
        game.animals.player_motion_ms.insert(1, 0);
        game.sample_animal_proximity(0);
        let mut now = 0;
        for (flags, distance, acceptance, adds) in [
            (Motion::RUNNING, 1., 0., false),
            (Motion::DEFERRED_MOVEMENT, 1., 0., false),
            (Motion::DEFERRED_MOVEMENT | Motion::SPRINTING, 10., 0., false),
            (Motion::DEFERRED_MOVEMENT | Motion::RUNNING, 1., 70., false),
            (Motion::DEFERRED_MOVEMENT | Motion::SPRINTING, 1., 0., true),
            (Motion::DEFERRED_MOVEMENT | Motion::RUNNING, 9.9, 0., true),
        ] {
            let at = Motion { player: 1, x: 10.5 + distance, y: 10.5, z: 0. };
            game.positions.insert(1, (at.x, at.y, at.z));
            let mut packet = at.disconnected_snapshot(&[]);
            packet[28..30].copy_from_slice(&flags.to_be_bytes());
            let end = packet.len();
            packet[end - 3] = 0;
            assert_eq!(Motion::movement_flags(&packet).unwrap(), flags);
            game.latest_player_motion.insert(1, packet);
            game.animals.acceptance.insert((1, 1), acceptance);
            now += 100;
            game.world_age += 4.8 / (120. * game.sandbox.minutes_per_day() as f64);
            game.sample_animal_proximity(now);
            game.sample_animal_proximity(now);
            let points = game.animals.running_stress.remove(&1).unwrap_or_default();
            assert!((points - if adds { 0.0048 } else { 0. }).abs() < 0.00001);
        }
        game.world_age += 0.001;
        game.sample_animal_proximity(1000);
        assert!(game.animals.running_stress.is_empty());
    }

    #[test]
    fn isolated_run_and_sprint_apply_the_same_gene_scaled_increment() {
        use nec_proto::zombie::PlayerPosition as Motion;
        // BaseAnimalBehavior.spotted passes multiplier / 1000 to
        // IsoAnimal.changeStress. Measure before whole-point replication.
        for (movement, moves) in [
            (0, false),
            (Motion::SPRINTING, false),
            (Motion::DEFERRED_MOVEMENT | Motion::RUNNING, true),
            (Motion::DEFERRED_MOVEMENT | Motion::SPRINTING, true),
        ] {
            let mut game = crate::game::animals::tests::with_hen();
            let mut hen = game.animals.records[&1].clone();
            let player = Motion { player: 1, x: 11.5, y: 10.5, z: 0. };
            let mut packet = player.disconnected_snapshot(&[]);
            packet[28..30].copy_from_slice(&movement.to_be_bytes());
            let end = packet.len();
            packet[end - 3] = 0;
            game.positions.insert(1, (player.x, player.y, player.z));
            game.latest_player_motion.insert(1, packet);
            game.animals.known.entry(1).or_default().insert(1);
            game.animals.acceptance.insert((1, 1), 0.);
            game.sample_animal_proximity(0);
            for step in 1..=100 {
                game.animals.player_motion_ms.insert(1, step * 100);
                game.world_age += 4.8 / (120. * game.sandbox.minutes_per_day() as f64);
                game.sample_animal_proximity(step * 100);
            }
            let points = game.animals.running_stress.get(&1).copied().unwrap_or_default();
            assert!((points - if moves { 0.48 } else { 0. }).abs() < 0.00001);
            for (high, factor) in [(false, 1.5), (true, 0.15)] {
                let genes = game.animals.needs.entry(1).or_default();
                genes.stress = Some(0.5);
                genes.high_stress = high;
                hen.stress = 0.15;
                game.change_animal_stress(&mut hen, points);
                assert!((hen.stress - (0.15 + points * factor / 100.)).abs() < 0.000001);
            }
        }
    }

    #[test]
    fn smoke_on_the_animal_square_blocks_spotting_before_acceptance_and_stress() {
        use nec_proto::zombie::PlayerPosition as Motion;
        let mut game = ram();
        let at = game.animals.records[&1].at();
        game.animals.known.entry(1).or_default().insert(1);
        game.animals.player_motion_ms.insert(1, 0);
        let mut packet = Motion { player: 1, x: 11.5, y: 10.5, z: 0. }.disconnected_snapshot(&[]);
        let flags = Motion::DEFERRED_MOVEMENT | Motion::SPRINTING;
        packet[28..30].copy_from_slice(&flags.to_be_bytes());
        let end = packet.len();
        packet[end - 3] = 0;
        assert_eq!(Motion::movement_flags(&packet).unwrap(), flags);
        game.latest_player_motion.insert(1, packet);
        game.positions.insert(1, (11.5, 10.5, 0.));
        game.sample_animal_proximity(0);
        game.test_brush_contact(at, true);
        game.world_age += 0.001;
        game.sample_animal_proximity(100);
        assert!(game.animals.running_stress.is_empty());
        assert!(!game.check_stressed_player(1));
        assert!(game.animals.acceptance.is_empty());

        game.test_brush_contact(at, false);
        game.test_brush_contact((11, 10, 0), true);
        game.world_age += 0.001;
        game.sample_animal_proximity(200);
        assert!(game.animals.running_stress[&1] > 0.);
        assert!(game.animals.acceptance.contains_key(&(1, 1)));
    }

    #[test]
    fn ram_requires_high_stress_unfamiliar_visible_and_nearby_player() {
        let mut game = ram();
        game.animals.records.get_mut(&1).unwrap().stress = 0.8;
        assert!(!game.check_stressed_player(1));
        game.animals.records.get_mut(&1).unwrap().stress = 1.;
        game.animals.acceptance.insert((1, 1), 30.);
        for _ in 0..100 {
            assert!(!game.check_stressed_player(1));
        }
        game.animals.acceptance.insert((1, 1), 0.);
        game.positions.insert(1, (20.5, 10.5, 0.));
        assert!(!game.check_stressed_player(1));
        game.positions.insert(1, (10.5, 10.5, 1.));
        game.animal_contact(1, 1);
        game.positions.insert(1, (13.1, 10.5, 0.));
        game.animal_contact(1, 1);
        assert!(game.animals.player_cooldown.is_empty());
        game.positions.insert(1, (10.5, 10.5, 0.));
        assert!((0..100).any(|_| game.check_stressed_player(1)));
        assert!(game.resting_after_contact(1));
    }

    #[test]
    fn ram_contact_matches_stock_frame_and_waits_for_game_time() {
        let mut game = ram();
        let mut genes = Needs::default();
        genes.strength = Some(0.2937314);
        game.animals.needs.insert(1, genes);
        game.animal_contact(1, 1);
        game.animal_contact(1, 1);
        let packets: Vec<_> = game
            .outbox
            .iter()
            .filter(|m| m.kind == PacketType::AnimalHitPlayer)
            .collect();
        assert_eq!(packets.len(), 1);
        let bytes = &packets[0].payload;
        assert_eq!(bytes.len(), 59);
        assert_eq!(&bytes[..9], &[0, 1, 0, 1, 1, 0, 16, 0, 11]);
        assert_eq!(&bytes[9..20], b"HitReaction");
        assert_eq!(&bytes[34..39], &[0x3f, 0x80, 0, 0, 9]);
        assert_eq!(&bytes[54..], &[0, 0x3e, 0x16, 0x63, 0xf6]);
        game.world_age = game.animals.player_cooldown[&1];
        assert!(!game.resting_after_contact(1));
    }
}
