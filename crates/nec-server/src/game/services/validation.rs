//! Dedicated connection validation. Timers use the server clock, not in-game minutes.
mod events;
use super::{experience::PERKS, Game};
use nec_game::condition::has_trait;
use nec_proto::health::Condition;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct State {
    counters: BTreeMap<(&'static str, &'static str), u32>,
    log_after: Option<u64>,
    cooled: u64,
    sampled: u64,
    movement: u64,
    speed: [SpeedSample; 4],
    events: [events::Window; 4],
    teleported: [Option<u64>; 4],
    getting_up: [bool; 4],
    role_until: Option<u64>,
    god_off_until: Option<u64>,
    xp: Vec<(f32, i32, f32)>,
}

#[derive(Clone, Copy, Default)]
struct SpeedSample {
    at: u64,
    position: Option<[f32; 2]>,
    tiles_per_second: f32,
    seated: bool,
    hit_vehicle: Option<i16>,
}

impl SpeedSample {
    fn update(&mut self, now: u64, next: [f32; 2], seated: bool, hit: Option<i16>) {
        let elapsed = now.saturating_sub(self.at);
        if elapsed
            > if self.position.is_none() {
                15_000
            } else {
                1_000
            }
        {
            if let Some([x, y]) = self.position.filter(|p| *p != [0., 0.]) {
                self.tiles_per_second = (x - next[0]).hypot(y - next[1]) * 1000. / elapsed as f32;
            }
            self.position = Some(next);
            self.at = now;
            self.seated = seated;
            self.hit_vehicle = hit;
        } else if hit.is_some() {
            self.hit_vehicle = hit;
        }
    }
}
impl Game {
    pub(in crate::game) fn validation_teleport(&mut self, player: i16) {
        let id = self.connection_owner(player);
        let slot = self.slots.get(&player).copied().unwrap_or(0) as usize;
        let now = self.now_ms();
        if let Some(stamp) = self
            .services
            .online
            .get_mut(&id)
            .and_then(|p| p.validation.teleported.get_mut(slot))
        {
            *stamp = Some(now);
        }
        self.reset_speed_sample(player);
    }

    fn reset_speed_sample(&mut self, player: i16) {
        let id = self.connection_owner(player);
        let slot = self.slots.get(&player).copied().unwrap_or(0) as usize;
        let now = self.now_ms();
        if let Some(sample) = self
            .services
            .online
            .get_mut(&id)
            .and_then(|p| p.validation.speed.get_mut(slot))
        {
            *sample = SpeedSample {
                at: now,
                ..Default::default()
            };
        }
    }

    pub(in crate::game) fn speed_limit_exceeded(
        &mut self,
        sender: i16,
        player: i16,
        now: u64,
        next: [f32; 2],
        seated: bool,
        hit: Option<i16>,
    ) -> bool {
        if self.services.options.int("AntiCheatSpeed") == 4 || self.dead.contains(&player) {
            return false;
        }
        let id = self.connection_owner(player);
        let slot = self.slots.get(&player).copied().unwrap_or(0) as usize;
        let Some(sample) = self
            .services
            .online
            .get_mut(&id)
            .and_then(|p| p.validation.speed.get_mut(slot))
        else {
            return false;
        };
        sample.update(now, next, seated, hit);
        let sample = *sample;
        if sample.tiles_per_second <= 10.0 {
            return false;
        }
        let vehicle = sample.seated
            || sample
                .hit_vehicle
                .zip(sample.position)
                .is_some_and(|(car, at)| self.near_recent_vehicle_path(car, at));
        let limit = if vehicle {
            self.services
                .options
                .value("SpeedLimit")
                .parse()
                .unwrap_or(70.0)
        } else {
            20.0
        };
        if sample.tiles_per_second <= limit {
            return false;
        }
        let sender = self.connection_owner(sender);
        if [
            "TeleportToPlayer",
            "TeleportToCoordinates",
            "TeleportPlayerToAnotherPlayer",
            "UseFastMoveCheat",
        ]
        .iter()
        .any(|cap| self.has_capability(sender, cap))
        {
            return false;
        }
        let Some(actor) = self
            .services
            .online
            .get(&sender)
            .map(|p| p.username.clone())
        else {
            return false;
        };
        let packet = if player == sender && !seated {
            "PlayerPacket"
        } else {
            "VehiclePhysicsPacket"
        };
        self.validation_failure(
            sender,
            &actor,
            "AntiCheatSpeed",
            "Speed",
            &format!(
                "{packet}: speed={:.6} > limit={limit:.6}",
                sample.tiles_per_second
            ),
        );
        true
    }
}

