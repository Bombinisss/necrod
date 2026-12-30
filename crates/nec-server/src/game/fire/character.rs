use super::super::topology::{position_square, At, Form};
use super::super::{Game, Outgoing, Target};
use nec_game::body_damage::{BodyHealth, Part};
use nec_game::loot::Rng;
use nec_proto::zombie::PlayerPosition;
use nec_proto::PacketType;

// 75 * minutesPerDay ticks per world hour gives three normalized damage
// ticks in a dedicated 100 ms character update at every supported day length.
const UPDATE_TICKS: f64 = 3.0;
const MAX_UPDATES_PER_POLL: usize = 100;
const TICK_EPSILON: f64 = 1e-8;

#[derive(Clone)]
pub(super) struct Cursor {
    age: f64,
    until_update: f64,
    rng: Rng,
}

#[derive(Clone, Copy)]
struct Source {
    start: f64,
    end: f64,
}

impl Cursor {
    fn advance_cold(&mut self, age: f64, elapsed: f64) {
        // Cold updates have no outcomes. Retain their phase without iterating
        // through each elapsed update.
        let remaining = (self.until_update - elapsed).rem_euclid(UPDATE_TICKS);
        self.until_update = if remaining < TICK_EPSILON || UPDATE_TICKS - remaining < TICK_EPSILON {
            UPDATE_TICKS
        } else {
            remaining
        };
        self.age = age;
    }
}

impl Game {
    pub(in crate::game) fn player_on_fire(&self, player: i16) -> bool {
        self.bodies.get(&player).is_some_and(|body| body.on_fire)
    }

    pub(in crate::game) fn start_player_fire_clock(&mut self, player: i16) {
        let seed = self.zombie_seed ^ self.world_age.to_bits() ^ self.now_ms() ^ (player as u64);
        self.fires.characters.insert(
            player,
            Cursor {
                age: self.world_age,
                until_update: UPDATE_TICKS,
                rng: Rng::new(seed),
            },
        );
    }

    pub(in crate::game) fn forget_player_fire_clock(&mut self, player: i16) {
        self.fires.characters.remove(&player);
    }

    pub(super) fn tick_character_fires(&mut self) {
        for player in self.fires.characters.keys().copied().collect::<Vec<_>>() {
            self.advance_player_fire(player, false);
        }
    }

    pub(in crate::game) fn settle_player_fire_clocks(&mut self) {
        for player in self.fires.characters.keys().copied().collect::<Vec<_>>() {
            self.settle_player_fire(player);
        }
    }

    pub(in crate::game) fn settle_player_fire(&mut self, player: i16) -> bool {
        self.advance_player_fire(player, true)
    }

