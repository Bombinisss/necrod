use chrono::{Datelike, Days, NaiveDate};
use nec_proto::join::GameClock;
use nec_proto::connection::ErosionSeason;

mod erosion;
mod simplex;

pub(super) use simplex::noise as air_mass_noise;

pub(super) type Color = [f32; 8];
type SeasonColors = [[Color; 4]; 3]; // warm, normal, cloudy by summer, fall, winter, spring

const NEUTRAL: Color = [0.33, 0.33, 0.33, 0.8, 0.33, 0.33, 0.33, 0.8];
const STOCK_PALETTE: &str =
    include_str!("../../../../../assets/lua/server/Climate/ClimateMain.lua");
pub(super) const NEW_FOG: Color = [0.9, 0.9, 0.95, 1.0, 0.9, 0.9, 0.95, 1.0];

#[derive(Clone)]
pub(super) struct Palette {
    phases: [SeasonColors; 3], // dawn, day, dusk
    night: [Color; 2],
    fog: Color,
    rain: Color,
    tropical: Color,
    blizzard: Color,
}

impl Default for Palette {
    fn default() -> Self {
        Self::from_lua(STOCK_PALETTE)
    }
}

impl Palette {
    /// Read the literal color assignments in the installed ClimateMain.lua.
    /// The server uses the data without executing arbitrary Lua.
    pub(super) fn from_lua(lua: &str) -> Self {
        let mut palette = Self {
            phases: [[[NEUTRAL; 4]; 3]; 3],
            night: [[0.33, 0.33, 0.33, 0.4, 0.33, 0.33, 0.33, 0.4]; 2],
            fog: [0.3, 0.3, 0.3, 0.8, 0.3, 0.3, 0.3, 0.8],
            rain: NEUTRAL,
            tropical: NEUTRAL,
            blizzard: NEUTRAL,
        };
        let mut named = None;
        for line in lua.lines() {
            let line = line.split("--").next().unwrap_or("").trim();
            if let Some((_, call)) = line.split_once("setSeasonColor") {
                if let Some((phase, weather, season, color, exterior)) = season_entry(call) {
                    set_half(&mut palette.phases[phase][weather][season], exterior, color);
                }
                continue;
            }
            if let Some((_, call)) = line.split_once("c = ") {
                named = call.split_once(':').map(|(_, method)| method);
                continue;
            }
            let color = match named.and_then(|name| name.split_once('(').map(|(name, _)| name)) {
                Some("getColNightNoMoon") => &mut palette.night[0],
                Some("getColNightMoon") => &mut palette.night[1],
                Some("getColFogLegacy") => &mut palette.fog,
                Some("getCloudColorBlueish") => &mut palette.rain,
                Some("getCloudColorTropical") => &mut palette.tropical,
                Some("getCloudColorBlizzard") => &mut palette.blizzard,
                _ => continue,
            };
            let Some((method, args)) = line.strip_prefix("c:set").and_then(arguments) else {
                continue;
            };
            if let Some(rgba) = rgba(args) {
                match method {
                    "Interior" => set_half(color, false, rgba),
                    "Exterior" => set_half(color, true, rgba),
                    _ => (),
                }
            }
        }
        palette
    }

    pub(super) fn color(&self, sky: &Solar, input: LightInput) -> Color {
        let (from, to, season) = season(sky.date, input.bounds, sky.config.seeds);
        let segment = |phase: usize| {
            let in_season = |weather| {
                let colors: &[Color; 4] = &self.phases[phase][weather];
                blend(colors[from], colors[to], season)
            };
            if phase == 2 {
                if input.cloudy < 0.5 {
                    blend(in_season(0), in_season(1), input.cloudy * 2.0)
                } else {
                    blend(in_season(1), in_season(2), input.cloudy * 2.0 - 1.0)
                }
            } else {
                blend(in_season(0), in_season(2), input.cloudy)
            }
        };
        let (from, to, phase) = sky.phase();
        let mut color = blend(segment(from), segment(to), phase);
        color = blend(color, self.fog, input.fog);
        color = blend(
            color,
            blend(self.night[0], self.night[1], sky.moon),
            sky.night(),
        );
        let rain = if input.blizzard {
            self.blizzard
        } else if input.tropical {
            self.tropical
        } else {
            self.rain
        };
        blend(color, rain, input.rain * (1.0 - sky.night()))
    }
}

