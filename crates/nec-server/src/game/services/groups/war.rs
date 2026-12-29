//! Dedicated WarManager. Wars are session state. Safehouse hit points are durable.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
enum State {
    Ended = 0,
    Started = 1,
    Blocked = 2,
    Refused = 3,
    Claimed = 4,
    Accepted = 5,
    Canceled = 6,
}

pub(super) struct War {
    pub(super) house: i32,
    attacker: String,
    state: State,
    until: i64,
}

impl War {
    fn packet(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i32(&mut out, self.house);
        put_utf(&mut out, &self.attacker);
        put_i32(&mut out, self.state as i32);
        put_i64(&mut out, self.until);
        out
    }
}

impl Services {
    pub(super) fn war_access(&self, house: &House, actor: &str) -> bool {
        if self.group_sessions.wars.is_empty() || !self.options.flag("War") {
            return false;
        }
        let Some(war) = self
            .group_sessions
            .wars
            .iter()
            .find(|w| w.house == house.rect.stock_id() && w.state == State::Started)
        else {
            return false;
        };
        let attacker = canonical(&war.attacker);
        let defender = canonical(&house.roster.owner);
        actor == attacker
            || self.groups.factions.values().any(|f| {
                f.roster.has(actor) && (f.roster.has(&attacker) || f.roster.has(&defender))
            })
    }
}

impl Game {
    fn war_clock(&self) -> i64 {
        // WarSync uses the same epoch as TimeSync. Neither game speed nor sleep
        // changes the countdown.
        crate::server_nanos() / 1_000_000 + self.skew_ms as i64
    }

    pub(in crate::game::services) fn replay_wars(&mut self, id: i16) {
        for index in 0..self.services.group_sessions.wars.len() {
            let packet = self.services.group_sessions.wars[index].packet();
            self.push(Target::Player(id), WarSync, packet);
        }
    }

    pub(super) fn change_war(&mut self, id: i16, actor: &str, payload: &[u8]) -> Option<()> {
        if !self.services.options.flag("War") {
            return None;
        }
        let mut read = Reader::new(payload);
        let house = read.i32().ok()?;
        let attacker = read.utf().ok()?.to_owned();
        let ordinal = read.i32().ok()?;
        read.finish().ok()?;
        let home = self.services.groups.houses.get(&house)?;
        let wars = &self.services.group_sessions.wars;
        let index = wars
            .iter()
            .position(|w| w.house == house && w.attacker == attacker);
        let packet = if ordinal == State::Claimed as i32 {
            if actor != attacker
                || home.roster.has(&canonical(actor))
                || wars.iter().any(|w| w.attacker == attacker)
            {
                return None;
            }
            let war = War {
                house,
                attacker,
                state: State::Claimed,
                until: self.war_clock()
                    + 1000 * i64::from(self.services.options.int("WarStartDelay")),
            };
            let packet = war.packet();
            self.services.group_sessions.wars.push(war);
            packet
        } else {
            let index = index?;
            let pending = wars[index].state == State::Claimed;
            let state = match ordinal {
                0 if self.has_capability(id, "CanGoInsideSafehouses") => State::Ended,
                3 if pending && actor == home.roster.owner => State::Refused,
                5 if pending && actor == home.roster.owner => State::Accepted,
                6 if pending && actor == attacker => State::Canceled,
                _ => return None,
            };
            // Decisions retain the original claim deadline. Only the server
            // advances Accepted and Canceled into their timed phases.
            let war = &mut self.services.group_sessions.wars[index];
            war.state = state;
            let packet = war.packet();
            if state == State::Ended {
                self.services.group_sessions.wars.remove(index);
            }
            packet
        };
        self.push(Target::Near, WarSync, packet);
        Some(())
    }

    pub(super) fn tick_wars(&mut self) {
        if self.services.group_sessions.wars.is_empty() {
            return;
        }
        let enabled = self.services.options.flag("War");
        let now = self.war_clock();
        let mut index = 0;
        while index < self.services.group_sessions.wars.len() {
            let war = &self.services.group_sessions.wars[index];
            if enabled && war.until > now {
                index += 1;
                continue;
            }
            let state = if !enabled {
                State::Ended
            } else {
                match war.state {
                    State::Accepted => State::Started,
                    State::Canceled => State::Blocked,
                    State::Claimed | State::Refused => {
                        let key = war.house;
                        let mut next = self.services.groups.clone();
                        let Some(home) = next.houses.get_mut(&key) else {
                            self.services.group_sessions.wars.remove(index);
                            continue;
                        };
                        home.hit_points = home.hit_points.saturating_add(1);
                        if home.hit_points == self.services.options.int("WarSafehouseHitPoints") {
                            // Release removes all wars for the same property.
                            if self.release_house(key).is_none() {
                                index += 1;
                            } else {
                                index = 0;
                            }
                            continue;
                        }
                        let packet = home.live();
                        if self.commit_groups(next).is_none() {
                            index += 1;
                            continue;
                        }
                        self.push(Target::Near, SafehouseSync, packet);
                        State::Ended
                    }
                    _ => State::Ended,
                }
            };
            let war = &mut self.services.group_sessions.wars[index];
            war.state = state;
            if state != State::Ended {
                war.until = now + 1000 * i64::from(self.services.options.int("WarDuration"));
            }
            let packet = war.packet();
            if state == State::Ended {
                self.services.group_sessions.wars.remove(index);
            } else {
                index += 1;
            }
            self.push(Target::Near, WarSync, packet);
        }
    }
}
