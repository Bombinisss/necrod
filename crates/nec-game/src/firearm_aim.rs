//! Stock firearm accuracy curves with the default combat configuration.

const POINT_BLANK: f32 = 3.5;

#[derive(Clone, Copy, Debug, Default)]
pub struct AimRecovery {
    pub delay: f32,
    pub recoil: f32,
}

impl AimRecovery {
    pub fn after_shot(delay: f32, aiming_time: f32, recoil: f32) -> Self {
        Self {
            delay: (delay + recoil * 0.25 + aiming_time * 0.05).clamp(0.0, aiming_time.max(0.0)),
            recoil,
        }
    }

    pub fn remaining(self, elapsed_ms: u64, aiming: u8, marksman: bool) -> f32 {
        self.advance(elapsed_ms, aiming, marksman, false).delay
    }

    pub fn advance(self, elapsed_ms: u64, aiming: u8, marksman: bool, racking: bool) -> Self {
        let level = f32::from(aiming);
        let elapsed = elapsed_ms as f32 * 0.048 * 0.625;
        let recoil_scale = 1.0 - level / 30.0;
        let pause = self.recoil * recoil_scale;
        let gain = if racking {
            0.0
        } else {
            (elapsed - pause).max(0.0) * (1.0 + 0.05 * level + if marksman { 0.1 } else { 0.0 })
        };
        Self {
            delay: (self.delay - gain).max(0.0),
            recoil: (self.recoil - elapsed / recoil_scale).max(0.0),
        }
    }
}

pub fn movement_duration(previous: f32, moving: bool, multiplier: f32) -> f32 {
    let rate = if moving { 1.25 } else { -0.625 };
    (previous + multiplier * rate).clamp(0.0, 70.0)
}

pub fn target_movement_penalty(flags: i16) -> f32 {
    use nec_proto::zombie::PlayerPosition;

    if flags & PlayerPosition::SPRINTING != 0 {
        25.0
    } else if flags & PlayerPosition::RUNNING != 0 {
        15.0
    } else if flags & PlayerPosition::DEFERRED_MOVEMENT != 0 {
        5.0
    } else {
        0.0
    }
}

pub fn shooter_movement_penalty(duration: f32, aiming: u8, nimble: u8, distance: f32) -> f32 {
    let skill = f32::from(aiming) + f32::from(nimble);
    let scale = if distance < 10.0 {
        distance / 10.0
    } else {
        1.0 + (distance - 10.0) * 0.07
    };
    duration * (1.0 - skill / 40.0) * scale
}

pub fn outdoor_weather_penalty(
    [wind, rain, fog]: [f32; 3],
    distance: f32,
    aiming: f32,
    marksman: bool,
    outdoorsman: bool,
    thermal_sight: bool,
) -> f32 {
    let wind = wind * (6.0 - aiming * 0.2) * distance * if marksman { 0.6 } else { 1.0 };
    let rain = rain * distance * 0.5;
    let exposed = (wind + rain) * if outdoorsman { 1.0 } else { 1.5 };
    let fog = if thermal_sight { 0.0 } else { fog * 10.0 * distance };
    (exposed + fog) * (distance / POINT_BLANK).min(1.0)
}

pub struct HitChance {
    pub weapon_chance: i32,
    pub aiming_level: u8,
    pub aiming_perk_bonus: f32,
    pub marksman: bool,
    pub distance: f32,
    pub target_prone: bool,
    pub aiming_delay: f32,
    pub sight_range: [f32; 2],
    /// Vehicle and target movement subtract before the point-blank adjustment.
    pub direct_penalty: f32,
    /// Shooter movement, pain, moodles, weather and headgear.
    pub combined_penalty: f32,
}

