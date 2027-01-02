//! Stock WeatherPeriod.createWeatherPattern and WeatherStage interpolation.
use super::{lighting, Climate, GameClock, Period, Solar};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Kind {
    Start,
    Showers,
    Heavy,
    Storm,
    Clearing,
    Moderate,
    Drizzle,
    Blizzard,
    Tropical,
    Intermezzo,
}
use Kind::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Stage {
    kind: Kind,
    hours: f64,
    fog: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Pattern {
    cooling: bool,
    stages: Vec<Stage>,
}

// java.util.Random, including the bounded draws used by Collections.shuffle.
struct Random(u64);
impl Random {
    fn new(seed: i64) -> Self {
        Self(seed as u64 ^ 0x5deece66d)
    }
    fn bits(&mut self, bits: u32) -> u32 {
        self.0 = self.0.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1 << 48) - 1);
        (self.0 >> (48 - bits)) as u32
    }
    fn draw(&mut self, bound: f32) -> f32 {
        self.bits(24) as f32 / 16_777_216.0 * bound
    }
    fn index(&mut self, n: u32) -> u32 {
        if n.is_power_of_two() {
            return ((u64::from(n) * u64::from(self.bits(31))) >> 31) as u32;
        }
        loop {
            let value = self.bits(31);
            if value - value % n <= i32::MAX as u32 - (n - 1) {
                return value % n;
            }
        }
    }
    fn stage(&mut self, kind: Kind, base: f32, range: f32) -> Stage {
        let hours = f64::from(if range == 0.0 { base } else { base + self.draw(range) });
        let fog = match kind {
            Storm if self.index(100) < 33 => 0.1 + self.draw(0.4),
            Blizzard => 0.55 + self.draw(0.2),
            Tropical => 0.6 + self.draw(0.4),
            _ => 0.0,
        };
        Stage { kind, hours, fog }
    }
}

impl Pattern {
    fn create(seed: i64, season: u8, mean: f32, rain: u8, cooling: bool, strength: f32) -> Self {
        let mut rng = Random::new(seed);
        let color = rng.draw(100.0);
        let (storm, tropical, blizzard, scale) = match season {
            1 => (75.0, 10.0, 0.0, 1.25),
            2 => (60.0, 55.0, 0.0, 1.0),
            3 => (75.0, 80.0, 0.0, 1.15),
            4 => (100.0, 25.0, 0.0, 1.35),
            _ => {
                let chance = if mean < 5.5 {
                    ((5.5 - mean) * 3.0 + 25.0 + if mean < 2.5 { 55.0 } else { 0.0 }).min(95.0)
                } else {
                    0.0
                };
                (10.0, 0.0, chance, 1.0)
            }
        };
        let scale = scale
            * match rain {
                1 => 0.5,
                2 => 0.75,
                4 => 1.25,
                5 => 1.5,
                _ => 1.0,
            };
        let mut core = Vec::new();
        if cooling {
            let tropical = strength > 0.75 && tropical > 0.0 && rng.draw(100.0) < tropical;
            let blizzard =
                !tropical && strength > 0.75 && blizzard > 0.0 && rng.draw(100.0) < blizzard;
            let storm = !tropical && !blizzard && strength > 0.5 && rng.draw(100.0) < storm;
            let limit = (24.0 + rng.draw(24.0)) * strength;
            if tropical {
                core.push(rng.stage(Tropical, 8.0, 16.0 * strength));
                for chance in [60.0, 30.0] {
                    if rng.draw(100.0) < chance * strength {
                        core.push(rng.stage(Storm, 5.0, 5.0 * strength));
                    }
                }
            } else if blizzard {
                core.push(rng.stage(Blizzard, 24.0, 24.0 * strength));
            } else if storm {
                core.push(rng.stage(Storm, 5.0, 5.0 * strength));
                for (chance, range) in [(70.0, 4.0), (50.0, 4.0), (25.0, 3.0), (12.5, 2.0)] {
                    if rng.draw(100.0) < chance * strength {
                        core.push(rng.stage(Storm, 4.0, range * strength));
                    }
                }
            }
            let mut duration: f32 = core.iter().map(|s| s.hours as f32).sum();
            while duration < limit {
                let stage = match rng.index(10) {
                    0 => rng.stage(Moderate, 1.0, 3.0 * strength),
                    1..=3 => rng.stage(Showers, 2.0, 4.0 * strength),
                    _ => rng.stage(Heavy, 2.0, 4.0 * strength),
                };
                duration += stage.hours as f32;
                core.push(stage);
            }
        } else {
            // Stock rolls another color when a warming front was assigned red.
            if (season == 2 && color >= 25.0) || season == 3 {
                rng.draw(100.0);
            }
            let limit = (12.0 + rng.draw(12.0)) * strength;
            let mut duration = 0.0;
            while duration < limit {
                let kind = match rng.index(10) {
                    0 => Showers,
                    1..=4 => Drizzle,
                    _ => Moderate,
                };
                let stage = rng.stage(kind, 2.0, 3.0 * strength);
                duration += stage.hours as f32;
                core.push(stage);
            }
        }
        for i in (1..core.len()).rev() {
            core.swap(i, rng.index(i as u32 + 1) as usize);
        }
        let mut chance = 30.0 + rng.draw(30.0);
        let mut stages = vec![rng.stage(Start, 1.0, 2.0 * strength)];
        let count = core.len();
        for (i, stage) in core.into_iter().enumerate() {
            stages.push(stage);
            if i + 1 < count && rng.draw(100.0) < chance {
                stages.push(rng.stage(Clearing, 1.0, 2.0 * strength));
                stages.push(rng.stage(Intermezzo, 1.0, 3.0 * strength));
                chance = 30.0 + rng.draw(30.0);
            }
        }
        stages.push(rng.stage(Clearing, 2.0, 3.0 * strength));
        for stage in &mut stages {
            stage.hours *= scale;
        }
        Self { cooling, stages }
    }
}