    pub(super) fn settle_square_player_fire(&mut self, at: At) -> Result<(), &'static str> {
        let players: Vec<_> = self
            .fires
            .characters
            .keys()
            .copied()
            .filter(|&player| self.fire_player_square(player) == Some(at))
            .collect();
        for player in players {
            if !self.settle_player_fire(player) {
                return Err("could not settle player fire");
            }
        }
        Ok(())
    }

    fn fire_player_square(&self, player: i16) -> Option<At> {
        let &(x, y, z) = self.positions.get(&player)?;
        position_square([x, y, z])
    }

    fn contact_sources(&self, player: i16) -> [Option<Source>; 2] {
        let Some(at) = self.fire_player_square(player) else {
            return [None; 2];
        };
        if self.seated_position(player).is_some() || self.player_god_mode(player) {
            return [None; 2];
        }
        self.square_contact_sources(at)
    }

    pub(in crate::game) fn live_flame_contact(&self, at: At) -> bool {
        self.square_contact_sources(at).into_iter().flatten().any(|source| {
            source.start <= self.world_age && self.world_age < source.end
        })
    }

    fn square_contact_sources(&self, at: At) -> [Option<Source>; 2] {
        let brush = self.fires.flames.get(&at).and_then(|flame| {
            if flame.smoke || flame.energy <= 0 {
                return None;
            }
            let limit = self.brush_lifetime(at, flame, self.farm_weather().0);
            let rate = flame
                .clock
                .map_or(super::LEGACY_TICKS_PER_HOUR, |clock| clock.rate);
            Some(Source {
                start: flame.started,
                end: self.world_age
                    + (f64::from(limit) - flame.elapsed_ticks(self.world_age)) / rate,
            })
        });
        let camp = self.fires.campfires.get(&at).and_then(|camp| {
            let id = camp.flame.filter(|_| camp.lit && camp.fuel > 0.0)?;
            self.objects_on_site(at)
                .iter()
                .any(|row| {
                    row.id == id
                        && matches!(&row.form, Form::Fixture { class: 32, body, .. }
                        if body.get(36) == Some(&1))
                })
                .then_some(Source {
                    start: camp.flame_started.unwrap_or(camp.update),
                    end: camp.update + camp.fuel / 60.0,
                })
        });
        [brush, camp]
    }

    fn advance_player_fire(&mut self, player: i16, settle: bool) -> bool {
        let Some(mut cursor) = self.fires.characters.get(&player).cloned() else {
            return true;
        };
        let Some(previous) = self.bodies.get(&player).filter(|body| {
            body.overall() > 0.0
                && self.positions.contains_key(&player)
                && !self.dead.contains(&player)
                && !self.pending_player_deaths.contains_key(&player)
        }) else {
            self.forget_player_fire_clock(player);
            return true;
        };
        let rate = self.brush_ticks_per_hour();
        let sources = self.contact_sources(player);
        let god = self.player_god_mode(player);
        let elapsed = (self.world_age - cursor.age) * rate;
        if elapsed <= TICK_EPSILON && !(god && previous.on_fire) {
            return true;
        }
        let has_contact = |age| {
            sources
                .iter()
                .flatten()
                .any(|source| source.end > age && source.start < self.world_age)
        };
        if !previous.on_fire && !has_contact(cursor.age) {
            cursor.advance_cold(self.world_age, elapsed);
            self.fires.characters.insert(player, cursor);
            return true;
        }
        if !god && !settle && elapsed + TICK_EPSILON < cursor.until_update {
            return false;
        }
        let running = self
            .latest_player_motion
            .get(&player)
            .and_then(|motion| PlayerPosition::movement_flags(motion).ok())
            .is_some_and(|flags| flags & PlayerPosition::RUNNING != 0);
        let mut body = previous.clone();
        let mut stopped = god && body.on_fire;
        body.on_fire &= !god;

        for _ in 0..MAX_UPDATES_PER_POLL {
            let elapsed = (self.world_age - cursor.age) * rate;
            if elapsed <= TICK_EPSILON {
                break;
            }
            if !body.on_fire && !has_contact(cursor.age) {
                cursor.advance_cold(self.world_age, elapsed);
                break;
            }
            let due = elapsed + TICK_EPSILON >= cursor.until_update;
            if !due && !settle {
                break;
            }
            let ticks = elapsed.min(cursor.until_update);
            let end = (cursor.age + ticks / rate).min(self.world_age);
            if !body.on_fire
                && due
                && sources
                    .iter()
                    .flatten()
                    .any(|source| source.start < end && end < source.end)
                && cursor.rng.below(23) == 0
            {
                ignite_player(&mut body, &mut cursor.rng, self.sandbox.injury_severity);
            }
            if body.on_fire {
                fire_damage(&mut body, 0.228, ticks);
                if due && cursor.rng.below(if running { 50 } else { 133 }) == 0 {
                    body.on_fire = false;
                    stopped = true;
                }
            } else {
                let contact = contact_ticks(sources, cursor.age, end, rate);
                if contact > 0.0 {
                    fire_damage(&mut body, 0.114, contact);
                }
            }
            cursor.age = end;
            cursor.until_update = if due {
                UPDATE_TICKS
            } else {
                cursor.until_update - ticks
            };
            if body.overall() <= 0.0 {
                body.on_fire = false;
                break;
            }
        }

        if body != *previous {
            let Some(write) = self.profile_write(player, &body) else {
                return false;
            };
            if self.inventory.store_mut().commit(&[write]).is_err() {
                return false;
            }
            let fatal = body.overall() <= 0.0;
            let changed_flag = body.on_fire != previous.on_fire;
            let stopped = stopped && !body.on_fire;
            self.bodies.insert(player, body);
            if fatal {
                self.forget_player_fire_clock(player);
                self.kill_player_by(player, (-1, 0), 0.0);
                return true;
            }
            self.sync_injury(player);
            if changed_flag || stopped {
                self.publish_player_fire(player, stopped);
            }
        }
        let settled = (self.world_age - cursor.age) * rate <= TICK_EPSILON;
        self.fires.characters.insert(player, cursor);
        settled
    }

    pub(in crate::game) fn publish_player_fire(&mut self, player: i16, stopped: bool) {
        let on_fire = self.player_on_fire(player);
        let id = player.to_be_bytes();
        for packet in &mut self.outbox {
            if matches!(
                packet.kind,
                PacketType::PlayerUpdateReliable | PacketType::PlayerUpdateUnreliable
            ) && packet.payload.starts_with(&id)
            {
                let _ = PlayerPosition::set_motion_fire(&mut packet.payload, on_fire);
            }
        }
        let snapshot = self
            .latest_player_motion
            .get_mut(&player)
            .and_then(|motion| {
                PlayerPosition::set_motion_fire(motion, on_fire).ok()?;
                Some(motion.clone())
            });
        let Some(&(x, y, _)) = self.positions.get(&player) else {
            return;
        };
        let recipients: Vec<_> = self
            .zombie_connections()
            .into_iter()
            .filter(|conn| {
                conn.id != player
                    && self.remote_players.contains(&(conn.id, player))
                    && conn.relevant_to(x, y, f32::from(conn.relevant_range) * 8.0)
            })
            .map(|conn| conn.id)
            .collect();
        for observer in recipients.iter().copied() {
            if let Some(payload) = &snapshot {
                self.outbox.push(Outgoing {
                    target: Target::Player(observer),
                    kind: PacketType::PlayerUpdateReliable,
                    payload: payload.clone(),
                    ordered_with_profile: true,
                });
            }
        }
        if stopped {
            let packet = vec![1, id[0], id[1], 34];
            for observer in recipients.into_iter().chain([player]) {
                self.outbox.push(Outgoing {
                    target: Target::Player(observer),
                    kind: PacketType::ObjectChange,
                    payload: packet.clone(),
                    ordered_with_profile: true,
                });
            }
        }
    }
}