#[derive(Clone, Copy)]
pub(super) struct LightInput {
    pub bounds: (f32, f32),
    pub cloudy: f32,
    pub fog: f32,
    pub rain: f32,
    pub tropical: bool,
    pub blizzard: bool,
}

fn arguments(call: &str) -> Option<(&str, impl Iterator<Item = &str>)> {
    let (name, after) = call.split_once('(')?;
    let (args, _) = after.split_once(')')?;
    Some((name.trim(), args.split(',').map(str::trim)))
}

fn rgba(mut args: impl Iterator<Item = impl AsRef<str>>) -> Option<[f32; 4]> {
    let mut color = [0.0; 4];
    for channel in &mut color {
        *channel = args.next()?.as_ref().parse().ok()?;
        if !(0.0..=1.0).contains(channel) {
            return None;
        }
    }
    Some(color)
}

fn season_entry(call: &str) -> Option<(usize, usize, usize, [f32; 4], bool)> {
    let (phase, mut args) = arguments(call)?;
    let phase = ["Dawn", "Day", "Dusk"]
        .iter()
        .position(|name| *name == phase)?;
    let weather = args.next()?;
    let weather = ["WARM", "NORMAL", "CLOUDY"]
        .iter()
        .position(|name| *name == weather)?;
    let season = args.next()?;
    let season = ["SUMMER", "FALL", "WINTER", "SPRING"]
        .iter()
        .position(|name| *name == season)?;
    let color = rgba(&mut args)?;
    let exterior = args.next()?.parse().ok()?;
    Some((phase, weather, season, color, exterior))
}

fn set_half(color: &mut Color, exterior: bool, rgba: [f32; 4]) {
    let start = if exterior { 4 } else { 0 }; // ClimateColorInfo.write order
    color[start..start + 4].copy_from_slice(&rgba);
}

pub(super) struct Solar {
    config: ErosionSeason,
    date: NaiveDate,
    time: f32,
    pub dawn: f32,
    pub dusk: f32,
    afternoon: f32,
    pub(super) day_cycle: u8,
    pub day_percent: f32,
    pub moon: f32,
}

impl Solar {
    #[cfg(test)]
    pub(super) fn new(clock: GameClock) -> Self {
        Self::configured(clock, ErosionSeason::default())
    }

    pub(super) fn configured(clock: GameClock, config: ErosionSeason) -> Self {
        let date =
            NaiveDate::from_ymd_opt(clock.year, (clock.month + 1) as u32, (clock.day + 1) as u32)
                .unwrap_or_else(|| NaiveDate::from_ymd_opt(1993, 7, 9).unwrap());
        let progress = |date: NaiveDate| {
            let solstice = |year, month| NaiveDate::from_ymd_opt(year, month, 22).unwrap();
            let (summer, winter) = (solstice(date.year(), 6), solstice(date.year(), 12));
            if date < summer {
                between(date, solstice(date.year() - 1, 12), summer)
            } else if date < winter {
                1.0 - between(date, summer, winter)
            } else {
                between(date, winter, solstice(date.year() + 1, 6))
            }
        };
        let today = progress(date);
        let tomorrow = progress(date.checked_add_days(Days::new(1)).unwrap_or(date));
        // ErosionSeason defaults: Kentucky latitude, 23.44° axial tilt, and
        // a noon that shifts by up to two game hours between solstices.
        let tilt = f64::from(config.latitude).to_radians().tan() * 23.44_f64.to_radians().tan();
        let winter = (2.0 * tilt.acos().to_degrees() / 15.0) as f32;
        let length = lerp(winter, 24.0 - winter, cosine(today));
        let noon = config.noon + 2.0 * today;
        Self {
            config,
            date,
            time: clock.time_of_day,
            dawn: noon - length / 2.0,
            dusk: noon + length / 2.0,
            afternoon: noon + 2.0,
            day_cycle: 1,
            day_percent: lerp(today, tomorrow, clock.time_of_day / 24.0),
            moon: moon(date, clock.month as usize),
        }
    }