impl Kind {
    fn target(self, strength: f32) -> f32 {
        match self {
            Start | Intermezzo => 0.0,
            Clearing | Drizzle => 0.25 * strength,
            Showers | Moderate => 0.5 * strength,
            Heavy | Storm => strength,
            Blizzard | Tropical => 1.0,
        }
    }
}

pub(super) struct Sample {
    pub kind: Kind,
    pub end: f64,
    pub progress: f32,
    pub strength: f32,
    pub rain: f32,
    pub cooling: f32,
    pub fog: f32,
    wind: Option<f32>,
    blend: f32,
}

impl Sample {
    pub fn wind(&self, baseline: f32) -> f32 {
        self.wind
            .map_or(baseline, |v| lighting::lerp(baseline, v, self.blend))
    }
}

impl Period {
    pub(super) fn sample(&self, now: f64) -> Option<Sample> {
        let pattern = self.pattern.as_ref()?;
        let mut start = self.start;
        let mut entry = 0.0;
        for (i, stage) in pattern.stages.iter().enumerate() {
            let end = start + stage.hours;
            let kind = stage.kind;
            let target = kind.target(self.strength);
            let next = pattern
                .stages
                .get(i + 1)
                .map_or(0.0, |s| s.kind.target(self.strength));
            let exit = match kind {
                Heavy | Storm | Tropical | Blizzard => target,
                Clearing => 0.0,
                _ => next,
            };
            if now < end || i + 1 == pattern.stages.len() {
                let progress = ((now - start) / stage.hours).clamp(0.0, 1.0) as f32;
                let edge = progress.min(1.0 - progress);
                let strength = if kind == Start {
                    lighting::lerp(entry, exit, lighting::cosine(progress))
                } else {
                    let side = if progress < 0.5 { entry } else { exit };
                    lighting::lerp(side, target, lighting::cosine(edge * 2.0))
                };
                let bias = 0.3 * self.strength;
                let mut noise =
                    (1.0 + bias + lighting::air_mass_noise(now, 24000.0) as f32 * (1.0 - bias))
                        * 0.5;
                if matches!(kind, Heavy | Storm | Tropical | Blizzard) {
                    let push = self.strength * 0.5 * lighting::cosine((edge * 10.0).min(1.0));
                    noise = lighting::lerp(noise, 1.0, push);
                }
                let threshold = 0.35 - self.strength * 0.2;
                let rain = ((noise - threshold) / (1.0 - threshold)).max(0.0) * strength;
                let sign = if pattern.cooling { 1.0 } else { -1.0 };
                let cooling = sign * 7.0 * strength * (2.0 * strength).min(1.0);
                let wind = match kind {
                    Showers => Some(0.1 * noise),
                    Heavy => Some(0.5 * noise),
                    Storm => Some(0.2 + 0.5 * noise),
                    Tropical => Some(0.4 + 0.6 * noise),
                    Blizzard => Some(0.75 + 0.25 * noise),
                    _ => None,
                };
                let blend = (edge * 6.0).min(1.0);
                return Some(Sample {
                    kind,
                    end,
                    progress,
                    strength,
                    rain,
                    cooling,
                    fog: stage.fog * blend,
                    wind,
                    blend,
                });
            }
            start = end;
            entry = exit;
        }
        None
    }
}

