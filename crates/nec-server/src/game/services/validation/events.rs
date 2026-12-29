//! Connection policy for entries in the dedicated PlayerHit wrapper.
//! Consistency, eligibility and account action are separate decisions.
use super::Game;
use nec_game::scripts::WeaponScript;
use nec_proto::{
    item::ItemRecord,
    lifecycle::{HitTarget, PlayerHitEntry},
};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Window {
    entries: VecDeque<(u64, usize)>,
    total: usize,
}

impl Window {
    fn record(&mut self, now: u64, interval: u64, limit: usize, count: usize) -> bool {
        // AttackRateChecker retains entries exactly on the oldest boundary.
        while self
            .entries
            .front()
            .is_some_and(|&(at, _)| now.saturating_sub(at) > interval * 3)
        {
            self.total -= self.entries.pop_front().unwrap().1;
        }
        if count > 0 {
            self.total += count;
            if let Some((_, n)) = self.entries.back_mut().filter(|(at, _)| *at == now) {
                *n += count;
            } else {
                self.entries.push_back((now, count));
            }
        }
        self.total > limit.saturating_mul(3)
    }
}

fn hit_limit(script: &WeaponScript, multi: bool) -> usize {
    let count = script
        .projectile_count
        .unwrap_or(1)
        .saturating_mul(script.max_hit_count.unwrap_or(1000));
    count.max(if multi { 3 } else { 0 }) as usize
}

impl Game {
    fn contact_position(&self, target: &HitTarget) -> Option<(&'static str, f32, f32, bool)> {
        Some(match *target {
            HitTarget::Square([x, y, _]) => ("PlayerHitSquarePacket", x, y, false),
            HitTarget::Object {
                position: [x, y, _],
                ..
            } => ("PlayerHitObjectPacket", x, y, true),
            HitTarget::Zombie { id, .. } => {
                let z = self.zombies.packet(id)?;
                ("PlayerHitZombiePacket", z.x, z.y, true)
            }
            HitTarget::Animal(id) => {
                let ([x, y, _], _) = self.animal_impact(id)?;
                ("PlayerHitAnimalPacket", x, y, true)
            }
            HitTarget::Vehicle(id) => {
                let [x, y, _] = self.contact_vehicle_position(id)?;
                ("PlayerHitVehiclePacket", x, y, false)
            }
            HitTarget::Player { id, .. } => {
                let &(x, y, _) = self.positions.get(&id)?;
                ("PlayerHitPlayerPacket", x, y, true)
            }
            HitTarget::Other => return None,
        })
    }

    pub(in crate::game) fn event_policy_allows(
        &mut self,
        player: i16,
        entry: &PlayerHitEntry,
        script: Option<&WeaponScript>,
        record: Option<&ItemRecord>,
    ) -> bool {
        let owner = self.connection_owner(player);
        if self.services.options.int("AntiCheatHit") == 4
            || !self.services.online.get(&owner).is_some_and(|p| p.joined)
        {
            return true;
        }
        let Some(&(x, y, _)) = self.positions.get(&player) else {
            return false;
        };
        let Some((packet, tx, ty, check_item)) = self.contact_position(&entry.target) else {
            return false;
        };
        let distance = (tx - x).hypot(ty - y);
        if !distance.is_finite() {
            return false;
        }
        let range = f32::from(self.player_relevant_range(owner)) * 8.0 * 1.2;
        if distance > range {
            self.report_hit_validation(
                player,
                "HitLongDistance",
                packet,
                &format!("distance={distance:.6} > range={range:.6}"),
            );
            return false;
        }
        if !check_item {
            return true;
        }
        let Some(script) = script else { return true };
        let tail = record.and_then(ItemRecord::weapon);
        let max_range = tail
            .as_ref()
            .map_or(script.max_range.unwrap_or(1.0), |value| value.max_range);
        let reason = if (distance - 5.0).max(0.0) > max_range {
            format!("distance={distance:.6} is greater than weapon range")
        } else if script.aimed_firearm
            && !self.player_unlimited_ammo(player)
            && record.is_some_and(|r| {
                self.inventory
                    .catalog()
                    .info(r.registry_id())
                    .is_some_and(|info| {
                        self.inventory
                            .catalog()
                            .ammo_registry(&info.script)
                            .is_some()
                    })
            })
            && record
                .and_then(ItemRecord::current_ammo_count)
                .unwrap_or_default()
                <= 0
            && !tail.as_ref().is_some_and(|t| t.round_chambered)
        {
            "not enough ammo".into()
        } else {
            let mode = tail
                .as_ref()
                .and_then(|v| v.fire_mode.as_deref())
                .or(script.fire_mode.as_deref());
            let interval = if !script.aimed_firearm {
                400
            } else if mode == Some("Auto") {
                15
            } else {
                150
            };
            let limit = hit_limit(script, self.sandbox.multi_hit_zombies);
            let now = self.now_ms();
            let slot = self.slots.get(&player).copied().unwrap_or_default() as usize;
            let Some(window) = self
                .services
                .online
                .get_mut(&owner)
                .and_then(|peer| peer.validation.events.get_mut(slot))
            else {
                return false;
            };
            if !window.record(now, interval, limit, entry.hits.len()) {
                return true;
            }
            "attack rate is too high".into()
        };
        self.report_hit_validation(player, "HitWeapon", packet, &reason);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn event_window_counts_across_packets_and_expires_strictly() {
        let mut w = Window::default();
        assert!(!w.record(0, 400, 1, 2));
        assert!(!w.record(0, 400, 1, 1));
        assert!(w.record(1200, 400, 1, 1));
        assert!(!w.record(1201, 400, 1, 2));
        assert!(w.record(1201, 400, 1, 1));
        assert!(!w.record(1300, 15, 1, 3));
        assert_eq!(w.total, 3);
        assert!(w.record(1301, 150, 1, 1));
    }

    #[test]
    fn event_limits_follow_stock_script_defaults_and_sandbox() {
        let mut script = WeaponScript::default();
        assert_eq!(hit_limit(&script, false), 1000);
        script.max_hit_count = Some(1);
        assert_eq!(hit_limit(&script, false), 1);
        assert_eq!(hit_limit(&script, true), 3);
        script.projectile_count = Some(9);
        assert_eq!(hit_limit(&script, true), 9);
    }
}
