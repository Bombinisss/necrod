use super::{cold_skin, Exposure, TemperatureLevels, PARTS};
use crate::body_damage::Part;
use crate::condition::has_trait;
use crate::loot::Rng;
use nec_proto::health::thermal::{ThermalState, CORE};
use nec_proto::health::{Condition, FATIGUE, HUNGER, THIRST, WETNESS};

#[derive(Clone, Copy, Default)]
pub struct RespiratoryClock {
    active_updates: u8,
    fractional_seconds: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RespiratoryEvent {
    pub cough: bool,
    pub alternate_sneeze: bool,
}

impl RespiratoryClock {
    pub fn update(
        &mut self,
        condition: &mut Condition,
        previous_cold: f32,
        world_seconds: f32,
        speaking: bool,
        rng: &mut Rng,
    ) -> Option<RespiratoryEvent> {
        let smoker = has_trait(condition, "smoker");
        let body = &mut condition.body;
        if !body.has_cold && !smoker {
            return None;
        }
        self.active_updates = self.active_updates.saturating_sub(1);
        let cold_level = [20.0, 40.0, 60.0, 75.0]
            .into_iter()
            .take_while(|&threshold| previous_cold > threshold)
            .count();
        let (min, max) = if body.has_cold {
            self.fractional_seconds = 0.0;
            let bounds = match cold_level {
                2 => (600, 800),
                3 => (300, 600),
                4 => (200, 300),
                _ => return None,
            };
            if speaking || body.sneeze_time < 0 {
                return None;
            }
            body.sneeze_time -= 1;
            bounds
        } else {
            if body.sneeze_time < 0 {
                body.sneeze_time = 43_200 + rng.below(86_400) as i32;
                self.fractional_seconds = 0.0;
                return None;
            }
            if speaking {
                return None;
            }
            let remaining = body.sneeze_time as f32 + self.fractional_seconds - world_seconds;
            body.sneeze_time = remaining as i32;
            self.fractional_seconds = remaining - body.sneeze_time as f32;
            (43_200, 129_600)
        };
        if body.sneeze_time as f32 + self.fractional_seconds > 0.0 || self.active_updates > 0 {
            return None;
        }
        let sneeze_roll = rng.below(100) > 50;
        let cough = cold_level != 2 && (!sneeze_roll || !body.has_cold);
        body.sneeze_time = min + rng.below((max - min) as u32) as i32;
        self.fractional_seconds = 0.0;
        self.active_updates = 25;
        Some(RespiratoryEvent {
            cough,
            alternate_sneeze: !cough && rng.below(2) == 1,
        })
    }
}

pub(super) fn update_cold(
    condition: &mut Condition,
    state: &ThermalState,
    exposure: Exposure,
    prior: TemperatureLevels,
    was_wet: bool,
) {
    let mut delta = 0.0;
    for (index, (node, &(surface, _, _))) in state.nodes.iter().zip(&PARTS).enumerate() {
        let mut contribution = 0.25 * cold_skin(node.skin) * surface;
        contribution *= 1.0 + node.body_wetness.max(0.0);
        contribution *= 1.0 + 2.0 * (node.clothing_wetness - 0.5).max(0.0);
        contribution *= match Part::ALL[index] {
            Part::TorsoUpper => 16.0,
            Part::Head => 4.0,
            Part::Neck => 8.0,
            _ => 1.0,
        };
        delta += contribution;
    }
    if prior.cold > 1 {
        delta *= prior.cold as f32;
    }
    let prone = has_trait(condition, "pronetoillness");
    let resilient = has_trait(condition, "resilient");
    let outdoorsman = has_trait(condition, "outdoorsman");
    let body = &mut condition.body;
    if delta <= 0.1 {
        body.catch_a_cold = (body.catch_a_cold - 0.175).max(0.0);
    } else if !body.has_cold {
        if prone {
            delta *= 1.7;
        }
        if resilient {
            delta *= 0.45;
        }
        if outdoorsman {
            delta *= 0.25;
        }
        body.catch_a_cold += 0.003 * delta * exposure.multiplier;
        if body.catch_a_cold >= 100.0 {
            body.catch_a_cold = 0.0;
            body.has_cold = true;
            body.cold_strength = 20.0;
            body.sneeze_time = 0;
        }
    }
    if !body.has_cold {
        return;
    }
    let resting = exposure.room
        && !was_wet
        && prior.cold == 0
        && condition.stats[FATIGUE] <= 0.5
        && condition.stats[HUNGER] <= 0.25
        && condition.stats[THIRST] <= 0.25;
    let medication = body.cold_reduction > 0.0;
    if medication {
        body.cold_reduction = (body.cold_reduction - 0.005 * exposure.multiplier).max(0.0);
    }
    if resting || medication {
        let factor = if resilient {
            1.5
        } else if prone {
            0.5
        } else {
            1.0
        };
        let recovery = 0.0112 * factor * exposure.multiplier;
        body.cold_strength -= recovery;
        if body.cold_reduction > 0.0 {
            body.cold_strength -= recovery;
        }
        if body.cold_strength < 0.0 {
            body.cold_strength = 0.0;
            body.has_cold = false;
            body.catch_a_cold = 0.0;
        }
    } else {
        let factor = if resilient {
            0.8
        } else if prone {
            1.2
        } else {
            1.0
        };
        body.cold_strength = (body.cold_strength + 0.0112 * factor * exposure.multiplier).min(100.0);
    }
}

pub(super) fn is_wet(condition: &Condition) -> bool {
    condition.stats[WETNESS] > 15.0
}

pub(super) fn update_injury(
    state: &mut ThermalState,
    exposure: Exposure,
    prior: TemperatureLevels,
) {
    state.damage_counter += exposure.world_seconds_per_step;
    if state.damage_counter <= 1.0 {
        return;
    }
    let air = exposure.air_with_wind;
    let core = state.nodes[CORE].temperature;
    let change = core - state.core_sample;
    if prior.cold == 4 && air < 0.0 && change <= 0.0 {
        let seconds = 120.0 + 480.0 * (1.0 - (core - 20.0) / 5.0);
        state.damage = (state.damage + (air.abs() / 10.0).clamp(0.0, 1.0) / seconds) * 1.2;
        state.damage_duration += state.damage_counter;
        state.damage = state.damage.min(state.damage_duration / 7200.0);
    } else if prior.heat == 4 && air > 37.0 && change >= 0.0 {
        let seconds = 120.0 + 480.0 * (core - 41.0);
        state.damage += ((air - 37.0) / 8.0).clamp(0.0, 1.0) / seconds;
        state.damage = state.damage.min(0.3);
        state.damage_duration = 0.0;
    } else {
        state.damage -= 0.011_111_111;
        state.damage_duration = 0.0;
    }
    state.damage_counter = 0.0;
    state.damage = state.damage.clamp(0.0, 1.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thermal::{Enclosure, Weather, MULTIPLIER};

    #[test]
    fn thermal_symptoms_use_previous_moodle_and_strict_severity_thresholds() {
        let mut rng = Rng::new(19);
        for (previous, interval) in [
            (60.0, 600..800),
            (60.01, 300..600),
            (75.0, 300..600),
            (75.01, 200..300),
        ] {
            let mut coughs = 0;
            for _ in 0..64 {
                let mut patient = Condition::default();
                patient.body.has_cold = true;
                patient.body.cold_strength = 50.0;
                patient.body.sneeze_time = 1;
                let event = RespiratoryClock::default()
                    .update(&mut patient, previous, 0.1, false, &mut rng)
                    .unwrap();
                assert!(interval.contains(&patient.body.sneeze_time));
                coughs += i32::from(event.cough);
            }
            if previous == 60.0 {
                assert_eq!(coughs, 0);
            } else {
                assert!((1..64).contains(&coughs));
            }
        }
    }

    #[test]
    fn thermal_symptom_clocks_keep_speech_and_world_time_separate() {
        let mut condition = Condition::default();
        let mut rng = Rng::new(19);
        let mut clock = RespiratoryClock::default();
        condition.body.has_cold = true;
        condition.body.sneeze_time = 1;
        assert!(clock
            .update(&mut condition, 50.0, 10.0, true, &mut rng)
            .is_none());
        assert_eq!(condition.body.sneeze_time, 1);
        assert!(clock
            .update(&mut condition, 40.0, 10.0, false, &mut rng)
            .is_none());
        let mild = clock
            .update(&mut condition, 40.01, 10.0, false, &mut rng)
            .unwrap();
        assert!(!mild.cough);
        assert!((600..800).contains(&condition.body.sneeze_time));
        condition.body.sneeze_time = 1;
        for _ in 0..24 {
            assert!(clock
                .update(&mut condition, 76.0, 10.0, false, &mut rng)
                .is_none());
        }

        let mut smoker = Condition::default();
        smoker.traits.push("Smoker".into());
        let mut clock = RespiratoryClock::default();
        assert!(clock
            .update(&mut smoker, 0.0, 0.5, false, &mut rng)
            .is_none());
        assert!((43_200..129_600).contains(&smoker.body.sneeze_time));
        smoker.body.sneeze_time = 1;
        assert!(clock
            .update(&mut smoker, 0.0, 0.5, false, &mut rng)
            .is_none());
        let symptom = clock
            .update(&mut smoker, 0.0, 0.5, false, &mut rng)
            .unwrap();
        assert!(symptom.cough && !symptom.alternate_sneeze);
    }

    fn exposure(room: bool) -> Exposure {
        Weather {
            air: -10.0,
            wind: 0.0,
            humidity: 0.4,
            rain: None,
            daylight: 0.5,
        }
        .exposure(Enclosure {
            known_square: true,
            room,
            ..Enclosure::default()
        })
    }

    #[test]
    fn thermal_cold_catches_at_the_exact_boundary_and_recovers_under_stock_conditions() {
        let mut state = ThermalState::default();
        state.nodes[CORE].skin = 20.0;
        state.nodes[CORE].body_wetness = 1.0;
        state.nodes[CORE].clothing_wetness = 1.0;
        let cold = TemperatureLevels { cold: 2, heat: 0 };
        let warm = TemperatureLevels { cold: 0, heat: 0 };
        let mut patient = Condition::default();
        update_cold(&mut patient, &state, exposure(false), cold, true);
        let increment = 0.003 * (0.25 * 0.18 * 2.0 * 2.0 * 16.0 * 2.0) * 4.8;
        assert!((patient.body.catch_a_cold - increment).abs() < 1e-8);
        patient.body.catch_a_cold = 100.0 - increment / 2.0;
        update_cold(&mut patient, &state, exposure(false), cold, true);
        assert!(patient.body.has_cold);
        assert_eq!(patient.body.catch_a_cold, 0.0);
        assert_eq!(patient.body.sneeze_time, 0);
        let rate = 0.0112 * MULTIPLIER;
        assert_eq!(patient.body.cold_strength, 20.0 + rate);

        patient.body.cold_reduction = 0.05;
        update_cold(&mut patient, &state, exposure(false), cold, true);
        assert!((patient.body.cold_reduction - 0.026).abs() < 1e-7);
        assert!((patient.body.cold_strength - (20.0 - rate)).abs() < 3e-6);
        patient.body.cold_reduction = 0.0;
        patient.body.cold_strength = rate / 2.0;
        patient.stats[FATIGUE] = 0.5;
        patient.stats[THIRST] = 0.25;
        patient.stats[HUNGER] = 0.25;
        update_cold(
            &mut patient,
            &ThermalState::default(),
            exposure(true),
            warm,
            false,
        );
        assert_eq!(patient.body.cold_strength, 0.0);
        assert!(!patient.body.has_cold);
    }

    #[test]
    fn thermal_mallow_recovery_expires_on_the_last_single_rate_step() {
        let state = ThermalState::default();
        let cold = TemperatureLevels { cold: 2, heat: 0 };
        let mut patient = Condition::default();
        patient.body.has_cold = true;
        // CommonMallow and CommonMallowDried each supply five units.
        // BodyDamage decrements before deciding whether to apply a second recovery.
        for (dose, double_steps) in [(5.0, 208), (10.0, 416)] {
            patient.body.cold_strength = 80.0;
            patient.body.cold_reduction = dose;
            for _ in 0..double_steps {
                update_cold(&mut patient, &state, exposure(false), cold, true);
                assert!(patient.body.cold_reduction > 0.0);
            }
            let before = patient.body.cold_strength;
            let rate = 0.0112 * 4.8;
            assert!((before - (80.0 - 2.0 * rate * double_steps as f32)).abs() < 0.002);
            update_cold(&mut patient, &state, exposure(false), cold, true);
            assert_eq!(patient.body.cold_reduction, 0.0);
            assert_eq!(patient.body.cold_strength, before - rate);
            update_cold(&mut patient, &state, exposure(false), cold, true);
            assert_eq!(patient.body.cold_strength, before);
        }
    }

    #[test]
    fn thermal_injury_tracks_two_game_hours_then_recovers_during_warming() {
        let mut state = ThermalState::default();
        let mut env = exposure(false);
        env.world_seconds_per_step = 1.5;
        env.air_with_wind = -10.0;
        state.nodes[CORE].temperature = 23.0;
        state.core_sample = 23.0;
        let critical = TemperatureLevels { cold: 4, heat: 0 };
        // Stock Thermoregulator.updateThermalDamage is duration-limited here.
        for step in 1..=4_801 {
            update_injury(&mut state, env, critical);
            assert_eq!(state.damage, (step as f32 / 4_800.0).min(1.0));
        }
        // A rising core starts recovery even before the moodle changes.
        state.nodes[CORE].temperature = 23.1;
        for step in 1..=91 {
            update_injury(&mut state, env, critical);
            assert_eq!(state.damage_duration, 0.0);
            assert!((state.damage - (1.0 - step as f32 / 90.0).max(0.0)).abs() < 0.000002);
        }
        assert_eq!(state.damage, 0.0);
    }

    #[test]
    fn thermal_injury_uses_lagged_core_windchill_clock_and_stock_thaw_rate() {
        let mut state = ThermalState::default();
        let mut env = exposure(false);
        env.world_seconds_per_step = 0.5;
        env.air_with_wind = -10.0;
        state.nodes[CORE].temperature = 23.0;
        state.core_sample = 24.0;
        let critical = TemperatureLevels { cold: 4, heat: 0 };
        for _ in 0..2 {
            update_injury(&mut state, env, critical);
        }
        assert_eq!(state.damage, 0.0);
        assert_eq!(state.damage_counter, 1.0);
        update_injury(&mut state, env, critical);
        assert_eq!(state.damage_duration, 1.5);
        assert_eq!(state.damage, 1.5 / 7200.0);

        state.damage = 0.05;
        state.core_sample = 22.0;
        env.world_seconds_per_step = 1.1;
        update_injury(&mut state, env, critical);
        assert_eq!(state.damage_duration, 0.0);
        assert_eq!(state.damage, 0.05 - 0.011_111_111);
    }
}
