//! Ordinary stock thermoregulation and skin/worn garment wetness.

use nec_proto::health::{
    thermal::{ThermalState, CORE, STEP_MS},
    Condition, ENDURANCE, FATIGUE, FITNESS, HUNGER, INTOXICATION, SICKNESS, TEMPERATURE, THIRST,
    WETNESS,
};
use nec_proto::player::BODY_PART_COUNT;

use crate::body_damage::Part;

mod illness;
pub mod loose_clothing;
pub use illness::{RespiratoryClock, RespiratoryEvent};

const MULTIPLIER: f32 = 4.8;
const MAX_ELAPSED_MS: u64 = 2_000;
const METABOLIC_DEFAULT: f32 = 1.5;
const METABOLIC_MAX: f32 = 10.3;

// BodyPartType's skin surface, distance to core, and umbrella multiplier.
const PARTS: [(f32, f32, f32); BODY_PART_COUNT] = [
    (0.01, 0.8, 0.35),
    (0.01, 0.8, 0.35),
    (0.035, 0.6, 0.3),
    (0.035, 0.6, 0.3),
    (0.045, 0.3, 0.25),
    (0.045, 0.3, 0.25),
    (0.18, 0.0, 0.2),
    (0.12, 0.05, 0.25),
    (0.08, 0.05, 0.05),
    (0.02, 0.02, 0.1),
    (0.06, 0.3, 0.3),
    (0.09, 0.45, 0.55),
    (0.09, 0.45, 0.55),
    (0.07, 0.75, 0.75),
    (0.07, 0.75, 0.75),
    (0.02, 1.0, 1.0),
    (0.02, 1.0, 1.0),
];