    fn phase(&self) -> (usize, usize, f32) {
        if self.time < self.dawn || self.time > self.dusk {
            let elapsed = (self.time - self.dusk).rem_euclid(24.0);
            (2, 0, elapsed / (24.0 - self.dusk + self.dawn))
        } else if self.time < self.afternoon {
            (0, 1, (self.time - self.dawn) / (self.afternoon - self.dawn))
        } else {
            (
                1,
                2,
                (self.time - self.afternoon) / (self.dusk - self.afternoon),
            )
        }
    }

    pub(super) fn night(&self) -> f32 {
        match self.day_cycle {
            2 => 0.0,
            3 => 1.0,
            _ => (time_bell(self.time, self.dusk, self.dawn) * 2.0).min(1.0),
        }
    }

    pub(super) fn thermal_daylight(&self) -> f32 {
        // Stock uses this lagged curve for both daylight terms in square temperatures.
        time_bell(self.time, self.dawn + 4.0, self.dusk + 4.0)
    }

    pub(super) fn thermal_night(&self) -> f32 {
        time_bell(self.time, self.dusk + 4.0, self.dawn + 4.0)
    }

    pub(super) fn plant_progress(&self, bounds: (f32, f32)) -> (u8, f32) {
        // ErosionSeason.setDay passes the zero-based day to GregorianCalendar.
        season_progress(self.date - Days::new(1), bounds, self.config.seeds)
    }

    pub(super) fn weather_season(&self, bounds: (f32, f32)) -> u8 {
        season_progress(self.date, bounds, self.config.seeds).0
    }

    pub(super) fn moon_phase(&self) -> u8 {
        moon_phase(self.date, self.date.month0() as usize)
    }

    pub(super) fn seasonal_temperature(&self, minimum: f32, maximum: f32) -> f32 {
        let solstice = |year, month| NaiveDate::from_ymd_opt(year, month, 22).unwrap();
        let temperature_on = |date: NaiveDate| {
            // Shift the observation date so even a short lag with a December
            // minimum uses the noise sample from the right solstice year.
            let date = date - chrono::TimeDelta::days(i64::from(self.config.lag));
            let year = date.year();
            let winter = solstice(year, 12);
            let summer = solstice(year, 6);
            let (start, end, from, to) = if date < summer {
                (solstice(year - 1, 12), summer, minimum, maximum)
            } else if date < winter {
                (summer, winter, maximum, minimum)
            } else {
                (winter, solstice(year + 1, 6), minimum, maximum)
            };
            let low = from + erosion::extreme_offset(start.year(), start.month() == 12, &self.config);
            let high = to + erosion::extreme_offset(end.year(), end.month() == 12, &self.config);
            lerp(low, high, cosine(between(date, start, end)))
        };
        lerp(
            temperature_on(self.date),
            temperature_on(self.date + Days::new(1)),
            cosine(self.time / 24.0),
        )
    }

    pub(super) fn intensity(&self, wind: f32, rain: f32, fog_blend: f32) -> (f32, f32) {
        let night = self.night();
        let daylight = (1.0 - night) * (1.0 - 0.15 * self.day_percent - 0.2 * wind);
        let twilight = 0.25 * daylight; // stock headless/legacy shader branch
        let (from, to, phase) = self.phase();
        let intensity = match (from, to) {
            (2, 0) => lerp(twilight, 0.4, night),
            (0, 1) => lerp(twilight, daylight, phase),
            _ => lerp(daylight, twilight, phase),
        };
        let intensity = lerp(
            lerp(intensity, 0.8, cosine(fog_blend)),
            0.4,
            rain * (1.0 - night),
        );
        let ambient = (1.0 - 0.55 * rain).min(1.0 - night);
        (intensity, lerp(daylight, ambient, rain))
    }