impl HitChance {
    pub fn percent(&self) -> u8 {
        let distance = self.distance;
        let delay = self.aiming_delay.max(0.0);
        let [min, max] = self.sight_range;
        let sightless = sightless_bonus(distance, self.target_prone)
            - sightless_delay(delay, distance);
        let sighted = sighted_bonus(distance, min, max) - sighted_delay(delay, distance, min, max);
        // PZMath.max returns its second argument when the first is not greater,
        // including a NaN sight result from a zero-width range.
        let adjustment = if sightless > sighted { sightless } else { sighted };
        let mut chance = self.weapon_chance.min(95) as f32
            + self.aiming_perk_bonus * f32::from(self.aiming_level)
            + if self.marksman { 20.0 } else { 0.0 }
            + adjustment
            - self.direct_penalty;
        let mut combined = self.combined_penalty;
        if distance < POINT_BLANK {
            let scale = distance / POINT_BLANK;
            combined *= scale / 5.0;
            chance /= scale * 1.1;
        }
        ((chance - combined) as i32).clamp(5, 100) as u8
    }
}

fn sightless_bonus(distance: f32, prone: bool) -> f32 {
    let remaining = POINT_BLANK - distance;
    if remaining < 0.0 {
        remaining * (15.0 - remaining * 0.7)
    } else {
        remaining / POINT_BLANK * 40.0 * if prone { 2.0 } else { 1.0 }
    }
}

fn sightless_delay(delay: f32, distance: f32) -> f32 {
    if distance < POINT_BLANK {
        delay * distance / POINT_BLANK
    } else if distance > POINT_BLANK {
        delay * (1.0 + distance - POINT_BLANK * 0.1)
    } else {
        delay
    }
}

fn sighted_bonus(distance: f32, min: f32, max: f32) -> f32 {
    if distance < min {
        if distance <= POINT_BLANK {
            return 0.0;
        }
        let gap = min - distance;
        return -gap * (4.0 + gap * 0.3);
    }
    if distance > max {
        let gap = distance - max;
        return -gap * (4.0 + gap * 0.3);
    }
    let width = max - min;
    let offset = distance - (min + width * 0.5);
    15.0 * (-offset.powi(2) / (2.0 * (width / 7.0)).powi(2)).exp()
}

