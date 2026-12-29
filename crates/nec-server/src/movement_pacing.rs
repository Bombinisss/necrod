use std::time::{Duration, Instant};

use nec_proto::table::{Command, Value};

const MODULE: &str = "NecrodMovement";
// Allow a small burst so datagrams bunched by the network can still arrive.
const BURST: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval(u64);

impl Interval {
    pub const LEGACY: Self = Self(50);

    pub fn millis(self) -> u64 {
        self.0
    }

    pub fn acknowledgment(self) -> Vec<u8> {
        self.reply("EnableV1")
    }

    pub fn vehicle_acknowledgment(self) -> Vec<u8> {
        self.reply("EnableVehicleV1")
    }

    fn reply(self, verb: &str) -> Vec<u8> {
        Command {
            slot: 0, // Server commands have no local player slot on the wire.
            module: MODULE.into(),
            verb: verb.into(),
            args: vec![(
                Value::Text("intervalMs".into()),
                Value::Number(self.millis() as f64),
            )],
        }
        .encode_server()
    }
}

pub fn requested_interval(slot: u8, payload: &[u8]) -> Option<Interval> {
    let command = Command::decode(payload).ok()?;
    if command.slot != slot || command.module != MODULE || command.verb != "RequestV1" {
        return None;
    }
    if command.args.is_empty() {
        return Some(Interval::LEGACY);
    }
    if command.args.len() != 1 {
        return None;
    }
    let millis @ 1..=200 = command.integer("intervalMs")? else {
        return None;
    };
    Some(Interval(millis as u64))
}

/// Vehicle pacing is a separate capability. Old builds only negotiate on-foot updates.
pub fn vehicle_interval(slot: u8, payload: &[u8]) -> Option<Interval> {
    let cmd = Command::decode(payload).ok()?;
    if cmd.slot != slot || cmd.module != MODULE || cmd.verb != "RequestVehicleV1" || cmd.args.len() != 1 {
        return None;
    }
    let ms @ 15..=150 = cmd.integer("intervalMs")? else {
        return None;
    };
    Some(Interval(ms as u64))
}

/// A towing rig sends one snapshot per body. Keep independent credits and a
/// bounded number of transient collision owners without allocating on login.
#[derive(Debug)]
pub struct VehicleBudget {
    interval: Interval,
    bodies: Vec<(i16, SnapshotBudget)>,
}

impl VehicleBudget {
    pub fn new(interval: Interval) -> Self {
        Self { interval, bodies: Vec::new() }
    }

    pub fn take(&mut self, payload: &[u8], now: Instant) -> bool {
        let Some(id) = payload.first_chunk::<2>().copied().map(i16::from_be_bytes) else {
            return true; // Leave malformed messages to the ordinary validator.
        };
        if let Some((_, entry)) = self.bodies.iter_mut().find(|(key, _)| *key == id) {
            return entry.take(now);
        }
        if self.bodies.len() >= 16 {
            self.bodies.retain(|(_, b)| now.saturating_duration_since(b.last_refill) < b.period * BURST);
            if self.bodies.len() >= 16 {
                return false;
            }
        }
        let mut budget = SnapshotBudget::new(self.interval, now);
        let allowed = budget.take(now);
        self.bodies.push((id, budget));
        allowed
    }
}

#[derive(Debug)]
pub struct SnapshotBudget {
    period: Duration,
    last_refill: Instant,
    credit: Duration,
}

impl SnapshotBudget {
    pub fn new(interval: Interval, now: Instant) -> Self {
        let period = Duration::from_millis(interval.millis());
        Self {
            period,
            last_refill: now,
            credit: period * BURST,
        }
    }

    pub fn take(&mut self, now: Instant) -> bool {
        self.credit = (self.credit + now.saturating_duration_since(self.last_refill))
            .min(self.period * BURST);
        self.last_refill = now;
        if let Some(credit) = self.credit.checked_sub(self.period) {
            self.credit = credit;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_the_capability_protocol_and_local_slot() {
        let request = b"\x00\x00\x0eNecrodMovement\x00\x09RequestV1\x00";
        assert_eq!(requested_interval(0, request), Some(Interval::LEGACY));
        assert_eq!(requested_interval(1, request), None);
        assert_eq!(requested_interval(0, &request[..request.len() - 1]), None);

        for (millis, accepted) in [
            (0.0, false),
            (1.0, true),
            (10.0, true),
            (15.0, true),
            (15.5, false),
            (20.0, true),
            (50.0, true),
            (200.0, true),
            (201.0, false),
        ] {
            let mut request = vec![0];
            request.extend(
                Command {
                    slot: 0,
                    module: MODULE.into(),
                    verb: "RequestV1".into(),
                    args: vec![(Value::Text("intervalMs".into()), Value::Number(millis))],
                }
                .encode_server(),
            );
            let interval = requested_interval(0, &request);
            assert_eq!(interval, accepted.then_some(Interval(millis as u64)));
            if let Some(interval) = interval {
                let mut reply = vec![0];
                reply.extend(interval.acknowledgment());
                let reply = Command::decode(&reply).unwrap();
                assert_eq!(reply.module, MODULE);
                assert_eq!(reply.verb, "EnableV1");
                assert_eq!(reply.integer("intervalMs"), Some(millis as i32));
            }
        }
    }

    #[test]
    fn vehicle_handshake_is_distinct_and_trailer_has_separate_credit() {
        let ask = |ms| {
            let mut request = vec![2];
            request.extend(Command {
                slot: 2, module: MODULE.into(), verb: "RequestVehicleV1".into(),
                args: vec![(Value::Text("intervalMs".into()), Value::Number(ms))],
            }.encode_server());
            request
        };
        for ms in [0., 14., 15.5, 151.] {
            assert_eq!(vehicle_interval(2, &ask(ms)), None);
        }
        assert_eq!(requested_interval(2, &ask(15.)), None);
        assert_eq!(vehicle_interval(0, &ask(15.)), None);
        let interval = vehicle_interval(2, &ask(15.)).unwrap();
        let mut reply = vec![0];
        reply.extend(interval.vehicle_acknowledgment());
        let reply = Command::decode(&reply).unwrap();
        assert_eq!(reply.verb, "EnableVehicleV1");
        assert_eq!(reply.integer("intervalMs"), Some(15));
        let now = Instant::now();
        let mut budget = VehicleBudget::new(interval);
        for id in 0i16..16 {
            for _ in 0..BURST {
                assert!(budget.take(&id.to_be_bytes(), now));
            }
            assert!(!budget.take(&id.to_be_bytes(), now));
        }
        assert!(!budget.take(&[0, 17], now));
        assert!(budget.take(&[0, 0], now + Duration::from_millis(15)));
        assert!(budget.take(&[0, 17], now + Duration::from_millis(45)));
    }

    #[test]
    fn caps_replaceable_snapshots_and_recovers_from_bunching() {
        let now = Instant::now();
        for interval in [Interval(1), Interval(15), Interval::LEGACY, Interval(200)] {
            let period = Duration::from_millis(interval.millis());
            let mut budget = SnapshotBudget::new(interval, now);
            for _ in 0..3 {
                assert!(budget.take(now));
            }
            assert!(!budget.take(now));
            assert!(!budget.take(now + period / 2));
            assert!(budget.take(now + period));
            assert!(!budget.take(now + period));
            assert!(budget.take(now + period * 100));
        }
    }
}