impl Climate {
    pub(super) fn front_noise(&self, hour: f64) -> f32 {
        lighting::air_mass_noise(
            (self.lighting_seed % 8000) as f64,
            hour / self.air_mass_frequency(),
        ) as f32
    }

    pub(super) fn front_at(&self, hour: f64, time: f32) -> Option<(bool, f32)> {
        let cooling = self.front_noise(hour - 1.0) >= 0.0;
        if (self.front_noise(hour) >= 0.0) == cooling {
            return None;
        }
        // CalculateWeatherFrontStrength polls the current and previous three
        // calendar days at noon. AirFront retains two earlier matching samples.
        let noon = (hour - f64::from(time)).round() + 12.0;
        let mut samples = [0.0_f32; 4];
        let mut count = 0;
        for day in (0..4).rev() {
            let value = self.front_noise(noon - f64::from(day * 24));
            if (value >= 0.0) == cooling {
                samples[count] = value.abs();
                count += 1;
            }
        }
        let max = |values: &[f32]| values.iter().copied().fold(0.0, f32::max);
        let strength = 0.75 * max(&samples[count.saturating_sub(3)..]) + 0.25 * max(&samples);
        (strength >= 0.1).then_some((cooling, strength))
    }

    fn weather_seed(&self, clock: GameClock) -> i64 {
        let year = i64::from(clock.year) - 1990;
        let month = i64::from(clock.month);
        let day = i64::from(clock.day) + 1;
        let a = (self.lighting_seed % 8000) as i64;
        let b = 8000 + (self.lighting_seed / 8000 % 8000) as i64;
        year * 100000 + month * day * 1234 + year * month * 10000 + (b - a) * day
    }

    pub(super) fn single_stage(&self, age: f64, clock: GameClock, kind: Kind, hours: f32) -> Period {
        let mut rng = Random::new(self.weather_seed(clock));
        let hours = hours.max(1.0);
        let stages = vec![
            rng.stage(Start, 1.0, 0.0),
            rng.stage(kind, hours, 0.0),
            rng.stage(Clearing, 1.0, 0.0),
        ];
        Period {
            start: age,
            end: age + f64::from(hours) + 2.0,
            strength: 0.95,
            thunder: false,
            tropical: false,
            blizzard: false,
            staged_storm: false,
            pattern: Some(Pattern { cooling: true, stages }),
        }
    }