    /// Stock chooses a morning fog bank once per day. Necrod derives the
    /// offset from its world seed; independent stock saves draw their own.
    pub(super) fn dawn_fog(&self, world_seed: u64, mean_temperature: f32) -> (f32, f32) {
        let year = i64::from(self.date.year() - 1990);
        let month = i64::from(self.date.month0());
        let day = i64::from(self.date.day());
        let offset = (world_seed.rotate_left(17) % 16_000) as i64;
        let day_seed = year * 100_000 + month * day * 1234 + year * month * 10_000 - offset * day;
        let mut random = (day_seed as u64 ^ 0x0005_deec_e66d) & ((1 << 48) - 1);
        let mut next = |bits| {
            random = (random.wrapping_mul(0x0005_deec_e66d).wrapping_add(11)) & ((1 << 48) - 1);
            (random >> (48 - bits)) as u32
        };
        let roll = loop {
            let bits = next(31);
            let roll = bits % 1000;
            if bits - roll <= i32::MAX as u32 - 999 {
                break roll;
            }
        };
        if roll >= 200 {
            return (0.0, 0.0);
        }
        let (strength, extra) = if roll < 25 {
            (1.0, 2.0)
        } else {
            (next(24) as f32 / (1 << 24) as f32, 0.0)
        };
        let (temperature_factor, random_factor) = if mean_temperature < 0.0 {
            (5.0, 8.0)
        } else if mean_temperature < 10.0 {
            (2.5, 5.0)
        } else if mean_temperature < 20.0 {
            (1.5, 2.5)
        } else {
            (1.0, 1.0)
        };
        let duration = (4.0
            + extra
            + strength * temperature_factor
            + random_factor * (next(24) as f32 / (1 << 24) as f32))
            .min(23.0 - self.dawn);
        let weight = time_bell(self.time, self.dawn - 2.0, self.dawn + duration);
        (0.2 + 0.8 * strength, (weight * (duration / 3.0)).min(1.0))
    }
}

fn between(date: NaiveDate, start: NaiveDate, end: NaiveDate) -> f32 {
    (date - start).num_days() as f32 / (end - start).num_days() as f32
}

/// ErosionSeason.setYearData samples each side of the solstice separately.
fn season(date: NaiveDate, bounds: (f32, f32), seeds: [i32; 3]) -> (usize, usize, f32) {
    let (id, progress) = season_progress(date, bounds, seeds);
    let transition = |from, middle, to| {
        if progress < 0.5 {
            (from, middle, 0.5 + progress)
        } else {
            (middle, to, progress - 0.5)
        }
    };
    match id {
        1 => transition(2, 3, 0),
        2 => (3, 0, 0.5 + 0.5 * progress),
        4 => transition(0, 1, 2),
        _ => transition(1, 2, 3),
    }
}

fn season_progress(date: NaiveDate, (minimum, maximum): (f32, f32), seeds: [i32; 3]) -> (u8, f32) {
    let edges = |year, month, origin, temperature: f32, sign: f32| {
        let center = NaiveDate::from_ymd_opt(year, month, 22).unwrap();
        let modifier = if temperature < 0.0 { 0.05 } else { 0.02 } * sign * temperature;
        let offset = |x, y| {
            let days = 40.0 + 40.0 * modifier + 20.0 * erosion::season_noise(x, y, seeds);
            Days::new(days.floor() as u64)
        };
        (center - offset(origin + year, origin), center + offset(origin, origin + year))
    };
    let year = date.year();
    let (last_start, winter_end) = edges(year - 1, 12, 64, minimum, -1.0);
    let (summer_start, summer_end) = edges(year, 6, 128, maximum, 1.0);
    let (winter_start, next_end) = edges(year, 12, 64, minimum, -1.0);
    if date < winter_end {
        (5, between(date, last_start, winter_end))
    } else if date < summer_start {
        (1, between(date, winter_end, summer_start))
    } else if date < summer_end {
        (2, between(date, summer_start, summer_end))
    } else if date < winter_start {
        (4, between(date, summer_end, winter_start))
    } else {
        (5, between(date, winter_start, next_end))
    }
}

