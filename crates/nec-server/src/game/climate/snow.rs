//! ClimateManager.updateSnow. Natural ground cover follows the hourly snow
//! balance. Endless snow overrides only the fraction sent to the renderer.
use super::{Climate, GameClock};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Snowpack {
    // Keep the fraction fields used by earlier m8:climate saves. Once a full
    // strength reading exists it can distinguish 7.5 from the cap of 10.
    snow: f32,
    last_snow: f32,
    snow_depth: Option<f32>,
    snow_peak: f32,
    snow_melt: f32,
    snow_minute: Option<i64>,
    pub(super) winter_sprites: bool,
}

impl Snowpack {
    pub(super) fn strength(&self) -> f32 {
        self.snow_depth
            .unwrap_or_else(|| self.snow.clamp(0., 1.) * 7.5)
    }

    fn settle(&mut self) {
        let strength = (self.strength() + self.snow_peak - self.snow_melt).clamp(0., 10.);
        self.snow_depth = Some(strength);
        self.snow = (strength / 7.5).min(1.);
        self.snow_peak = 0.;
        self.snow_melt = 0.;
    }

    fn observe(&mut self, snow: bool, precipitation: f32, temperature: f32, daylight: f32) {
        if snow {
            self.snow_peak = self.snow_peak.max(precipitation);
        }
        if temperature > 0. {
            let melt = temperature / 10.;
            self.snow_melt = self.snow_melt.max(melt * 0.2 + melt * 0.8 * daylight);
        }
        if !snow {
            self.snow_melt += precipitation;
        }
    }

    pub(super) fn due(&self, age: f64) -> bool {
        self.snow_minute
            .is_none_or(|last| (age * 60.).floor() as i64 > last)
    }
}

impl Climate {
    pub(super) fn snow_fraction(&self) -> f32 {
        if self.cycles.weather >= 5 {
            0.7
        } else {
            self.snowpack.snow
        }
    }

    /// The main climate packet and checkpoint remain on the ten-minute
    /// cadence. Only the local peak and melt sample needs each game minute.
    pub(super) fn sample_snow(&mut self, age: f64, clock: GameClock, values: Option<[f32; 13]>) {
        if !self.snowpack.due(age) {
            return;
        }
        let minute = (age * 60.).floor() as i64;
        let last = self.snowpack.snow_minute.replace(minute);
        if last.is_some_and(|t| t / 1440 != minute / 1440) {
            self.snowpack.last_snow = self.snowpack.snow;
        }
        if self.cycles.weather >= 5 {
            return;
        }
        if last.is_some_and(|t| t / 60 != minute / 60) || minute % 60 == 0 {
            self.snowpack.settle();
            return;
        }
        let sky = self.sky(clock);
        self.snowpack.winter_sprites = sky.plant_progress(self.seasonal_bounds()).0 == 5;
        let values = values.unwrap_or_else(|| self.conditions(age, clock, &sky).0);
        let snow = self.is_snow(age, clock);
        self.snowpack
            .observe(snow, values[3], values[4], values[11]);
    }
}

#[cfg(test)]
mod tests {
    use super::super::lighting;
    use super::*;
    use crate::game::tests::game;
    use nec_game::population::Sandbox;

    fn read_tail(climate: &Climate, age: f64, clock: GameClock) -> [f32; 6] {
        let bytes = climate.packet(age, clock);
        // Packet 0, 13 floats, two RGBA pairs and the snow boolean.
        let tail = &bytes[1 + 13 * 4 + 16 * 4 + 1..];
        std::array::from_fn(|i| f32::from_be_bytes(tail[4 * i..4 * i + 4].try_into().unwrap()))
    }

    #[test]
    fn climate_packet_does_not_repeat_cloud_temperature_and_precipitation_as_snow() {
        let mut c = Climate::seed(4243, 10.);
        c.configure(10., None, 5);
        c.overrides.values[3] = (true, 0.75);
        c.overrides.values[4] = (true, -8.);
        c.overrides.values[8] = (true, 0.09);
        let sample = read_tail(&c, 10., GameClock::START);
        assert_eq!(sample[4], 0.);
        assert_eq!(sample[3], 0.);
        assert_eq!(sample[1], 0.);
        assert_eq!(
            sample[0],
            lighting::air_mass_noise(4243., 10. / 120.) as f32
        );
        assert_eq!(
            sample[2],
            lighting::air_mass_noise(4243., -38. / 120.) as f32
        );
    }

    #[test]
    fn forced_snow_sets_cover_independent_of_precipitation_and_accumulation() {
        let mut game = game();
        for mode in [5, 6, 2, 5, 1] {
            let config = Sandbox::parse(&format!("ClimateCycle = {mode},"));
            game.set_sandbox(config);
            game.world_age += 1.25;
            game.climate.advance(game.world_age, game.clock());
            let state = read_tail(&game.climate, game.world_age, game.clock());
            assert_eq!(state[3], if mode >= 5 { 0.7 } else { 0. });
            assert_eq!(state[4], 0.);
            assert_eq!(game.forage_weather().snow, 0.);
        }
    }

