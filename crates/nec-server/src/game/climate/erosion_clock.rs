//! ErosionMain.initConfig selects a unit once. mainTimer uses the current
//! ErosionDays, but keeps the accumulated ticks and growth on a mode switch.
use super::{Climate, Game};
use nec_game::population::Sandbox;
use nec_persist::{Key, StoreWrite};
use serde::{Deserialize, Serialize};
use std::io;

const KEY: &str = "clock:erosion:v1";

/// One persisted point per change of mode. The normal world-age checkpoint
/// accounts for all intervening ten-minute updates without another writer.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(in crate::game) struct ErosionClock {
    step: i64,
    unit: i32,
    ticks: i32,
    growth: i32,
    epoch: i32,
    days: i32,
}

impl ErosionClock {
    fn new(sandbox: &Sandbox, step: i64) -> Self {
        // GameTime.minutesMod begins at -1, even for a non-default start time.
        Self::initialized(sandbox, step).advance(1)
    }

    fn initialized(sandbox: &Sandbox, step: i64) -> Self {
        let days = sandbox.erosion_days;
        let unit = match sandbox.erosion_speed {
            _ if days > 0 => 144,
            1 => 144 / 5,
            2 => 72,
            4 => 288,
            5 => 720,
            _ => 144,
        };
        let duration = if days > 0 {
            days as f32
        } else {
            (unit * 100) as f32 / 144.0
        };
        let prior = f32::from(sandbox.time_since_apocalypse.saturating_sub(1)) * 30.0;
        let growth = ((prior / duration).min(1.0) * 100.0) as i32;
        Self {
            step,
            unit,
            ticks: 0,
            growth,
            epoch: 0,
            days,
        }
    }

    fn advance(mut self, count: i32) -> Self {
        if count == 0 {
            return self;
        }
        if self.days < 0 {
            self.growth = 0;
        } else if self.days > 0 {
            self.ticks = self.ticks.saturating_add(count);
            self.growth = (self.ticks as f32 / 144.0 / self.days as f32 * 100.0) as i32;
        } else {
            // A custom interval can leave ticks far above the original unit.
            // Stock consumes that overflow with one reset on the next step.
            let first_reset = (self.unit - self.ticks).max(1);
            if count < first_reset {
                self.ticks += count;
            } else {
                let remaining = count - first_reset;
                self.ticks = remaining % self.unit;
                self.growth = self.growth.saturating_add(1 + remaining / self.unit);
            }
        }
        self
    }

    fn at(mut self, step: i64) -> Self {
        let midnight = |tick: i64| tick.saturating_add(42).div_euclid(144);
        let count = step.saturating_sub(self.step).clamp(0, i64::from(i32::MAX)) as i32;
        let nights = (midnight(step) - midnight(self.step)).clamp(0, i64::from(i32::MAX));
        self.epoch = self.epoch.saturating_add(nights as i32);
        self.step = step;
        self.advance(count)
    }

    fn write(self) -> io::Result<StoreWrite> {
        Ok(StoreWrite::put(
            Key::Meta(KEY.into()),
            serde_json::to_vec(&self)?,
        ))
    }

    fn read(bytes: &[u8]) -> io::Result<Self> {
        let clock: Self = serde_json::from_slice(bytes)?;
        if clock.step < 0
            || !matches!(clock.unit, 28 | 72 | 144 | 288 | 720)
            || clock.ticks < 0
            || clock.growth < 0
            || clock.epoch < 0
            || !(-1..=36500).contains(&clock.days)
        {
            return Err(io::Error::other("invalid erosion clock"));
        }
        Ok(clock)
    }
}

impl Game {
    fn initial_erosion(&self, step: i64) -> ErosionClock {
        let start = Climate::ten_minute(self.start.initial_age());
        ErosionClock::new(&self.sandbox, start).at(step)
    }

    pub(in crate::game) fn restore_erosion_clock(
        &self,
        writes: &mut Vec<StoreWrite>,
    ) -> io::Result<ErosionClock> {
        let current = Climate::ten_minute(self.world_age);
        let store = self.inventory.store();
        let clock = if let Some(active) = self.erosion_clock {
            // Reloading services inside the same process is not a new GameTime.
            active.at(current)
        } else if let Some(bytes) = store.try_meta(KEY)? {
            // Advance the saved portion under the old rule first. On a cold
            // start the server reads its saved ticks, then initializes minutesMod.
            let mut clock = ErosionClock::read(&bytes)?.at(current);
            clock.days = self.sandbox.erosion_days;
            clock.epoch = 0;
            clock.advance(1)
        } else if store
            .try_meta(nec_game::inventory::WORLD_AGE_KEY)?
            .is_some()
            && self.world_age != self.start.initial_age()
        {
            // Previous Necrod versions counted from 09:00 regardless of start
            // time. Preserve the existing map's growth when upgrading.
            // The first legacy update was step 12. Older 07:00 worlds can
            // still be before it, with their original pre-growth intact.
            let mut clock = ErosionClock::initialized(&self.sandbox, 11);
            if clock.days < 0 {
                clock.growth = 0;
            }
            clock.at(current)
        } else {
            self.initial_erosion(current)
        };
        writes.push(clock.write()?);
        super::super::generators::ensure_clock_write(self, writes);
        Ok(clock)
    }