fn moon(date: NaiveDate, month: usize) -> f32 {
    const PHASES: [f32; 8] = [0.0, 0.25, 0.5, 0.75, 1.0, 0.75, 0.5, 0.25];
    PHASES[moon_phase(date, month) as usize]
}

fn moon_phase(date: NaiveDate, month: usize) -> u8 {
    const DAYS: [i32; 12] = [-1, -1, 30, 58, 89, 119, 150, 180, 211, 241, 272, 303];
    let year = date.year();
    let day = date.day() as i32 + DAYS[month.min(11)] + i32::from(month > 2 && date.leap_year());
    let century = year / 100 + 1;
    let golden = year % 19 + 1;
    let mut epact = (11 * golden + 20 + (8 * century + 5) / 25 - 5 - (3 * century / 4 - 12)) % 30;
    if epact <= 0 {
        epact += 30;
    }
    if epact == 24 || (epact == 25 && golden > 11) {
        epact += 1;
    }
    ((((day + epact) * 6 + 11) % 177) / 22 & 7) as u8
}

pub(super) fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + t * (to - from)
}

fn blend(from: Color, to: Color, t: f32) -> Color {
    std::array::from_fn(|index| lerp(from[index], to[index], t))
}

pub(super) fn cosine(t: f32) -> f32 {
    ((1.0 - (f64::from(t) * std::f64::consts::PI).cos()) * 0.5) as f32
}