fn contact_ticks(sources: [Option<Source>; 2], start: f64, end: f64, rate: f64) -> f64 {
    let [a, b] = sources.map(|source| {
        source.map_or((start, start), |source| {
            let left = source.start.clamp(start, end);
            (left, source.end.clamp(left, end))
        })
    });
    let overlap = (a.1.min(b.1) - a.0.max(b.0)).max(0.0);
    (a.1 - a.0 + b.1 - b.0 - overlap) * rate
}

fn ignite_player(body: &mut BodyHealth, rng: &mut Rng, severity: u8) {
    body.on_fire = true;
    let part = Part::ALL[rng.below(Part::ALL.len() as u32) as usize];
    let scale = match severity {
        1 => 0.5,
        3 => 1.5,
        _ => 1.0,
    };
    let wound = body.part_mut(part);
    wound.burn_time = (50.0 + rng.below(1 << 20) as f32 * (50.0 / (1 << 20) as f32)) * scale;
    wound.need_burn_wash = true;
    wound.last_burn_wash = 0.0;
}

fn fire_damage(body: &mut BodyHealth, per_tick: f32, ticks: f64) {
    let loss = per_tick * ticks as f32 / Part::ALL.len() as f32;
    for part in Part::ALL {
        body.add_damage(part, loss / part.damage_modifier());
    }
}

#[cfg(test)]
mod tests;
