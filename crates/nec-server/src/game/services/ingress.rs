//! Stock 42.23 PacketsCache admission and the separate vehicle physics budget.
use super::{Game, PacketType};
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

#[derive(Default)]
pub(super) struct Ingress {
    rates: HashMap<i16, ConnectionRates>,
    physics: Vec<(i16, PacketType, Vec<u8>)>,
    pressure: u16,
    dropped: usize,
    denied: usize,
}

impl Ingress {
    pub(super) fn forget(&mut self, id: i16) {
        self.rates.remove(&id);
        self.physics.retain(|entry| entry.0 != id);
    }
}

#[derive(Default)]
struct ConnectionRates {
    packets: HashMap<u16, RateWindow>,
    last_report: u64,
    last_action_error: Option<u64>,
}

#[derive(Default)]
struct RateWindow {
    timestamps: VecDeque<u64>,
    excess: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Accept,
    Reject,
    React,
}

impl RateWindow {
    fn record(&mut self, now: u64, limit: usize) -> Decision {
        let times = &mut self.timestamps;
        while times
            .front()
            .is_some_and(|&stamp| now.saturating_sub(stamp) > 1000)
        {
            times.pop_front();
        }
        // PacketsCache counts before insertion. Keep rejected arrivals up
        // through the reaction, then bound memory until the window slides.
        let size = times.len();
        if size <= 3 * limit {
            times.push_back(now);
        }
        if size >= limit {
            self.excess = self.excess.saturating_add(1);
        }
        if size == 3 * limit {
            Decision::React
        } else if size >= 2 * limit {
            Decision::Reject
        } else {
            Decision::Accept
        }
    }
}

impl ConnectionRates {
    // Sample malformed action diagnostics per connection independently
    // of admission policy. Never throttle the actual game response here.
    fn report_action_error(&mut self, now: u64) -> bool {
        if self.last_action_error.is_some_and(|last| now.saturating_sub(last) <= 1000) {
            return false;
        }
        self.last_action_error = Some(now);
        true
    }