    pub(in crate::game) fn prepare_erosion_edit(
        &self,
        next: &Sandbox,
        writes: &mut Vec<StoreWrite>,
    ) -> io::Result<Option<ErosionClock>> {
        if self.sandbox.erosion_days == next.erosion_days
            && (self.erosion_clock.is_some()
                || (self.sandbox.erosion_speed == next.erosion_speed
                    && self.sandbox.time_since_apocalypse == next.time_since_apocalypse))
        {
            return Ok(self.erosion_clock);
        }
        let current = Climate::ten_minute(self.world_age);
        let mut clock = self
            .erosion_clock
            .unwrap_or_else(|| self.initial_erosion(current))
            .at(current);
        clock.days = next.erosion_days;
        writes.push(clock.write()?);
        super::super::generators::ensure_clock_write(self, writes);
        Ok(Some(clock))
    }

    pub fn erosion_time(&self) -> [i32; 4] {
        self.erosion_at(Climate::ten_minute(self.world_age))
    }

    pub(super) fn erosion_at(&self, step: i64) -> [i32; 4] {
        let clock = self
            .erosion_clock
            .map_or_else(|| self.initial_erosion(step), |c| c.at(step));
        [clock.unit, clock.ticks, clock.growth, clock.epoch]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_forward_matches_individual_main_timer_calls_in_every_mode() {
        for speed in 1..=5 {
            for days in [-1, 0, 1, 27, 36500] {
                let sandbox = Sandbox {
                    erosion_speed: speed,
                    erosion_days: days,
                    time_since_apocalypse: 2,
                    ..Sandbox::default()
                };
                let base = ErosionClock::new(&sandbox, 30);
                for ticks in [0, 1, base.unit - 1, base.unit, base.unit * 3 + 9] {
                    let mut state = ErosionClock { ticks, ..base };
                    let start = state;
                    for i in 0..=1700 {
                        if i <= 3 || i % 23 == 0 {
                            let jumped = start.at(start.step + i);
                            assert_eq!((jumped.ticks, jumped.growth), (state.ticks, state.growth));
                            assert_eq!(jumped.epoch, ((start.step + i + 42) / 144) as i32);
                        }
                        if days < 0 {
                            state.growth = 0;
                        } else {
                            state.ticks += 1;
                            if days > 0 {
                                state.growth =
                                    (state.ticks as f32 / 144.0 / days as f32 * 100.0) as i32;
                            } else if state.ticks >= state.unit {
                                state.ticks = 0;
                                state.growth += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn all_world_starts_count_one_update_and_epoch_starts_at_zero() {
        for start_time in 1..=9 {
            let sandbox = Sandbox {
                start_time,
                erosion_speed: 4,
                erosion_days: 0,
                ..Default::default()
            };
            let mut game = crate::game::tests::game();
            game.load_world_start(&sandbox).unwrap();
            game.set_sandbox(sandbox);
            game.load_services().unwrap();
            assert_eq!(game.erosion_time(), [288, 1, 0, 0], "{start_time}");
            game.world_age += 24.0;
            assert_eq!(game.erosion_time(), [288, 145, 0, 1]);
        }
    }

    #[test]
    fn upgrading_worlds_keeps_their_previous_growth_including_legacy_dawn() {
        for (age, days, expected) in [
            (17.25_f64, 0, [28, 8, 103, 1]),
            (17.25, 2, [144, 92, 31, 1]),
            (17.25, -1, [28, 0, 0, 1]),
            (0.25, 0, [28, 0, 100, 0]),
            (0.25, 2, [144, 0, 100, 0]),
            (0.25, -1, [28, 0, 0, 0]),
        ] {
            let mut game = crate::game::tests::game();
            let sandbox = Sandbox {
                erosion_speed: 1,
                time_since_apocalypse: 2,
                erosion_days: days,
                ..Sandbox::default()
            };
            let store = game.inventory.store_mut();
            store.set_meta("clock:start_v2", &[1, 7, 9, 1]).unwrap();
            store
                .set_meta(nec_game::inventory::WORLD_AGE_KEY, &age.to_be_bytes())
                .unwrap();
            game.world_age = age;
            game.load_world_start(&sandbox).unwrap();
            game.set_sandbox(sandbox);
            game.load_services().unwrap();
            assert_eq!(game.erosion_time(), expected, "{age} {days}");
        }
    }

    #[test]
    fn invalid_clock_is_rejected_without_writing_a_replacement() {
        let mut game = crate::game::tests::game();
        let data = br#"{"step":300,"ticks":5,"growth":10,"unit":0,"epoch":1,"days":0}"#;
        game.inventory.store_mut().set_meta(KEY, data).unwrap();
        assert!(game.load_services().is_err());
        assert_eq!(game.inventory.store().meta(KEY).unwrap(), data);
    }
}