impl Game {
    pub(in crate::game) fn reject_distant_contact(
        &mut self, player: i16, packet: &str, distance: f32,
    ) -> bool {
        if distance <= 10.0 || self.services.options.int("AntiCheatHit") == 4 {
            return false;
        }
        let owner = self.connection_owner(player);
        if !self.services.online.get(&owner).is_some_and(|p| p.joined) {
            return false;
        }
        self.report_hit_validation(player, "HitShortDistance", packet,
            &format!("distance={distance:.6} > range=10"));
        true
    }

    pub(in crate::game) fn report_hit_validation(
        &mut self, player: i16, check: &'static str, packet: &str, reason: &str,
    ) {
        let owner = self.connection_owner(player);
        let Some(peer) = self.services.online.get(&owner).filter(|p| p.joined) else {
            return;
        };
        let actor = peer.username.clone();
        self.validation_failure(owner, &actor, "AntiCheatHit", check, &format!("{packet}: {reason}"));
    }

    /// All three stock packet checks share a policy but keep independent counters.
    pub(super) fn role_changed_at(&mut self, player: i16, now: u64) {
        if let Some(peer) = self.services.online.get_mut(&player) {
            peer.validation.role_until = Some(now.saturating_add(2_000));
        }
    }

    pub(super) fn god_disabled(&mut self, player: i16) {
        let now = self.now_ms();
        if let Some(peer) = self.services.online.get_mut(&player) {
            peer.validation.god_off_until = Some(now.saturating_add(500));
        }
    }

    pub(in crate::game) fn reject_player_mode(
        &mut self, player: i16, flags: i16, kind: nec_proto::PacketType, now: u64,
    ) -> bool {
        // NetworkPlayerVariables.Flags and IsoPlayer.getAnticheatMask.
        const GOD: i16 = 1 << 10;
        const DEBUG: i16 = 1 << 11;
        if flags & (GOD | DEBUG) == 0 || self.services.options.int("AntiCheatPermission") == 4 {
            return false;
        }
        let owner = self.connection_owner(player);
        if self.has_capability(owner, "ToggleGodModHimself") {
            return false;
        }
        let Some(peer) = self.services.online.get(&owner) else { return false };
        let state = self.services.online.get(&player).map(|p| &p.validation);
        if state.is_some_and(|s| s.role_until.is_some_and(|end| now <= end)) {
            return false;
        }
        let invalid_god = flags & GOD != 0 && !self.player_god_mode(player)
            && !state.is_some_and(|s| s.god_off_until.is_some_and(|end| now <= end));
        let invalid_debug = flags & DEBUG != 0 && !self.has_capability(owner, "ConnectWithDebug");
        if !invalid_god && !invalid_debug {
            return false;
        }
        let reason = match kind {
            nec_proto::PacketType::PlayerUpdateReliable => "PlayerPacketReliable: invalid mode",
            _ => "PlayerPacketUnreliable: invalid mode",
        };
        let actor = peer.username.clone();
        self.validation_failure(owner, &actor, "AntiCheatPermission", "Power", reason);
        true
    }

    pub(crate) fn packet_failure(&mut self, id: i16, check: &'static str, reason: &str) {
        if self.services.options.int("AntiCheatPacketException") == 4 {
            return;
        }
        let Some(peer) = self.services.online.get(&id).filter(|p| p.joined) else {
            return;
        };
        let actor = peer.username.clone();
        self.validation_failure(id, &actor, "AntiCheatPacketException", check, reason);
    }

