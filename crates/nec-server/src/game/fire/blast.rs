//! Apply the fire and smoke portion of a throwable impact to live world state.
use super::{At, Game};
use nec_game::{
    loot::Rng,
    scripts::ThrowableScript,
    thrown::{blast_squares, BlastMode, BlastSquare},
};

impl Game {
    /// Plan using the same per-mode iteration and independent random rolls as
    /// stock. Damage and instant square burning are separate impact effects.
    pub(in crate::game) fn plan_blast_squares(
        &self,
        at: At,
        weapon: &ThrowableScript,
        rng: &mut Rng,
    ) -> Vec<(BlastMode, BlastSquare)> {
        let chance = weapon.fire_starting_chance.unwrap_or(0);
        let mut result = Vec::new();
        let mut line_clear = self.blast_line_checker(at);
        for (mode, radius) in [
            (BlastMode::Explosion, weapon.explosion_range.unwrap_or(0)),
            (BlastMode::Fire, weapon.fire_range.unwrap_or(0)),
            (BlastMode::Smoke, weapon.smoke_range.unwrap_or(0)),
        ] {
            if radius <= 0 {
                continue;
            }
            result.extend(
                blast_squares(
                    at,
                    radius,
                    chance,
                    mode,
                    |target| {
                        !self.non_pvp_zone_at(target.0, target.1) && line_clear(target)
                    },
                    rng,
                )
                .into_iter()
                .map(|square| (mode, square)),
            );
        }
        result
    }

