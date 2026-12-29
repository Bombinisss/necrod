//! Opt-in timings for matching slow transactions to packet captures.
//! Only fixed labels are logged. Keys can include account names or user text.
use super::{Key, StoreWrite};
use std::io::Write;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn threshold(value: &str) -> Option<Duration> {
    value
        .parse()
        .ok()
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
}

/// A positive NECROD_SLOW_SAVE_MS enables transaction and packet wait
/// diagnostics for this process. No clock reads on the disabled path.
pub fn slow_save_threshold() -> Option<Duration> {
    static LIMIT: OnceLock<Option<Duration>> = OnceLock::new();
    *LIMIT.get_or_init(|| threshold(&std::env::var("NECROD_SLOW_SAVE_MS").ok()?))
}

fn category(key: &Key) -> &'static str {
    match key {
        Key::PlayerInventory { .. } => "inventory",
        Key::ObjectContainer { .. } => "container",
        Key::FloorItems { .. } => "floor",
        Key::ObjectState { .. } => "object",
        Key::CorpseAppearance(_) => "appearance",
        Key::CorpseInventory(_) => "loot",
        Key::Meta(name) if name.starts_with("profile:") => "profile",
        Key::Meta(name) if name.starts_with("zombie:ordinary:") => "zombie",
        Key::Meta(name) if name.starts_with("m8:animal:") => "animal",
        Key::Meta(name) if name.starts_with("m8:plot:") => "plot",
        Key::Meta(name) if name == "m8:climate" => "climate",
        Key::Meta(name) if name == "m6:world_age_hours" => "clock",
        Key::Meta(_) => "metadata",
    }
}

pub(super) struct Timer {
    start: Instant,
    limit: Duration,
    source: &'static str,
}

impl Timer {
    pub(super) fn start(source: &'static str) -> Option<Self> {
        Some(Self {
            limit: slow_save_threshold()?,
            start: Instant::now(),
            source,
        })
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    pub(super) fn finish(self, batch: &[StoreWrite], steps: [Option<Duration>; 3], ok: bool) {
        let total = self.elapsed();
        if total < self.limit {
            return;
        }
        let end = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let [ordered, acquired, staged] = steps.map(|step| step.unwrap_or(total));
        let _ = writeln!(
            std::io::stderr().lock(),
            "slow-save end_us={} source={} first={} rows={} ok={} total_us={} order_us={} begin_us={} apply_us={} commit_us={}",
            end.as_micros(), self.source, category(&batch[0].key), batch.len(), ok, total.as_micros(),
            ordered.as_micros(), acquired.saturating_sub(ordered).as_micros(), staged.saturating_sub(acquired).as_micros(),
            total.saturating_sub(staged).as_micros(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_save_is_opt_in_and_only_uses_fixed_record_categories() {
        for value in ["", "false", "-1", "0", "9999999999999999999999"] {
            assert_eq!(threshold(value), None);
        }
        assert_eq!(threshold("25"), Some(Duration::from_millis(25)));
        assert_eq!(category(&Key::Meta("profile:0:alice".into())), "profile");
        assert_eq!(category(&Key::Meta("private-key".into())), "metadata");
        assert_eq!(
            category(&Key::PlayerInventory {
                username: "alex".into(),
                slot: 2
            }),
            "inventory"
        );
    }
}
