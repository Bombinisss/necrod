//! Multiplayer Safety timers and the interval between a lost transport and logout.
use super::{Game, PacketType, PlayerSafety, Target};

pub(super) struct DelayedExit {
    pub(super) deadline: u64,
    next_snapshot: u64,
}

impl Game {
    // Stock counts down the toggle first, then the cooldown. Both clocks
    // pause inside a non-PvP zone, unlike the disconnect deadline.
    fn cooldown_clock(&self, id: i16) -> u64 {
        let now = self
            .safety_zone_since
            .get(&id)
            .copied()
            .unwrap_or_else(|| self.now_ms());
        match self.safety_toggles.get(&id) {
            Some(PlayerSafety::Toggle { due_ms, .. }) => now.max(*due_ms),
            _ => now,
        }
    }

    pub(super) fn remaining_safety_cooldown(&self, id: i16) -> u64 {
        self.safety_cooldowns
            .get(&id)
            .map_or(0, |end| end.saturating_sub(self.cooldown_clock(id)))
    }

    pub(super) fn record_safety_contact(&mut self, actor: i16, target: i16, contacts: usize) {
        let increment = self.services.safety_cooldown_ms();
        if let Some(exit) = self.delayed_exits.get_mut(&target) {
            exit.deadline = exit
                .deadline
                .saturating_add(increment.saturating_mul(contacts as u64));
        }
        if !self.safety_state(actor).enabled {
            let start = self.cooldown_clock(actor);
            let end = self.safety_cooldowns.entry(actor).or_default();
            *end = (*end).max(start).saturating_add(increment);
            self.push(
                Target::Near,
                PacketType::ChangeSafety,
                self.safety_state(actor).encode_update(actor),
            );
        }
    }

    /// The socket closes immediately. Keep the player and account until
    /// GameServer.DelayedConnection would remove them from the world.
    pub(crate) fn transport_gone(&mut self, id: i16) {
        let delay = self.services.safety_disconnect_ms();
        let safety = self.safety_state(id);
        if delay == 0
            || !self.health_rules.pvp
            || !self.health_rules.safety
            || !self.positions.contains_key(&id)
            || self.dead.contains(&id)
            || (safety.toggle <= 0.0 && safety.cooldown <= 0.0)
        {
            self.session_gone(id);
            return;
        }
        let now = self.now_ms();
        self.delayed_exits.entry(id).or_insert(DelayedExit {
            deadline: now + delay,
            next_snapshot: now + 1000,
        });
        self.zombies.connection_gone(id, now);
        self.send_disconnected_snapshot(id);
    }

    fn send_disconnected_snapshot(&mut self, id: i16) {
        let Some(&(x, y, z)) = self.positions.get(&id) else {
            return;
        };
        let position = nec_proto::zombie::PlayerPosition {
            player: id,
            x,
            y,
            z,
        };
        let motion = self.latest_player_motion.entry(id).or_default();
        *motion = position.disconnected_snapshot(motion);
        let payload = motion.clone();
        for viewer in self.zombie_connections() {
            if viewer.relevant_to(x, y, f32::from(viewer.relevant_range) * 8.0) {
                if self.remote_players.contains(&(viewer.id, id)) {
                    self.push(
                        Target::Player(viewer.id),
                        PacketType::PlayerUpdateReliable,
                        payload.clone(),
                    );
                } else {
                    self.ensure_remote_player(viewer.id, id);
                }
            }
        }
    }

    pub(super) fn finish_delayed_exits(&mut self, now: u64) {
        let mut updates = Vec::new();
        for (&id, exit) in &mut self.delayed_exits {
            if now > exit.deadline || self.dead.contains(&id) {
                updates.push((id, true));
            } else if now >= exit.next_snapshot {
                exit.next_snapshot = now + 1000;
                updates.push((id, false));
            }
        }
        for (id, expired) in updates {
            if expired {
                self.session_gone(id);
            } else {
                self.send_disconnected_snapshot(id);
            }
        }
    }
}