    #[test]
    fn hourly_balance_survives_reload_and_tracks_legacy_fraction() {
        let mut game = game();
        // Pre-upgrade climate snapshots stored a fraction, not depth.
        let mut json = serde_json::to_value(&game.climate).unwrap();
        json["snow"] = serde_json::json!(0.2);
        json.as_object_mut().unwrap().remove("snow_depth");
        game.climate = serde_json::from_value(json).unwrap();
        assert_eq!(game.forage_weather().snow, 1.5);
        let mut c = game.climate.clone();
        c.overrides.snow = (true, true);
        let mut values = [0.0; 13];
        values[3] = 0.75;
        values[4] = -8.;
        values[11] = 0.5;
        let sample = |c: &mut Climate, age, v| c.sample_snow(age, GameClock::START, Some(v));
        sample(&mut c, 2.25, values);
        values[3] = 0.25;
        sample(&mut c, 2.5, values);
        let mut c: Climate = serde_json::from_slice(&serde_json::to_vec(&c).unwrap()).unwrap();
        sample(&mut c, 3.0, values);
        assert_eq!(c.snowpack.strength(), 2.25);
        assert_eq!(c.snow_fraction(), 0.3);
        game.climate = c.clone();
        assert_eq!(game.forage_weather().snow, 2.25);
        c.overrides.snow = (true, false);
        values[3] = 0.;
        values[4] = 5.;
        sample(&mut c, 3.25, values);
        sample(&mut c, 3.5, values);
        sample(&mut c, 4., values);
        assert!((c.snowpack.strength() - 1.95).abs() < 1e-6);
        // Precipitation melts on every distinct game minute. A repeated
        // server tick within the same game minute must not double count it.
        values[3] = 0.25;
        values[4] = 0.;
        sample(&mut c, 4.25, values);
        sample(&mut c, 4.251, values);
        sample(&mut c, 4.5, values);
        sample(&mut c, 5., values);
        assert!((c.snowpack.strength() - 1.45).abs() < 1e-6);
        let mut pack = c.snowpack;
        pack.observe(false, 3., 25., 1.);
        pack.settle();
        assert_eq!(pack.strength(), 0.);
        for _ in 0..15 {
            pack.observe(true, 1., -8., 0.);
            pack.settle();
        }
        assert_eq!(pack.strength(), 10.);
        assert_eq!(pack.snow, 1.);
    }

    #[test]
    fn sqlite_checkpoint_restores_depth_above_full_coverage_and_partial_hour() {
        use nec_game::{fixtures, inventory::Inventory, loot::LootTables};
        let path = std::env::temp_dir().join(format!("necrod-snow-{}.db", crate::server_nanos()));
        let open = || {
            let mut g = super::super::Game::new(Inventory::new(
                Box::new(fixtures::FakeMap),
                Box::new(nec_persist::SqliteStore::open(&path).unwrap()),
                fixtures::catalog(),
                LootTables::default(),
                1,
            ));
            g.load_climate(4243, None, "ClimateCycle = 2,").unwrap();
            g
        };
        let mut g = open();
        g.climate.overrides.snow = (true, true);
        g.climate.overrides.values[3] = (true, 0.75);
        g.climate.overrides.values[4] = (true, -8.);
        g.climate.snowpack.snow_depth = Some(8.);
        g.climate.snowpack.snow = 1.;
        g.world_age = 2.5;
        assert!(g.tick_climate(1000));
        assert_eq!(g.climate.snowpack.snow_peak, 0.75);
        drop(g);
        let mut g = open();
        assert_eq!(g.world_age, 2.5);
        assert_eq!(g.forage_weather().snow, 8.);
        assert_eq!(g.climate.snowpack.snow_peak, 0.75);
        g.world_age = 3.0;
        assert!(g.tick_climate(2000));
        assert_eq!(g.forage_weather().snow, 8.75);
        drop(g);
        let mut g = open();
        assert_eq!(g.world_age, 3.);
        assert_eq!(g.climate.snowpack.snow_peak, 0.);
        assert_eq!(g.climate.snow_fraction(), 1.);
        assert_eq!(g.forage_weather().snow, 8.75);
        assert!(g.tick_climate(3000));
        assert_eq!(g.forage_weather().snow, 8.75);
        drop(g);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn forced_modes_resume_the_natural_cover_after_thaw() {
        let mut c = Climate::default();
        c.snowpack.snow = 0.35;
        c.configure_cycles(2., &Sandbox::parse("ClimateCycle = 6,"));
        c.advance(6., GameClock::START);
        assert_eq!(c.snow_fraction(), 0.7);
        assert_eq!(c.snowpack.strength(), 2.625);
        c.configure_cycles(6., &Sandbox::parse("ClimateCycle = 2,"));
        assert_eq!(c.snow_fraction(), 0.35);
        assert_eq!(c.snowpack.strength(), 2.625);
    }
}
