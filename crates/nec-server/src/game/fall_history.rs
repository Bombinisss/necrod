//! Recent authoritative player positions for validating a landing. History is
//! bounded independently of the client's configured movement packet rate.

use std::collections::VecDeque;

const HISTORY_MS: u64 = 10_000;
const BUCKET_MS: u64 = 100;

#[derive(Debug, Clone, Default)]
pub(super) struct History {
    samples: VecDeque<Sample>,
    active: Option<Fall>,
    enter_packet: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Copy)]
struct Fall {
    entered_at: u64,
    origin_z: f32,
    x: f32,
    y: f32,
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    at: u64,
    position: (f32, f32, f32),
}

impl History {
    pub(super) fn record(&mut self, now: u64, position: (f32, f32, f32)) {
        while self
            .samples
            .front()
            .is_some_and(|s| now.saturating_sub(s.at) > HISTORY_MS)
        {
            self.samples.pop_front();
        }
        // Keep the highest position in each bucket so rapid packet rates cannot
        // erase the launch height before the falling-state packet arrives.
        if let Some(last) = self.samples.back_mut() {
            if now / BUCKET_MS == last.at / BUCKET_MS {
                if position.2 > last.position.2 {
                    *last = Sample { at: now, position };
                }
                return;
            }
        }
        self.samples.push_back(Sample { at: now, position });
    }

    fn highest_near(&self, now: u64, x: f32, y: f32, radius: f32) -> Option<f32> {
        self.samples
            .iter()
            .filter(|s| {
                now.saturating_sub(s.at) <= HISTORY_MS
                    && (s.position.0 - x).hypot(s.position.1 - y) <= radius
            })
            .map(|s| s.position.2)
            .reduce(f32::max)
    }

    /// Start a fall once, preserving a recent height from before stock's
    /// sometimes-delayed falling-state entry. An idle transition does not reset it.
    pub(super) fn begin(&mut self, now: u64, position: (f32, f32, f32)) -> bool {
        if self
            .active
            .is_some_and(|fall| now.saturating_sub(fall.entered_at) > HISTORY_MS)
        {
            self.active = None;
            self.enter_packet = None;
        }
        if self.active.is_some()
            || ![position.0, position.1, position.2]
                .iter()
                .all(|v| v.is_finite())
        {
            return false;
        }
        let origin_z = self
            .highest_near(now, position.0, position.1, 2.0)
            .unwrap_or(position.2)
            .max(position.2);
        self.active = Some(Fall {
            entered_at: now,
            origin_z,
            x: position.0,
            y: position.1,
        });
        true
    }

    pub(super) fn set_enter_packet(&mut self, packet: &[u8]) {
        if self.active.is_some() {
            self.enter_packet = Some(packet.to_vec());
        }
    }

    pub(super) fn active_packet(&self, now: u64) -> Option<&[u8]> {
        self.active
            .filter(|fall| now.saturating_sub(fall.entered_at) <= HISTORY_MS)?;
        self.enter_packet.as_deref()
    }

    /// Consume a matching landing only after validating its location, duration,
    /// and impact against the observed launch height. The margin accounts for
    /// packet sampling and stock physics integration, not an arbitrary speed.
    pub(super) fn land(&mut self, now: u64, position: (f32, f32, f32), impact: f32) -> bool {
        let Some(fall) = self.active else {
            return false;
        };
        if ![position.0, position.1, position.2, impact]
            .iter()
            .all(|v| v.is_finite())
            || impact < 0.0
            || now.saturating_sub(fall.entered_at) > HISTORY_MS
            || (position.0 - fall.x).hypot(position.1 - fall.y) > 4.0
            || position.2 > fall.origin_z + 0.15
            || impact
                > nec_game::falling::impact_from_height(
                    (fall.origin_z - position.2).max(0.0) + 0.15,
                )
        {
            return false;
        }
        self.active = None;
        self.enter_packet = None;
        // Stock can exit and re-enter the falling state while still airborne.
        // A zero-impact exit ends that animation without consuming the launch height.
        if impact > 0.0 {
            self.samples.clear();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_local_high_point_and_expires_old_samples() {
        let mut history = History::default();
        for ms in 0..1000 {
            history.record(ms, (5.0, 5.0, 2.0 - ms as f32 / 1000.0));
        }
        assert_eq!(history.samples.len(), 10);
        assert_eq!(history.highest_near(1000, 5.0, 5.0, 1.0), Some(2.0));
        assert_eq!(history.highest_near(1000, 50.0, 50.0, 1.0), None);
        history.record(11_001, (5.0, 5.0, 0.0));
        assert_eq!(history.highest_near(11_001, 5.0, 5.0, 1.0), Some(0.0));
    }

    #[test]
    fn stock_rope_fall_is_accepted_once_and_unrealistic_landings_are_rejected() {
        let mut history = History::default();
        history.record(1000, (5.0, 5.0, 0.706));
        assert!(history.begin(1100, (5.0, 5.0, 0.355)));
        assert!(!history.begin(1101, (5.0, 5.0, 0.355)));
        assert!(!history.land(1300, (5.0, 5.0, 0.0), 99.0));
        assert!(!history.land(1300, (50.0, 5.0, 0.0), 2.6578));
        assert!(history.land(1300, (5.0, 5.0, 0.0), 2.6578));
        assert!(!history.land(1301, (5.0, 5.0, 0.0), 2.6578));
    }

    #[test]
    fn airborne_zero_impact_exits_preserve_height_for_the_final_landing() {
        let mut history = History::default();
        history.record(1000, (5.0, 5.0, 3.0));
        assert!(history.begin(1300, (5.0, 5.0, 2.64)));
        let impact = nec_game::falling::impact_from_height(3.0);
        for (now, altitude) in [(1310, 2.63), (1390, 1.94), (1490, 0.95)] {
            assert!(!history.land(now, (5.0, 5.0, altitude), impact));
            assert!(history.land(now, (5.0, 5.0, altitude), 0.0));
            history.record(now, (5.0, 5.0, altitude));
            assert!(history.begin(now + 1, (5.0, 5.0, altitude - 0.01)));
        }
        assert!(history.land(1600, (5.0, 5.0, 0.0), impact));
        assert!(!history.land(1601, (5.0, 5.0, 0.0), impact));
    }

    #[test]
    fn expired_fall_and_missing_entry_do_not_land() {
        let mut history = History::default();
        assert!(!history.land(0, (0.0, 0.0, 0.0), 0.0));
        assert!(history.begin(0, (0.0, 0.0, 1.0)));
        assert!(!history.land(HISTORY_MS + 1, (0.0, 0.0, 0.0), 1.0));
        assert!(history.begin(HISTORY_MS + 2, (0.0, 0.0, 1.0)));
    }
}
