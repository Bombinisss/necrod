//! Stock ClimateManager.updateSandboxOverrides, before admin overrides.
use super::{lighting::lerp, Climate, GameClock, Solar};
use nec_game::{loot::Rng, population::Sandbox};

#[derive(Clone, Copy)]
pub(super) struct Cycles {
    day: u8,
    pub(super) weather: u8,
    fog: u8,
    pub(super) snow_override: Option<bool>,
    weather_since: i64,
    fog_since: i64,
}

impl Default for Cycles {
    fn default() -> Self {
        Self {
            day: 1,
            weather: 1,
            fog: 1,
            snow_override: None,
            weather_since: 0,
            fog_since: 0,
        }
    }
}

impl Climate {
    pub(in crate::game) fn configure_cycles(&mut self, age: f64, sandbox: &Sandbox) {
        let c = &mut self.cycles;
        c.day = sandbox.day_night_cycle;
        if c.weather != sandbox.climate_cycle {
            c.weather = sandbox.climate_cycle;
            c.weather_since = age.floor() as i64;
            // ClimateManager sets the boolean on endless-weather changes.
            // Dry and normal modes leave it until WeatherPeriod takes over.
            if c.weather >= 3 {
                c.snow_override = Some(c.weather >= 5);
            }
        }
        let fog = if c.weather == 6 && sandbox.fog_cycle != 2 {
            4
        } else {
            sandbox.fog_cycle
        };
        if c.fog != fog {
            c.fog = fog;
            c.fog_since = age.floor() as i64;
        }
    }

    pub(super) fn sky(&self, clock: GameClock) -> Solar {
        let mut sky = Solar::configured(clock, self.season);
        sky.day_cycle = self.cycles.day;
        // ErosionSeason uses equal endpoints for both endless presets.
        if sky.day_cycle != 1 {
            sky.dawn = 0.0;
            sky.dusk = 0.0;
        }
        sky
    }
}

impl Cycles {
    // Use stable per-hour targets across readers. Stock rolls Rand.Next
    // on hour changes, so match its ranges and blend, not its RNG stream.
    pub(super) fn apply(&self, age: f64, seed: u64, values: &mut [f32; 13]) {
        let hour = age.floor() as i64;
        let fraction = age.fract() as f32;
        let blend = |channel: u64, since: i64, min: f32, max: f32| {
            let sample = |h: i64| {
                let mut rng = Rng::new(seed ^ (h as u64).rotate_left(21) ^ channel);
                lerp(min, max, rng.below(1_000_000) as f32 / 1_000_000.0)
            };
            let previous = if hour <= since { 0.0 } else { sample(hour - 1) };
            lerp(previous, sample(hour), fraction)
        };
        if self.weather == 2 {
            values[3] = 0.0;
            values[6] = 0.0;
        } else if self.weather >= 3 && fraction > 0.0 {
            let calm = matches!(self.weather, 3 | 5);
            let channel = u64::from(self.weather) * 16;
            let target =
                |index: u64, low, high| blend(channel + index, self.weather_since, low, high);
            values[3] = if calm {
                target(3, 0.1, 0.5)
            } else {
                target(3, 0.5, 1.0)
            };
            values[6] = if calm {
                target(6, 0.0, 0.3)
            } else {
                target(6, 0.3, 1.0)
            };
            if self.weather >= 5 {
                values[4] = target(4, -20.0, 0.0);
            }
        }
        if self.fog == 2 {
            values[5] = 0.0;
        } else if self.fog >= 3 && fraction > 0.0 {
            values[5] = blend(5, self.fog_since, 0.1, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_weather_keeps_the_previous_phase_until_a_weather_period_or_reload() {
        for mode in [3, 5] {
            let mut climate = Climate::default();
            climate.configure_cycles(2., &Sandbox::parse(&format!("ClimateCycle = {mode},")));
            for next in [2, 1] {
                climate.configure_cycles(2.5, &Sandbox::parse(&format!("ClimateCycle = {next},")));
                assert_eq!(climate.is_snow(2.5, GameClock::START), mode == 5);
                assert_eq!(climate.liquid_rain(2.5, GameClock::START), None);
            }
            let saved = serde_json::to_vec(&climate).unwrap();
            let restored: Climate = serde_json::from_slice(&saved).unwrap();
            assert!(restored.cycles.snow_override.is_none());
            climate.period = Some(climate.single_stage(
                2.5,
                GameClock::START,
                super::super::front::Kind::Storm,
                1.,
            ));
            climate.advance(2.75, GameClock::START);
            assert!(climate.cycles.snow_override.is_none());
        }
    }

    #[test]
    fn cycles_control_light_precipitation_wind_temperature_and_fog() {
        let mut climate = Climate::seed(412, 2.);
        for mode in 2..=6 {
            for fog in 1..=3 {
                let sandbox = Sandbox::parse(&format!(
                    "ClimateCycle = {mode},\nDayNightCycle = 3,\nFogCycle = {fog},"
                ));
                climate.configure_cycles(2., &sandbox);
                for hour in 3..51 {
                    let age = f64::from(hour) + 0.5;
                    let clock = GameClock {
                        time_of_day: ((age + 7.) % 24.) as f32,
                        ..GameClock::START
                    };
                    let values = climate.floats(age, clock);
                    assert_eq!((values[2], values[9]), (1., 0.));
                    assert!(values.iter().all(|v| v.is_finite()));
                    if mode == 2 {
                        assert_eq!((values[3], values[6]), (0., 0.));
                    } else {
                        let calm = matches!(mode, 3 | 5);
                        let (rain, wind) = if calm {
                            (0.1..0.5, 0.0..0.3)
                        } else {
                            (0.5..1.0, 0.3..1.0)
                        };
                        assert!(rain.contains(&values[3]) && wind.contains(&values[6]));
                        assert_eq!(climate.is_snow(age, clock), mode >= 5);
                        assert_eq!(climate.liquid_rain(age, clock).is_some(), mode < 5);
                        if mode >= 5 {
                            assert!((-20.0..0.0).contains(&values[4]));
                        }
                    }
                    if fog == 2 {
                        assert_eq!(values[5], 0.);
                    } else if mode == 6 || fog == 3 {
                        assert!((0.1..1.0).contains(&values[5]));
                    }
                }
            }
        }
        let midnight = GameClock {
            time_of_day: 0.5,
            ..GameClock::START
        };
        climate.configure_cycles(2., &Sandbox::parse("DayNightCycle = 2,\nClimateCycle = 6,"));
        let day = climate.floats(17.5, midnight);
        assert!(day[9] > 0.0 && day[2] == 0.);
        climate.overrides.values[3] = (true, 0.73);
        climate.overrides.snow = (true, false);
        assert_eq!(climate.liquid_rain(17.5, midnight), Some(0.73));
        climate.configure_cycles(18., &Sandbox::default());
        assert_eq!(climate.floats(18., midnight)[2], 1.);
    }
}