    pub(in crate::game) fn clip_get_up_state(&mut self, player: i16, getting_up: bool) {
        let id = self.connection_owner(player);
        let slot = self.slots.get(&player).copied().unwrap_or(0) as usize;
        if let Some(state) = self
            .services
            .online
            .get_mut(&id)
            .and_then(|p| p.validation.getting_up.get_mut(slot))
        {
            *state = getting_up;
        }
    }

    pub(in crate::game) fn reject_blocked_motion(
        &mut self,
        player: i16,
        next: (f32, f32, f32),
        hit: i16,
        kind: nec_proto::PacketType,
    ) -> bool {
        use crate::game::topology::position_square;
        if self.services.options.int("AntiCheatNoClip") == 4 {
            return false;
        }
        let id = self.connection_owner(player);
        let slot = self.slots.get(&player).copied().unwrap_or(0) as usize;
        let Some(p) = self.services.online.get(&id).filter(|p| p.joined) else {
            return false;
        };
        let now = self.now_ms();
        if slot >= 4
            || p.validation.getting_up[slot]
            || p.validation.teleported[slot].is_some_and(|at| now.saturating_sub(at) <= 500)
            || p.admin_flags[17] != 0
            || (p.extra[17] != 0 && self.has_capability(id, "ToggleNoclipHimself"))
            || (p.extra[15] != 0 && self.has_capability(id, "UseFastMoveCheat"))
            || self.player_fall_on_front.contains_key(&player)
            || (hit >= 0 && self.near_recent_vehicle_path(hit, [next.0, next.1]))
        {
            return false;
        }
        let Some(&(x, y, z)) = self.positions.get(&player) else {
            return false;
        };
        let (Some(a), Some(b)) = (
            position_square([x, y, z]),
            position_square([next.0, next.1, next.2]),
        ) else {
            return false;
        };
        let Some(why) = self.blocked_passage(player, a, b) else {
            return false;
        };
        let p = self.services.online.get_mut(&id).unwrap();
        let actor = p.username.clone();
        // AntiCheatNoClip.react removes the normal teleport grace after a correction.
        p.validation.teleported[slot] = None;
        self.reset_speed_sample(player);
        self.push(
            super::Target::Player(player),
            nec_proto::PacketType::Teleport,
            nec_proto::command::encode_teleport(player, x, y, z),
        );
        // The log groups identical reasons. Match the stock packet class
        // and square-to-square distance even when the pose is fractional.
        let class = if kind == nec_proto::PacketType::PlayerUpdateUnreliable {
            "PlayerPacketUnreliable"
        } else {
            "PlayerPacketReliable"
        };
        let dx = b.0 as f32 - a.0 as f32;
        let dy = b.1 as f32 - a.1 as f32;
        let dz = b.2 as f32 - a.2 as f32;
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        self.validation_failure(
            id,
            &actor,
            "AntiCheatNoClip",
            "NoClip",
            &format!(
                "{class}: {why} blocked ({},{},{}) => ({},{},{}) len={len:.6}",
                a.0, a.1, a.2, b.0, b.1, b.2
            ),
        );
        true
    }
}

fn threshold(check: &str) -> u32 {
    match check {
        "Speed" | "NoClip" | "PlayerUpdate" => 4,
        "HitLongDistance" | "HitShortDistance" | "HitWeapon" | "XPUpdate" | "Target"
        | "VehicleEnter" => 2,
        _ => 1,
    }
}

// UpdateLimit.Check uses strict comparison and skips catch-up after a long pause.
fn due(now: u64, last: &mut u64, interval: u64) -> bool {
    let elapsed = now.saturating_sub(*last);
    if elapsed <= interval {
        return false;
    }
    *last = if elapsed > interval * 3 {
        now
    } else {
        *last + interval
    };
    true
}

fn boost_factor(c: &Condition, skill: &str, boost: i32) -> f32 {
    let mut factor = match boost {
        1 => 1.0,
        2 => 1.33,
        3 => 1.66,
        _ => 0.25,
    };
    if !matches!(skill, "Fitness" | "Strength") && has_trait(c, "fastlearner") {
        factor *= 1.3;
    }
    if matches!(
        skill,
        "Woodwork"
            | "Carving"
            | "Cooking"
            | "Electricity"
            | "Glassmaking"
            | "FlintKnapping"
            | "Masonry"
            | "Blacksmith"
            | "Mechanics"
            | "Pottery"
            | "Tailoring"
            | "MetalWelding"
    ) && has_trait(c, "crafty")
    {
        factor *= 1.3;
    }
    factor
}