pub(super) fn time_bell(time: f32, start: f32, end: f32) -> f32 {
    let length = (end - start).rem_euclid(24.0);
    let elapsed = (time - start).rem_euclid(24.0);
    if elapsed >= length {
        return 0.0;
    }
    cosine(1.0 - (2.0 * elapsed / length - 1.0).abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_palette_has_separate_indoor_outdoor_and_seasonal_colors() {
        let palette = Palette::default();
        assert_eq!(
            palette.phases[0][0][0],
            [0.13, 0.32, 0.37, 0.26, 0.57, 0.69, 0.75, 0.75]
        );
        assert_eq!(
            palette.phases[2][1][2],
            [0.1, 0.15, 0.22, 0.47, 0.35, 0.4, 0.46, 0.85]
        );
        assert_eq!(
            palette.night[0],
            [0.06, 0.06, 0.35, 0.4, 0.25, 0.25, 0.25, 0.8]
        );
        assert_eq!(palette.fog, [0.3, 0.3, 0.3, 0.8, 0.3, 0.3, 0.3, 0.8]);
        assert_eq!(&palette.blizzard[4..], &[0.38, 0.4, 0.5, 0.8]);
    }

    #[test]
    fn seasonal_light_matches_stock_calendar_and_temperature_presets() {
        // Stock 42.22.2 ErosionSeason.setDay in UTC, normal day/night cycle.
        for ((year, month, day), dawn, dusk, percent, seasons) in [
            ((1993, 1, 1), 7.9102826, 17.309498, 0.054945055, [(5, 0.5588235), (5, 0.5422535), (5, 0.5769231)]),
            ((1993, 3, 21), 7.5235834, 19.43246, 0.489011, [(1, 0.5964912), (1, 0.31111112), (1, 0.73015875)]),
            ((1993, 6, 22), 7.1799903, 21.82001, 1.0, [(2, 0.49295774), (2, 0.4920635), (2, 0.4935065)]),
            ((1993, 7, 9), 7.0500145, 21.578402, 0.90710384, [(2, 0.6126761), (2, 0.6269841), (2, 0.6038961)]),
            ((1993, 9, 22), 7.5058656, 19.483206, 0.49726778, [(4, 0.3125), (4, 0.53846157), (4, 0.2)]),
            ((1993, 12, 22), 7.8200097, 17.17999, 0.0, [(5, 0.49473685), (5, 0.4962963), (5, 0.49295774)]),
            ((1996, 2, 29), 7.7513824, 18.756813, 0.37704918, [(1, 0.30769232), (1, 0.0), (1, 0.45070422)]),
        ] {
            let sky = Solar::new(GameClock {
                year,
                month: month - 1,
                day: day - 1,
                time_of_day: 0.0,
                ..GameClock::START
            });
            assert!((sky.dawn - dawn).abs() < 0.00001);
            assert!((sky.dusk - dusk).abs() < 0.00001);
            assert!((sky.day_percent - percent).abs() < 0.00001);
            let presets = [(0.0, 25.0), (-10.0, 15.0), (15.0, 33.0)];
            for (bounds, (id, progress)) in presets.into_iter().zip(seasons) {
                let (from, to, weight) = season(sky.date, bounds, sky.config.seeds);
                let (start, t) = match id {
                    2 => (3, 0.5 + 0.5 * progress),
                    1 | 4 | 5 => {
                        let start = match id { 1 => 2, 4 => 0, _ => 1 };
                        (start + usize::from(progress >= 0.5), (0.5 + progress) % 1.0)
                    }
                    _ => unreachable!(),
                };
                assert_eq!((from, to), (start, (start + 1) % 4));
                assert!((weight - t).abs() < 0.00001, "{} {bounds:?} {weight} vs {t}", sky.date);
            }
        }
    }

    #[test]
    fn light_uses_morning_noon_dusk_and_moonlit_night_ramps() {
        let palette = Palette::default();
        let clear = LightInput {
            bounds: (0.0, 25.0),
            cloudy: 0.2,
            fog: 0.0,
            rain: 0.0,
            tropical: false,
            blizzard: false,
        };
        let sky = |time| {
            Solar::new(GameClock {
                time_of_day: time,
                ..GameClock::START
            })
        };
        let morning = sky(9.0);
        let noon = sky(12.0);
        let dusk = sky(morning.dusk);
        let night = sky(2.0);
        assert!((6.0..8.0).contains(&morning.dawn));
        assert!((20.0..22.0).contains(&morning.dusk));
        let (morning_light, daylight) = morning.intensity(0.2, 0.0, 0.0);
        assert!((0.8..0.9).contains(&daylight));
        assert!(noon.intensity(0.2, 0.0, 0.0).0 > morning_light);
        assert!(morning_light > dusk.intensity(0.2, 0.0, 0.0).0);
        assert_eq!(night.intensity(0.2, 0.0, 0.0), (0.4, 0.0));
        let morning_color = palette.color(&morning, clear);
        let noon_color = palette.color(&noon, clear);
        let dusk_color = palette.color(&dusk, clear);
        let night_color = palette.color(&night, clear);
        assert!(noon_color[4] > morning_color[4]);
        assert!(dusk_color[4] > dusk_color[6]);
        assert!(night_color[4] <= 0.33 && night_color[7] == 0.8);
        assert_eq!(night_color[4], night_color[6]);
        assert_ne!(noon_color[..4], noon_color[4..]);
    }

    #[test]
    fn thermal_daylight_uses_the_four_hour_lag_and_wraps_at_midnight() {
        let mut sky = Solar {
            dawn: 6.0,
            dusk: 22.0,
            ..Solar::new(GameClock::START)
        };
        for (time, expected) in [
            (9.0, 0.0),
            (10.0, 0.0),
            (14.0, 0.5),
            (18.0, 1.0),
            (22.0, 0.5),
            (0.0, 0.1464466),
            (2.0, 0.0),
            (3.0, 0.0),
        ] {
            sky.time = time;
            assert!((sky.thermal_daylight() - expected).abs() < 1e-6, "{time}");
        }
        sky.dusk = 18.0;
        sky.time = 0.0;
        assert_eq!(sky.thermal_daylight(), 0.0);
    }
}
