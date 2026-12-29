use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{Game, PacketType, Target};
use nec_proto::QueueMessage;

#[derive(Default)]
pub(super) struct LoginQueue {
    current: Option<(i16, u64)>,
    preferred: VecDeque<i16>,
    ordinary: VecDeque<i16>,
    admitted: BTreeSet<i16>,
    // Clients buffer ConnectedPlayer until PlayerConnect. Keep these
    // introductions separate from joined movement and spatial relevance.
    loading_profiles: BTreeMap<i16, BTreeSet<i16>>,
    check_at: u64,
    refresh_at: u64,
    day: i32,
    counters: [i32; 7],
}

impl LoginQueue {
    fn waiting(&self) -> impl Iterator<Item = i16> + '_ {
        self.preferred.iter().chain(&self.ordinary).copied()
    }

    fn release(&mut self, id: i16) {
        if self.current.is_some_and(|(active, _)| active == id) {
            self.current = None;
        }
    }
}

impl Game {
    pub(crate) fn loading_checksum(&mut self, id: i16, valid: bool) {
        let queue = &mut self.services.queue;
        if valid && queue.admitted.contains(&id) {
            queue.loading_profiles.entry(id).or_default();
        } else if let Some(seen) = queue.loading_profiles.remove(&id) {
            for subject in seen {
                self.push(Target::Connection(id), PacketType::PlayerTimeout, subject.to_be_bytes().to_vec());
            }
        }
    }

    pub(in crate::game) fn introduce_to_loading(&mut self, subject: i16) {
        let viewers: Vec<_> = self.services.queue.loading_profiles.iter()
            .filter_map(|(&id, seen)| (!seen.contains(&subject) && self.has_login(id)
                && self.services.online.get(&id).is_some_and(|p| !p.joined)).then_some(id))
            .collect();
        for id in viewers {
            if self.send_profile_to(id, subject, false, Target::Connection(id)) {
                self.services.queue.loading_profiles.get_mut(&id).unwrap().insert(subject);
            }
        }
    }

    pub(in crate::game) fn retire_loading_profile(&mut self, subject: i16) {
        let mut viewers = Vec::new();
        for (&id, seen) in &mut self.services.queue.loading_profiles {
            if seen.remove(&subject) {
                viewers.push(id);
            }
        }
        for id in viewers {
            self.push(Target::Connection(id), PacketType::PlayerTimeout, subject.to_be_bytes().to_vec());
        }
    }

    pub(super) fn finish_loading_profiles(&mut self, id: i16) {
        if let Some(seen) = self.services.queue.loading_profiles.remove(&id) {
            for subject in seen {
                if self.dead.contains(&subject) || !self.can_see_player(id, subject) {
                    self.push(Target::Connection(id), PacketType::PlayerTimeout, subject.to_be_bytes().to_vec());
                }
            }
        }
    }

    fn queue_player_count(&self) -> usize {
        self.services
            .queue
            .admitted
            .iter()
            .filter(|&&id| !self.has_capability(id, "HideFromSteamUserList"))
            .count()
    }

    pub(crate) fn waiting_for_login(&self, id: i16) -> bool {
        self.services.queue.waiting().any(|other| other == id)
    }

    pub(crate) fn request_login_queue(&mut self, id: i16) {
        if !self.has_login(id)
            || self.services.queue.admitted.contains(&id)
            || self.waiting_for_login(id)
        {
            return;
        }
        let preferred = self.has_capability(id, "PriorityLogin");
        let queue = &self.services.queue;
        let busy = queue.current.is_some()
            || !queue.preferred.is_empty()
            || (!preferred
                && (!queue.ordinary.is_empty()
                    || self.queue_player_count() >= self.max_players() as usize));
        if self.services.options.flag("LoginQueueEnabled") && busy {
            let queue = &mut self.services.queue;
            if preferred {
                queue.preferred.push_back(id);
            } else {
                queue.ordinary.push_back(id);
            }
            self.send_queue_positions();
        } else {
            self.admit_loading(id, self.now_ms());
        }
    }

    fn admit_loading(&mut self, id: i16, now: u64) {
        let timeout = self.services.options.int("LoginQueueConnectTimeout") as u64 * 1000;
        self.services.queue.current = Some((id, now + timeout));
        self.services.queue.admitted.insert(id);
        self.push(
            Target::Connection(id),
            PacketType::LoginQueueRequest,
            QueueMessage::encode_connection_immediate(),
        );
    }