    /// Commit all selected flame objects with the caller's impact records.
    /// Publication happens only after the complete topology batch succeeds.
    pub(in crate::game) fn commit_blast_ignition(
        &mut self,
        plan: &[(BlastMode, BlastSquare)],
        energy: i32,
        mut extra: Vec<nec_persist::StoreWrite>,
    ) -> Result<usize, &'static str> {
        let mut staged = std::collections::BTreeMap::new();
        let mut next = self.next_object_id();
        let sprite = self.fire_sprite();
        for (mode, square) in plan.iter().filter(|(_, square)| square.ignite) {
            let at = square.at;
            let smoke = *mode == BlastMode::Smoke;
            if staged.contains_key(&at) || self.fires.flames.len() + staged.len() >= super::MAX_FIRES
                || !self.brush_fire_allowed(at, smoke, true) {
                continue;
            }
            let sprite = sprite.ok_or("fire sprite unavailable")?;
            let id = next.ok_or("fire identity exhausted")?;
            next = id.checked_add(1);
            let energy = if energy > 0 && !smoke {
                energy.saturating_sub(self.brush_floor_requirement(at).unwrap_or(0)).max(5)
            } else { energy };
            let flame = super::Flame::new(id, self.world_age, self.brush_ticks_per_hour(), energy, smoke);
            let mut rows = self.objects_on_site(at);
            rows.push(flame.object(self.world_age, sprite).ok_or("invalid flame object")?);
            extra.push(flame.write(at)?);
            staged.insert(at, (rows, flame));
        }
        for at in staged.keys() {
            self.settle_square_player_fire(*at)?;
        }
        let rows = staged.iter().map(|(at, (rows, _))| (*at, rows.clone())).collect();
        self.commit_topologies(rows, &[], extra)?;
        let smoke_squares: Vec<_> = plan.iter().filter(|(mode, _)| *mode == BlastMode::Smoke)
            .map(|(_, square)| square.at).collect();
        // Stock disorients zombies even when the smoke creation roll fails.
        // This follows the commit so a failed activation cannot change targets.
        self.zombies.disorient_in_smoke(&smoke_squares);
        let count = staged.len();
        for (at, (_, flame)) in staged {
            self.publish_flame(at, flame);
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blast_plan_preserves_uncached_sightlines_and_roll_order() {
        let media = nec_game::find_media_dir().expect("blast fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let center = (10755, 9413, 0);
        let weapon = ThrowableScript {
            explosion_range: Some(7),
            fire_range: Some(5),
            smoke_range: Some(6),
            fire_starting_chance: Some(35),
            ..Default::default()
        };
        let mut expected_rng = Rng::new(42);
        let mut expected = Vec::new();
        let mut blocked = false;
        for (mode, radius) in [(BlastMode::Explosion, 7), (BlastMode::Fire, 5), (BlastMode::Smoke, 6)] {
            expected.extend(
                blast_squares(center, radius, 35, mode, |target| {
                    if game.site(target).is_none() || game.non_pvp_zone_at(target.0, target.1) {
                        return false;
                    }
                    let clear = game.heat_line_clear(center, target);
                    blocked |= !clear;
                    clear
                }, &mut expected_rng)
                .into_iter()
                .map(|square| (mode, square)),
            );
        }
        assert!(blocked, "fixture should include blocked sightlines");
        let mut actual_rng = Rng::new(42);
        assert_eq!(game.plan_blast_squares(center, &weapon, &mut actual_rng), expected);
        assert_eq!(actual_rng.below(1 << 20), expected_rng.below(1 << 20));
    }

    #[test]
    fn smoke_without_ignition_roll_still_disorients_after_commit() {
        let mut game = crate::game::tests::game();
        let mut zombie = nec_proto::zombie::ZombiePacket::new(7,10.5,20.5);
        zombie.real_state = Some(10);
        game.zombies.insert(zombie);
        let plan = vec![(BlastMode::Smoke, BlastSquare { at: (10,20,0), ignite: false, burn: false })];
        game.commit_blast_ignition(&plan,40,Vec::new()).unwrap();
        assert_eq!(game.zombies.packet(7).unwrap().real_state,Some(0));
        assert_eq!(game.zombies.packet(7).unwrap().target.unwrap().target,-1);
    }

    #[test]
    fn pending_projectile_ignition_is_not_replayed_after_game_recreation() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let flight = nec_game::thrown::FlightRecord {
            owner: "bob".into(), slot: 0,
            item: nec_proto::item::ItemRecord::plain(1, 12345),
            projectile: nec_game::thrown::Projectile { position: [10755.5, 9413.5, 0.0], velocity: [0.0; 3] },
            ticks: 10, impact: Some(nec_game::thrown::Collision::Ground),
        };
        let weapon = ThrowableScript { fire_range: Some(1), explosion_range: Some(1), explosion_power: Some(10), fire_starting_chance: Some(100), ..Default::default() };
        game.ignite_projectile_impact(&flight, &weapon).unwrap();
        assert!(!game.fires.flames.is_empty());
        let marker = nec_persist::Key::Meta("throw:ignition:12345".into());
        let saved = game.inventory.store().get(&marker).unwrap();
        let plan: Vec<(u8, (i32, i32, i32), bool, bool)> = serde_json::from_slice(&saved).unwrap();
        assert!(plan.iter().any(|row| row.0 == 1 && row.2));
        game.burn_projectile_impact(&flight, &weapon).unwrap();
        assert!(game.inventory.store().get(&nec_persist::Key::Meta("throw:burn:12345:10755,9413,0".into())).is_some());
        game.outbox.clear();
        game.ignite_projectile_impact(&flight, &weapon).unwrap();
        game.burn_projectile_impact(&flight, &weapon).unwrap();
        assert!(game.outbox.is_empty());
        let mut game = Game::new(game.inventory);
        game.ignite_projectile_impact(&flight, &weapon).unwrap();
        game.burn_projectile_impact(&flight, &weapon).unwrap();
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.store().get(&marker), Some(saved));
    }

    #[test]
    fn blast_plan_uses_loaded_map_and_ignites_persistent_fire() {
        let media = nec_game::find_media_dir().expect("blast fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        let at = (10755, 9413, 0);
        let weapon = ThrowableScript {
            fire_range: Some(1),
            fire_starting_chance: Some(100),
            ..Default::default()
        };
        let plan = game.plan_blast_squares(at, &weapon, &mut Rng::new(42));
        assert!(plan
            .iter()
            .any(|(mode, square)| *mode == BlastMode::Fire && square.at == at && square.ignite));
        let marker = nec_persist::Key::Meta("test:blast-commit".into());
        assert!(game.commit_blast_ignition(&plan, 40, vec![nec_persist::StoreWrite::put(marker.clone(), vec![1])]).unwrap() > 0);
        assert_eq!(game.inventory.store().get(&marker), Some(vec![1]));
        assert!(game.fires.flames.values().any(|flame| !flame.smoke));
        let ids: std::collections::HashSet<_> = game.fires.flames.values().map(|flame| flame.id).collect();
        assert_eq!(ids.len(), game.fires.flames.len());
        for (at, flame) in &game.fires.flames {
            assert!(game.inventory.store().get(&super::super::storage(super::super::FIRE, *at)).is_some());
            assert!(game.objects_on_site(*at).iter().any(|object| object.id == flame.id));
        }
    }
}