    pub(super) fn generated(
        &self,
        age: f64,
        clock: GameClock,
        cooling: bool,
        strength: f32,
    ) -> Option<Period> {
        if strength < 0.1 {
            return None;
        }
        let sky = Solar::configured(clock, self.season);
        let bounds = self.seasonal_bounds();
        let season = sky.weather_season(bounds);
        let seed = self.weather_seed(clock);
        let pattern = Pattern::create(
            seed,
            season,
            self.seasonal_temperature(&sky),
            self.rain_setting,
            cooling,
            strength,
        );
        let duration: f64 = pattern.stages.iter().map(|s| s.hours).sum();
        Some(Period {
            start: age,
            end: age + duration,
            strength,
            thunder: false,
            tropical: false,
            blizzard: false,
            staged_storm: false,
            pattern: Some(pattern),
        })
    }
}

#[test]
fn all_sandbox_rain_and_temperature_profiles_affect_new_weather() {
    let mut climate = Climate::seed(6654 * 8000 + 6593, 0.0);
    let reference = climate.generated(0., GameClock::START, true, 0.9).unwrap();
    let base = reference.pattern.unwrap().stages;
    for (setting, bounds, frequency, duration) in [
        (1, (-10., 15.), 300., 0.50),
        (2, (-5., 20.), 240., 0.75),
        (3, (0., 25.), 166., 1.00),
        (4, (7., 29.), 145., 1.25),
        (5, (15., 33.), 120., 1.50),
    ] {
        climate.configure(0., Some(3), setting);
        assert_eq!(climate.air_mass_frequency(), frequency);
        let fresh = climate.generated(0., GameClock::START, true, 0.9).unwrap();
        let stages = fresh.pattern.unwrap().stages;
        assert_eq!(stages.len(), base.len());
        for (stage, expected) in stages.iter().zip(&base) {
            assert_eq!(stage.kind, expected.kind);
            assert!((stage.hours - expected.hours * duration).abs() < 1e-6);
        }
        climate.configure(0., Some(setting), 3);
        climate.configure(0., None, 1);
        assert_eq!(climate.seasonal_bounds(), bounds);
    }
}

#[test]
fn strong_front_variants_use_season_and_strength_limits() {
    let climate = Climate::seed(23272661, 0.0);
    assert!(climate
        .generated(0.0, GameClock::START, true, 0.099)
        .is_none());
    assert!(climate
        .generated(0.0, GameClock::START, true, 0.1)
        .is_some());
    for (season, mean, expected) in [(2, 25.0, Tropical), (5, -5.0, Blizzard)] {
        let mut found = false;
        for seed in 0..64 {
            for strength in [0.75, 0.9] {
                let pattern = Pattern::create(seed, season, mean, 3, true, strength);
                for stage in pattern.stages {
                    if matches!(stage.kind, Tropical | Blizzard) {
                        assert!(strength > 0.75);
                        assert_eq!(stage.kind, expected);
                        found = true;
                    }
                }
            }
        }
        assert!(found, "missing {expected:?}");
    }
}

#[test]
fn july_patterns_match_stock_dedicated_server() {
    // Movement Pacing fixture, July 9 1993, simplex offsets A=6593 and B=14654.
    let climate = Climate::seed(6654 * 8000 + 6593, 0.0);
    for (cooling, strength, duration, ids) in [
        (
            false,
            0.65,
            21.267428994178772,
            &[0, 5, 5, 4, 9, 6, 5, 4][..],
        ),
        (
            true,
            0.90,
            37.328653216362,
            &[0, 1, 3, 4, 9, 2, 4, 9, 3, 2, 4],
        ),
        (
            true,
            0.65,
            35.151161313056946,
            &[0, 5, 3, 2, 4, 9, 3, 4, 9, 1, 4],
        ),
    ] {
        let p = climate
            .generated(0.0, GameClock::START, cooling, strength)
            .unwrap();
        let actual: Vec<_> = p
            .pattern
            .as_ref()
            .unwrap()
            .stages
            .iter()
            .map(|s| s.kind as u8)
            .collect();
        assert_eq!(actual, ids);
        assert!((p.end - duration).abs() < 1e-6, "{} vs {duration}", p.end);
        let sample = p.sample(1.0).unwrap();
        assert_eq!(sample.cooling > 0.0, cooling);
        assert!(sample.rain > 0.0 && sample.rain < sample.strength);
    }
}