    fn reports(&mut self, now: u64, force: bool) -> Vec<(u16, u64)> {
        if !force && now.saturating_sub(self.last_report) <= 600_000 {
            return Vec::new();
        }
        self.last_report = now;
        self.packets
            .iter_mut()
            .filter_map(|(&id, rate)| {
                let count = std::mem::take(&mut rate.excess);
                (count > 0).then_some((id, count))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_warnings_are_sampled_per_connection_and_reset_on_leave() {
        let mut ingress = Ingress::default();
        let report = |i: &mut Ingress, id, now| i.rates.entry(id).or_default().report_action_error(now);
        assert!(report(&mut ingress, 1, 0));
        assert!(report(&mut ingress, 2, 0));
        assert!(!report(&mut ingress, 1, 1000));
        assert!(report(&mut ingress, 1, 1001));
        ingress.forget(1);
        assert!(report(&mut ingress, 1, 1001));
    }

    #[test]
    fn stock_packet_rate_thresholds_and_inclusive_window() {
        for limit in [100, 300, 1000] {
            let mut rate = RateWindow::default();
            for n in 1..=4 * limit {
                let expected = if n <= 2 * limit {
                    Decision::Accept
                } else if n == 3 * limit + 1 {
                    Decision::React
                } else {
                    Decision::Reject
                };
                assert_eq!(rate.record(42, limit), expected, "{limit} at {n}");
            }
            assert_eq!(rate.timestamps.len(), 3 * limit + 1);
            assert_eq!(rate.excess, (3 * limit) as u64);
            assert_eq!(rate.record(1042, limit), Decision::Reject);
            assert_eq!(rate.record(1043, limit), Decision::Accept);
            assert_eq!(rate.timestamps.len(), 1);
        }
    }

    #[test]
    fn packet_rate_reports_aggregate_excess_including_allowed_bursts() {
        let mut rates = ConnectionRates::default();
        for _ in 0..105 {
            rates.packets.entry(2).or_default().record(0, 100);
        }
        assert!(rates.reports(600_000, false).is_empty());
        assert_eq!(rates.reports(600_001, false), [(2, 5)]);
        assert!(rates.reports(600_001, true).is_empty());
        rates.packets.get_mut(&2).unwrap().record(1, 100);
        assert_eq!(rates.reports(600_002, true), [(2, 1)]);
    }

    #[test]
    fn physics_budget_checks_every_ten_and_recovers_one_step_per_cycle() {
        let mut game = Game::new(nec_game::inventory::Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(nec_persist::MemoryStore::new()),
            nec_game::fixtures::catalog(),
            nec_game::loot::LootTables::default(),
            1,
        ));
        let calls = std::cell::Cell::new(0);
        for _ in 0..13 {
            game.queue_physics(4, PacketType::VehiclePhysicsReliable, &[]);
        }
        game.drain_physics(|| {
            calls.set(calls.get() + 1);
            Duration::from_micros(if calls.get() == 1 { 70_999 } else { 71_000 })
        });
        assert_eq!(game.services.ingress.dropped, 3);
        assert_eq!(game.services.ingress.pressure, 1);
        game.queue_physics(4, PacketType::VehiclePhysicsUnreliable, &[]);
        game.drain_physics(|| Duration::from_millis(80));
        assert_eq!(game.services.ingress.dropped, 4);
        assert_eq!(game.services.ingress.pressure, 2);
        game.drain_physics(|| Duration::from_millis(90));
        assert!(game.reject_busy_login());
        game.drain_physics(|| Duration::ZERO);
        assert!(!game.reject_busy_login());
        assert_eq!(game.services.ingress.denied, 0);
        assert_eq!(game.services.ingress.dropped, 0);
    }
}

impl Game {
    pub(in crate::game) fn report_action_error(&mut self, actor: i16, error: nec_proto::DecodeError) {
        let id = self.connection_owner(actor);
        let now = self.now_ms();
        let rates = self.services.ingress.rates.entry(id).or_insert_with(|| ConnectionRates {
            last_report: now,
            ..Default::default()
        });
        if rates.report_action_error(now) {
            crate::diagnostics::network_warning(format_args!(
                "NetTimedAction from player {actor} did not decode: {error}"
            ));
        }
    }

    pub(crate) fn admit_packet(
        &mut self,
        id: i16,
        kind: PacketType,
        arrival: std::time::Instant,
    ) -> bool {
        let policy = self.services.options.int("AntiCheatPacketRate");
        if policy == 4 {
            return true;
        }
        // All 306 target build entries use the server fallback (-1).
        let limit = self.services.options.int("MaxPacketsPerSecond") as usize;
        let now = arrival.saturating_duration_since(self.started).as_millis() as u64;
        let rates = self
            .services
            .ingress
            .rates
            .entry(id)
            .or_insert_with(|| ConnectionRates {
                last_report: now,
                ..Default::default()
            });
        let result = rates
            .packets
            .entry(kind.id())
            .or_default()
            .record(now, limit);
        if result == Decision::React && matches!(policy, 1 | 2) {
            if let Some(player) = self.services.online.get(&id) {
                let actor = player.username.clone();
                self.validation_failure(
                    id,
                    &actor,
                    "AntiCheatPacketRate",
                    "PacketRate",
                    &format!("packet {kind:?} limit {limit} has exceeded"),
                );
            }
        }
        result == Decision::Accept
    }

    pub(crate) fn flush_packet_rates(&mut self, id: i16, force: bool) {
        let now = self.now_ms();
        let Some(rates) = self.services.ingress.rates.get_mut(&id) else {
            return;
        };
        let reports = if self.services.options.int("AntiCheatPacketRate") == 4 {
            Vec::new()
        } else {
            rates.reports(now, force)
        };
        if force {
            self.services.ingress.rates.remove(&id);
        }
        if reports.is_empty() {
            return;
        }
        let Some(p) = self.services.online.get(&id) else {
            return;
        };
        let (actor, ping) = (p.username.clone(), p.latency);
        let limit = self.services.options.int("MaxPacketsPerSecond");
        for (ordinal, count) in reports {
            if let Some(kind) = PacketType::from_id(ordinal) {
                let message = format!("Connection {actor} packet {kind:?} limit {limit} has exceeded on {count} packets ping={ping}");
                eprintln!("{message}");
                self.admin_chat_notice(&message);
            }
        }
    }

    pub(crate) fn queue_physics(&mut self, actor: i16, kind: PacketType, bytes: &[u8]) {
        self.services
            .ingress
            .physics
            .push((actor, kind, bytes.to_vec()));
    }

    pub(crate) fn drain_physics(&mut self, elapsed: impl Fn() -> Duration) {
        let mut pending = std::mem::take(&mut self.services.ingress.physics);
        let total = pending.len();
        for (index, (actor, kind, bytes)) in pending.drain(..).enumerate() {
            if index % 10 == 0 && elapsed().as_millis() > 70 {
                if self.services.ingress.pressure == 0 {
                    let message = "Server is too busy. Server will drop updates of vehicle's physics. Server is closed for new connections.";
                    eprintln!("{message}");
                    self.admin_chat_notice(message);
                }
                self.services.ingress.pressure += 2;
                self.services.ingress.dropped += total - index;
                break;
            }
            self.on_vehicle_packet(actor, kind, &bytes, crate::server_nanos() / 1_000_000);
        }
        let state = &mut self.services.ingress;
        state.physics = pending;
        if state.pressure == 1 {
            eprintln!(
                "Server is working normal. Server dropped {} packets and {} connections.",
                state.dropped, state.denied
            );
            state.dropped = 0;
            state.denied = 0;
        }
        state.pressure = state.pressure.saturating_sub(1).min(1000);
    }

    pub(super) fn reject_busy_login(&mut self) -> bool {
        if self.services.ingress.pressure == 0
            || !self.services.options.flag("DenyLoginOnOverloadedServer")
        {
            return false;
        }
        self.services.ingress.denied += 1;
        true
    }
}