    fn advance_queue(&mut self, now: u64) {
        if self.services.queue.current.is_some() {
            return;
        }
        let next = self.services.queue.preferred.pop_front().or_else(|| {
            if self.queue_player_count() < self.max_players() as usize {
                self.services.queue.ordinary.pop_front()
            } else {
                None
            }
        });
        if let Some(id) = next {
            self.admit_loading(id, now);
            self.send_queue_positions();
        }
    }

    pub(crate) fn login_queue_done(&mut self, id: i16) {
        self.services.queue.release(id);
        self.advance_queue(self.now_ms());
    }

    pub(super) fn leave_login_queue(&mut self, id: i16) {
        let queue = &mut self.services.queue;
        queue.release(id);
        queue.admitted.remove(&id);
        queue.loading_profiles.remove(&id);
        queue.preferred.retain(|&other| other != id);
        queue.ordinary.retain(|&other| other != id);
        self.send_queue_positions();
    }

    pub(in crate::game) fn tick_login_queue(&mut self, now: u64) {
        if now >= self.services.queue.check_at {
            self.services.queue.check_at = now + 3050;
            if !self.services.options.flag("LoginQueueEnabled") {
                // A reload disabling serialization must not strand existing waiters.
                while let Some(id) = self
                    .services
                    .queue
                    .preferred
                    .pop_front()
                    .or_else(|| self.services.queue.ordinary.pop_front())
                {
                    self.admit_loading(id, now);
                }
                return;
            }
            if let Some((id, deadline)) = self.services.queue.current {
                if now >= deadline || self.services.online.get(&id).is_none_or(|p| p.joined) {
                    // Timeout frees the loading turn. The slow client stays connected.
                    self.services.queue.release(id);
                }
            }
            self.advance_queue(now);
        }
        if now >= self.services.queue.refresh_at {
            self.services.queue.refresh_at = now + 20_000;
            self.send_queue_positions();
        }
    }

    pub(super) fn queue_counters(&mut self) -> &mut [i32; 7] {
        let day = self.clock().nights_survived;
        let queue = &mut self.services.queue;
        if queue.day != day {
            queue.day = day;
            queue.counters = [0; 7];
        }
        &mut queue.counters
    }

    pub(in crate::game) fn record_queue_zombie_death(&mut self, burning: bool) {
        let counters = self.queue_counters();
        counters[0] += i32::from(burning);
        counters[1] += 1;
    }

    pub(in crate::game) fn record_queue_reanimation(&mut self) {
        self.queue_counters()[2] += 1;
    }

    pub(in crate::game) fn record_queue_player_death(&mut self, id: i16, killer: u8) {
        let burning = self.player_on_fire(id);
        let counters = self.queue_counters();
        counters[3] += i32::from(burning);
        counters[4] += i32::from(killer == crate::game::CHARACTER_ZOMBIE);
        counters[5] += i32::from(killer == crate::game::CHARACTER_PLAYER);
    }

    fn send_queue_positions(&mut self) {
        let waiting: Vec<_> = self.services.queue.waiting().collect();
        if waiting.is_empty() {
            return;
        }
        let mut body = vec![QueueMessage::PlaceInQueue as u8, 0];
        body.extend((self.max_players() as i16).to_be_bytes());
        body.extend((self.queue_player_count() as i16).to_be_bytes());
        body.extend((self.zombies.len() as i32).to_be_bytes());
        for n in *self.queue_counters() {
            body.extend(n.to_be_bytes());
        }
        let clock = self.clock();
        body.extend([
            (clock.time_of_day.fract() * 60.0) as u8,
            clock.time_of_day as u8,
            clock.day as u8,
            clock.month as u8,
        ]);
        body.extend((clock.year as i16).to_be_bytes());
        let (weather, season, moon) = self.queue_weather();
        for n in weather {
            body.extend(n.to_be_bytes());
        }
        body.extend([season, moon]);
        for (index, id) in waiting.into_iter().enumerate() {
            body[1] = (index + 1).min(255) as u8;
            self.push(
                Target::Connection(id),
                PacketType::LoginQueueRequest,
                body.clone(),
            );
        }
    }
}
