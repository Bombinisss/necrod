use super::{Game, Target};
use nec_persist::{Key, StoreWrite};
use nec_proto::join::GameClock;
use nec_proto::services::{put_f32, put_i32, put_utf};
use nec_proto::{PacketType, Reader};
use serde::{Deserialize, Serialize};

mod lighting;
mod front;
mod thunder;
use lighting::{LightInput, Palette, Solar};
use nec_proto::connection::ErosionSeason;

const CLIMATE_KEY: &str = "m8:climate";
const MINUTES_PER_TICK: f64 = 10.0;

const fn normal_climate_setting() -> u8 {
    3
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Period {
    #[serde(default)]
    pattern: Option<front::Pattern>,
    start: f64,
    end: f64,
    strength: f32,
    thunder: bool,
    tropical: bool,
    blizzard: bool,
    #[serde(default)]
    staged_storm: bool,
}

impl Period {
    fn progress(&self, now: f64) -> f32 {
        ((now - self.start) / (self.end - self.start)).clamp(0.0, 1.0) as f32
    }

    fn intensity(&self, now: f64) -> f32 {
        if let Some(stage) = self.sample(now) {
            return stage.rain;
        }
        if self.staged_storm {
            return self.storm_strength(now);
        }
        let phase = self.progress(now);
        self.strength
            * (phase.mul_add(4.0, 0.25))
                .min(1.0)
                .min(((1.0 - phase) * 5.0).max(0.0))
    }

    fn is_thundering(&self, now: f64) -> bool {
        if let Some(stage) = self.sample(now) {
            return stage.kind == front::Kind::Storm;
        }
        self.thunder && (!self.staged_storm || (self.start + 1.0..self.end - 1.0).contains(&now))
    }

    fn storm_strength(&self, now: f64) -> f32 {
        let blend = |time: f64, start: f32, end: f32| {
            let amount = (1.0 - (time.clamp(0.0, 1.0) * std::f64::consts::PI).cos()) as f32 * 0.5;
            lighting::lerp(start, end, amount)
        };
        if now < self.start + 1.0 {
            blend(now - self.start, 0.0, self.strength)
        } else if now < self.end - 1.0 {
            self.strength
        } else {
            let remaining = (self.end - now).clamp(0.0, 1.0);
            let target = self.strength * 0.25;
            if remaining > 0.5 {
                blend((1.0 - remaining) * 2.0, self.strength, target)
            } else {
                blend(1.0 - remaining * 2.0, target, 0.0)
            }
        }
    }

    fn wind(&self, now: f64, baseline: f32) -> f32 {
        if let Some(stage) = self.sample(now) {
            return stage.wind(baseline);
        }
        if !self.staged_storm {
            return (baseline + 0.6 * self.intensity(now)).min(1.0);
        }
        let start = self.start + 1.0;
        let end = self.end - 1.0;
        if !(start..end).contains(&now) {
            return baseline;
        }
        let progress = ((now - start) / (end - start)) as f32;
        let edge = progress.min(1.0 - progress);
        let push = self.strength * 0.5 * lighting::cosine((edge * 10.0).min(1.0));
        let bias = 0.3 * self.strength;
        let noise = lighting::air_mass_noise(now, 24_000.0) as f32;
        let noise = (1.0 + bias + noise * (1.0 - bias)) * 0.5;
        let noise = lighting::lerp(noise, 1.0, push);
        let target = if self.blizzard {
            0.75 + 0.25 * noise
        } else if self.tropical {
            0.4 + 0.6 * noise
        } else {
            0.2 + 0.5 * noise
        };
        lighting::lerp(baseline, target, (edge * 6.0).min(1.0))
    }

    fn flags(&self, now: f64) -> (bool, bool) {
        self.sample(now).map_or((self.tropical, self.blizzard), |stage| {
            (stage.kind == front::Kind::Tropical, stage.kind == front::Kind::Blizzard)
        })
    }

    fn network(&self, now: f64, out: &mut Vec<u8>) {
        let (tropical, blizzard) = self.flags(now);
        let sample = self.sample(now);
        out.extend_from_slice(&[
            1,
            self.is_thundering(now).into(),
            tropical.into(),
            blizzard.into(),
        ]);
        put_f32(out, sample.as_ref().map_or_else(|| self.intensity(now), |s| s.strength));
        out.extend_from_slice(&(self.end - self.start).to_be_bytes());
        let progress = self.progress(now);
        put_f32(out, progress);
        let stage_progress = if let Some(stage) = sample {
            stage.progress
        } else if self.staged_storm {
            if now < self.start + 1.0 {
                now - self.start
            } else if now < self.end - 1.0 {
                (now - self.start - 1.0) / (self.end - self.start - 2.0)
            } else {
                now - (self.end - 1.0)
            }
            .clamp(0.0, 1.0) as f32
        } else {
            (progress * 3.0).fract()
        };
        put_f32(out, stage_progress);
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Overrides {
    values: [(bool, f32); 13],
    colors: [(bool, [f32; 8]); 2],
    snow: (bool, bool),
}

impl Overrides {
    fn decode(reader: &mut Reader<'_>) -> Option<Self> {
        let mut data = Self::default();
        for (index, (enabled, value)) in data.values.iter_mut().enumerate() {
            *enabled = reader.bool().ok()?;
            *value = reader.f32().ok()?;
            let bounds = match index {
                4 => -80.0..=65.0,
                7 => -1.0..=1.0,
                10 => 0.0..=200.0,
                _ => 0.0..=1.0,
            };
            if !bounds.contains(value) {
                return None;
            }
        }
        for (enabled, color) in &mut data.colors {
            *enabled = reader.bool().ok()?;
            for value in color {
                *value = reader.f32().ok()?;
                if !(0.0..=1.0).contains(value) {
                    return None;
                }
            }
        }
        data.snow = (reader.bool().ok()?, reader.bool().ok()?);
        reader.finish().ok()?;
        Some(data)
    }

    fn snapshot(&self) -> Vec<u8> {
        let mut out = vec![4];
        for (enabled, value) in self.values {
            out.push(enabled.into());
            put_f32(&mut out, value);
        }
        for (enabled, color) in self.colors {
            out.push(enabled.into());
            for value in color {
                put_f32(&mut out, value);
            }
        }
        out.extend_from_slice(&[self.snow.0.into(), self.snow.1.into()]);
        out
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Climate {
    #[serde(skip)]
    season: ErosionSeason,
    known_tick: i64,
    period: Option<Period>,
    overrides: Overrides,
    wet: f32,
    puddles: f32,
    mud: f32,
    snow: f32,
    last_snow: f32,
    previous_rain: bool,
    #[serde(default = "normal_climate_setting")]
    temperature_setting: u8,
    #[serde(default = "normal_climate_setting")]
    rain_setting: u8,
    #[serde(default)]
    thunder: thunder::Thunder,
    #[serde(default)]
    lighting_seed: u64,
    #[serde(skip)]
    palette: Palette,
    #[serde(skip)]
    no_fog: bool,
    #[serde(skip)]
    next_puddles: u64,
    #[serde(skip)]
    wait_since: Option<u64>,
}

impl Default for Climate {
    fn default() -> Self {
        Self {
            season: ErosionSeason::default(),
            known_tick: 0,
            period: None,
            overrides: Overrides::default(),
            wet: 0.0,
            puddles: 0.0,
            mud: 0.0,
            snow: 0.0,
            last_snow: 0.0,
            previous_rain: false,
            temperature_setting: normal_climate_setting(),
            rain_setting: normal_climate_setting(),
            thunder: thunder::Thunder::default(),
            lighting_seed: 0,
            palette: Palette::default(),
            no_fog: false,
            next_puddles: 0,
            wait_since: None,
        }
    }
}

impl Climate {
    pub(super) fn configure(&mut self, _age: f64, temperature: Option<u8>, rain: u8) {
        if let Some(temperature) = temperature {
            self.temperature_setting = temperature;
        }
        self.rain_setting = rain;
    }

    pub(super) fn seed(seed: u64, age: f64) -> Self {
        let mut climate = Self {
            lighting_seed: seed,
            ..Self::default()
        };
        climate.known_tick = Self::ten_minute(age);
        climate
    }

    fn ten_minute(age: f64) -> i64 {
        (age * 60.0 / MINUTES_PER_TICK).floor() as i64
    }

    fn write(&self) -> Option<StoreWrite> {
        Some(StoreWrite::put(
            Key::Meta(CLIMATE_KEY.to_owned()),
            serde_json::to_vec(self).ok()?,
        ))
    }

    fn advance(&mut self, age: f64, clock: GameClock) -> bool {
        let step = Self::ten_minute(age);
        if step <= self.known_tick {
            return false;
        }
        let elapsed = ((step - self.known_tick) as f32 / 6.0).min(72.0);
        let day_changed = step.div_euclid(144) != self.known_tick.div_euclid(144);
        let previous_age = self.known_tick as f64 * MINUTES_PER_TICK / 60.0;
        self.known_tick = step;
        let mut transition = self
            .period
            .as_ref()
            .is_some_and(|period| {
                if let Some(stage) = period.sample(previous_age) {
                    if age >= stage.end {
                        // Consecutive storm stages each launch their own clouds.
                        self.thunder.clear();
                        return true;
                    }
                    return false;
                }
                period.is_thundering(previous_age) != period.is_thundering(age)
            });
        if self.period.as_ref().is_some_and(|period| age >= period.end) {
            self.period = None;
            transition = true;
        }
        let hour = age.floor();
        if self.period.is_none() && hour > previous_age.floor() {
            let time = (clock.time_of_day - age.fract() as f32).round().rem_euclid(24.0);
            if let Some((cooling, strength)) = self.front_at(hour, time) {
                self.period = self.generated(age, clock, cooling, strength);
                transition = true;
            }
        }
        let rain = self.floats(age, clock)[3];
        self.wet = (self.wet + (rain * 0.65 - 0.13) * elapsed).clamp(0.0, 1.0);
        self.puddles = (self.puddles + (self.wet * rain * 0.19 - 0.06) * elapsed).clamp(0.0, 1.0);
        self.mud = self.wet * self.puddles;
        if day_changed {
            self.last_snow = self.snow;
        }
        if self.is_snow(age, clock) {
            self.snow = (self.snow + rain * 0.1 * elapsed).min(1.0);
        } else {
            self.snow = (self.snow - elapsed * 0.08).max(0.0);
        }
        transition
    }

    fn air_temperature(&self, age: f64, clock: GameClock) -> f32 {
        self.temperature_for_solar(age, &Solar::configured(clock, self.season))
    }

    fn air_mass_frequency(&self) -> f64 {
        match self.rain_setting {
            1 => 300.0,
            2 => 240.0,
            4 => 145.0,
            5 => 120.0,
            _ => 166.0,
        }
    }

    fn air_mass_temperature(&self, age: f64) -> f32 {
        // Stock saves a random offset in this range. Derive ours from the
        // saved world seed so the air mass is continuous across restarts.
        let offset = (self.lighting_seed % 8_000) as f64;
        8.0 * lighting::air_mass_noise(offset, (age - 48.0) / self.air_mass_frequency()) as f32
    }

    fn outdoor_wind(&self, age: f64, day_percent: f32, air_mass: f32) -> f32 {
        let offset = (self.lighting_seed % 8_000) as f64;
        let noise = lighting::air_mass_noise(age / 40.0, offset) as f32;
        0.65 * (noise + 1.0) * 0.5 * (1.0 - (air_mass / 8.0 + 1.0) * 0.5)
            * (1.0 - day_percent * 0.4)
    }

    fn outdoor_humidity(&self, age: f64, temperature: f32) -> f32 {
        // Stock uses a separate world-stable sample offset for humidity.
        let offset = ((self.lighting_seed % 8_000 + 2713) % 8_000) as f64;
        let noise = lighting::air_mass_noise(offset, age / self.air_mass_frequency()) as f32;
        (1.0 + noise) * 0.5 * ((temperature + 45.0) / 90.0).clamp(0.0, 1.0)
    }

    fn temperature_for_solar(&self, age: f64, sky: &Solar) -> f32 {
        // ClimateValues applies separate four-hour-lagged day and night curves.
        self.seasonal_temperature(sky) + self.air_mass_temperature(age) + 1.0
            - 5.0 * (1.0 - sky.thermal_daylight())
            - 5.0 * sky.thermal_night()
    }

    fn seasonal_bounds(&self) -> (f32, f32) {
        let (winter, summer) = match self.temperature_setting {
            1 => (-10.0, -10.0),
            2 => (-5.0, -5.0),
            4 => (7.5, 4.0),
            5 => (15.0, 8.0),
            _ => (0.0, 0.0),
        };
        ((self.season.minimum as f32 + winter).trunc(), self.season.maximum as f32 + summer)
    }

    fn seasonal_temperature(&self, sky: &Solar) -> f32 {
        let (minimum, maximum) = self.seasonal_bounds();
        sky.seasonal_temperature(minimum, maximum)
    }

    fn is_snow(&self, age: f64, clock: GameClock) -> bool {
        if self.overrides.snow.0 {
            return self.overrides.snow.1;
        }
        let temp = self.overrides.values[4];
        let temp = if temp.0 {
            temp.1
        } else {
            let stage = self.period.as_ref().and_then(|p| p.sample(age));
            self.air_temperature(age, clock) - stage.map_or(0.0, |s| s.cooling)
        };
        temp < 0.0
    }

    fn floats(&self, age: f64, clock: GameClock) -> [f32; 13] {
        self.conditions(age, clock, &Solar::configured(clock, self.season)).0
    }

    fn conditions(
        &self,
        age: f64,
        clock: GameClock,
        sky: &Solar,
    ) -> ([f32; 13], lighting::Color, f32) {
        let hour = clock.time_of_day;
        let sample = self.period.as_ref().and_then(|period| period.sample(age));
        let rain = sample.as_ref().map_or_else(
            || self.period.as_ref().map_or(0.0, |p| p.intensity(age)),
            |stage| stage.rain,
        );
        let cooling = if let Some(ref stage) = sample {
            stage.cooling
        } else if self.period.as_ref().is_some_and(|period| period.staged_storm) {
            7.0 * rain * (2.0 * rain).min(1.0)
        } else {
            rain * 4.0
        };
        let temperature = self.temperature_for_solar(age, sky);
        let baseline = self.outdoor_wind(age, sky.day_percent, self.air_mass_temperature(age));
        let wind = sample.as_ref().map_or_else(
            || self.period.as_ref().map_or(baseline, |p| p.wind(age, baseline)),
            |stage| stage.wind(baseline),
        );
        let wet_fog = sample.as_ref().map_or_else(
            || (self.wet * (0.5 - (hour - sky.dawn).abs() * 0.15)).clamp(0.0, 0.6),
            |stage| stage.fog,
        );
        let (tropical, blizzard) = sample.as_ref().map_or_else(
            || self.period.as_ref().map_or((false, false), |p| (p.tropical, p.blizzard)),
            |s| (s.kind == front::Kind::Tropical, s.kind == front::Kind::Blizzard),
        );
        let (fog_strength, fog_blend) =
            sky.dawn_fog(self.lighting_seed, self.seasonal_temperature(sky));
        let fog = wet_fog.max(lighting::cosine(fog_blend) * fog_strength);
        let (intensity, daylight) = sky.intensity(wind, rain, wet_fog.max(fog_blend));
        let base_desat = (1.0 - sky.day_percent) * 0.4;
        let desat = lighting::lerp(base_desat, 0.8 * fog_strength, lighting::cosine(fog_blend));
        let color = self.palette.color(
            sky,
            LightInput {
                bounds: self.seasonal_bounds(),
                cloudy: (0.4 + wind + rain).clamp(0.0, 1.0),
                fog,
                rain,
                tropical,
                blizzard,
            },
        );
        let mut values = [
            lighting::lerp(desat, 0.3, sample.as_ref().map_or(rain, |s| s.strength)),
            intensity,
            sky.night(),
            rain,
            temperature - cooling,
            if self.no_fog { 0.0 } else { wet_fog },
            wind,
            (age as f32 / 12.0).sin(),
            (0.09 + rain).min(1.0),
            daylight,
            0.0, // calculated from effective daylight and fog below
            daylight,
            self.outdoor_humidity(age, temperature),
        ];
        for (value, (enabled, forced)) in values.iter_mut().zip(self.overrides.values) {
            if enabled {
                *value = forced;
            }
        }
        if !self.overrides.values[10].0 {
            let (min, max) = view_distance(values[11], values[5]);
            values[10] = lighting::lerp(min, max, values[11]);
        }
        (values, color, fog_strength)
    }

    fn packet(&self, age: f64, clock: GameClock) -> Vec<u8> {
        let (climate, color, fog_strength) = self.conditions(age, clock, &Solar::configured(clock, self.season));
        let mut out = vec![0];
        for value in climate {
            put_f32(&mut out, value);
        }
        let default_colors = [color, lighting::NEW_FOG];
        for (index, (enabled, color)) in self.overrides.colors.into_iter().enumerate() {
            for value in if enabled {
                color
            } else {
                default_colors[index]
            } {
                put_f32(&mut out, value);
            }
        }
        out.push(self.is_snow(age, clock).into());
        for value in [
            climate[8], climate[8], climate[4], self.snow, climate[3], climate[6],
        ] {
            put_f32(&mut out, value);
        }
        out.push((fog_strength > 0.0 || climate[5] > 0.0).into());
        put_f32(&mut out, fog_strength.max(climate[5]));
        out.push((self.snow > 0.01).into());
        self.write_period(age, &mut out);
        out
    }

    fn write_period(&self, age: f64, out: &mut Vec<u8>) {
        if let Some(period) = &self.period {
            period.network(age, out);
        } else {
            out.push(0);
        }
    }

    fn basic(&self, age: f64, clock: GameClock, [_, ticks, growth, epoch]: [i32; 4]) -> Vec<u8> {
        let storm = self.period.as_ref().is_some_and(|period| period.is_thundering(age));
        // WeatherPacket carries the legacy GameTime fields. ClimateManager
        // independently calculates seasonal dawn/dusk for render lighting.
        let mut out = vec![12, 3, storm.into()];
        let light = self.floats(age, clock);
        let (view_min, view_max) = view_distance(light[11], light[5]);
        for value in [0.0, 0.24, 1.0, view_min, view_max] {
            put_f32(&mut out, value);
        }
        put_utf(&mut out, self.season_weather());
        put_i32(&mut out, growth);
        put_i32(&mut out, ticks);
        put_i32(&mut out, epoch);
        out.extend_from_slice(&[(self.snow * 100.0) as u8, (self.last_snow * 100.0) as u8]);
        put_f32(&mut out, clock.time_of_day);
        out
    }

    fn puddle_packet(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for value in [self.wet, self.puddles, self.mud] {
            put_f32(&mut out, value);
        }
        out
    }

    fn rain_packet(&self, age: f64, clock: GameClock) -> Option<Vec<u8>> {
        let intensity = self.liquid_rain(age, clock)?;
        let mut out = Vec::new();
        put_i32(&mut out, 120);
        put_i32(&mut out, 240);
        put_f32(&mut out, intensity);
        Some(out)
    }

    fn liquid_rain(&self, age: f64, clock: GameClock) -> Option<f32> {
        let intensity = self.floats(age, clock)[3];
        (intensity > 0.001 && !self.is_snow(age, clock)).then_some(intensity)
    }

    fn season_weather(&self) -> &'static str {
        if self.period.is_some() {
            "rain"
        } else {
            "sunny"
        }
    }
}

impl Game {
    pub fn load_climate(
        &mut self,
        seed: u64,
        media: Option<&std::path::Path>,
        sandbox: &str,
    ) -> std::io::Result<()> {
        self.climate = match self.inventory.store().meta(CLIMATE_KEY) {
            Some(bytes) => serde_json::from_slice(&bytes)?,
            None => Climate::seed(seed, self.world_age),
        };
        self.climate.lighting_seed = seed;
        if let Some(lua) = media.and_then(|media| {
            std::fs::read_to_string(media.join("lua/server/Climate/ClimateMain.lua")).ok()
        }) {
            self.climate.palette = Palette::from_lua(&lua);
        }
        self.climate.no_fog = sandbox.lines().any(|line| {
            let line = line.split("--").next().unwrap_or("");
            line.split_once('=').is_some_and(|(name, value)| {
                name.trim() == "FogCycle" && value.trim().trim_end_matches(',').trim() == "2"
            })
        });
        Ok(())
    }

    pub(super) fn reload_palette(&mut self, lua: &str) {
        self.climate.palette = Palette::from_lua(lua);
    }

    pub fn set_weather_bounds(&mut self, generated: Option<[i32; 4]>) {
        let cells = generated.unwrap_or(thunder::DEFAULT_CELLS);
        let bounds = self.map.as_ref().map_or(cells, |map| map.meta_bounds(cells));
        self.climate.thunder.set_bounds(bounds);
    }

    pub(super) fn plant_progress(&self) -> (u8, f32) {
        Solar::configured(self.clock(), self.climate.season).plant_progress(self.climate.seasonal_bounds())
    }

    pub(super) fn plant_season(&self) -> u8 {
        Solar::configured(self.clock(), self.climate.season).weather_season(self.climate.seasonal_bounds())
    }

    pub(super) fn queue_weather(&self) -> ([f32; 6], u8, u8) {
        let clock = self.clock();
        let sky = Solar::configured(clock, self.climate.season);
        let (values, _, _) = self.climate.conditions(self.world_age, clock, &sky);
        let angle = values[7];
        let degrees = if angle > 0.0 {
            45.0 + angle * 180.0
        } else if angle > -0.25 {
            45.0 + angle * 45.0
        } else {
            360.0 - (angle.abs() - 0.25) * 180.0
        };
        let rain = if self.climate.is_snow(self.world_age, clock) { 0.0 } else { values[3] };
        ([self.air_temperature(), values[12], rain, values[6] * 120.0, degrees, values[5]],
            sky.weather_season(self.climate.seasonal_bounds()), sky.moon_phase())
    }

    /// ErosionMain counts ten-minute updates from the 09:00 world start.
    /// Epoch counts calendar midnights, independently of growth speed.
    pub fn erosion_time(&self) -> [i32; 4] {
        self.erosion_at(Climate::ten_minute(self.world_age))
    }

    fn erosion_at(&self, step: i64) -> [i32; 4] {
        let epoch = ((step + 42) / 144) as i32;
        // GameTime.minutesMod starts at -1, so 09:00 already counts once.
        let elapsed = (step - 11).max(0).min(i64::from(i32::MAX)) as i32;
        let days = self.sandbox.erosion_days;
        let unit = match self.sandbox.erosion_speed {
            _ if days > 0 => 144,
            1 => 144 / 5,
            2 => 72,
            4 => 288,
            5 => 720,
            _ => 144,
        };
        let prior = f32::from(self.sandbox.time_since_apocalypse.saturating_sub(1)) * 30.0;
        let (ticks, growth) = if days < 0 {
            (0, 0)
        } else if days > 0 {
            let initial = ((prior / days as f32).min(1.0) * 100.0) as i32;
            let growth = if elapsed == 0 { initial } else {
                (elapsed as f32 / 144.0 / days as f32 * 100.0) as i32
            };
            (elapsed, growth)
        } else {
            let duration = (unit * 100) as f32 / 144.0;
            let initial = ((prior / duration).min(1.0) * 100.0) as i32;
            (elapsed % unit, initial + elapsed / unit)
        };
        [unit, ticks, growth, epoch]
    }

    pub fn erosion_season(&self) -> &ErosionSeason {
        &self.climate.season
    }

    pub fn load_erosion_season(&mut self, ini: &str) {
        self.climate.season = season_from_ini(ini);
    }

    pub fn climate_payload(&self) -> Vec<u8> {
        self.climate.packet(self.world_age, self.clock())
    }

    pub fn initial_weather(&self) -> Vec<(PacketType, Vec<u8>)> {
        let mut packets = vec![
            (
                PacketType::Weather,
                self.climate.basic(self.world_age, self.clock(), self.erosion_time()),
            ),
            (PacketType::SyncPuddles, self.climate.puddle_packet()),
        ];
        if let Some(rain) = self.climate.rain_packet(self.world_age, self.clock()) {
            packets.push((PacketType::StartRain, rain));
        }
        packets
    }

    pub(super) fn precipitation(&self) -> f32 {
        self.climate.floats(self.world_age, self.clock())[3]
    }

    pub(super) fn forage_weather(&self) -> nec_game::foraging::definitions::Conditions {
        nec_game::foraging::definitions::Conditions {
            month: (self.clock().month + 1) as u8,
            rain: f64::from(self.precipitation()),
            puddles: f64::from(self.climate.puddles),
            snow: f64::from(self.climate.snow),
        }
    }

    pub(super) fn drying_snow(&self) -> bool {
        self.climate.is_snow(self.world_age, self.clock())
    }

    pub(super) fn firearm_weather(&self) -> [f32; 3] {
        let clock = self.clock();
        let climate = self.climate.floats(self.world_age, clock);
        let rain = if self.climate.is_snow(self.world_age, clock) {
            0.0
        } else {
            climate[3]
        };
        [climate[6], rain, climate[5]]
    }

    pub(super) fn wet_ground(&self) -> f32 {
        self.climate.wet
    }

    pub(super) fn zombie_sight_distance(&self) -> f32 {
        self.climate.floats(self.world_age, self.clock())[10]
    }

    pub(super) fn thermal_weather(&self) -> nec_game::thermal::Weather {
        let clock = self.clock();
        let sky = Solar::configured(clock, self.climate.season);
        let (climate, _, _) = self.climate.conditions(self.world_age, clock, &sky);
        nec_game::thermal::Weather {
            air: climate[4],
            wind: climate[6],
            humidity: climate[12],
            rain: (climate[3] > 0.0 && !self.climate.is_snow(self.world_age, clock))
                .then_some(climate[3]),
            daylight: sky.thermal_daylight(),
        }
    }

    pub(super) fn after_dawn(&self) -> bool {
        let clock = self.clock();
        let dawn = Solar::configured(clock, self.climate.season).dawn;
        clock.time_of_day > dawn && clock.time_of_day < dawn + 2.0
    }

    pub(super) fn farm_weather(&self) -> (Option<f32>, bool) {
        (
            self.climate.liquid_rain(self.world_age, self.clock()),
            self.climate.season_weather() == "sunny",
        )
    }

    pub(super) fn collector_precipitation(&self) -> f32 {
        let clock = self.clock();
        let intensity = self.climate.floats(self.world_age, clock)[3];
        intensity * if self.climate.is_snow(self.world_age, clock) { 0.5 } else { 1.0 }
    }

    #[cfg(test)]
    pub(super) fn farm_weather_fixture(&mut self, intensity: f32, snow: bool, sunny: bool) {
        self.climate.overrides.values[3] = (true, intensity);
        self.climate.overrides.snow = (true, snow);
        self.climate.period = (!sunny).then_some(Period {
            start: self.world_age - 1.0,
            end: self.world_age + 24.0,
            strength: intensity,
            thunder: false,
            tropical: false,
            blizzard: snow,
            pattern: None,
            staged_storm: false,
        });
    }

    pub(super) fn radio_noise(&self) -> f32 {
        let age = self.world_age;
        let Some(p) = self.climate.period.as_ref().filter(|p| p.start <= age && age < p.end) else { return 0.0 };
        let strength = p.sample(age).map_or_else(|| p.intensity(age), |s| s.strength);
        strength * if p.is_thundering(age) || p.tropical || p.blizzard { 0.7 } else { 0.35 }
    }

    pub(super) fn radio_forecast(&self, day: usize) -> [[f32; 13]; 24] {
        let midnight = self.world_age - f64::from(self.clock().time_of_day) + 24.0 * day as f64;
        std::array::from_fn(|i| {
            let age = midnight + i as f64;
            self.climate.floats(age, self.clock_at(age))
        })
    }

    pub(super) fn air_temperature(&self) -> f32 {
        self.climate.air_temperature(self.world_age, self.clock())
    }

    /// The ten-minute step and its consumers must use the same weather.
    /// Leave the boundary unconsumed while a periodic save finishes.
    pub(super) fn tick_climate(&mut self, now: u64) -> bool {
        if Climate::ten_minute(self.world_age) > self.climate.known_tick {
            if self.inventory.store().periodic_write_busy()
                && now.saturating_sub(*self.climate.wait_since.get_or_insert(now)) < 500
            {
                return false;
            }
            self.climate.wait_since = None;
            let mut next = self.climate.clone();
            let transition = next.advance(self.world_age, self.clock());
            if !self.save_climate(next, now, transition, true) {
                return false;
            }
        } else {
            self.climate.wait_since = None;
        }
        self.tick_thunder(now);
        true
    }

    fn tick_thunder(&mut self, now: u64) {
        for event in self.climate.thunder.events(self.world_age, now) {
            self.publish_thunder(
                Target::Near,
                event.square[0],
                event.square[1],
                event.effects,
            );
        }
    }

    pub(super) fn command_rain(
        &mut self,
        intensity: Option<f32>,
    ) -> &'static str {
        let mut next = self.climate.clone();
        let precipitation = &mut next.overrides.values[3];
        let reply = if let Some(value) = intensity {
            *precipitation = (true, value);
            "Rain started"
        } else {
            precipitation.0 = false;
            "Rain stopped"
        };
        if !self.commit_climate(next, self.now_ms(), false) {
            return "Rain override could not be saved.";
        }
        reply
    }

    pub(super) fn command_storm(
        &mut self,
        hours: Option<f32>,
    ) -> &'static str {
        let mut next = self.climate.clone();
        let age = self.world_age;
        next.thunder.clear();
        let reply = if let Some(hours) = hours {
            next.period = Some(next.single_stage(age, self.clock(), front::Kind::Storm, hours));
            "Thunderstorm started"
        } else {
            next.overrides.values[3].0 = false;
            next.period = None;
            "Weather stopped"
        };
        if !self.commit_climate(next, self.now_ms(), true) {
            return "Weather change could not be saved.";
        }
        reply
    }

    // ISTriggerThunderUI targets one online square or each online player.
    // Unlike the console commands this enables all three effects together.
    pub(super) fn editor_thunder(&mut self, actor: i16, command: &nec_proto::table::Command) -> Option<()> {
        use nec_proto::table::Value;
        if !self.has_capability(actor, "ClimateManager") {
            return None;
        }
        let &Value::Bool(all) = Value::get(&command.args, "isAll")? else { return None };
        let online = self.positions.values().filter_map(|&(x,y,_)| {
            (x.is_finite() && y.is_finite()).then_some((x.floor() as i32, y.floor() as i32))
        });
        if all && command.args.len() == 1 {
            for (x,y) in online.collect::<Vec<_>>() {
                self.publish_thunder(Target::Near, x, y, [1; 3]);
            }
        } else if !all && command.args.len() == 3 {
            let (x,y) = (command.integer("x")?, command.integer("y")?);
            // A remote player's interpolated square can differ by one tile.
            if !online.into_iter().any(|(px,py)| px.abs_diff(x) <= 1 && py.abs_diff(y) <= 1) {
                return None;
            }
            self.publish_thunder(Target::Near, x, y, [1; 3]);
        } else {
            return None;
        }
        Some(())
    }

    pub(super) fn command_thunder(&mut self, username: Option<&str>, lightning: bool) -> String {
        let Some(username) = username else {
            return "Pass a username".into();
        };
        let Some(&(x, y, _)) = self.names.iter()
            .find(|(_, name)| name.eq_ignore_ascii_case(username))
            .and_then(|(id, _)| self.positions.get(id))
        else {
            if username.len() > 4096 { return "User not found".into(); }
            return format!(r#"User "{username}" not found"#);
        };
        self.publish_thunder(Target::Near, x.floor() as i32, y.floor() as i32, [0, u8::from(lightning), 1]);
        if lightning { "Lightning triggered" } else { "Thunder triggered" }.into()
    }

    fn publish_thunder(&mut self, target: Target, x: i32, y: i32, effects: [u8; 3]) {
        let mut packet = vec![2];
        put_i32(&mut packet, x);
        put_i32(&mut packet, y);
        packet.extend(effects);
        self.push(target, PacketType::ClimateManagerPacket, packet);
    }

    fn commit_climate(&mut self, next: Climate, now: u64, transition: bool) -> bool {
        self.save_climate(next, now, transition, false)
    }

    fn save_climate(&mut self, mut next: Climate, now: u64, transition: bool, periodic: bool) -> bool {
        let age = self.world_age;
        let clock = self.clock();
        let rain = next.rain_packet(age, clock);
        let rain_changed = self.climate.previous_rain != rain.is_some();
        next.previous_rain = rain.is_some();
        if let Some(period) = next
            .period
            .as_ref()
            .filter(|period| period.is_thundering(age) || period.flags(age).0)
        {
            if !next.thunder.active {
                let mut players: Vec<_> = self
                    .positions
                    .iter()
                    .filter(|(id, _)| !self.dead.contains(id))
                    .collect();
                players.sort_unstable_by_key(|(&id, _)| id);
                let targets: Vec<_> = players
                    .into_iter()
                    .map(|(_, &(x, y, _))| [x.floor() as i32, y.floor() as i32])
                    .collect();
                let end = if let Some(stage) = period.sample(age) {
                    stage.end
                } else if period.staged_storm {
                    period.end - 1.0
                } else {
                    period.end
                };
                let angle = if period.staged_storm {
                    0.0
                } else {
                    next.floats(age, clock)[7] * 180.0
                };
                next.thunder
                    .begin([age, end], now, period, angle, &targets, next.lighting_seed);
            }
        } else {
            next.thunder.clear();
        }
        let Some(write) = next.write() else {
            return false;
        };
        let records = [write, self.world_age_write()];
        if periodic {
            match self.inventory.store_mut().queue_refresh(records.to_vec()) {
                Ok(Some(result)) => {
                    self.after_commit(result, move |game, saved| {
                        if let Err(error) = &saved {
                            eprintln!("climate save failed: {error}");
                        } else {
                            game.publish_climate(next, now, transition, rain, rain_changed);
                            game.tick_thunder(now);
                        }
                        game.finish_after_weather(now, saved.is_ok());
                    });
                    return false;
                }
                Ok(None) => {}
                Err(_) => return false,
            }
        }
        if self.inventory.store_mut().commit(&records).is_err() {
            return false;
        }
        self.publish_climate(next, now, transition, rain, rain_changed);
        true
    }

    fn publish_climate(
        &mut self, next: Climate, now: u64, transition: bool,
        rain: Option<Vec<u8>>, rain_changed: bool,
    ) {
        let age = self.world_age;
        let clock = self.clock();
        let midnight = (next.known_tick + 42).div_euclid(144)
            != (self.climate.known_tick + 42).div_euclid(144);
        self.climate = next;
        self.push(
            Target::Near,
            PacketType::ClimateManagerPacket,
            self.climate_payload(),
        );
        if transition {
            let mut period = vec![1];
            self.climate.write_period(age, &mut period);
            self.push(Target::Near, PacketType::ClimateManagerPacket, period);
        }
        if midnight {
            // A weather front only changes the climate period. Sending
            // Weather here mid-day also makes ErosionMain refresh the map.
            // GameTime advances the calendar and sends Weather before
            // ErosionMain.EveryTenMinutes updates the new day's counter.
            let boundary = (self.climate.known_tick + 42).div_euclid(144) * 144 - 42;
            let time = self.erosion_at(boundary - 1);
            self.push(
                Target::Near,
                PacketType::Weather,
                self.climate.basic(age, clock, time),
            );
        }
        if rain_changed {
            let (kind, payload) = rain.map_or((PacketType::StopRain, Vec::new()), |data| {
                (PacketType::StartRain, data)
            });
            self.push(Target::Near, kind, payload);
        }
        if now >= self.climate.next_puddles {
            self.climate.next_puddles = now + 10_000;
            self.push(
                Target::Near,
                PacketType::SyncPuddles,
                self.climate.puddle_packet(),
            );
        }
    }

    pub fn on_climate_command(&mut self, actor: i16, bytes: &[u8]) {
        if !self.has_capability(actor, "ClimateManager") {
            return;
        }
        let mut read = Reader::new(bytes);
        let mut next = self.climate.clone();
        let clock = self.clock();
        let age = self.world_age;
        let transition = match read.u8() {
            Ok(5) if read.u8().is_ok() && read.finish().is_ok() => {
                self.push(
                    Target::Player(actor),
                    PacketType::ClimateManagerPacket,
                    next.overrides.snapshot(),
                );
                return;
            }
            Ok(6) => {
                let Some(overrides) = Overrides::decode(&mut read) else {
                    return;
                };
                next.overrides = overrides;
                false
            }
            Ok(7) => {
                let Some(control) = control(&mut read) else {
                    return;
                };
                let (stop, trigger, generate, duration, storm, tropical, blizzard, strength, front) =
                    control;
                if stop {
                    next.period = None;
                } else if generate {
                    next.period = next.generated(age, clock, front == 0, strength);
                } else if trigger {
                    let kind = if storm {
                        Some(front::Kind::Storm)
                    } else if tropical {
                        Some(front::Kind::Tropical)
                    } else {
                        blizzard.then_some(front::Kind::Blizzard)
                    };
                    next.period = kind.map(|kind| next.single_stage(age, clock, kind, duration));
                } else {
                    return;
                }
                next.thunder.clear();
                true
            }
            _ => return,
        };
        self.commit_climate(next, self.now_ms(), transition);
    }
}

fn season_from_ini(ini: &str) -> ErosionSeason {
    let mut season = ErosionSeason::default();
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    for (name, value) in ini.lines().filter_map(|line| line.trim().strip_prefix("season.")?.split_once('=')) {
        let value = value.trim();
        let integer = |old| value.parse::<i32>().unwrap_or(old);
        let float = |old| value.parse::<f32>().ok().filter(|v| v.is_finite()).unwrap_or(old);
        match name.trim() {
            "lat" => {
                let lat = integer(season.latitude);
                // Beyond the polar circles the stock acos would produce NaN.
                if (-66..=66).contains(&lat) {
                    season.latitude = lat;
                }
            }
            "tempMax" => season.maximum = integer(season.maximum),
            "tempMin" => season.minimum = integer(season.minimum),
            "tempDiff" => season.difference = integer(season.difference),
            "seasonLag" => season.lag = integer(season.lag).clamp(-365, 365),
            "noon" => season.noon = float(season.noon),
            "seedA" => season.seeds[0] = integer(season.seeds[0]),
            "seedB" => season.seeds[1] = integer(season.seeds[1]),
            "seedC" => season.seeds[2] = integer(season.seeds[2]),
            key => {
                if let Some(i) = months.iter().position(|&month| month == key) {
                    season.rain[i] = float(season.rain[i]);
                }
            }
        }
    }
    season
}

fn view_distance(daylight: f32, fog: f32) -> (f32, f32) {
    let min = 19.0 - fog * 8.0;
    let max = min + 4.0 + 7.0 * daylight * (1.0 - fog);
    (min * 3.0, max * 3.0)
}

fn control(read: &mut Reader<'_>) -> Option<(bool, bool, bool, f32, bool, bool, bool, f32, i32)> {
    let state = (
        read.bool().ok()?,
        read.bool().ok()?,
        read.bool().ok()?,
        read.f32().ok()?,
        read.bool().ok()?,
        read.bool().ok()?,
        read.bool().ok()?,
        read.f32().ok()?,
        read.i32().ok()?,
    );
    read.finish().ok()?;
    let (stop, trigger, generate, duration, _, _, _, strength, front) = state;
    if u8::from(stop) + u8::from(trigger) + u8::from(generate) != 1
        || !duration.is_finite()
        || !strength.is_finite()
        || (trigger && !(0.1..=168.0).contains(&duration))
        || (generate && (!(0.0..=1.0).contains(&strength) || !(-1..=1).contains(&front)))
    {
        return None;
    }
    Some(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weather_waits_for_the_snapshot_without_consuming_the_boundary() {
        use nec_game::{fixtures, inventory::Inventory, loot::LootTables};
        use nec_persist::SqliteStore;

        let path = std::env::temp_dir().join(format!("necrod-climate-{}.db", std::process::id()));
        assert!(!path.exists());
        let open = || {
            let mut game = Game::new(Inventory::new(
                Box::new(fixtures::FakeMap),
                Box::new(SqliteStore::open_writer_fixture(&path).unwrap()),
                fixtures::catalog(),
                LootTables::default(),
                1,
            ));
            game.load_climate(1, None, "").unwrap();
            game
        };
        let mut game = open();
        let before = game.climate.known_tick;
        game.world_age += 1.0 / 6.0 + 0.001;
        let mut writer = rusqlite::Connection::open(&path).unwrap();
        let lock = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        game.inventory.store_mut().schedule_snapshot(vec![StoreWrite::put(
            Key::Meta("zombie:ordinary:1".into()), vec![1],
        )]).unwrap();
        assert!(game.inventory.store().snapshots_pending());
        assert!(!game.tick_climate(1000));
        assert!(!game.tick_climate(1499));
        assert_eq!(game.climate.known_tick, before);
        assert!(game.outbox.is_empty());
        assert!(game.inventory.store().meta(CLIMATE_KEY).is_none());
        lock.rollback().unwrap();
        drop(writer);
        // The metadata read waits for the snapshot without advancing the clock.
        assert_eq!(game.inventory.store().meta("zombie:ordinary:1"), Some(vec![1]));
        // The acquired transaction can itself be slow. The clock, weather
        // and downstream simulation must stay behind its receipt.
        let mut writer = rusqlite::Connection::open(&path).unwrap();
        writer.execute_batch("CREATE TRIGGER reject_weather AFTER INSERT ON meta
            WHEN new.name='m8:climate' BEGIN SELECT RAISE(ABORT, 'reject weather'); END;").unwrap();
        assert!(!game.tick_climate(1499));
        assert!(!game.resolve_world_writes(true));
        assert_eq!(game.climate.known_tick, before);
        assert!(game.inventory.store().meta(CLIMATE_KEY).is_none());
        assert!(!game.outbox.iter().any(|p| p.kind == PacketType::ClimateManagerPacket));
        writer.execute_batch("DROP TRIGGER reject_weather").unwrap();
        let lock = writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        assert!(!game.tick_climate(1500));
        assert!(!game.tick_climate(2000));
        assert!(game.resolve_world_writes(false));
        assert_eq!(game.climate.known_tick, before);
        lock.rollback().unwrap();
        drop(writer);
        assert!(!game.resolve_world_writes(true));
        assert!(game.tick_climate(2001));
        assert_eq!(game.climate.known_tick, before + 1);
        let updates = |g: &Game| g.outbox.iter().filter(|p| {
            p.kind == PacketType::ClimateManagerPacket && p.payload.first() == Some(&0)
        }).count();
        assert_eq!(updates(&game), 1);
        drop(game);
        let mut restored = open();
        assert_eq!(restored.climate.known_tick, before + 1);
        assert!(restored.tick_climate(1));
        assert_eq!(updates(&restored), 0);
        drop(restored);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn native_grass_uses_the_world_calendar_before_client_loading() {
        let mut game = crate::game::tests::game();
        game.world_age = 2.0;
        let (season, progress) = game.plant_progress();
        assert_eq!(season, 2);
        assert!((progress - 86.0 / 142.0).abs() < 0.00001, "{progress}");
        assert_eq!(nec_game::erosion::grass_season(10716, 9378, (season, progress)), 2);
        assert_eq!(nec_game::erosion::grass_season(10718, 9378, (season, progress)), 3);
    }

    #[test]
    fn weather_front_does_not_advance_the_client_erosion_map_before_midnight() {
        let mut game = crate::game::tests::game();
        game.world_age = 8.0;
        game.climate.known_tick = 47;
        let mut next = game.climate.clone();
        next.known_tick = 48;
        game.outbox.clear();
        game.publish_climate(next, 0, true, None, false);
        assert_eq!(game.outbox.iter().filter(|out| out.kind == PacketType::ClimateManagerPacket).count(), 2);
        assert!(!game.outbox.iter().any(|out| out.kind == PacketType::Weather));

        game.world_age = 17.0;
        game.climate.known_tick = 101;
        let mut next = game.climate.clone();
        next.known_tick = 102;
        game.outbox.clear();
        game.publish_climate(next, 1, true, None, false);
        assert_eq!(game.outbox.iter().filter(|out| out.kind == PacketType::Weather).count(), 1);
    }

    #[test]
    fn erosion_midnight_updates_without_a_weather_front_and_uses_sandbox_speed() {
        let mut game = crate::game::tests::game();
        game.world_age = 2.0;
        assert_eq!(game.erosion_time(), [144, 1, 0, 0]);
        game.world_age = 17.0;
        game.climate.known_tick = 101;
        let mut next = game.climate.clone();
        next.known_tick = 102;
        assert!(game.commit_climate(next, 0, false));
        let packet = game.outbox.iter().find(|out| out.kind == PacketType::Weather).unwrap();
        let end = packet.payload.len() - 6;
        assert_eq!(packet.payload[end - 12..end], [0_i32, 90, 0].map(i32::to_be_bytes).concat());
        assert_eq!(game.erosion_time(), [144, 91, 0, 1]);
        game.outbox.clear();
        assert!(game.commit_climate(game.climate.clone(), 1, false));
        assert!(!game.outbox.iter().any(|out| out.kind == PacketType::Weather));
        game.world_age = 41.0;
        let mut next = game.climate.clone();
        next.known_tick = 246;
        assert!(game.commit_climate(next, 2, false));
        let packet = game.outbox.iter().find(|out| out.kind == PacketType::Weather).unwrap();
        let end = packet.payload.len() - 6;
        assert_eq!(packet.payload[end - 12..end], [1_i32, 90, 1].map(i32::to_be_bytes).concat());
        game.world_age = 26.0;
        for (settings, expected) in [
            ("ErosionSpeed = 1,", [28, 5, 5, 1]),
            ("ErosionSpeed = 2,", [72, 1, 2, 1]),
            ("ErosionSpeed = 4,", [288, 145, 0, 1]),
            ("ErosionSpeed = 5,", [720, 145, 0, 1]),
            ("ErosionDays = -1,", [144, 0, 0, 1]),
            ("ErosionDays = 20,", [144, 145, 5, 1]),
            ("TimeSinceApo = 2,", [144, 1, 31, 1]),
        ] {
            game.set_sandbox(nec_game::population::Sandbox::parse(settings));
            assert_eq!(game.erosion_time(), expected, "{settings}");
        }
    }

    #[test]
    fn outdoor_wind_and_humidity_match_stock_samples() {
        let climate = Climate { lighting_seed: 42, ..Climate::default() };
        let age = 72.0;
        let wind = climate.outdoor_wind(age, 0.3, climate.air_mass_temperature(age));
        assert!((wind - 0.24337922).abs() < 1e-6);
        assert!((climate.outdoor_humidity(age, 20.0) - 0.62936395).abs() < 1e-6);
        assert_eq!(climate.outdoor_humidity(age, -50.0), 0.0);
    }

    #[test]
    fn air_mass_temperature_uses_stock_noise_and_rain_frequency() {
        let mut climate = Climate { lighting_seed: 42, ..Climate::default() };
        assert!((climate.air_mass_temperature(0.0) - 8.0 * 0.21350725).abs() < 1e-6);
        climate.rain_setting = 5;
        assert!((climate.air_mass_temperature(72.0) - 8.0 * -0.4012349).abs() < 1e-6);
    }

    #[test]
    fn sandbox_temperature_changes_air_and_precipitation_type() {
        let mut game = crate::game::tests::game();
        let summer = GameClock {
            day: 22,
            time_of_day: 0.0,
            ..GameClock::START
        };
        let winter = GameClock { month: 0, day: 21, ..summer };
        let base = game.climate.clone();
        game.set_sandbox(nec_game::population::Sandbox::parse(
            "Temperature = 1,\nRain = 5,",
        ));
        assert_eq!((game.sandbox().temperature, game.sandbox().rain), (1, 5));
        assert!(
            (game.climate.air_temperature(48.0, summer) - (base.air_temperature(48.0, summer) - 10.0)).abs()
                < 0.00001
        );
        assert!(
            (game.climate.air_temperature(48.0, winter) - (base.air_temperature(48.0, winter) - 10.0)).abs()
                < 0.00001
        );
        assert!(game.climate.is_snow(48.0, winter));
        let warm = nec_game::population::Sandbox::parse("Temperature = 5,");
        game.apply_sandbox(warm.clone(), false);
        assert_eq!(game.sandbox().temperature, 5);
        assert!(game.climate.is_snow(48.0, winter));
        game.set_sandbox(warm);
        assert!(
            (game.climate.air_temperature(48.0, summer) - (base.air_temperature(48.0, summer) + 8.0)).abs()
                < 0.00001
        );
        assert!(
            (game.climate.air_temperature(48.0, winter) - (base.air_temperature(48.0, winter) + 15.0)).abs()
                < 0.00001
        );
        assert!(!game.climate.is_snow(48.0, winter));
    }

    #[test]
    fn custom_erosion_matches_stock_solar_and_mean_temperatures() {
        let season = season_from_ini(
            "season.lat=45\nseason.tempMax=30\nseason.tempMin=-12\nseason.tempDiff=11\n\
             season.seasonLag=5\nseason.noon=11.75\nseason.seedA=5\nseason.seedB=99\n\
             season.seedC=201\nseason.jan=0.1\nseason.dec=0.5",
        );
        assert_eq!((season.rain[0], season.rain[11]), (0.1, 0.5));
        let mut climate = Climate { season, ..Climate::default() };
        // Stock ErosionSeason.setDay at midnight UTC with the same configuration.
        for (year, month, day, dawn, dusk, mean) in [
            (1993, 1, 1, 7.54738, 16.1724, -14.033555),
            (1993, 3, 21, 6.787146, 18.668898, 4.982334),
            (1993, 6, 22, 6.0370536, 21.462946, 29.232903),
            (1993, 7, 9, 5.9236927, 21.204723, 28.883516),
            (1993, 9, 22, 6.7592382, 18.729832, 10.537563),
            (1993, 12, 22, 7.4629464, 16.037054, -11.304177),
            (1996, 2, 29, 7.1494126, 17.858784, -1.9564962),
        ] {
            let clock = GameClock { year, month: month - 1, day: day - 1, time_of_day: 0.0, ..GameClock::START };
            let sky = Solar::configured(clock, season);
            assert!((sky.dawn - dawn).abs() < 0.00001);
            assert!((sky.dusk - dusk).abs() < 0.00001);
            assert!((climate.seasonal_temperature(&sky) - mean).abs() < 0.00001);
        }
        climate.temperature_setting = 4;
        assert_eq!(climate.seasonal_bounds(), (-4.0, 34.0));
    }

    #[test]
    fn outdoor_temperature_uses_seasonal_day_and_night_peaks() {
        let climate = Climate::default();
        for month in [0, 6] {
            let mut clock = GameClock { month, ..GameClock::START };
            let sky = Solar::new(clock);
            let day_peak = ((sky.dawn + sky.dusk) * 0.5 + 4.0).rem_euclid(24.0);
            for (hour, offset) in [
                (day_peak, 1.0),
                ((day_peak + 12.0).rem_euclid(24.0), -9.0),
                ((sky.dawn + 4.0).rem_euclid(24.0), -4.0),
            ] {
                clock.time_of_day = hour;
                let mean = climate.seasonal_temperature(&Solar::new(clock));
                assert!((climate.air_temperature(48.0, clock) - mean - offset).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn thermal_square_temperatures_use_lagged_daylight_independent_of_render_overrides() {
        use nec_game::thermal::Enclosure;

        let mut game = crate::game::tests::game();
        let sky = Solar::new(GameClock::START);
        let peak_age = f64::from((sky.dawn + sky.dusk) * 0.5 + 4.0 - 7.0);
        let outdoor = Enclosure {
            known_square: true,
            ..Enclosure::default()
        };
        let room = Enclosure {
            room: true,
            ..outdoor
        };
        let upstairs = Enclosure { level: 1, ..room };
        let powered = Enclosure {
            hydro: true,
            ..room
        };
        let vehicle = Enclosure {
            vehicle: true,
            ..outdoor
        };

        for (age, render_daylight, lag, cold_room, warm_room, warm_vehicle) in [
            (2.0, 1.0, 0.0, 13.6, 28.0, 37.1),
            (peak_age, 0.0, 1.0, 16.4, 24.0, 43.9),
        ] {
            game.world_age = age;
            game.climate.overrides.values[11] = (true, render_daylight);
            game.climate.overrides.values[4] = (true, 8.0);
            let cold = game.thermal_weather();
            assert_eq!(game.climate.floats(age, game.clock())[11], render_daylight);
            assert!((cold.daylight - lag).abs() < 1e-6);
            assert!((cold.exposure(room).air - cold_room).abs() < 1e-5);
            assert_eq!(cold.exposure(powered).air, 22.0);
            assert_eq!(cold.exposure(outdoor).air, 8.0);

            game.climate.overrides.values[4] = (true, 32.0);
            let warm = game.thermal_weather();
            assert!((warm.exposure(upstairs).air - warm_room).abs() < 1e-5);
            assert!((warm.exposure(vehicle).air - warm_vehicle).abs() < 1e-5);
            assert_eq!(warm.exposure(powered).air, 22.0);
            assert_eq!(warm.exposure(outdoor).air, 32.0);
        }
    }

    #[test]
    fn hot_unpowered_room_matches_stock_dedicated_afternoon_sample() {
        use nec_game::thermal::Enclosure;

        let mut game = crate::game::tests::game();
        game.world_age = 10.020761;
        game.climate.overrides.values[4] = (true, 32.0);
        let weather = game.thermal_weather();
        let ground = Enclosure {
            known_square: true,
            room: true,
            ..Enclosure::default()
        };
        let upstairs = Enclosure { level: 1, ..ground };
        let ground_air = weather.exposure(ground).air;
        let upstairs_air = weather.exposure(upstairs).air;
        assert!((ground_air - 27.030327).abs() < 0.1, "ground: {ground_air}");
        assert!((upstairs_air - 24.306648).abs() < 0.1, "upstairs: {upstairs_air}");
    }

    #[test]
    fn sandbox_rain_scales_front_frequency_and_duration_once() {
        let clock = GameClock::START;
        let mut dry = Climate::seed(15, 0.0);
        let mut wet = dry.clone();
        dry.configure(0.0, Some(3), 1);
        wet.configure(0.0, Some(3), 5);
        assert_eq!(dry.air_mass_frequency() / wet.air_mass_frequency(), 2.5);
        let mut reloaded: Climate = serde_json::from_slice(&serde_json::to_vec(&wet).unwrap()).unwrap();
        reloaded.configure(0.0, Some(3), 5);
        assert_eq!(reloaded.air_mass_frequency(), wet.air_mass_frequency());
        let dry_period = dry.generated(0.0, clock, true, 0.65).unwrap();
        let wet_period = reloaded.generated(0.0, clock, true, 0.65).unwrap();
        assert!((wet_period.end / dry_period.end - 3.0).abs() < 0.00001);
        wet.period = Some(wet_period.clone());
        wet.configure(1.0, None, 1);
        assert_eq!(wet.period.unwrap().end, wet_period.end);
    }

    #[test]
    fn hourly_air_mass_crossing_starts_a_natural_period() {
        let mut climate = Climate::seed(72, 0.0);
        let mut clock = GameClock::START;
        for hour in 1..=720 {
            let age = f64::from(hour);
            clock.time_of_day = (age as f32 + 9.0) % 24.0;
            if climate.advance(age, clock) {
                let period = climate.period.as_ref().unwrap();
                assert!(period.strength >= 0.1);
                assert_ne!(climate.air_mass_temperature(age + 47.0) >= 0.0,
                    climate.air_mass_temperature(age + 48.0) >= 0.0);
                assert_eq!(period.intensity(age), 0.0);
                assert!((1..=60).any(|i| period.intensity(age + i as f64 / 6.0) > 0.0));
                return;
            }
        }
        panic!("no weather front in a month");
    }

    #[test]
    fn wet_natural_ground_updates_owner_and_observer_movement() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 12));
        game.set_world(data.world.clone());
        let map = game.map.as_ref().unwrap();
        let mut natural = None;
        let mut paving = None;
        for x in 10742..10758 {
            for y in 9408..9424 {
                let enclosure = game.thermal_enclosure([x, y, 0]);
                if !enclosure.known_square || enclosure.room || enclosure.roof {
                    continue;
                }
                let square = map.square(x, y, 0).unwrap();
                let position = (x as f32 + 0.5, y as f32 + 0.5, 0.0);
                match map.tiles().natural_floor_sand(&square.sprites) {
                    Some(false) => natural = Some(position),
                    None if square.sprites.iter().any(|&sprite| map.tiles().is_floor(sprite)) => paving = Some(position),
                    _ => {}
                }
            }
        }
        let natural = natural.expect("exposed natural floor");
        let paving = paving.expect("exposed non-natural floor");
        for (id, position) in [(1, natural), (2, paving)] {
            let name = id.to_string();
            let descriptor = nec_proto::default_survivor_desc(&name, "");
            game.prepare_character(id, &name, 0, &[], &descriptor, &[]).unwrap();
            game.player_ready(id, position);
        }
        game.remote_players.insert((2, 1));
        game.health_sync.insert(1, [0; 3]);
        for (now, position, wetness, expected_walk, expected_run) in [
            (2_000, natural, 1.0, 0.55 * 0.925 * 0.85, (0.55 * 0.925 - 0.15) * 0.85),
            (4_000, paving, 1.0, 0.8 * 0.925 * 0.85, (0.8 * 0.925 - 0.15) * 0.85),
            (6_000, natural, 0.5, 0.675 * 0.925 * 0.85, (0.675 * 0.925 - 0.15) * 0.85),
        ] {
            game.positions.insert(1, position);
            game.climate.wet = wetness;
            game.outbox.clear();
            game.tick_condition_sync(now);
            for recipient in [1, 2] {
                let packet = game.outbox.iter().find(|out| {
                    out.kind == PacketType::PlayerInjuries && out.target == Target::Player(recipient)
                        && out.payload[..2] == 1_i16.to_be_bytes()
                }).unwrap_or_else(|| panic!("missing injuries for {recipient} at {position:?}"));
                let walk = f32::from_be_bytes(packet.payload[14..18].try_into().unwrap());
                let run = f32::from_be_bytes(packet.payload[18..22].try_into().unwrap());
                assert!((walk - expected_walk).abs() < 1e-6, "walk {walk} at {position:?}");
                assert!((run - expected_run).abs() < 1e-6, "run {run} at {position:?}");
            }
        }
    }

    #[test]
    fn dedicated_pvp_uses_weather_at_the_target_square() {
        use nec_proto::inventory::ContainerId;

        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 12));
        game.set_world(data.world.clone());
        for (id, x) in [(1, 10746.5), (2, 10752.5)] {
            let name = id.to_string();
            let descriptor = nec_proto::default_survivor_desc(&name, "");
            game.prepare_character(id, &name, 0, &[], &descriptor, &[]).unwrap();
            game.player_ready(id, (x, 9406.5, 0.0));
        }
        let square = game.thermal_enclosure([10752, 9406, 0]);
        assert!(square.known_square && !square.room && !square.roof);
        let registry = game.inventory.catalog().lookup("Base.Revolver_Short").unwrap();
        let gun = game.inventory.build_item(registry, 100).unwrap();
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 1 }, gun)
            .unwrap();
        game.hands.insert(1, (100, -1));
        game.player_aiming_since.insert(1, (100, 0, None));
        game.skew_ms = 3_000;

        // Stock dedicated reports white square lighting. At six tiles,
        // the settled stock .38 starts at 50 minus 4.3 beyond its sights.
        // Wind and rain scale by 1.5 for a shooter without Outdoorsman.
        for (wind, rain, fog, multiplier, expected) in [
            (0.0, 0.0, 0.0, 1.0, 45),
            (0.0, 0.0, 0.35, 1.0, 24),
            (0.25, 0.4, 0.35, 1.0, 9),
            (0.25, 0.4, 0.35, 0.5, 27),
            (0.25, 0.4, 0.35, 0.0, 45),
        ] {
            game.climate.overrides.values[3] = (true, rain);
            game.climate.overrides.values[5] = (true, fog);
            game.climate.overrides.values[6] = (true, wind);
            game.sandbox.firearm_weather_multiplier = multiplier;
            assert_eq!(game.firearm_pvp_hit_chance(1, 2, 100), Some(expected));
        }

        game.sandbox.firearm_weather_multiplier = 1.0;
        game.climate.overrides.snow = (true, true);
        assert_eq!(game.firearm_weather(), [0.25, 0.0, 0.35]);
        assert_eq!(game.firearm_pvp_hit_chance(1, 2, 100), Some(11));
        game.climate.overrides.snow = (true, false);
        assert_eq!(game.firearm_pvp_hit_chance(1, 2, 100), Some(9));

        game.positions.insert(1, (10755.5, 9413.5, 0.0));
        game.positions.insert(2, (10748.5, 9410.5, 0.0));
        let outside = game.thermal_enclosure([10755, 9413, 0]);
        assert!(outside.known_square && !outside.room && !outside.roof);
        assert!(game.thermal_enclosure([10748, 9410, 0]).room);
        assert_eq!(game.firearm_pvp_hit_chance(1, 2, 100), Some(37));
        game.positions.insert(2, (10755.5, 9413.5, 0.0));
        game.positions.insert(1, (10748.5, 9410.5, 0.0));
        assert_eq!(game.firearm_pvp_hit_chance(1, 2, 100), Some(5));
    }

    #[test]
    fn rain_commands_publish_and_persist_the_override_then_resume_natural_weather() {
        let mut game = crate::game::tests::game();
        assert_eq!(game.console_command("startrain 85"), "Rain started");
        assert_eq!(game.thermal_weather().rain, Some(0.85));
        assert!(game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::StartRain));
        let saved = game
            .inventory
            .store()
            .get(&Key::Meta(CLIMATE_KEY.to_owned()))
            .unwrap();
        let saved: Climate = serde_json::from_slice(&saved).unwrap();
        assert_eq!(saved.overrides.values[3], (true, 0.85));

        assert_eq!(game.console_command("stoprain"), "Rain stopped");
        assert_eq!(game.thermal_weather().rain, None);
        assert!(game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::StopRain));

        game.climate.period = Some(Period {
            start: game.world_age - 2.0,
            end: game.world_age + 4.0,
            strength: 0.5,
            thunder: false,
            tropical: false,
            blizzard: false,
            pattern: None,
            staged_storm: false,
        });
        assert_eq!(game.console_command("startrain 0"), "Rain started");
        assert_eq!(game.thermal_weather().rain, None);
        assert_eq!(game.console_command("stoprain"), "Rain stopped");
        assert_eq!(game.thermal_weather().rain, Some(0.5));
        assert!(game.climate.period.is_some());
        assert_eq!(
            game.run_command(
                nec_game::commands::Caller::Player("bob"),
                Some(1),
                "startrain"
            ),
            r#"Player "bob" has not right to execute "startrain" command"#
        );
        assert_eq!(game.thermal_weather().rain, Some(0.5));
    }

    #[test]
    fn staged_storm_wind_fades_to_baseline_and_respects_storm_type() {
        let mut period = Period {
            start: 10.0,
            end: 22.0,
            strength: 0.8,
            thunder: true,
            tropical: false,
            blizzard: false,
            pattern: None,
            staged_storm: true,
        };
        let baseline = 0.12;
        for age in [10.5, 11.0, 21.0, 21.5, 22.0] {
            assert_eq!(period.wind(age, baseline), baseline);
        }
        let thunder = period.wind(16.0, baseline);
        assert!((0.2..=0.7).contains(&thunder));
        period.tropical = true;
        let tropical = period.wind(16.0, baseline);
        assert!(tropical > thunder);
        period.blizzard = true;
        assert!(period.wind(16.0, baseline) > tropical);
        assert!((period.wind(11.001, baseline) - baseline).abs() < 0.001);
        assert!((period.wind(20.999, baseline) - baseline).abs() < 0.001);
    }

    #[test]
    fn short_weather_controls_resume_with_the_same_join_state_and_clear_on_time() {
        for (kind, flags) in [
            (front::Kind::Storm, [1, 0, 0]),
            (front::Kind::Tropical, [0, 1, 0]),
            (front::Kind::Blizzard, [0, 0, 1]),
        ] {
            let mut game = crate::game::tests::game();
            let start = game.world_age;
            let clock = game.clock();
            game.climate.period = Some(game.climate.single_stage(start, clock, kind, 0.25));
            game.climate.overrides.values[4] = (true, 20.0);
            for (elapsed, expected) in [(0.5, [0; 3]), (1.5, flags), (2.5, [0; 3])] {
                game.world_age = start + elapsed;
                game.climate.advance(game.world_age, clock);
                let mut wire = Vec::new();
                game.climate.write_period(game.world_age, &mut wire);
                assert_eq!(&wire[1..4], &expected);
                assert_eq!(f64::from_be_bytes(wire[8..16].try_into().unwrap()), 3.0);
                if elapsed == 1.5 {
                    let before = game.climate_payload();
                    let join = game.initial_weather();
                    let rain = game.farm_weather().0.unwrap();
                    assert_eq!(game.thermal_weather().rain, Some(rain));
                    assert!(join.iter().any(|(ty, bytes)| *ty == PacketType::StartRain
                        && bytes[8..] == rain.to_be_bytes()));
                    let bytes = game.climate.write().unwrap().value.unwrap();
                    game.climate = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(game.climate_payload(), before);
                    assert_eq!(game.initial_weather(), join);
                }
            }
            game.world_age = start + 3.0;
            assert!(game.climate.advance(game.world_age, clock));
            assert!(game.climate.period.is_none());
            assert!(game.farm_weather().0.is_none());
        }
    }

    #[test]
    fn manual_storm_keeps_rain_override_until_stopweather_and_has_three_stages() {
        let mut game = crate::game::tests::game();
        let age = game.world_age;
        game.climate.known_tick = Climate::ten_minute(age);
        assert_eq!(game.console_command("startrain 85"), "Rain started");
        assert_eq!(game.console_command("startstorm 2"), "Thunderstorm started");
        assert_eq!(game.thermal_weather().rain, Some(0.85));
        let mut climate = game.climate.clone();
        let period = climate.period.as_ref().unwrap();
        assert_eq!(period.end - period.start, 4.0);
        assert_eq!(period.intensity(age), 0.0);
        assert!(!period.is_thundering(age + 0.5));
        assert!(period.is_thundering(age + 2.0));
        assert_eq!(period.sample(age + 2.0).unwrap().strength, 0.95);
        assert!((0.0..=0.95).contains(&period.intensity(age + 2.0)));
        assert_eq!(game.console_command("startstorm 6"), "Thunderstorm started");
        assert_eq!(game.climate.period.as_ref().unwrap().end, age + 8.0);
        assert!(!period.is_thundering(age + 3.5));
        assert_eq!(period.intensity(age + 4.0), 0.0);
        assert!(climate.advance(age + 1.0, game.clock()));
        assert!(climate.advance(age + 3.0, game.clock()));
        assert!(climate.advance(age + 4.0, game.clock()));
        assert!(climate.period.is_none());

        assert_eq!(game.console_command("stopweather"), "Weather stopped");
        assert!(game.climate.period.is_none());
        assert_eq!(game.thermal_weather().rain, None);
        let persisted = game.inventory.store().meta(CLIMATE_KEY).unwrap();
        let persisted: Climate = serde_json::from_slice(&persisted).unwrap();
        assert!(persisted.period.is_none());
        assert!(!persisted.overrides.values[3].0);
    }

    #[test]
    fn manual_thunder_broadcasts_rumble_at_the_target_square() {
        let mut game = crate::game::tests::game();
        game.names.insert(1, "Bob".to_owned());
        game.positions.insert(1, (10743.75, 9404.5, 0.0));
        assert_eq!(game.console_command("thunder"), "Pass a username");
        assert_eq!(game.console_command("thunder nowhere"), r#"User "nowhere" not found"#);
        assert_eq!(game.console_command("thunder bob"), "Thunder triggered");
        let messages: Vec<_> = game
            .outbox
            .iter()
            .filter(|message| message.kind == PacketType::ClimateManagerPacket)
            .collect();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].target, Target::Near);
        let mut event = Reader::new(&messages[0].payload);
        assert_eq!(event.u8().unwrap(), 2);
        assert_eq!((event.i32().unwrap(), event.i32().unwrap()), (10743, 9404));
        assert_eq!(event.take(3).unwrap(), [0, 0, 1]);
        assert!(event.finish().is_ok());
        assert!(game.climate.period.is_none());
    }

    #[test]
    fn storm_clouds_repeat_between_climate_updates_and_stop_with_the_period() {
        let mut game = crate::game::tests::game();
        game.positions.insert(1, (10743.5, 9404.5, 0.0));
        let thunder_events = |game: &Game| {
            game.outbox
                .iter()
                .filter(|message| {
                    message.kind == PacketType::ClimateManagerPacket
                        && message.payload.first() == Some(&2)
                })
                .count()
        };
        assert_eq!(game.console_command("startstorm 2"), "Thunderstorm started");
        game.tick_climate(10_000);
        assert_eq!(thunder_events(&game), 0);

        game.world_age += 1.1;
        game.tick_climate(12_000);
        assert_eq!(thunder_events(&game), 0);
        assert!(game.climate.thunder.active);
        let persisted = game.inventory.store().meta(CLIMATE_KEY).unwrap();
        let mut saved: Climate = serde_json::from_slice(&persisted).unwrap();
        assert!(saved.thunder.active);
        let restored = saved.thunder.events(game.world_age, 0);
        assert!((1..=2).contains(&restored.len()));
        assert!(restored
            .iter()
            .all(|event| event.effects[0] == event.effects[1]));
        game.tick_climate(12_049);
        assert_eq!(thunder_events(&game), 0);
        game.tick_climate(12_050);
        let first = thunder_events(&game);
        assert_eq!(first, restored.len());
        game.tick_climate(17_100);
        assert_eq!(thunder_events(&game), first * 2);

        assert_eq!(game.console_command("stopweather"), "Weather stopped");
        assert!(!game.climate.thunder.active);
        game.tick_climate(23_000);
        assert_eq!(thunder_events(&game), first * 2);
    }

    #[test]
    fn disabled_fog_preserves_dawn_shading_and_admin_overrides_remain_independent() {
        let clock = GameClock::START;
        let sky = Solar::new(clock);
        let mean = Climate::default().seasonal_temperature(&sky);
        let seed = (0..256)
            .find(|&seed| sky.dawn_fog(seed, mean).1 == 1.0)
            .unwrap();
        let mut climate = Climate {
            no_fog: true,
            ..Climate::seed(seed, 2.0)
        };
        let (values, color, strength) = climate.conditions(2.0, clock, &sky);
        assert!(strength >= 0.2);
        assert_eq!(values[1], 0.8);
        assert_eq!(values[5], 0.0);
        assert_eq!(values[9], values[11]);
        assert!(color[4] < 0.6 && color[7] < 1.0);
        let payload = climate.packet(2.0, clock);
        assert_eq!(payload[142], 1); // dayDoFog remains true
        assert_eq!(
            f32::from_be_bytes(payload[143..147].try_into().unwrap()),
            strength
        );

        climate.overrides.values[1] = (true, 0.2);
        climate.overrides.values[5] = (true, 0.4);
        climate.overrides.values[11] = (true, 0.5);
        climate.overrides.colors[0] = (true, [0.42; 8]);
        let payload = climate.packet(2.0, clock);
        let mut read = Reader::new(&payload[1..]);
        let values: Vec<_> = (0..13).map(|_| read.f32().unwrap()).collect();
        assert_eq!((values[1], values[5], values[11]), (0.2, 0.4, 0.5));
        assert!((0..8).all(|_| read.f32().unwrap() == 0.42));
    }

    #[test]
    fn legacy_period_without_stages_keeps_its_saved_rain_curve() {
        let old: Period = serde_json::from_str(
            r#"{"start":2.0,"end":6.0,"strength":0.8,"thunder":true,"tropical":false,"blizzard":false}"#,
        ).unwrap();
        assert_eq!(old.intensity(2.0), 0.2);
        assert_eq!(old.intensity(4.0), 0.8);
        assert!(old.is_thundering(4.0));
        assert_eq!(old.intensity(6.0), 0.0);
    }

    #[test]
    fn front_reaches_thermal_weather_and_frozen_precipitation_stays_dry() {
        let mut game = crate::game::tests::game();
        game.climate = Climate::seed(23272661, 0.0);
        game.climate.period = game.climate.generated(2.5, GameClock::START, true, 0.65);
        game.world_age = 5.0;
        let age = game.world_age;
        let stage = game.climate.period.as_ref().unwrap().sample(age).unwrap();
        assert_eq!(stage.kind, front::Kind::Heavy);
        let weather = game.thermal_weather();
        assert_eq!(weather.rain, Some(stage.rain));
        assert!(stage.rain > 0.0);
        assert_eq!(weather.wind, stage.wind(0.0));
        game.climate.overrides.values[4] = (true, -5.0);
        let frozen = game.thermal_weather();
        assert_eq!(frozen.air, -5.0);
        assert_eq!(frozen.rain, None);
        assert_eq!(frozen.wind, weather.wind);
    }

    #[test]
    fn a_period_uses_stock_network_size_and_resumes_from_durable_weather() {
        let clock = GameClock::START;
        let mut climate = Climate::seed(72, 0.0);
        let start = 2.0;
        climate.period = climate.generated(start, clock, true, 0.8);
        assert_eq!(climate.floats(start, clock)[3], 0.0);
        assert_eq!(climate.packet(start, clock).len(), 172);
        let mid = (climate.period.as_ref().unwrap().end + start) / 2.0;
        climate.advance(mid, clock);
        let write = climate.write().unwrap();
        let mut reloaded: Climate = serde_json::from_slice(&write.value.unwrap()).unwrap();
        assert_eq!(reloaded.packet(mid, clock), climate.packet(mid, clock));
        assert_eq!(reloaded.puddle_packet(), climate.puddle_packet());
        let end = reloaded.period.as_ref().unwrap().end;
        assert!(reloaded.advance(end + 1.0, clock));
        assert_eq!(reloaded.packet(end + 1.0, clock).len(), 149);
        assert!(reloaded.rain_packet(end + 1.0, clock).is_none());
    }
}