#[derive(Debug, Clone, Copy)]
pub struct Weather {
    pub air: f32,
    pub wind: f32,
    pub humidity: f32,
    pub rain: Option<f32>,
    pub daylight: f32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Enclosure {
    pub known_square: bool,
    pub room: bool,
    pub roof: bool,
    pub level: i32,
    pub hydro: bool,
    pub vehicle: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Exposure {
    pub air: f32,
    pub air_with_wind: f32,
    pub humidity: f32,
    pub rain: Option<f32>,
    pub sheltered: bool,
    pub garment_sheltered: bool,
    pub broken_windshield_speed: Option<f32>,
    pub room: bool,
    pub world_seconds_per_step: f32,
    pub multiplier: f32,
    pub activity_met: f32,
    pub carry_weight_ratio: f32,
    pub umbrella: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemperatureLevels {
    pub cold: usize,
    pub heat: usize,
}

impl TemperatureLevels {
    pub fn from_condition(condition: &Condition) -> Self {
        let temperature = condition.stats[TEMPERATURE];
        let intoxication = condition.stats[INTOXICATION];
        Self {
            cold: cold_level(temperature, intoxication),
            heat: [37.5, 39.0, 40.0, 41.0]
                .into_iter()
                .take_while(|&threshold| temperature > threshold)
                .count(),
        }
    }

    /// The two moodles are mutually exclusive under stock temperature rules.
    pub fn movement(self) -> f32 {
        [1.0, 1.0, 0.66, 0.33, 0.0][self.cold.max(self.heat)]
    }

    pub fn exertion(self) -> f32 {
        if self.heat == 4 {
            2.0
        } else {
            1.0
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Needs {
    pub fluids: f64,
    pub energy: f64,
    pub fatigue: f64,
}

impl Default for Needs {
    fn default() -> Self {
        Self {
            fluids: 1.0,
            energy: 1.0,
            fatigue: 1.0,
        }
    }
}

pub fn needs(state: Option<&ThermalState>) -> Needs {
    let mut needs = Needs::default();
    let Some(state) = state else { return needs };
    let (primary, secondary) =
        PARTS
            .iter()
            .zip(&state.nodes)
            .fold((0.0, 0.0), |(a, b), (&(surface, _, _), node)| {
                (a + node.primary * surface, b + node.secondary * surface)
            });
    let pri = primary.abs() * primary.abs();
    let sec = secondary.abs() * secondary.abs();
    if primary < 0.0 {
        needs.energy += f64::from(0.05 * pri);
        needs.fatigue += f64::from(0.25 * pri);
    } else if primary > 0.0 {
        needs.fluids += f64::from(0.25 * pri);
        needs.fatigue += f64::from(0.25 * pri);
    }
    if secondary < 0.0 {
        needs.energy += f64::from(0.1 * sec);
        needs.fatigue += f64::from(0.75 * sec);
    } else if secondary > 0.0 {
        needs.fluids += f64::from(3.75 * sec);
        needs.fatigue += f64::from(1.75 * sec);
    }
    needs
}

pub fn action_time_modifier(state: Option<&ThermalState>) -> f32 {
    let Some(state) = state else { return 1.0 };
    let mut scale = 1.0;
    for (index, &weight) in [0.3, 0.3, 0.15, 0.15, 0.1, 0.1].iter().enumerate() {
        scale += weight * (0.25 * cold_skin(state.nodes[index].skin) * PARTS[index].0);
    }
    scale
}

fn cold_skin(skin: f32) -> f32 {
    if skin < 33.0 {
        let delta = 1.0 - (skin - 20.0) / 13.0;
        delta * delta
    } else {
        0.0
    }
}

impl Weather {
    pub fn exposure(self, enclosure: Enclosure) -> Exposure {
        let mut air = self.air;
        let mut air_with_wind = air;
        if enclosure.known_square {
            if enclosure.room || enclosure.vehicle {
                if enclosure.room && enclosure.hydro {
                    air = 22.0;
                } else if air <= 22.0 {
                    let mut difference = 22.0 - air;
                    if enclosure.level >= 1 {
                        difference = (f64::from(difference) * 0.85) as f32;
                    }
                    air += difference * (0.4 + 0.2 * self.daylight);
                } else {
                    let mut difference = air - 22.0;
                    let mut factor = 0.4 + 0.2 * self.daylight;
                    if enclosure.level < 1 {
                        difference = (f64::from(difference) * 0.85) as f32;
                    } else {
                        factor += 0.2 * self.daylight;
                    }
                    air -= difference * factor;
                    if !enclosure.room && enclosure.vehicle {
                        air = air + difference + difference * self.daylight;
                    }
                }
                air_with_wind = air;
            } else {
                let velocity = (f64::from(self.wind * 120.0)).powf(f64::from(0.16_f32)) as f32;
                air_with_wind =
                    air.min(13.12 + 0.6215 * air - 11.37 * velocity + 0.3965 * air * velocity);
            }
        }
        Exposure {
            air,
            air_with_wind,
            humidity: self.humidity,
            rain: self.rain,
            sheltered: enclosure.room || enclosure.roof,
            garment_sheltered: enclosure.room || enclosure.roof,
            broken_windshield_speed: None,
            room: enclosure.room,
            world_seconds_per_step: 0.0,
            multiplier: MULTIPLIER,
            activity_met: 0.0,
            carry_weight_ratio: 0.0,
            umbrella: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Layer {
    pub covered: u32,
    /// Length of the stock coverage list, including Back and overlapping entries.
    pub rain_covered_parts: u32,
    pub holes: u32,
    pub insulation: f32,
    pub wind_resistance: f32,
    pub water_resistance: f32,
    pub condition: f32,
    pub wetness: f32,
    pub head_fallback: bool,
    pub no_blood_coverage: bool,
    pub break_when_wet: bool,
    pub broken: bool,
}

impl Layer {
    fn covers(&self, part: usize) -> bool {
        self.covered & (1 << part) != 0
    }

    fn has_hole(&self, part: usize) -> bool {
        self.holes & (1 << part) != 0
    }

    fn thermal_for(&self, part: usize) -> bool {
        (self.insulation > 0.0 || self.wind_resistance > 0.0)
            && (self.covers(part)
                || self.head_fallback
                    && part == Part::Head as usize
                    && self.covered & ((1 << BODY_PART_COUNT) - 1) == 0)
    }
}

pub fn initialize(condition: &mut Condition) {
    if condition.body.thermal.is_none() {
        let mut state =
            ThermalState::from_legacy(condition.stats[TEMPERATURE], &condition.body.parts);
        state.damage = condition.body.cold_damage_stage.clamp(0.0, 1.0);
        condition.body.thermal = Some(state);
    }
}

/// Advance active dedicated time with an ordinary 100 ms stock update.
/// A server process that was stalled for longer than the bounded recovery
/// window resumes from its latest environment sample.
pub fn advance_active(
    condition: &mut Condition,
    elapsed_ms: u64,
    exposure: Exposure,
    inside_to_outside: &mut [Layer],
    mut on_body_update: impl FnMut(&mut Condition, f32, f32),
) {
    initialize(condition);
    let mut state = condition.body.thermal.take().expect("initialized");
    let elapsed = elapsed_ms.min(MAX_ELAPSED_MS) + u64::from(state.remainder_ms);
    state.remainder_ms = (elapsed % u64::from(STEP_MS)) as u16;
    for _ in 0..elapsed / u64::from(STEP_MS) {
        let previous_cold = if condition.body.has_cold {
            condition.body.cold_strength
        } else {
            0.0
        };
        step(condition, &mut state, exposure, inside_to_outside);
        on_body_update(condition, previous_cold, exposure.world_seconds_per_step);
    }
    condition.body.thermal = Some(state);
}

pub fn reset(condition: &mut Condition) {
    condition.stats[TEMPERATURE] = 37.0;
    condition.stats[WETNESS] = 0.0;
    for part in &mut condition.body.parts {
        part.wetness = 0.0;
    }
    condition.body.cold_damage_stage = 0.0;
    condition.body.thermal = Some(ThermalState::default());
}

fn step(condition: &mut Condition, state: &mut ThermalState, env: Exposure, layers: &mut [Layer]) {
    let prior = TemperatureLevels::from_condition(condition);
    let was_wet = illness::is_wet(condition);
    let stats = &mut condition.stats;
    let prior_temperature = stats[TEMPERATURE].clamp(20.0, 40.0);
    let hunger = stats[HUNGER];
    let fatigue = stats[FATIGUE];
    let energy = 0.6 * (1.0 - (0.4 * hunger + 0.6 * hunger * hunger))
        + 0.4 * (1.0 - (0.4 * fatigue + 0.6 * fatigue * fatigue));
    let fluids = 1.0 - stats[THIRST];
    let normalized_weight =
        ((f64::from(condition.nutrition[4]) / 75.0 - 0.5) * f64::from(0.666_f32)) as f32;
    let weight = (normalized_weight.clamp(0.0, 1.0) - 0.5) * 2.0;
    let fitness = stats[FITNESS];

    state.setpoint = 37.0 + stats[SICKNESS] * 2.0;
    state.core_change_counter += env.multiplier;
    if state.core_change_counter > 100.0 {
        state.core_change_counter = 0.0;
        state.core_change = state.nodes[CORE].temperature - state.core_sample;
        state.core_sample = state.nodes[CORE].temperature;
    }
    let offered = METABOLIC_DEFAULT
        .max(state.metabolic_target)
        .max(env.activity_met)
        .max((1.0 - stats[ENDURANCE]).clamp(0.0, 1.0) * 3.0 * energy);
    let carry = env.carry_weight_ratio.clamp(0.0, 1.0);
    let target = (offered * (1.0 + carry * carry * 0.35)).min(METABOLIC_MAX);
    let difference = target - state.metabolic_rate;
    let coefficient = if difference > 0.0 { 0.001 } else { 0.0004 };
    if difference.abs() >= 1.0e-7 {
        state.metabolic_rate += difference * (coefficient * env.multiplier);
    }
    let cold = prior.cold;
    let meta_mod = [1.0, 1.0, 0.66, 0.33, 0.0][cold];
    state.metabolic_rate_real = state.metabolic_rate * (0.2 + 0.8 * energy * meta_mod);
    state.metabolic_target = -1.0;

    let prim_heat_mod = if env.air_with_wind <= state.setpoint - 2.0 {
        1.0
    } else if env.air < state.setpoint + 2.0 {
        1.0 - (env.air - (state.setpoint - 2.0)) / 4.0
    } else {
        0.0
    };
    let humidity_mod = 1.0 - (env.humidity - 0.5).max(0.0) * 2.0;
    let mut total = 0.0;
    for (index, ((surface, _, _), node)) in PARTS.into_iter().zip(&mut state.nodes).enumerate() {
        node.body_wetness = (condition.body.parts[index].wetness * 0.01).clamp(0.0, 1.0);
        node.insulation = 0.0;
        node.wind_resistance = 0.0;
        node.clothing_wetness = 0.0;
        let mut count = 0;
        for layer in layers
            .iter()
            .filter(|layer| !layer.broken && layer.thermal_for(index))
        {
            count += 1;
            let wet = (layer.wetness * 0.01).clamp(0.0, 1.0);
            node.clothing_wetness += wet;
            if !layer.has_hole(index) {
                let insulation = layer.insulation;
                let wind = layer.wind_resistance;
                let condition = 0.5 + 0.5 * layer.condition;
                node.insulation += (insulation * 2.0 + 0.5 * insulation * insulation * insulation)
                    * ((1.0 - wet * 0.75) * condition);
                node.wind_resistance +=
                    (wind + 0.5 * wind * wind) * ((1.0 - wet * 0.45) * condition);
            }
        }
        if count != 0 {
            node.insulation += count as f32 * 0.05;
            node.wind_resistance += count as f32 * 0.05;
            node.clothing_wetness /= count as f32;
        }

        let external =
            env.air - (env.air - env.air_with_wind).max(0.0) / (1.0 + node.wind_resistance);
        let mut delta = external - node.skin;
        if delta <= 0.0 {
            delta *= 1.0 + 0.75 * node.body_wetness;
        } else {
            delta /= 1.0 + 3.0 * node.body_wetness;
        }
        delta *= 0.3;
        delta /= 1.0 + node.insulation;
        node.heat_delta = delta * surface;
        if node.primary > 0.0 {
            let mut loss = METABOLIC_DEFAULT * node.primary * surface / (1.0 + node.insulation);
            loss *= (0.2 + 0.8 * fluids) * (0.1 + 0.9 * prim_heat_mod);
            loss *= humidity_mod;
            loss *= 1.0 - 0.2 * weight;
            loss *= 1.0 + 0.2 * fitness;
            node.heat_delta -= loss;
        } else {
            let mut gain = METABOLIC_DEFAULT * node.primary.abs() * surface;
            gain *= 0.2 + 0.8 * energy;
            gain *= 1.0 + 0.2 * weight;
            gain *= 1.0 + 0.2 * fitness;
            node.heat_delta += gain;
        }
        if node.secondary > 0.0 {
            let mut loss =
                METABOLIC_MAX * 0.75 * node.secondary * surface / (1.0 + node.insulation);
            loss *= 0.1 + 0.9 * fluids;
            loss *= 0.85 + 0.15 * humidity_mod;
            loss *= 1.0 - 0.2 * weight;
            loss *= 1.0 + 0.2 * fitness;
            node.heat_delta -= loss;
        } else {
            let mut gain = METABOLIC_DEFAULT * node.secondary.abs() * surface;
            gain *= 0.1 + 0.9 * energy;
            gain *= 1.0 + 0.2 * weight;
            gain *= 1.0 + 0.2 * fitness;
            node.heat_delta += gain;
        }
        total += node.heat_delta;
    }

    let old_core = state.nodes[CORE].temperature;
    state.core_heat_delta = (total + state.metabolic_rate_real) * (0.00025 * env.multiplier);
    if state.core_heat_delta < 0.0 && old_core > state.setpoint {
        state.core_heat_delta *= 1.0 + (old_core - state.setpoint) / 2.0;
    } else if state.core_heat_delta >= 0.0 && old_core < state.setpoint {
        state.core_heat_delta *= 1.0 + (state.setpoint - old_core) / 4.0;
    }
    let mut core = (old_core + state.core_heat_delta).clamp(20.0, 42.0);
    if (prior_temperature - core).abs() > 0.001 {
        core += (prior_temperature - core) * 0.5;
    }
    state.nodes[CORE].temperature = core;
    stats[TEMPERATURE] = core.clamp(20.0, 40.0);
    let body_delta = core - state.setpoint;
    state.body_heat_delta = if body_delta >= 0.0 {
        body_delta
    } else if body_delta >= -1.0 {
        body_delta * 0.8
    } else {
        -0.8 - 0.2 * ((body_delta.abs().clamp(1.0, 11.0) - 1.0) / 10.0)
    }
    .clamp(-1.0, 1.0);

    for (index, ((_, distance, _), node)) in PARTS.into_iter().zip(&mut state.nodes).enumerate() {
        let cold = state.body_heat_delta < 0.0;
        let bend = if cold { distance } else { 1.0 - distance };
        node.primary = (state.body_heat_delta * (1.0 + bend)).clamp(-1.0, 1.0);
        node.secondary = node.primary * node.primary.abs() * node.primary.abs();
        let mut skin_min = core - 20.0;
        let opposite_distance = 0.4 + 0.6 * (1.0 - distance);
        if skin_min < env.air {
            if env.air < 33.0 {
                skin_min = env.air;
            } else {
                skin_min = (33.0 + 4.0 * ((env.air - 33.0) / 6.0) * opposite_distance)
                    .clamp(33.0, env.air);
                if skin_min > core {
                    skin_min = core - 0.25;
                }
            }
        }
        let insulation = 1.0 + node.insulation;
        let default_skin = core - 4.0;
        let target = if node.primary < 0.0 {
            default_skin - 12.0 * (0.4 + 0.6 * distance) / insulation
        } else {
            let rise = 4.0 * opposite_distance * (insulation * 0.5 * opposite_distance).max(1.0);
            (default_skin + rise).min(core)
        };
        let target = default_skin + (target - default_skin) * node.primary.abs();
        let skin_target = if target < skin_min {
            skin_min
        } else {
            target.min(core)
        };
        let skin_delta = skin_target - node.skin;
        let mut response = 0.0025 * env.multiplier;
        if (skin_delta < 0.0 && node.skin > 33.0) || (skin_delta > 0.0 && node.skin < 33.0) {
            response *= 3.0;
        }
        node.skin += skin_delta * response.min(1.0);
        if index != CORE {
            node.temperature = if node.skin >= core {
                core
            } else {
                node.skin + (core - node.skin) * 0.5
            };
        }
    }
    illness::update_injury(state, env, prior);
    condition.body.cold_damage_stage = state.damage;
    wetness(condition, state, env, layers);
    illness::update_cold(condition, state, env, prior, was_wet);
}

fn cold_level(temperature: f32, intoxication: f32) -> usize {
    if temperature < 25.0 {
        4
    } else if temperature < 30.0 {
        3
    } else if temperature < 35.0 && intoxication <= 70.0 {
        2
    } else if temperature < 36.5 && intoxication <= 30.0 {
        1
    } else {
        0
    }
}

fn wetness(condition: &mut Condition, state: &ThermalState, env: Exposure, layers: &mut [Layer]) {
    let windshield_rain = env
        .rain
        .zip(env.broken_windshield_speed)
        .map(|(rain, speed)| rain * rain * (speed / 50.0))
        .filter(|intensity| *intensity >= 0.1)
        .map_or(0.0, |intensity| intensity.min(1.0));
    let (outer_increase, outer_decrease) = if let Some(rain) = env.rain.filter(|_| !env.sheltered) {
        (if rain >= 0.1 { rain } else { 0.0 }, 0.0)
    } else {
        let drying = 0.1 + ((env.air - 5.0) / 10.0).max(0.0);
        (windshield_rain, (drying - 3.0 * windshield_rain).max(0.0))
    };
    let increase = 0.015 * env.multiplier;
    let decrease = 0.01 * env.multiplier;
    for layer in &mut *layers {
        if layer.break_when_wet && layer.wetness >= 100.0 {
            layer.broken = true;
        }
        if layer.no_blood_coverage {
            layer.wetness = 0.0;
        }
    }

    let mut perspiring = [0; BODY_PART_COUNT];
    for (index, (_, distance, _)) in PARTS.into_iter().enumerate() {
        let node = &state.nodes[index];
        let part = &mut condition.body.parts[index];
        let sweat = node.secondary.clamp(0.0, 1.0);
        let sweat = sweat * sweat * (0.2 + 0.8 * (1.0 - distance));
        let mut delta = if sweat > 0.1 {
            sweat * increase
        } else if outer_increase == 0.0 {
            let warmth = (node.skin - 20.0) / 22.0;
            -(warmth * warmth) * decrease
        } else {
            0.0
        };
        if delta == 0.0 {
            continue;
        }
        let wetting = delta > 0.0;
        perspiring[index] = usize::from(wetting);
        part.wetness = (part.wetness + delta).clamp(0.0, 100.0);
        if (wetting && part.wetness < 25.0) || (!wetting && part.wetness > 50.0) {
            continue;
        }
        if wetting {
            delta *= 0.4 + 0.6 * ((env.air + 10.0).clamp(0.0, 20.0) / 20.0);
        }
        let mut attenuate = false;
        for layer in layers
            .iter_mut()
            .filter(|layer| !layer.broken && layer.covers(index))
        {
            if wetting {
                perspiring[index] += 1;
            }
            if layer.has_hole(index)
                || (wetting && layer.wetness >= 100.0)
                || (!wetting && layer.wetness <= 0.0)
            {
                attenuate = true;
                continue;
            }
            let mut amount = delta;
            if wetting {
                let pass = (1.0 - layer.water_resistance).max(0.0);
                if pass == 0.0 {
                    perspiring[index] -= 1;
                    break;
                }
                amount *= pass;
            }
            if attenuate {
                amount /= 2.0
            }
            layer.wetness = (layer.wetness + amount).clamp(0.0, 100.0);
            break;
        }
    }

    let outer_delta = if outer_increase > 0.0 {
        outer_increase * increase
    } else {
        -outer_decrease * decrease
    };
    for (index, (_, _, umbrella)) in PARTS.into_iter().enumerate() {
        let max = if env.umbrella {
            100.0 * umbrella
        } else {
            100.0
        };
        let mut layer_count = layers
            .iter()
            .filter(|layer| !layer.broken && layer.covers(index))
            .count();
        let mut skipped = false;
        let mut dry_before = false;
        let mut divider = 2.0;
        for layer in layers
            .iter_mut()
            .rev()
            .filter(|layer| !layer.broken && layer.covers(index))
        {
            let part_count = 1 + layer_count;
            layer_count -= 1;
            if layer.has_hole(index) || (outer_delta > 0.0 && layer.wetness >= 100.0) {
                skipped = true;
                continue;
            }
            if outer_delta < 0.0 && layer.wetness <= 0.0 {
                dry_before = true;
                continue;
            }
            let mut delta = outer_delta;
            if outer_delta > 0.0 {
                let pass = (1.0 - layer.water_resistance).max(0.0);
                if pass == 0.0 {
                    break;
                }
                delta *= pass;
            }
            delta /= layer.rain_covered_parts.max(1) as f32;
            if skipped || dry_before {
                delta /= divider
            }
            if (outer_delta < 0.0 && part_count > perspiring[index])
                || (outer_delta > 0.0 && layer.wetness <= max)
            {
                layer.wetness = (layer.wetness + delta).clamp(0.0, 100.0);
            }
            if outer_delta > 0.0 {
                break;
            }
            if dry_before {
                divider *= 2.0
            }
        }
        let part = &mut condition.body.parts[index];
        let bottom = layers
            .iter()
            .find(|layer| !layer.broken && layer.covers(index));
        if let Some(layer) = bottom {
            if perspiring[index] == 0
                && ((outer_delta > 0.0 && layer.wetness >= 50.0 && part.wetness <= max)
                    || (outer_delta < 0.0 && layer.wetness <= 50.0))
            {
                part.wetness = (part.wetness + outer_delta / 2.0).clamp(0.0, 100.0);
            }
        } else if (outer_delta < 0.0 && perspiring[index] == 0) || part.wetness <= max {
            part.wetness = (part.wetness + outer_delta).clamp(0.0, 100.0);
        }
    }

    let average = condition
        .body
        .parts
        .iter()
        .map(|part| part.wetness)
        .sum::<f32>()
        / BODY_PART_COUNT as f32;
    let wetness = average + (condition.stats[WETNESS] - average) * 0.1;
    condition.stats[WETNESS] = wetness.clamp(0.0, 100.0);
    for part in &mut condition.body.parts {
        part.wetness = condition.stats[WETNESS];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advance(
        condition: &mut Condition,
        elapsed_ms: u64,
        exposure: Exposure,
        layers: &mut [Layer],
    ) {
        advance_active(condition, elapsed_ms, exposure, layers, |_, _, _| {});
    }

    #[test]
    fn moodle_thresholds_and_temperature_modifiers_follow_stock() {
        let mut condition = Condition::default();
        for (temp, cold, heat, movement) in [
            (36.5, 0, 0, 1.0),
            (35.0, 1, 0, 1.0),
            (34.9, 2, 0, 0.66),
            (29.9, 3, 0, 0.33),
            (24.9, 4, 0, 0.0),
            (37.5, 0, 0, 1.0),
            (39.0, 0, 1, 1.0),
            (40.0, 0, 2, 0.66),
            (41.01, 0, 4, 0.0),
        ] {
            condition.stats[TEMPERATURE] = temp;
            let levels = TemperatureLevels::from_condition(&condition);
            assert_eq!(levels, TemperatureLevels { cold, heat });
            assert_eq!(levels.movement(), movement);
            assert_eq!(levels.exertion(), if heat == 4 { 2.0 } else { 1.0 });
        }
        condition.stats[TEMPERATURE] = 34.9;
        condition.stats[INTOXICATION] = 70.01;
        assert_eq!(TemperatureLevels::from_condition(&condition).cold, 0);
        condition.stats[TEMPERATURE] = 29.9;
        assert_eq!(TemperatureLevels::from_condition(&condition).cold, 3);
    }

    #[test]
    fn stock_needs_and_timed_action_modifiers_use_surface_and_cold_hands() {
        let mut state = ThermalState::default();
        assert_eq!(needs(Some(&state)), Needs::default());
        assert_eq!(action_time_modifier(Some(&state)), 1.0);
        for node in &mut state.nodes {
            node.primary = 1.0;
            node.secondary = 1.0;
        }
        let warm = needs(Some(&state));
        assert!((warm.fluids - 5.0).abs() < 1e-5);
        assert_eq!(warm.energy, 1.0);
        assert!((warm.fatigue - 3.0).abs() < 1e-5);
        for node in &mut state.nodes {
            node.primary = -1.0;
            node.secondary = -1.0;
            node.skin = 20.0;
        }
        let cold = needs(Some(&state));
        assert_eq!(cold.fluids, 1.0);
        assert!((cold.energy - 1.15).abs() < 1e-5);
        assert!((cold.fatigue - 2.0).abs() < 1e-5);
        assert!((action_time_modifier(Some(&state)) - 1.006375).abs() < 1e-6);
        state.nodes[CORE].skin = -10.0;
        assert!((action_time_modifier(Some(&state)) - 1.006375).abs() < 1e-6);
    }

    fn outdoors(air: f32, wind: f32, rain: Option<f32>) -> Exposure {
        Weather {
            air,
            wind,
            rain,
            humidity: 0.4,
            daylight: 0.5,
        }
        .exposure(Enclosure {
            known_square: true,
            ..Enclosure::default()
        })
    }

    #[test]
    fn fast_forward_scales_wetness_without_multiplying_body_callbacks() {
        let mut patient = Condition::default();
        let mut env = outdoors(23.0, 0.25, Some(0.8));
        env.world_seconds_per_step = 192.0;
        env.multiplier *= 120.0;
        let mut calls = Vec::new();
        advance_active(&mut patient, 100, env, &mut [], |_, _, seconds| calls.push(seconds));
        assert_eq!(calls, [192.0]);
        assert!((patient.stats[WETNESS] - 6.2208).abs() < 0.001);
        advance(&mut patient, 1_900, env, &mut []);
        assert!((patient.stats[WETNESS] - 100.0).abs() < 0.01);
        env.rain = None;
        advance(&mut patient, 2_000, env, &mut []);
        assert!(patient.stats[WETNESS] < 0.01);
    }

    #[test]
    fn neutral_heat_balance_and_chunked_elapsed_time_preserve_the_stock_core() {
        let mut neutral = Condition::default();
        advance(&mut neutral, 100, outdoors(28.0, 0.0, None), &mut []);
        assert_eq!(neutral.stats[TEMPERATURE], 37.0);
        let settled = neutral.body.thermal.unwrap();
        assert!(settled.core_heat_delta.abs() < 1.0e-6);
        assert_eq!(settled.nodes[0].skin, 33.0);

        let env = outdoors(-5.0, 0.4, Some(0.6));
        let mut whole = Condition::default();
        let mut split = whole.clone();
        advance(&mut whole, 317, env, &mut []);
        for millis in [47, 122, 148] {
            advance(&mut split, millis, env, &mut []);
        }
        assert_eq!(split, whole);
        let state = whole.body.thermal.as_ref().unwrap();
        assert_eq!(state.remainder_ms, 17);
        assert!(whole.stats[TEMPERATURE] < 37.0);
        assert!(state.nodes[0].skin < state.nodes[CORE].skin);
    }

    #[test]
    fn roof_shelter_retains_wind_and_liquid_rain_uses_the_stock_threshold() {
        let weather = Weather {
            air: 10.0,
            wind: 0.5,
            rain: Some(0.1),
            humidity: 0.6,
            daylight: 0.5,
        };
        let exposed = weather.exposure(Enclosure {
            known_square: true,
            ..Enclosure::default()
        });
        let roof = weather.exposure(Enclosure {
            known_square: true,
            roof: true,
            ..Enclosure::default()
        });
        let room = weather.exposure(Enclosure {
            known_square: true,
            room: true,
            ..Enclosure::default()
        });
        let powered = weather.exposure(Enclosure {
            known_square: true,
            room: true,
            hydro: true,
            ..Enclosure::default()
        });
        assert_eq!(exposed.air_with_wind, roof.air_with_wind);
        assert!(exposed.air_with_wind < 10.0);
        assert_eq!((room.air, room.air_with_wind), (16.0, 16.0));
        assert_eq!(powered.air, 22.0);
        let mut bare = Condition::default();
        let mut sheltered = bare.clone();
        advance(&mut bare, 100, exposed, &mut []);
        advance(&mut sheltered, 100, roof, &mut []);
        assert!((bare.stats[WETNESS] - 0.00648).abs() < 1.0e-6);
        assert_eq!(sheltered.stats[WETNESS], 0.0);
        let mut mist = Condition::default();
        advance(
            &mut mist,
            100,
            Exposure {
                rain: Some(0.099),
                ..exposed
            },
            &mut [],
        );
        assert_eq!(mist.stats[WETNESS], 0.0);
    }

    #[test]
    fn a_roofed_seat_blocks_rain_except_through_a_destroyed_moving_windshield() {
        let weather = Weather {
            air: 10.0,
            wind: 0.5,
            rain: Some(0.5),
            humidity: 0.6,
            daylight: 0.5,
        };
        let seat = weather.exposure(Enclosure {
            known_square: true,
            roof: true,
            vehicle: true,
            ..Enclosure::default()
        });
        assert_eq!((seat.air, seat.air_with_wind), (16.0, 16.0));
        for (speed, sheltered, expected) in [
            (None, true, 0.0),
            (Some(0.0), true, 0.0),
            (Some(-50.0), true, 0.0),
            (Some(19.0), true, 0.0),
            (Some(50.0), true, 0.0162),
            (Some(250.0), true, 0.0648),
            (Some(250.0), false, 0.0324),
        ] {
            let mut body = Condition::default();
            advance(
                &mut body,
                100,
                Exposure {
                    sheltered,
                    broken_windshield_speed: speed,
                    ..seat
                },
                &mut [],
            );
            assert!((body.stats[WETNESS] - expected).abs() < 1.0e-6);
        }
    }

    #[test]
    fn holes_keep_layer_bonus_but_pass_rain_to_the_inner_layer() {
        let cover = 1 << CORE;
        let layer = Layer {
            covered: cover,
            rain_covered_parts: 1,
            holes: 0,
            insulation: 0.5,
            wind_resistance: 0.5,
            water_resistance: 0.25,
            condition: 1.0,
            wetness: 0.0,
            head_fallback: false,
            no_blood_coverage: false,
            break_when_wet: false,
            broken: false,
        };
        let mut layers = [
            layer.clone(),
            Layer {
                holes: cover,
                ..layer
            },
        ];
        let mut body = Condition::default();
        advance(&mut body, 100, outdoors(10.0, 0.5, Some(1.0)), &mut layers);
        let torso = body.body.thermal.unwrap().nodes[CORE];
        assert!((torso.insulation - 1.1625).abs() < 1.0e-6);
        assert!((torso.wind_resistance - 0.725).abs() < 1.0e-6);
        assert!((layers[0].wetness - 0.027).abs() < 1.0e-6);
        assert_eq!(layers[1].wetness, 0.0);
    }

    #[test]
    fn thermal_rain_divisor_includes_coverage_without_a_thermal_node() {
        let mut body = Condition::default();
        let mut layers = [Layer {
            covered: 1 << CORE,
            rain_covered_parts: 2,
            holes: 0,
            insulation: 0.0,
            wind_resistance: 0.0,
            water_resistance: 0.0,
            condition: 1.0,
            wetness: 0.0,
            head_fallback: false,
            no_blood_coverage: false,
            break_when_wet: false,
            broken: false,
        }];
        advance(&mut body, 100, outdoors(10.0, 0.5, Some(1.0)), &mut layers);
        assert!((layers[0].wetness - 0.036).abs() < 1.0e-6);
    }

    #[test]
    fn stock_temperature_stat_stops_at_forty_even_with_hotter_raw_core() {
        let mut condition = Condition::default();
        condition.stats[TEMPERATURE] = 40.0;
        condition.body.cold_damage_stage = 0.02;
        initialize(&mut condition);
        condition.body.thermal.as_mut().unwrap().nodes[CORE].temperature = 41.0;
        let hot = Exposure {
            world_seconds_per_step: 1.1,
            ..outdoors(65.0, 0.0, None)
        };
        advance(&mut condition, 100, hot, &mut []);
        assert_eq!(condition.stats[TEMPERATURE], 40.0);
        assert_eq!(TemperatureLevels::from_condition(&condition).heat, 2);
        assert!((condition.body.cold_damage_stage - (0.02 - 0.011_111_111)).abs() < 1e-6);
        let core = condition.body.thermal.unwrap().nodes[CORE].temperature;
        assert!((40.0..42.0).contains(&core));
    }
}