fn boosts(desc: Option<&Vec<u8>>) -> BTreeMap<String, i32> {
    desc.and_then(|d| nec_proto::player::survivor_desc_skill_boosts(d))
        .unwrap_or_default()
}

impl State {
    // SuspiciousActivity belongs to the connection, before character loading.
    pub(super) fn connected(now: u64) -> Self {
        Self { cooled: now, ..Default::default() }
    }

    // AntiCheat.doLogUser shares one strict deadline across all checks.
    pub(super) fn should_log(&mut self, now: u64) -> bool {
        if self.log_after.is_some_and(|deadline| now <= deadline) {
            return false;
        }
        self.log_after = Some(now.saturating_add(1_000));
        true
    }

    // GameServer.sendOptionsToClients resets points, retaining the keys
    // displayed by the admin panel and the original cooldown deadline.
    pub(super) fn options_reloaded(&mut self, now: u64) {
        for value in self.counters.values_mut() {
            *value = 0;
        }
        self.movement = now;
    }

    pub(super) fn user_log_counters(&self) -> Vec<(&'static str, i32)> {
        // RequestUserLogPacket is read with AntiCheat.valueOf. Emit only
        // stock names in EnumMap order, retaining cooled entries at zero.
        const ORDER: &[&str] = &[
            "Safety", "HitVehicle", "HitLongDistance", "HitShortDistance", "HitWeapon",
            "PacketRakNet", "PacketException", "PacketType", "XPUpdate", "ChecksumUpdate",
            "Target", "PlayerUpdate", "VehicleEnter", "Power", "Capability", "SafeHouseOwner",
            "SafeHouseMember", "SafeHousePlayer", "Speed", "NoClip",
        ];
        ORDER.iter().filter_map(|&name| {
            self.counters.iter().find_map(|(&(_, check), &count)| {
                (check == name).then_some((name, count.min(i32::MAX as u32) as i32))
            })
        }).collect()
    }

    pub(super) fn report(&mut self, option: &'static str, check: &'static str) -> (u32, u32) {
        let value = self.counters.entry((option, check)).or_default();
        *value = value.saturating_add(1);
        (*value, threshold(check))
    }

    fn excessive_growth(
        &mut self,
        c: &Condition,
        ranks: &BTreeMap<String, i32>,
        rules: &nec_game::experience::Rules,
    ) -> bool {
        for (skill, previous) in PERKS.split_whitespace().zip(&mut self.xp) {
            let current = c.skill_xp(skill);
            let rank = ranks.get(skill).copied().unwrap_or(0);
            // AntiCheatXPUpdate uses the larger of the current and previous
            // bonus since a gain can finish the last level of the book.
            let bonus = c.book_bonuses.get(skill).map_or(1.0, |b| b.multiplier.max(1.0));
            let (old, prior_rank, prior_bonus) = std::mem::replace(previous, (current, rank, bonus));
            let limit = 1000.0
                * f64::from(bonus.max(prior_bonus))
                * f64::from(rules.sandbox_rate(skill).max(1.0))
                * f64::from(boost_factor(c, skill, rank.max(prior_rank)));
            if f64::from(current - old) > limit {
                return true;
            }
        }
        false
    }
}

impl Game {
    pub(in crate::game) fn start_validation(&mut self, id: i16, now: u64) {
        if let Some(player) = self.services.online.get_mut(&id) {
            player.validation = State {
                cooled: player.validation.cooled,
                counters: std::mem::take(&mut player.validation.counters),
                log_after: player.validation.log_after,
                sampled: now,
                speed: [SpeedSample {
                    at: now,
                    ..Default::default()
                }; 4],
                movement: now,
                ..Default::default()
            };
            self.sync_validation_xp(id);
        }
    }