fn sighted_delay(delay: f32, distance: f32, min: f32, max: f32) -> f32 {
    let scale = if min > -1.0 && distance >= min && distance <= max {
        let half = (max - min) * 0.5;
        1.0 - (1.0 - (distance - (min + half)).abs() / half) * 0.25
    } else if distance > max {
        1.0 + (distance - max) * 0.1
    } else {
        1.0
    };
    delay * scale * (distance / POINT_BLANK).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firearm_recovery_holds_during_recoil_then_decays_and_accumulates() {
        let shot = AimRecovery::after_shot(0.0, 40.0, 20.0);
        assert_eq!(shot.delay, 7.0);
        assert_eq!(shot.remaining(500, 0, false), 7.0);
        assert!((shot.remaining(800, 0, false) - 3.0).abs() < 1e-5);
        assert_eq!(shot.remaining(1000, 0, false), 0.0);
        assert_eq!(AimRecovery::after_shot(39.0, 40.0, 20.0).delay, 40.0);
        let during_rack = shot.advance(800, 0, false, true);
        assert_eq!(during_rack.delay, 7.0);
        assert_eq!(during_rack.recoil, 0.0);
        assert_eq!(during_rack.remaining(100, 0, false), 4.0);
    }

    #[test]
    fn movement_accumulates_and_decays_with_stock_rates_and_distance_scaling() {
        use nec_proto::zombie::PlayerPosition as Motion;
        assert_eq!(target_movement_penalty(0), 0.0);
        assert_eq!(target_movement_penalty(Motion::DEFERRED_MOVEMENT), 5.0);
        assert_eq!(target_movement_penalty(Motion::RUNNING), 15.0);
        assert_eq!(target_movement_penalty(Motion::SPRINTING | Motion::RUNNING), 25.0);
        let moving = movement_duration(0.0, true, 48.0);
        assert_eq!(moving, 60.0);
        assert_eq!(movement_duration(moving, true, 48.0), 70.0);
        let settled = movement_duration(moving, false, 48.0);
        assert_eq!(settled, 30.0);
        assert_eq!(movement_duration(settled, false, 48.0), 0.0);
        assert_eq!(shooter_movement_penalty(settled, 4, 6, 5.0), 11.25);
        assert!((shooter_movement_penalty(settled, 4, 6, 20.0) - 38.25).abs() < 1e-5);
    }

    #[test]
    fn stock_weather_penalty_scales_with_distance_and_thermal_sights_bypass_fog() {
        let weather = [0.5, 0.8, 0.3];
        assert!((outdoor_weather_penalty(weather, 10.0, 5.0, false, false, false) - 73.5).abs() < 1e-5);
        assert!((outdoor_weather_penalty(weather, 10.0, 5.0, true, true, true) - 19.0).abs() < 1e-5);
        assert!((outdoor_weather_penalty(weather, 1.75, 5.0, false, false, false) - 6.43125).abs() < 1e-5);
    }

    #[test]
    fn stock_curves_apply_sight_delay_and_penalties_before_clamping() {
        let mut input = HitChance {
            weapon_chance: 55,
            aiming_level: 3,
            aiming_perk_bonus: 4.0,
            marksman: false,
            distance: 6.0,
            target_prone: false,
            aiming_delay: 8.0,
            sight_range: [2.0, 10.0],
            direct_penalty: 15.0,
            combined_penalty: 4.0,
        };
        assert_eq!(input.percent(), 57);
        input.marksman = true;
        assert_eq!(input.percent(), 77);
        input.distance = 1.75;
        assert_eq!(input.percent(), 100);
        input.distance = 40.0;
        assert_eq!(input.percent(), 5);
    }

    #[test]
    fn stock_accuracy_matrix_matches_distance_movement_optics_and_weather() {
        use nec_proto::zombie::PlayerPosition;

        // Expected percentages from the 42.22.2 stock distance and aim-delay
        // helpers, composed with CombatManager's default penalties.
        let pistol = || HitChance {
            weapon_chance: 50,
            aiming_level: 0,
            aiming_perk_bonus: 4.0,
            marksman: false,
            distance: 4.0,
            target_prone: false,
            aiming_delay: 25.0,
            sight_range: [2.0, 6.0],
            direct_penalty: 0.0,
            combined_penalty: 0.0,
        };
        let settled = || HitChance { aiming_delay: 0.0, ..pistol() };
        let weather = |outdoorsman, thermal_sight| {
            outdoor_weather_penalty([0.4, 0.55, 0.5], 6.0, 0.0, false, outdoorsman, thermal_sight)
        };
        let rifle = || HitChance {
            weapon_chance: 65,
            distance: 6.0,
            sight_range: [2.0, 10.0],
            ..settled()
        };
        let cases = [
            ("point blank", HitChance { distance: 2.0, ..pistol() }, 84),
            ("prone at point blank", HitChance { distance: 3.25, target_prone: true, ..pistol() }, 39),
            ("point blank boundary", HitChance { distance: 3.5, ..pistol() }, 42),
            ("initial aim", pistol(), 46),
            ("settled aim", settled(), 65),
            ("beyond sights", HitChance { distance: 9.0, ..pistol() }, 5),
            ("marksman with optics", HitChance {
                weapon_chance: 58,
                aiming_level: 4,
                marksman: true,
                distance: 8.0,
                aiming_delay: 8.0,
                sight_range: [2.0 * (1.0 - 4.0 / 30.0), 10.0 * (1.0 + 4.0 / 30.0)],
                ..pistol()
            }, 98),
            ("collapsed sight range", HitChance { aiming_delay: 10.0, sight_range: [4.0, 4.0], ..pistol() }, 5),
            ("moving shooter and running target", HitChance {
                direct_penalty: target_movement_penalty(PlayerPosition::RUNNING),
                combined_penalty: shooter_movement_penalty(25.0, 0, 0, 4.0),
                ..settled()
            }, 40),
            ("sprinting target", HitChance {
                direct_penalty: target_movement_penalty(PlayerPosition::SPRINTING),
                ..settled()
            }, 40),
            ("outdoor weather", HitChance { combined_penalty: weather(false, false), ..rifle() }, 25),
            ("thermal optics", HitChance { combined_penalty: weather(false, true), ..rifle() }, 55),
            ("thermal optics and Outdoorsman", HitChance { combined_penalty: weather(true, true), ..rifle() }, 63),
            ("sheltered target", rifle(), 80),
            ("passenger at 10 km/h", HitChance { direct_penalty: 20.0, ..settled() }, 45),
        ];
        for (scenario, input, expected) in cases {
            assert_eq!(input.percent(), expected, "{scenario}");
        }
    }
}
