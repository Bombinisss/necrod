//! Dedicated PingManager policy and connected RakNet probes.
//! ACK timing is for retransmission, not the stock player's ping history.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const PROBE: Duration = Duration::from_secs(5);
const SAMPLE: Duration = Duration::from_secs(1);
const SAMPLES: usize = 60;
const GRACE: Duration = Duration::from_secs(15 + 60);

#[derive(Debug, Default)]
pub(crate) struct Monitor {
    pending: Option<([u8; 8], Instant)>,
    next_probe: Option<Instant>,
    next_sample: Option<Instant>,
    joined: Option<Instant>,
    recent: VecDeque<i32>,
    history: VecDeque<i32>,
}

impl Monitor {
    // The client echoes the acceptance timestamp in NewIncomingConnection
    // before Login, often in the very same datagram.
    pub fn accepted(&mut self, now: Instant, stamp: i64) {
        self.pending = Some((stamp.to_be_bytes(), now));
    }

    pub fn incoming(&mut self, now: Instant, message: &[u8]) {
        if self.next_probe.is_some() || message.len() < 17 || message[0] != 0x13 {
            return;
        }
        let times = &message[message.len() - 16..];
        self.observe_echo(now, &times[..8]);
        self.start(now);
    }

    pub fn start(&mut self, now: Instant) {
        self.next_probe.get_or_insert(now);
        self.next_sample.get_or_insert(now + SAMPLE);
    }

    pub fn joined(&mut self, now: Instant) {
        self.joined = Some(now);
    }

    pub fn probe(&mut self, now: Instant, stamp: i64) -> Option<[u8; 9]> {
        if now < self.next_probe? {
            return None;
        }
        self.next_probe = Some(now + PROBE);
        let mut bytes = [0; 9];
        bytes[1..].copy_from_slice(&stamp.to_be_bytes());
        self.pending = Some((stamp.to_be_bytes(), now));
        Some(bytes)
    }

    // Only the echoed token identifies the outstanding request. Both clock
    // readings used to measure elapsed time come from this server.
    pub fn pong(&mut self, now: Instant, packet: &[u8]) {
        if packet.len() == 17 && packet[0] == 3 && self.next_probe.is_some() {
            self.observe_echo(now, &packet[1..9]);
        }
    }

    fn observe_echo(&mut self, now: Instant, echo: &[u8]) {
        let Some((token, sent)) = self.pending else {
            return;
        };
        if echo != token {
            return;
        }
        self.pending = None;
        if self.recent.len() == 5 {
            self.recent.pop_front();
        }
        self.recent.push_back(
            now.saturating_duration_since(sent)
                .as_millis()
                .min(i32::MAX as u128) as i32,
        );
    }

    pub fn average(&self) -> Option<i32> {
        if self.recent.is_empty() {
            return None;
        }
        Some(
            (self.recent.iter().map(|&v| i64::from(v)).sum::<i64>() / self.recent.len() as i64)
                as i32,
        )
    }

    pub fn violation(&mut self, now: Instant, limit: i32) -> bool {
        if self.next_sample.is_none_or(|t| now < t) {
            return false;
        }
        self.next_sample = Some(now + SAMPLE);
        let Some(&last) = self.recent.back() else {
            return false;
        };
        if self.history.len() == SAMPLES {
            self.history.pop_front();
        }
        self.history.push_back(last);
        // Keep sampling through loading and disabled periods. A reload
        // re-evaluates the same raw window against the new threshold.
        if limit <= 0
            || self.history.len() < SAMPLES
            || self
                .joined
                .is_none_or(|t| now.saturating_duration_since(t) <= GRACE)
        {
            return false;
        }
        let over = self.history.iter().filter(|&&ms| ms > limit).count();
        let sum: i32 = self.history.iter().map(|&ms| ms.min(1000)).sum();
        over >= 20 && (sum + 59) / 60 > limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ping_limit_has_a_sample_before_the_first_regular_probe() {
        let start = Instant::now();
        let mut monitor = Monitor::default();
        let accepted = nec_raknet::build_connection_request_accepted(
            "127.0.0.1:12345".parse().unwrap(),
            0,
            100i64.to_be_bytes(),
            140,
        );
        assert_eq!(
            &accepted[accepted.len() - 16..accepted.len() - 8],
            &100i64.to_be_bytes()
        );
        monitor.accepted(start, 140);
        assert!(monitor.probe(start, 141).is_none());
        let mut incoming = vec![0x13; 78];
        incoming.extend_from_slice(&accepted[accepted.len() - 8..]);
        incoming.extend_from_slice(&i64::MAX.to_be_bytes());
        let now = start + Duration::from_millis(81);
        monitor.incoming(now, &incoming);
        assert_eq!(monitor.average(), Some(81));
        monitor.incoming(now + SAMPLE, &incoming);
        assert_eq!(monitor.average(), Some(81));
        assert!(monitor.probe(now, 221).is_some());

        let mut invalid = Monitor::default();
        invalid.accepted(start, 139);
        invalid.incoming(now, &incoming);
        assert_eq!(invalid.average(), None);
        assert!(invalid.probe(now, 221).is_some());
    }

    #[test]
    fn connected_ping_requires_current_token_and_uses_server_elapsed_time() {
        let now = Instant::now();
        let mut m = Monitor::default();
        m.start(now);
        let probe = m.probe(now, 42).unwrap();
        assert!(m.probe(now + Duration::from_secs(4), 99).is_none());
        let mut pong = nec_raknet::connected_pong(&probe, -12345).unwrap();
        pong[8] ^= 1;
        m.pong(now, &pong);
        assert_eq!(m.average(), None);
        pong[8] ^= 1;
        m.pong(now + Duration::from_millis(32), &pong);
        m.pong(now + Duration::from_millis(300), &pong);
        assert_eq!(m.average(), Some(32));
        let t = now + PROBE;
        let probe = m.probe(t, 77).unwrap();
        m.pong(
            t + Duration::from_millis(40),
            &nec_raknet::connected_pong(&probe, 0).unwrap(),
        );
        assert_eq!(m.average(), Some(36));
    }

    #[test]
    fn ping_limit_waits_for_join_grace_and_counts_one_sample_per_interval() {
        let now = Instant::now();
        let mut m = Monitor::default();
        m.start(now);
        m.recent.push_back(300);
        for sec in 1..=90 {
            let at = now + Duration::from_secs(sec);
            assert!(!m.violation(at, 100));
            assert!(!m.violation(at, 100));
            assert_eq!(m.history.len(), (sec as usize).min(60));
        }
        let join = now + Duration::from_secs(90);
        m.joined(join);
        assert!(!m.violation(join + GRACE, 100));
        assert!(!m.violation(join + GRACE + SAMPLE, 0));
        assert!(m.violation(join + GRACE + SAMPLE * 2, 100));
    }

    #[test]
    fn ping_limit_needs_twenty_over_and_a_capped_rounded_mean() {
        let start = Instant::now();
        let check = |high: usize, spike: i32, base: i32, limit: i32| {
            let mut m = Monitor::default();
            m.start(start);
            m.joined(start);
            let mut result = false;
            for i in 0..60 {
                m.recent.clear();
                m.recent.push_back(if i < high { spike } else { base });
                result = m.violation(start + GRACE + SAMPLE * (i as u32 + 1), limit);
                if i < 59 {
                    assert!(!result)
                }
            }
            result
        };
        assert!(!check(19, 999, 100, 100));
        assert!(check(20, 101, 100, 100));
        assert!(!check(20, 102, 99, 100));
        assert!(!check(20, 5000, 0, 350));
        assert!(!check(60, 5000, 0, 1000));
    }
}