    pub(super) fn sync_validation_xp(&mut self, id: i16) {
        let (Some(player), Some(body)) = (self.services.online.get_mut(&id), self.bodies.get(&id))
        else {
            return;
        };
        let ranks = boosts(self.descriptors.get(&id));
        let xp = &mut player.validation.xp;
        // NetworkCharacterAI.setXpBoost returns 1 for a perk with no previous entry.
        if xp.is_empty() {
            xp.resize(PERKS.split_whitespace().count(), (0.0, 1, 1.0));
        }
        for (skill, entry) in PERKS.split_whitespace().zip(xp) {
            entry.0 = body.condition.skill_xp(skill);
            entry.2 = body.condition.book_bonuses.get(skill).map_or(1.0, |b| b.multiplier.max(1.0));
            if let Some(rank) = ranks.get(skill) {
                entry.1 = *rank;
            }
        }
    }

    pub(in crate::game) fn received_movement(&mut self, id: i16, now: u64) {
        let id = self.connection_owner(id);
        if let Some(player) = self.services.online.get_mut(&id) {
            player.validation.movement = now;
        }
    }

    pub(in crate::game) fn player_validation_enabled(&self) -> bool {
        self.services.options.int("AntiCheatPlayer") != 4
    }

    pub(in crate::game) fn invalid_player_action(
        &mut self,
        id: i16,
        check: &'static str,
        reason: &str,
    ) -> bool {
        let id = self.connection_owner(id);
        let Some(player) = self.services.online.get(&id).filter(|p| p.joined) else {
            return false;
        };
        if !self.player_validation_enabled() {
            return false;
        }
        let actor = player.username.clone();
        self.validation_failure(id, &actor, "AntiCheatPlayer", check, reason);
        true
    }

    pub(in crate::game) fn tick_validation(&mut self, now: u64) {
        let player_enabled = self.player_validation_enabled();
        let xp_enabled = self.services.options.int("AntiCheatXP") != 4;
        let mut reports = Vec::new();
        let mut notices = Vec::new();
        for (&id, player) in &mut self.services.online {
            let state = &mut player.validation;
            if self.delayed_exits.contains_key(&id) || self.clock_fast_forward {
                state.movement = now;
                continue;
            }
            if due(now, &mut state.cooled, 150_000) {
                for (&(option, check), count) in &mut state.counters {
                    if *count == 0 {
                        continue;
                    }
                    *count -= 1;
                    let action = match self.services.options.int(option) {
                        1 => "Ban",
                        2 => "Kick",
                        3 => "Log",
                        _ => continue,
                    };
                    notices.push(format!("Anti-cheat=\"{check}\" is triggered for connection=\"{}\" server-option=\"{option}\" reason=\"cooldown\" counter={count}/{} action=\"{action}\" ping={}",player.username,threshold(check),player.latency));
                }
            }
            if !player.joined {
                state.movement = now;
                continue;
            }
            if xp_enabled && due(now, &mut state.sampled, 60_000) {
                if let Some(body) = self.bodies.get(&id) {
                    if state.excessive_growth(
                        &body.condition,
                        &boosts(self.descriptors.get(&id)),
                        &self.experience,
                    ) {
                        reports.push((id, player.username.clone(), "AntiCheatXP", "XPUpdate"));
                    }
                }
            }
            if self.dead.contains(&id) || self.pending_player_deaths.contains_key(&id) {
                state.movement = now;
            } else if player_enabled && due(now, &mut state.movement, 30_000) {
                reports.push((
                    id,
                    player.username.clone(),
                    "AntiCheatPlayer",
                    "PlayerUpdate",
                ));
            }
        }
        for notice in notices {
            self.admin_chat_notice(&notice);
        }
        for (id, actor, option, check) in reports {
            if check == "PlayerUpdate"
                && (self.seated_position(id).is_some()
                    || (1..4)
                        .filter_map(|slot| self.local_player(id, slot))
                        .any(|p| self.dead.contains(&p) || self.seated_position(p).is_some()))
            {
                self.received_movement(id, now);
                continue;
            }
            self.validation_failure(id, &actor, option, check, "update failed");
        }
    }
}
