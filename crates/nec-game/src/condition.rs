use crate::body_damage::{BodyHealth, Part};
use crate::loot::Rng;
use nec_proto::health::{
    BodyPart, Condition, DISCOMFORT, ENDURANCE, FATIGUE, FOOD_SICKNESS, HUNGER, INTOXICATION,
    NICOTINE_WITHDRAWAL, NICOTINE_WITHDRAWAL_MAX, PAIN, PANIC, POISON, SICKNESS, STRESS, THIRST,
    UNHAPPINESS, WETNESS, ZOMBIE_FEVER, ZOMBIE_INFECTION,
};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Rules {
    pub pvp: bool,
    pub safety: bool,
    pub pause_empty: bool,
    pub sleep_allowed: bool,
    pub sleep_needed: bool,
    pub pvp_melee: f32,
    pub pvp_firearm: f32,
    pub equipped_carry_multiplier: f32,
    rates: StatRates,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            pvp: true,
            safety: true,
            pause_empty: true,
            sleep_allowed: false,
            sleep_needed: false,
            pvp_melee: 30.0,
            pvp_firearm: 50.0,
            equipped_carry_multiplier: 0.3,
            rates: StatRates::default(),
        }
    }
}

impl Rules {
    pub fn climb_endurance_cost(&self, duration: f32) -> f32 {
        self.rates.running * duration
    }

    pub fn load(media: &Path) -> Self {
        let mut rules = Self::default();
        if let Ok(lua) = std::fs::read_to_string(media.join("lua/shared/defines.lua")) {
            rules.rates = StatRates::parse(&lua);
            if let Some(rate) = lua.lines().find_map(|line| {
                let (key, value) = line.split("--").next()?.split_once('=')?;
                (key.trim() == "EquippedOrWornEncumbranceMultiplier")
                    .then(|| numeric(value.trim().trim_end_matches(',')))?
            }) {
                rules.equipped_carry_multiplier = rate;
            }
        }
        rules
    }

    pub fn reload_defines(&mut self, media: &Path) {
        let fresh = Self::load(media);
        self.rates = fresh.rates;
        self.equipped_carry_multiplier = fresh.equipped_carry_multiplier;
    }

    pub fn apply_server_options(&mut self, ini: &str) {
        for (key, value) in ini
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.trim(), value.trim()))
        {
            match key {
                "PVP" => self.pvp = value.parse().unwrap_or(self.pvp),
                "SafetySystem" => self.safety = value.parse().unwrap_or(self.safety),
                "PauseEmpty" => self.pause_empty = value.parse().unwrap_or(self.pause_empty),
                "SleepAllowed" => self.sleep_allowed = value.parse().unwrap_or(self.sleep_allowed),
                "SleepNeeded" => self.sleep_needed = value.parse().unwrap_or(self.sleep_needed),
                "PVPMeleeDamageModifier" => {
                    self.pvp_melee = numeric(value).unwrap_or(self.pvp_melee)
                }
                "PVPFirearmDamageModifier" => {
                    self.pvp_firearm = numeric(value).unwrap_or(self.pvp_firearm)
                }
                _ => {}
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct StatRates {
    thirst: f32,
    hunger: f32,
    sleeping_thirst: f32,
    sleeping_hunger: f32,
    exercise_hunger: f32,
    well_fed_hunger: f32,
    fatigue: f32,
    stress: f32,
    stress_from_discomfort: f32,
    stress_from_bite_or_scratch: Option<f32>,
    vehicle_discomfort: f32,
    endurance: f32,
    running: f32,
    sprinting: f32,
    food_sickness: f32,
    corpse_filter_drain: f32,
    poison: f32,
}

impl StatRates {
    fn parse(lua: &str) -> Self {
        let mut rates = Self {
            endurance: 0.0000930 / 3.0,
            running: 0.0000520,
            sprinting: 0.0004550,
            sleeping_thirst: 0.000001,
            sleeping_hunger: 0.000001,
            stress_from_discomfort: 0.000_000_13,
            vehicle_discomfort: 0.25,
            corpse_filter_drain: 0.3,
            ..Self::default()
        };
        for line in lua.lines() {
            let Some((key, value)) = line
                .split("--")
                .next()
                .and_then(|line| line.split_once('='))
            else {
                continue;
            };
            let Some(rate) = numeric(value.trim().trim_end_matches(',')) else {
                continue;
            };
            match key.trim() {
                "ThirstIncrease" => rates.thirst = rate,
                "HungerIncrease" => rates.hunger = rate,
                "ThirstSleepingIncrease" => rates.sleeping_thirst = rate,
                "HungerIncreaseWhenExercise" => rates.exercise_hunger = rate,
                "HungerIncreaseWhileAsleep" => rates.sleeping_hunger = rate,
                "HungerIncreaseWhenWellFed" => rates.well_fed_hunger = rate,
                "FatigueIncrease" => rates.fatigue = rate,
                "StressDecrease" => rates.stress = rate,
                "StressFromDiscomfort" => rates.stress_from_discomfort = rate,
                "StressFromBiteOrScratch" => rates.stress_from_bite_or_scratch = Some(rate),
                "VehicleDiscomfortWhenOverEncumbered" => rates.vehicle_discomfort = rate,
                "ImobileEnduranceIncrease" => rates.endurance = rate,
                "RunningEnduranceReduce" => rates.running = rate,
                "SprintingEnduranceReduce" => rates.sprinting = rate,
                "FoodSicknessDecrease" => rates.food_sickness = rate,
                "CorpseSicknessFilterDrainMultiplier" => rates.corpse_filter_drain = rate,
                "PoisonLevelDecrease" => rates.poison = rate,
                _ => {}
            }
        }
        rates
    }
}

fn numeric(value: &str) -> Option<f32> {
    let number = if let Some((left, right)) = value.split_once('*') {
        numeric(left)? * numeric(right)?
    } else if let Some((left, right)) = value.split_once('/') {
        numeric(left)? / numeric(right)?
    } else {
        value.trim().parse().ok()?
    };
    (number.is_finite() && number >= 0.0).then_some(number)
}

#[derive(Debug, Default, Clone, Copy)]
pub enum Activity {
    #[default]
    Rest,
    Walk,
    Run,
    Sprint,
    Seated,
    Asleep,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Exertion {
    pub activity: Activity,
    pub load: u8,
    pub sneaking: bool,
    pub god_mode: bool,
    pub unlimited_endurance: bool,
    pub body_updates: u64,
    /// GameTime multiplier for one dedicated update, independent of packet cadence.
    pub single_update_multiplier: f32,
    pub in_vehicle: bool,
    pub clothing_discomfort: f32,
    pub dragging_corpse: bool,
    pub corpse_sickness_rate: f32,
    pub newly_visible_zombies: u32,
    pub wound_clothing: WoundClothing,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WoundClothing {
    pub dirty: u32,
    pub bloody: u32,
}

pub fn endurance_level(value: f32) -> u8 {
    [0.75, 0.5, 0.25, 0.1]
        .into_iter()
        .take_while(|&threshold| value <= threshold)
        .count() as u8
}

pub fn load_level(weight: f32, capacity: i32) -> u8 {
    let ratio = weight / capacity as f32;
    if ratio >= 1.75 {
        4
    } else if ratio >= 1.5 {
        3
    } else if ratio >= 1.25 {
        2
    } else {
        u8::from(ratio > 1.0)
    }
}

fn rising_level(value: f32, thresholds: [f32; 4]) -> u8 {
    thresholds
        .into_iter()
        .take_while(|&threshold| value > threshold)
        .count() as u8
}

fn needs_levels(condition: &Condition) -> (u8, u8) {
    (
        rising_level(condition.stats[HUNGER], [0.15, 0.25, 0.45, 0.70]),
        rising_level(condition.stats[THIRST], [0.12, 0.25, 0.70, 0.84]),
    )
}

fn sickness_level(condition: &Condition) -> u8 {
    let percent = |stat: usize| condition.stats[stat].clamp(0.0, 100.0);
    let apparent_infection = percent(FOOD_SICKNESS)
        .max(percent(ZOMBIE_FEVER))
        .max(percent(ZOMBIE_INFECTION));
    let sickness = condition.stats[SICKNESS].clamp(0.0, 1.0);
    rising_level(
        apparent_infection / 100.0 + sickness,
        [0.25, 0.50, 0.75, 0.90],
    )
}

fn bleeding_level(condition: &Condition) -> u8 {
    let parts = &condition.body.parts;
    if parts[Part::Neck as usize].bleeding {
        4
    } else {
        parts.iter().filter(|wound| wound.bleeding).count().min(4) as u8
    }
}

pub fn carry_capacity(body: &BodyHealth) -> i32 {
    let condition = &body.condition;
    let strength = nec_proto::health::perk_level(condition.strength_xp, true);
    let modifier = [
        0.8f32, 0.9, 1.07, 1.24, 1.41, 1.58, 1.75, 1.92, 2.09, 2.26, 2.5,
    ];
    let delta = [
        ("strong", 1.5),
        ("weak", 0.75),
        ("feeble", 0.9),
        ("stout", 1.25),
    ]
    .into_iter()
    .find(|&(name, _)| has_trait(condition, name))
    .map_or(1.0, |(_, delta)| delta);
    let (hunger, thirst) = needs_levels(condition);
    let need_reduction = |level: u8| i32::from(level.saturating_sub(1).min(2));
    let sickness = sickness_level(condition);
    let bleeding = bleeding_level(condition);
    let injured = rising_level(100.0 - body.overall(), [20.0, 40.0, 60.0, 75.0]);
    let reduction = need_reduction(hunger)
        + need_reduction(thirst)
        + i32::from(sickness.saturating_sub(1))
        + i32::from(bleeding >= 2)
        + i32::from(injured.saturating_sub(1));
    let weight = (8.0 * modifier[usize::from(strength)]) as i32;
    ((weight - reduction).max(0) as f32 * delta) as i32
}

// Stock dedicated runs its ordinary body update at 10 Hz. GameTime scales
// the 60 FPS reference by 0.8, giving that update a nominal multiplier of 4.8.
pub const REFERENCE_BODY_UPDATES_PER_SECOND: u64 = 10;
pub const REFERENCE_UPDATE_MULTIPLIER: f32 = 4.8;
// Legacy needs timers use 24 units per second. Stock body-part and status
// progression uses the full 48 units per second at ordinary speed.
const STATUS_TIME_SCALE: f32 = 2.0;
const SEVERE_MOODLE_DAMAGE: f32 = 0.0165;

#[derive(Debug, Clone, Copy)]
pub struct LoadInjury {
    damage: f32,
    stiffness: f32,
}

impl LoadInjury {
    pub fn new(level: u8, multiplier: f32, strain_factor: f64) -> Self {
        debug_assert!(matches!(level, 3 | 4));
        let damage = SEVERE_MOODLE_DAMAGE / (f32::from(5 - level) / 10.0) * multiplier;
        let stiffness = (f64::from(damage / 2.0 * 2.5) * strain_factor) as f32;
        Self { damage, stiffness }
    }

    pub fn apply(self, body: &mut BodyHealth) {
        body.reduce_general_health(self.damage);
        if self.stiffness > 0.0 {
            for part in [Part::TorsoUpper, Part::TorsoLower] {
                let wound = body.part_mut(part);
                wound.stiffness = (wound.stiffness + self.stiffness).clamp(0.0, 100.0);
            }
        }
    }
}

fn endurance_change(
    condition: &Condition,
    multiplier: f32,
    sandbox: &crate::population::Sandbox,
    rates: &StatRates,
    exertion: Exertion,
) -> f32 {
    let fitness = usize::from(nec_proto::health::perk_level(condition.fitness_xp, true));
    let pacing = [0.9, 0.8, 0.75, 0.7, 0.65, 0.6, 0.57, 0.53, 0.49, 0.46, 0.43][fitness];
    let recovery = [0.7, 0.8, 0.9, 1.0, 1.1, 1.2, 1.3, 1.4, 1.5, 1.55, 1.6][fitness];
    let regen = [1.8, 1.3, 1.0, 0.7, 0.4][usize::from(sandbox.endurance_regen.clamp(1, 5) - 1)];
    let fatigue = condition.stats[FATIGUE];
    let rest = rates.endurance * regen * recovery * multiplier;
    let sneak = if exertion.sneaking { 1.5 } else { 1.0 };
    let trait_factor = if has_trait(condition, "athletic") {
        0.8
    } else if has_trait(condition, "overweight") {
        2.9
    } else {
        1.4
    };
    let asthma = if has_trait(condition, "asthmatic") {
        1.0
    } else {
        0.7
    };
    let load = usize::from(exertion.load);
    let heat = crate::thermal::TemperatureLevels::from_condition(condition).exertion();
    // IsoPlayer.updateEndurance charges a moving drag at sprint rate,
    // then checks the actual walking gait independently.
    let active_drain = |rate: f32| {
        let weight = [1.0, 1.5, 1.9, 2.3, 2.8][load];
        rate * (trait_factor * 2.3 * pacing * heat) * 0.5 * asthma * multiplier * sneak * weight
    };
    let walking = || {
        if endurance_level(condition.stats[ENDURANCE]) >= 2 {
            -rates.running / 7.0 * sneak * exertion.body_updates as f32
        } else if load <= 1 {
            rest * 0.25 * (1.0 - fatigue)
        } else {
            0.0
        }
    };
    match exertion.activity {
        Activity::Run if !exertion.dragging_corpse => -active_drain(rates.running),
        Activity::Run | Activity::Sprint => -active_drain(rates.sprinting),
        Activity::Walk if exertion.dragging_corpse => walking() - active_drain(rates.sprinting),
        Activity::Walk => {
            let load_drain = match load {
                3 => 1.9,
                4 => 2.3,
                _ => 0.0,
            };
            let heavy = -rates.running
                * (trait_factor * 3.0 * pacing * heat)
                * 0.5
                * asthma
                * multiplier
                * sneak
                * load_drain
                / 2.0;
            heavy + walking()
        }
        Activity::Asleep => {
            let idle = if load <= 1 && !exertion.in_vehicle {
                rest * (1.0 - 0.85 * fatigue)
            } else {
                0.0
            };
            idle + 2.0 * rest
        }
        Activity::Rest if load <= 1 => rest * (1.0 - 0.85 * fatigue),
        Activity::Seated => rest * 5.0 * (1.0 - 0.8 * fatigue),
        Activity::Rest => 0.0,
    }
}

fn sleeping_fatigue(condition: &Condition, hours: f64) -> f32 {
    let mut recovery = if has_trait(condition, "needslesssleep") {
        1.0 / 0.75
    } else if has_trait(condition, "needsmoresleep") {
        1.0 / 1.18
    } else {
        1.0
    };
    if has_trait(condition, "insomniac") {
        recovery *= 0.5;
    }
    if has_trait(condition, "nightowl") {
        recovery *= 1.4;
    }
    // Dedicated motion carries neither bed quality nor a fall-asleep delay.
    let fatigue = f64::from(condition.stats[FATIGUE]);
    let threshold = f64::from(0.3f32);
    let fast = 0.7 / 5.0 * recovery;
    let slow = 0.3 / 7.0 * recovery;
    let fast_hours = ((fatigue - threshold).max(0.0) / fast).min(hours);
    (fatigue - fast_hours * fast - (hours - fast_hours) * slow).max(0.0) as f32
}

// IsoGameCharacter.updateThirst and the awake hunger update use
// GameTime.getDeltaMinutesPerDay in addition to the tick multiplier.
fn progress_needs(
    condition: &mut Condition,
    multiplier: f32,
    sandbox: &crate::population::Sandbox,
    rates: &StatRates,
    well_fed: bool,
    activity: Activity,
    fluids: f64,
) {
    let asleep = matches!(activity, Activity::Asleep);
    let running = matches!(activity, Activity::Run | Activity::Sprint);
    let decrease = sandbox.stats_decrease_multiplier();
    let scale = f64::from(multiplier) * (30.0 / sandbox.minutes_per_day()) * decrease;
    let mut thirst_traits = 1.0;
    if has_trait(condition, "highthirst") {
        thirst_traits *= 2.0;
    }
    if has_trait(condition, "lowthirst") {
        thirst_traits *= 0.5;
    }
    // The local-player running thirst adjustment does not apply on dedicated.
    let thirst_rate = if asleep {
        f64::from(rates.sleeping_thirst)
    } else {
        f64::from(rates.thirst) * fluids
    };
    let thirst = thirst_rate * scale * thirst_traits;
    let hunger = if well_fed && !running {
        let factor = if asleep {
            f64::from(rates.sleeping_hunger) * decrease
        } else {
            1.0
        };
        f64::from(rates.well_fed_hunger) * factor * scale
    } else {
        let rate = if asleep {
            f64::from(rates.sleeping_hunger)
        } else if running {
            f64::from(rates.exercise_hunger) / if well_fed { 1.0 } else { 3.0 }
        } else {
            f64::from(rates.hunger)
        };
        let mut appetite = 1.0;
        if has_trait(condition, "heartyappetite") {
            appetite *= 1.5;
        }
        if has_trait(condition, "lighteater") {
            appetite *= 0.75;
        }
        // Integrate the remaining hunger deficit across variable server steps.
        (1.0 - f64::from(condition.stats[HUNGER])) * -(-rate * scale * appetite).exp_m1()
    };
    for (index, increase) in [(THIRST, thirst), (HUNGER, hunger)] {
        condition.stats[index] = (condition.stats[index] + increase as f32).clamp(0.0, 1.0);
    }
}

pub fn progress(
    body: &mut BodyHealth,
    hours: f64,
    multiplier: f32,
    sandbox: &crate::population::Sandbox,
    rules: &Rules,
    exertion: Exertion,
    rng: &mut Rng,
) {
    let condition = &mut body.condition;
    // Stock refreshes moodles before the body update changes the underlying stats.
    let (hunger, thirst) = needs_levels(condition);
    let sickness = sickness_level(condition);
    let severe_bleeding = bleeding_level(condition) == 4;
    let general_wound_infection = if sandbox.wound_infection_factor > 0.0
        && (sickness == 4 || condition.stats[POISON] > 0.0)
    {
        let total: f32 = condition
            .body
            .parts
            .iter()
            .filter(|part| part.infected_wound)
            .map(|part| part.wound_infection)
            .sum();
        Some((total * 10.0 * sandbox.wound_infection_factor).min(100.0))
    } else {
        None
    };
    let well_fed = condition.body.food_healing > 0.0;
    let asleep = matches!(exertion.activity, Activity::Asleep);
    condition.hours_survived += hours;
    let status_multiplier = multiplier * STATUS_TIME_SCALE;
    let body_multiplier = exertion.body_updates as f32 * REFERENCE_UPDATE_MULTIPLIER;
    let exercise_soreness = condition
        .fitness
        .muscles
        .iter()
        .any(|muscle| muscle.delay_ticks == 0 && muscle.amount > 0.0);
    let mut wound_pain_target = 0.0;
    let mut bleeding_loss = 0.0;
    for (part, wound) in Part::ALL.into_iter().zip(&mut condition.body.parts) {
        wound_pain_target += wound_pain(wound, sandbox.injury_severity) * part.pain_modifier();
        let antibiotics = &mut condition.reduce_infection_power;
        bleeding_loss += progress_wound(wound, part, status_multiplier, antibiotics, exertion, rng);
        if !exercise_soreness {
            // BodyPart.update uses GameTime.getMultiplier, including
            // server time speed and sleep fast-forward.
            decay(&mut wound.stiffness, 0.002 * status_multiplier);
        }
    }
    let rates = &rules.rates;
    // IsoGameCharacter.calculateStats resets BEFORE endurance and the awake update.
    // With sleep optional, only the last dedicated tick survives a batched step.
    let reset_fatigue = !rules.sleep_allowed || !rules.sleep_needed;
    if reset_fatigue {
        condition.stats[FATIGUE] = 0.0;
    }
    let endurance = endurance_change(condition, status_multiplier, sandbox, rates, exertion);
    let thermal = crate::thermal::needs(condition.body.thermal.as_ref());
    progress_needs(
        condition,
        status_multiplier,
        sandbox,
        rates,
        well_fed,
        exertion.activity,
        thermal.fluids,
    );
    if asleep {
        condition.medication[0] = [0.0; 2];
        condition.medication[1] = [0.0; 2];
    }
    // Stock BodyDamage.Update clears intoxication at 0.0042 per multiplier unit.
    decay(&mut condition.stats[INTOXICATION], 0.0042 * body_multiplier);
    if !asleep && !exertion.god_mode && has_trait(condition, "smoker") {
        let rate = rates.stress_from_bite_or_scratch.unwrap_or(0.00005) / 8.0;
        for _ in 0..exertion.body_updates {
            condition.smoke_timer =
                (condition.smoke_timer + 0.0001 * REFERENCE_UPDATE_MULTIPLIER).min(10.0);
            if condition.smoke_timer > 1.0 {
                let factor = (condition.smoke_timer / 10.0).floor() + 1.0;
                let withdrawal = &mut condition.stats[NICOTINE_WITHDRAWAL];
                *withdrawal =
                    (*withdrawal + rate * factor * REFERENCE_UPDATE_MULTIPLIER).min(NICOTINE_WITHDRAWAL_MAX);
            }
        }
    }
    progress_discomfort(condition, multiplier, sandbox, rates, exertion);
    let stats = &mut condition.stats;
    // IsoGameCharacter.calculateStats resets this stat independently of
    // God Mode. Do not suppress the rest of the activity's effects.
    stats[ENDURANCE] = if exertion.unlimited_endurance {
        1.0
    } else {
        (stats[ENDURANCE] + endurance).clamp(0.0, 1.0)
    };
    if !asleep {
        stats[STRESS] = (stats[STRESS] - rates.stress * multiplier).clamp(0.0, 1.0);
    }
    let reduction = &mut condition.body.pain_reduction;
    let [pain_ticks, pain_delta] = &mut condition.medication[3];
    let thirty_fps_tick = REFERENCE_UPDATE_MULTIPLIER / 1.6;
    // Stock applies the weighted target before the wound timers change.
    for _ in 0..exertion.body_updates {
        let previous = stats[PAIN];
        if *pain_ticks > 0.0 {
            decay(&mut stats[PAIN], 0.023_333_333 * thirty_fps_tick);
            decay(pain_ticks, thirty_fps_tick);
        } else {
            *pain_delta = 0.0;
            let target = (wound_pain_target - *reduction).max(0.0);
            stats[PAIN] = if target > previous {
                (previous + (target - previous) / 500.0).min(100.0)
            } else {
                target
            };
        }
        decay(reduction, 0.005 * REFERENCE_UPDATE_MULTIPLIER);
        if stats[PAIN] == previous {
            decay(&mut stats[PAIN], 0.25 * thirty_fps_tick);
        }
    }
    decay(&mut condition.edible_remedy_timer, 0.015 * multiplier);
    let antidepressant_wait = condition.antidepressant_delay.clamp(0.0, multiplier);
    if condition.antidepressant_delay > 0.0 {
        condition.antidepressant_delay -= multiplier;
    }
    for (index, effect) in condition.medication[..3].iter_mut().enumerate() {
        let active_ticks = if index == 2 {
            multiplier - antidepressant_wait
        } else {
            multiplier
        };
        let active_ticks = active_ticks.min(effect[0]);
        if active_ticks <= 0.0 {
            if effect[0] <= 0.0 && index != 2 {
                effect[1] = 0.0;
            }
            continue;
        }
        decay(&mut effect[0], active_ticks);
        match index {
            0 => stats[FATIGUE] = (stats[FATIGUE] + effect[1] * active_ticks / 600.0).min(1.0),
            1 => decay(&mut stats[PANIC], 0.6 * active_ticks),
            2 => decay(&mut stats[UNHAPPINESS], 0.03 * active_ticks),
            _ => {}
        }
    }
    if exertion.body_updates > 0 {
        progress_panic(condition, exertion);
    }
    let stats = &mut condition.stats;
    if exertion.god_mode {
        condition.sleeping_pills = 0;
        condition.sleeping_pill_hours = 0.0;
    } else if condition.sleeping_pills > 0 {
        condition.sleeping_pill_hours += hours;
        while condition.sleeping_pill_hours > 2.0 {
            condition.sleeping_pill_hours -= 2.0;
            // Stock's dose setter restores the removed dose above 10 intoxication.
            if stats[INTOXICATION] <= 10.0 {
                condition.sleeping_pills -= 1;
                if condition.sleeping_pills == 0 {
                    condition.sleeping_pill_hours = 0.0;
                    break;
                }
            }
        }
    }
    condition.stats[FATIGUE] = if exertion.god_mode || (asleep && reset_fatigue) {
        0.0
    } else if asleep {
        sleeping_fatigue(condition, hours)
    } else {
        let endurance_factor = (1.0 - condition.stats[ENDURANCE]).max(0.3);
        let mut sleep_trait_factor = 1.0;
        if has_trait(condition, "needslesssleep") {
            sleep_trait_factor = 0.7;
        }
        if has_trait(condition, "needsmoresleep") {
            sleep_trait_factor = 1.3;
        }
        // Stock's sitting flag covers ground and furniture postures. Vehicle seats
        // share the activity classification for endurance, but not that flag.
        let posture_divisor =
            if matches!(exertion.activity, Activity::Seated) && !exertion.in_vehicle {
                1.5
            } else {
                1.0
            };
        let fatigue_multiplier = if reset_fatigue {
            exertion.single_update_multiplier
        } else {
            status_multiplier
        };
        let increase = (f64::from(rates.fatigue * fatigue_multiplier * endurance_factor)
            * sandbox.stats_decrease_multiplier()
            * (30.0 / sandbox.minutes_per_day())
            * sleep_trait_factor
            * thermal.fatigue
            / posture_divisor) as f32;
        // Tablet timers advance before calculateStats in the dedicated server.
        let prior = if reset_fatigue { 0.0 } else { condition.stats[FATIGUE] };
        (prior + increase).min(1.0)
    };
    let illness_damage = if exertion.god_mode {
        0.0
    } else {
        progress_illness(
            condition,
            rates,
            exertion.body_updates,
            general_wound_infection,
            exertion.corpse_sickness_rate,
        )
    };
    let bleeding_damage = if severe_bleeding {
        SEVERE_MOODLE_DAMAGE * body_multiplier
    } else {
        0.0
    };
    body.reduce_general_health(bleeding_loss);
    progress_needs_health(
        body,
        hunger,
        thirst,
        sickness,
        illness_damage + bleeding_damage,
        body_multiplier,
        exertion,
    );
    if exertion.god_mode {
        body.condition.restore_full_health();
    } else {
        progress_knox(body, sandbox.mortality, multiplier, rng);
        cap_thermal_health(body);
    }
}

fn progress_panic(condition: &mut Condition, exertion: Exertion) {
    if has_trait(condition, "desensitized") {
        condition.stats[PANIC] = 0.0;
        return;
    }
    let sightings = exertion.newly_visible_zombies;
    let mut recovery_updates = exertion.body_updates;
    if sightings > 0 {
        let count = if exertion.in_vehicle { sightings / 2 } else { sightings };
        let beta = condition.medication[1];
        let protection = if beta[0] > 0.0 { (1.0 - beta[1]).clamp(0.0, 1.0) } else { 1.0 };
        let cowardly = if has_trait(condition, "cowardly") { 2.0 } else { 1.0 };
        let brave = if has_trait(condition, "brave") { 0.3 } else { 1.0 };
        condition.stats[PANIC] =
            (condition.stats[PANIC] + 7.0 * count as f32 * protection * cowardly * brave).min(100.0);
        recovery_updates -= 1;
    }
    let months = (condition.hours_survived / (24.0 * 30.0)).floor().clamp(0.0, 5.0) as f32;
    let sleep_factor = if matches!(exertion.activity, Activity::Asleep) { 2.0 } else { 1.0 };
    let thirty_fps_multiplier = recovery_updates as f32 * REFERENCE_UPDATE_MULTIPLIER / 1.6;
    decay(
        &mut condition.stats[PANIC],
        0.06 * thirty_fps_multiplier * (1.0 + months) * sleep_factor,
    );
}

fn progress_illness(
    condition: &mut Condition,
    rates: &StatRates,
    body_updates: u64,
    wound_infection: Option<f32>,
    corpse_sickness_rate: f32,
) -> f32 {
    let infection = condition.stats[ZOMBIE_INFECTION];
    let wound_sickness = wound_infection.is_some_and(|level| level > infection);
    let mut damage = 0.0;
    for update in 0..body_updates {
        let poison = condition.stats[POISON];
        if poison == 0.0
            && condition.stats[FOOD_SICKNESS] == 0.0
            && !wound_sickness
            && corpse_sickness_rate == 0.0
        {
            break;
        }
        let sick = sickness_level(condition);
        let stats = &mut condition.stats;
        let step = REFERENCE_UPDATE_MULTIPLIER;
        if corpse_sickness_rate > 0.0 {
            stats[FOOD_SICKNESS] = (stats[FOOD_SICKNESS] + corpse_sickness_rate * step).min(100.0);
        } else if poison == 0.0 {
            decay(&mut stats[FOOD_SICKNESS], rates.food_sickness * step);
        }
        if poison > 0.0 {
            if poison > 10.0 && sick >= 1 {
                damage += 0.0035 * (poison / 10.0).min(3.0) * step;
            }
            let food_timer = condition.body.food_healing - update as f32 * step;
            let fed = [0.0, 1600.0, 3200.0, 4800.0]
                .into_iter()
                .take_while(|&threshold| food_timer > threshold)
                .count() as f32;
            decay(&mut stats[POISON], rates.poison * step + 0.00015 * fed);
            let growth = (2.0 + (stats[POISON] / 10.0).round()) * 0.001 * step;
            stats[FOOD_SICKNESS] = (stats[FOOD_SICKNESS] + growth).min(100.0);
        }
        if sick == 4 && (stats[FOOD_SICKNESS] > infection || wound_sickness) {
            damage += SEVERE_MOODLE_DAMAGE * step;
        }
    }
    damage
}

pub const MAX_CORPSE_SICKNESS_COUNT: usize = 25;

impl Rules {
    pub fn corpse_sickness_rate(&self, count: usize, impact: u8) -> f32 {
        let multiplier = match impact {
            1 => 0.0,
            2 => 0.01,
            4 => 0.11,
            5 => 1.0,
            _ => 0.07,
        };
        let excess = count.min(MAX_CORPSE_SICKNESS_COUNT).saturating_sub(5) as f32;
        self.rates.food_sickness * multiplier * excess
    }

    pub fn corpse_filter_drain(&self, rate: f32, use_delta: f32) -> f32 {
        rate * self.rates.corpse_filter_drain * use_delta * REFERENCE_UPDATE_MULTIPLIER
    }
}

pub fn corpse_sickness_after_protection(condition: &Condition, rate: f32, defense: f32) -> f32 {
    let trait_multiplier = if has_trait(condition, "resilient") {
        0.75
    } else if has_trait(condition, "pronetoillness") {
        1.25
    } else {
        1.0
    };
    rate * (1.0 - defense / 100.0).max(0.0) * trait_multiplier
}

fn progress_discomfort(
    condition: &mut Condition,
    multiplier: f32,
    sandbox: &crate::population::Sandbox,
    rates: &StatRates,
    exertion: Exertion,
) {
    if exertion.god_mode || multiplier <= 0.0 {
        return;
    }
    let temperature = crate::thermal::TemperatureLevels::from_condition(condition);
    let stats = &mut condition.stats;
    let wet = [15.0, 40.0, 70.0, 90.0]
        .into_iter()
        .take_while(|&threshold| stats[WETNESS] > threshold)
        .count();
    let vehicle = if exertion.in_vehicle {
        f32::from(exertion.load) * rates.vehicle_discomfort
    } else {
        0.0
    };
    let dragging = if exertion.dragging_corpse { 0.3 } else { 0.0 };
    let raw = (exertion.clothing_discomfort
        + dragging
        + 0.1 * (temperature.cold + temperature.heat + wet) as f32
        + vehicle)
        * (1.0 - 0.005 * stats[INTOXICATION]);
    // BodyDamage.UpdateDiscomfort caps the target just below Uncomfortable
    // while Alarmed or worse. Existing discomfort still recovers gradually.
    let raw = if stats[PANIC] >= 30.0 { raw.min(0.19) } else { raw };
    let target = raw.clamp(0.0, 1.0) * 100.0;
    let previous = stats[DISCOMFORT];
    let scale = multiplier * STATUS_TIME_SCALE;
    let step = 0.005
        * f64::from(REFERENCE_UPDATE_MULTIPLIER)
        * if target > previous { 0.025 } else { 1.0 };
    let steps = f64::from(scale / REFERENCE_UPDATE_MULTIPLIER);
    stats[DISCOMFORT] = if matches!(exertion.activity, Activity::Asleep)
        || f64::from((target - previous).abs()) < step
    {
        target
    } else {
        let blend = -(steps * (-step).ln_1p()).exp_m1();
        previous + (target - previous) * blend as f32
    };
    if previous >= 20.0 {
        let malus = 3.0 + 9.0 * (raw - 1.0).max(0.0);
        let stress = rates.stress_from_discomfort * stats[DISCOMFORT] * malus * scale;
        stats[STRESS] = (stats[STRESS]
            + (f64::from(stress) * (30.0 / sandbox.minutes_per_day())) as f32)
            .clamp(0.0, 1.0);
    }
}

fn cap_thermal_health(body: &mut BodyHealth) {
    let stage = body.condition.body.cold_damage_stage;
    if stage >= 1.0 {
        for part in &mut body.condition.body.parts {
            part.health = 0.0;
        }
    } else if stage > 0.0 {
        let maximum = 100.0 - stage * 100.0;
        body.reduce_general_health(body.overall() - maximum);
    }
}

pub fn change_nutrition(condition: &mut Condition, changes: [f32; 4]) {
    for ((value, change), (min, max)) in condition.nutrition[..4]
        .iter_mut()
        .zip(changes)
        .zip([(-2200.0, 3700.0), (-500.0, 1000.0), (-500.0, 1000.0), (-500.0, 1000.0)])
    {
        *value = (*value + change).clamp(min, max);
    }
}

pub fn spend_nutrition(
    condition: &mut Condition,
    world_seconds: f32,
    activity: Activity,
    action_calories: f32,
) {
    let energy = crate::thermal::needs(condition.body.thermal.as_ref()).energy as f32;
    let (rate, modifier, thermal) = match activity {
        Activity::Run => (0.13, 1.0, 1.0),
        Activity::Sprint => (0.13, 1.3, 1.0),
        Activity::Walk => (0.13, 0.6, 1.0),
        Activity::Asleep => (0.003, action_calories, energy),
        Activity::Rest | Activity::Seated => (0.016, action_calories, energy),
    };
    let calories_used = rate * modifier * thermal * (condition.nutrition[4] / 80.0) * world_seconds;
    change_nutrition(
        condition,
        [-calories_used, -0.00086 * world_seconds, -0.00113 * world_seconds, -0.0035 * world_seconds],
    );
}

/// Stock keeps weight at double precision in memory and saves it as a float.
pub struct WeightProgress {
    weight: f64,
    updates: u64,
}

impl WeightProgress {
    pub fn new(weight: f32) -> Self {
        Self {
            weight: f64::from(weight),
            updates: 0,
        }
    }

    /// Nutrition.setWeight also applies the minimum-weight penalty on direct edits.
    pub fn set_weight(&mut self, body: &mut BodyHealth, value: f64, multiplier: f32) {
        self.weight = value;
        if self.weight < 35.0 {
            self.weight = 35.0;
            body.reduce_general_health(SEVERE_MOODLE_DAMAGE * multiplier);
        }
        body.condition.nutrition[4] = self.weight as f32;
    }

    pub fn advance(
        &mut self,
        body: &mut BodyHealth,
        world_seconds: f32,
        multiplier: f32,
        updates: u64,
    ) {
        let [calories, _, lipids, carbs, _] = body.condition.nutrition;
        let gain_base = if self.weight > 70.0 && has_trait(&body.condition, "weightloss") {
            1800.0
        } else if self.weight < 90.0 && has_trait(&body.condition, "weightgain") {
            700.0
        } else {
            1000.0
        };
        let gain_threshold = gain_base + ((self.weight - 80.0) * 40.0) as f32;
        let loss_threshold = (((self.weight - 70.0) * 30.0) as f32).min(0.0);
        if calories > gain_threshold {
            let nutrient_multiplier = if carbs > 700.0 || lipids > 700.0 {
                3.0
            } else if carbs > 400.0 || lipids > 400.0 {
                2.0
            } else {
                1.0
            };
            let gain = 1.3e-5_f32 * nutrient_multiplier * (calories / 4000.0).min(1.0);
            self.weight += f64::from(gain * world_seconds);
        } else if calories < loss_threshold {
            let loss = 8.5e-6_f32 * (calories.abs() / 2500.0).min(1.0);
            self.weight -= f64::from(loss * world_seconds);
        }
        self.set_weight(body, self.weight, multiplier);

        self.updates += updates;
        if self.updates >= 2000 {
            self.updates %= 2000;
            let trait_name = match self.weight {
                w if w >= 100.0 => Some("obese"),
                w if w >= 85.0 => Some("overweight"),
                w if w <= 50.0 => Some("emaciated"),
                w if w <= 65.0 => Some("very underweight"),
                w if w <= 75.0 => Some("underweight"),
                _ => None,
            };
            const WEIGHT_TRAITS: [&str; 5] =
                ["obese", "overweight", "emaciated", "very underweight", "underweight"];
            body.condition.traits.retain(|name| {
                let id = name.rsplit(':').next().unwrap_or(name);
                !WEIGHT_TRAITS
                    .iter()
                    .any(|weight_trait| id.eq_ignore_ascii_case(weight_trait))
            });
            if let Some(trait_name) = trait_name {
                body.condition.traits.push(format!("base:{trait_name}"));
            }
        }
    }
}

fn progress_needs_health(
    body: &mut BodyHealth,
    hunger: u8,
    thirst: u8,
    sickness: u8,
    additional_damage: f32,
    multiplier: f32,
    exertion: Exertion,
) {
    if exertion.god_mode {
        return;
    }
    let timer = &mut body.condition.body.food_healing;
    let food_ticks = timer.clamp(0.0, multiplier);
    *timer -= food_ticks;
    let severe = hunger == 4 || thirst == 4;
    let healing = if matches!(exertion.activity, Activity::Asleep) {
        if severe {
            0.0
        } else {
            0.02 * multiplier + 0.015 * food_ticks
        }
    } else {
        let sickness_band = match sickness {
            2 | 3 => sickness,
            _ => 0,
        };
        let rate = match hunger.max(thirst).max(sickness_band) {
            4 => 0.0,
            3 => 0.0008,
            2 => 0.0013,
            _ => 0.002,
        };
        rate * multiplier + 0.015 * food_ticks
    };
    body.add_general_health(healing);
    let hunger_damage = if hunger == 4 {
        SEVERE_MOODLE_DAMAGE / 50.0 * multiplier
    } else {
        0.0
    };
    let thirst_damage = if thirst == 4 {
        SEVERE_MOODLE_DAMAGE / 10.0 * multiplier
    } else {
        0.0
    };
    body.reduce_general_health(hunger_damage + thirst_damage + additional_damage);
}

fn decay(value: &mut f32, by: f32) {
    *value = (*value - by).max(0.0);
}

pub fn wound_pain(wound: &BodyPart, severity: u8) -> f32 {
    let mut pain = wound.scratch_time * 1.7 + wound.cut_time * 2.5 + wound.deep_wound_time * 3.7;
    if wound.bite_time > 0.0 {
        pain += if wound.bandaged { 30.0 } else { 50.0 };
    }
    if (0.0..35.0).contains(&wound.stitch_time) && wound.stitch_time != 0.0 {
        pain += (35.0 - wound.stitch_time) / if wound.bandaged { 2.0 } else { 1.0 };
    }
    if wound.fracture_time > 0.0 {
        pain += wound.fracture_time
            / if wound.splint_factor > 0.0 {
                2.0
            } else {
                1.0
            };
    }
    if wound.bullet {
        pain += 50.0;
    }
    if wound.glass {
        pain += 10.0;
    }
    pain += wound.burn_time;
    if wound.bandaged {
        pain /= 1.5;
    }
    pain += wound.wound_infection.max(0.0) + wound.additional_pain + wound.stiffness / 3.5;
    pain * match severity {
        1 => 0.7,
        3 => 1.3,
        _ => 1.0,
    }
}

fn progress_wound(
    w: &mut BodyPart,
    part: Part,
    scale: f32,
    antibiotics: &mut f32,
    exertion: Exertion,
    rng: &mut Rng,
) -> f32 {
    let damage_scale = if part == Part::Neck {
        0.028_571_43
    } else {
        0.005_714_285_7
    };
    let unbandaged = !w.bandaged;
    let open_bleed = unbandaged && w.bleeding_time > 0.0;
    let active = |condition: bool, value: f32| if condition { value } else { 0.0 };
    let covered = if w.bandaged { 0.5 } else { 1.0 };
    let damage = active(w.deep_wound_time > 0.0 && !w.stitched, 3.125 * covered)
        + active(w.bullet, 3.125 * covered)
        + active(unbandaged && w.scratch_time > 0.0, 0.9375)
        + active(unbandaged && w.cut_time > 0.0, 1.875)
        + active(unbandaged && w.bite_time > 0.0, 2.1875)
        + active(unbandaged && w.burn_time > 0.0, 3.75)
        + active(!w.splint && w.fracture_time > 0.0, 3.125);
    w.health = (w.health - damage * damage_scale * scale).max(0.0);
    let bleeding_loss = active(
        open_bleed,
        0.285_714_3 * damage_scale * scale * (w.bleeding_time / 10.0),
    );

    progress_bite_and_burn(w, scale);
    if w.bleeding_time > 0.0 {
        decay(
            &mut w.bleeding_time,
            if w.bandaged { 0.0002 } else { 0.00002 } * scale,
        );
        if w.glass {
            w.bleeding_time = w.bleeding_time.max(3.0);
        }
        if !w.bandaged || w.bleeding_time == 0.0 {
            w.bleeding = w.bleeding_time > 0.0;
        }
        if w.bandaged {
            let wear = if w.deep_wound_time > 0.0 {
                0.005
            } else {
                0.0003
            };
            wear_bandage(w, wear * scale);
        }
    }

    if w.infected_wound {
        let mut remedy = 0.0;
        if w.alcohol_level > 0.0 {
            decay(&mut w.alcohol_level, 0.0002 * scale);
            remedy += 0.0002;
        }
        if *antibiotics > 0.0 {
            decay(antibiotics, 0.0002 * scale);
            remedy += 0.0002;
        }
        if w.garlic > 0.0 {
            decay(&mut w.garlic, 0.0008 * scale);
            remedy += 0.0002;
        }
        let growth = if w.infected {
            0.0002
        } else if w.glass {
            0.0001
        } else {
            0.00001
        };
        change_wound_infection(w, scale * if remedy > 0.0 { -remedy } else { growth });
    } else {
        if wound_can_infect(w) {
            let mask = 1 << part as u32;
            let chance = 40_000
                - if !w.bandaged {
                    10_000
                } else if w.bandage_life == 0.0 {
                    35_000
                } else {
                    0
                }
                - if w.scratch_time > 0.0 { 20_000 } else { 0 }
                - if w.cut_time > 0.0 { 25_000 } else { 0 }
                - if w.deep_wound_time > 0.0 { 30_000 } else { 0 }
                - if w.glass { 24_000 } else { 0 }
                - if w.burn_time > 0.0 {
                    23_000 + if w.need_burn_wash { 7_000 } else { 0 }
                } else {
                    0
                }
                - if exertion.wound_clothing.dirty & mask != 0 {
                    20_000
                } else {
                    0
                }
                - if exertion.wound_clothing.bloody & mask != 0 {
                    24_000
                } else {
                    0
                };
            w.infected_wound = infection_roll(chance.max(5_000) as u32, exertion.body_updates, rng);
        }
        decay(&mut w.alcohol_level, 0.0002 * scale);
    }
    if w.infected_wound && w.bandage_life > 0.0 {
        if w.alcoholic_bandage {
            change_wound_infection(w, -0.0006 * scale);
        }
        wear_bandage(w, 0.0002 * scale);
    }
    progress_wound_timers(w, scale, exertion.body_updates, rng);
    decay(&mut w.additional_pain, 0.005 * scale);
    bleeding_loss
}

pub fn wound_can_infect(wound: &BodyPart) -> bool {
    !wound.infected_wound
        && !wound.infected
        && !(wound.alcoholic_bandage && wound.bandage_life > 0.0)
        && (wound.deep_wound_time > 0.0
            || wound.scratch_time > 0.0
            || wound.cut_time > 0.0
            || wound.stitch_time > 0.0)
}

fn infection_roll(chance: u32, ticks: u64, rng: &mut Rng) -> bool {
    // Rand.AdjustForFramerate divides the dedicated-server denominator by three.
    (0..ticks).any(|_| rng.below(chance / 3) == 0)
}

fn change_wound_infection(w: &mut BodyPart, delta: f32) {
    w.wound_infection = (w.wound_infection + delta).clamp(-2.0, 10.0);
    w.infected_wound = w.wound_infection > 0.0;
}

fn wear_bandage(w: &mut BodyPart, amount: f32) {
    w.bandage_life -= amount;
    if w.bandage_life <= 0.0 {
        w.alcoholic_bandage = false;
        if w.bandage_life < 0.0 {
            w.bandage_life = 0.0;
            w.bandage_xp = true;
        }
    }
}

fn reset_poultices(w: &mut BodyPart) {
    w.plantain = 0.0;
    w.comfrey = 0.0;
    w.garlic = 0.0;
}

fn progress_bite_and_burn(w: &mut BodyPart, scale: f32) {
    if w.bite_time > 0.0 {
        decay(
            &mut w.bite_time,
            if w.bandaged { 0.0001 } else { 0.000005 } * scale,
        );
        if w.bandaged {
            wear_bandage(w, 0.0001 * scale);
        }
        if w.bite_time == 0.0 {
            w.bitten = false;
        }
    }
    if w.burn_time > 0.0 {
        decay(
            &mut w.burn_time,
            if w.bandaged { 0.0001 } else { 0.000005 } * scale,
        );
        if w.bandaged {
            wear_bandage(w, 0.0001 * scale);
        }
        if w.last_burn_wash - w.burn_time >= 20.0 {
            w.last_burn_wash = 0.0;
            w.need_burn_wash = true;
        }
        if w.burn_time == 0.0 {
            w.need_burn_wash = false;
        }
    }
}

fn progress_wound_timers(w: &mut BodyPart, scale: f32, ticks: u64, rng: &mut Rng) {
    #[derive(Clone, Copy)]
    enum Wound {
        Scratch,
        Cut,
        Deep,
    }
    for (kind, rate, open, wear, plantain) in [
        (Wound::Scratch, 0.00015, 0.00001, 0.00008, 0.0001),
        (Wound::Cut, 0.00005, 0.000001, 0.00001, 0.00005),
        (Wound::Deep, 0.00002, 0.000002, 0.0001, 0.000007),
    ] {
        let timer = match kind {
            Wound::Scratch => &mut w.scratch_time,
            Wound::Cut => &mut w.cut_time,
            Wound::Deep => &mut w.deep_wound_time,
        };
        if *timer <= 0.0 {
            continue;
        }
        if w.bandaged {
            let extra = if w.plantain > 0.0 {
                decay(&mut w.plantain, 0.0008 * scale);
                plantain
            } else {
                0.0
            };
            decay(timer, (rate + extra) * scale);
        } else {
            decay(timer, open * scale);
        }
        if matches!(kind, Wound::Deep) && (w.glass || !w.bandaged) {
            *timer = timer.max(3.0);
        }
        let cleared = *timer == 0.0;
        if w.bandaged {
            wear_bandage(w, wear * scale);
        }
        if cleared {
            w.bandage_xp = true;
            match kind {
                Wound::Scratch | Wound::Cut => {
                    if matches!(kind, Wound::Scratch) {
                        w.scratched = false;
                        w.stitch_xp = true;
                    } else {
                        w.cut = false;
                    }
                    w.bleeding = false;
                    w.bleeding_time = 0.0;
                    reset_poultices(w);
                }
                Wound::Deep => {
                    w.deep_wounded = false;
                    w.stitch_xp = true;
                }
            }
        }
    }
    if w.stitch_time > 0.0 && w.stitch_time < 50.0 {
        let rate = if w.bandaged { 0.0005 } else { 0.0002 };
        w.stitch_time = (w.stitch_time + rate * scale).min(50.0);
        if w.bandaged {
            wear_bandage(w, 0.0001 * scale);
        }
        if !w.alcoholic_bandage && !w.infected_wound {
            let chance = if w.bandaged { 80_000 } else { 20_000 };
            w.infected_wound = infection_roll(chance, ticks, rng);
        }
        if w.stitch_time > 30.0 {
            w.stitch_xp = true;
        }
    }
    if w.fracture_time > 0.0 {
        let rate = if w.splint_factor > 0.0 {
            0.00005 * w.splint_factor
        } else {
            0.000005
        };
        let extra = if w.comfrey > 0.0 {
            decay(&mut w.comfrey, 0.0005 * scale);
            0.000005
        } else {
            0.0
        };
        decay(&mut w.fracture_time, (rate + extra) * scale);
        if w.fracture_time == 0.0 {
            w.splint_xp = true;
            reset_poultices(w);
        }
    }
    if (w.wound_infection > 0.0 || w.infected_wound)
        && [
            w.burn_time,
            w.fracture_time,
            w.deep_wound_time,
            w.scratch_time,
            w.bite_time,
            w.cut_time,
            w.stitch_time,
        ]
        .into_iter()
        .all(|timer| timer <= 0.0)
    {
        w.wound_infection = 0.0;
        w.infected_wound = false;
    }
}

pub fn random_unit(rng: &mut Rng) -> f32 {
    rng.below(1_000_000) as f32 / 1_000_000.0
}

pub fn panic_level(panic: f32) -> u8 {
    [6.0, 30.0, 65.0, 80.0]
        .into_iter()
        .filter(|&threshold| panic > threshold)
        .count() as u8
}

pub fn stress_level(condition: &Condition) -> u8 {
    let stats = &condition.stats;
    let stress = (stats[STRESS] + stats[NICOTINE_WITHDRAWAL]).clamp(0.0, 1.0);
    [0.25, 0.5, 0.75, 0.9]
        .into_iter()
        .filter(|&threshold| stress > threshold)
        .count() as u8
}

pub fn has_trait(condition: &Condition, name: &str) -> bool {
    condition.traits.iter().any(|value| {
        value
            .rsplit(':')
            .next()
            .is_some_and(|id| id.eq_ignore_ascii_case(name))
    })
}

fn progress_knox(body: &mut BodyHealth, mortality: u8, scale: f32, rng: &mut Rng) {
    let condition = &mut body.condition;
    let infected = condition.body.parts.iter().any(|part| part.infected);
    let fever = condition.body.parts.iter().any(|part| part.fake_infected);
    if infected && mortality != 7 {
        let age = condition.hours_survived as f32;
        if condition.body.infection_time < 0.0 {
            condition.body.infection_time = age;
            let roll = random_unit(rng);
            let duration = match mortality {
                1 => 0.0,
                2 => roll / 120.0,
                3 => (0.5 + roll * 0.5) / 60.0,
                4 => 3.0 + roll * 9.0,
                5 => (2.0 + roll) * 24.0,
                6 => (1.0 + roll) * 168.0,
                _ => unreachable!(),
            };
            condition.body.infection_duration = duration
                * if has_trait(condition, "resilient") {
                    1.25
                } else if has_trait(condition, "pronetoillness") {
                    0.75
                } else {
                    1.0
                };
        }
        condition.stats[ZOMBIE_FEVER] = 0.0;
        let duration = condition.body.infection_duration;
        let fraction = if duration <= 0.0 {
            1.0
        } else {
            ((age - condition.body.infection_time.min(age)) / duration).clamp(0.0, 1.0)
        };
        condition.stats[ZOMBIE_INFECTION] = (fraction * 100.0).max(0.001);
        let limit = (1.0 - fraction.powi(4)) * 100.0;
        if limit <= 99.0 {
            let overall = body.overall();
            if overall > limit {
                let ratio = if limit == 0.0 { 0.0 } else { limit / overall };
                for part in &mut body.condition.body.parts {
                    part.health *= ratio;
                }
            }
        }
    } else if fever {
        let value = &mut condition.stats[ZOMBIE_FEVER];
        let change = scale * 0.001;
        if condition.reduce_infection_power > 0.0 {
            decay(&mut condition.reduce_infection_power, change);
            decay(value, change);
        } else if condition.body.reduce_fake_infection {
            decay(value, 2.0 * change);
        } else {
            *value = (*value + change).min(100.0);
            condition.body.reduce_fake_infection = *value >= 100.0;
        }
        if *value == 0.0 {
            condition.body.reduce_fake_infection = false;
            for part in &mut condition.body.parts {
                part.fake_infected = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::population::Sandbox;

    #[test]
    fn thermal_health_cap_uses_weighted_damage_without_restoring_health_on_thaw() {
        let mut body = BodyHealth {
            condition: Condition::default(),
            on_fire: false,
        };
        body.condition.body.cold_damage_stage = 0.25;
        cap_thermal_health(&mut body);
        assert!((body.overall() - 75.0).abs() < 1e-5);
        let injured = body.condition.body.parts.clone();
        body.condition.body.cold_damage_stage = 0.0;
        cap_thermal_health(&mut body);
        assert_eq!(body.condition.body.parts, injured);
        body.condition.body.cold_damage_stage = 1.0;
        cap_thermal_health(&mut body);
        assert_eq!(body.overall(), 0.0);
    }

    #[test]
    fn reachable_temperature_moodles_do_not_add_endurance_drain() {
        use nec_proto::health::TEMPERATURE;

        let rates = StatRates::parse("");
        let sandbox = Sandbox::default();
        let mut condition = Condition::default();
        condition.initialize_passive_xp();
        for (activity, load) in [(Activity::Walk, 4), (Activity::Run, 0), (Activity::Sprint, 0)] {
            let exertion = Exertion {
                activity,
                load,
                ..Exertion::default()
            };
            condition.stats[TEMPERATURE] = 37.0;
            let normal = endurance_change(&condition, 24.0, &sandbox, &rates, exertion);
            assert!(normal < 0.0);
            for temperature in [24.0, 29.0, 34.0, 36.0, 38.0, 40.0] {
                condition.stats[TEMPERATURE] = temperature;
                assert_eq!(
                    endurance_change(&condition, 24.0, &sandbox, &rates, exertion),
                    normal
                );
            }
        }
    }

    #[test]
    fn nutrition_weight_progression_accumulates_stock_gain_and_loss() {
        for (calories, carbs, trait_name, expected) in [
            (800.0, 0.0, "", 80.0),
            (800.0, 0.0, "weightgain", 80.0026),
            (1600.0, 401.0, "", 80.0104),
            (1600.0, 701.0, "", 80.0156),
            (1600.0, 701.0, "weightloss", 80.0),
            (-1000.0, 0.0, "", 79.9966),
        ] {
            let mut body = BodyHealth::default();
            body.condition.nutrition = [calories, 0.0, 0.0, carbs, 80.0];
            if !trait_name.is_empty() {
                body.condition.traits.push(format!("base:{trait_name}"));
            }
            let mut weight = WeightProgress::new(80.0);
            for _ in 0..10_000 {
                weight.advance(&mut body, 0.1, 2.4, 1);
            }
            assert!((body.condition.nutrition[4] - expected).abs() < 0.00001);
        }
    }

    #[test]
    fn nutrition_weight_traits_follow_stock_boundaries_and_minimum_weight_damages() {
        for (weight, expected) in [
            (50.0, Some("emaciated")),
            (50.01, Some("very underweight")),
            (65.0, Some("very underweight")),
            (65.01, Some("underweight")),
            (75.0, Some("underweight")),
            (80.0, None),
            (85.0, Some("overweight")),
            (100.0, Some("obese")),
        ] {
            let mut body = BodyHealth::default();
            body.condition.traits = vec!["base:very underweight".into(), "base:dextrous".into()];
            let mut progress = WeightProgress::new(weight);
            progress.advance(&mut body, 0.0, 0.0, 1999);
            assert!(has_trait(&body.condition, "very underweight"));
            progress.advance(&mut body, 0.0, 0.0, 1);
            let mut traits = vec!["base:dextrous".to_owned()];
            traits.extend(expected.map(|name| format!("base:{name}")));
            assert_eq!(body.condition.traits, traits);
        }
        let mut body = BodyHealth::default();
        body.condition.nutrition[0] = -2200.0;
        WeightProgress::new(35.0).advance(&mut body, 2.0, 2.4, 1);
        assert_eq!(body.condition.nutrition[4], 35.0);
        assert!((body.overall() - (100.0 - SEVERE_MOODLE_DAMAGE * 2.4)).abs() < 0.0001);
    }

    #[test]
    fn thermal_nutrition_scales_the_stationary_branches_only() {
        let mut warm = Condition::default();
        warm.nutrition = [1000.0, 10.0, 10.0, 10.0, 80.0];
        crate::thermal::initialize(&mut warm);
        let mut cold = warm.clone();
        for node in &mut cold.body.thermal.as_mut().unwrap().nodes {
            node.primary = -1.0;
            node.secondary = -1.0;
        }
        let check = |state: &Condition, activity, calories, expected| {
            let mut condition = state.clone();
            spend_nutrition(&mut condition, 100.0, activity, calories);
            assert!((condition.nutrition[0] - expected as f32).abs() < 0.0001);
            assert!((condition.nutrition[1] - 9.914).abs() < 0.0001);
            assert_eq!(condition.nutrition[4], 80.0);
        };
        check(&warm, Activity::Rest, 4.0, 993.6);
        check(&cold, Activity::Rest, 4.0, 992.64);
        check(&cold, Activity::Asleep, 1.0, 999.655);
        check(&cold, Activity::Sprint, 4.0, 983.1);
    }

    #[test]
    fn heavy_load_and_endurance_use_stock_boundary_comparisons() {
        let below = |value: f32| f32::from_bits(value.to_bits() - 1);
        let above = |value: f32| f32::from_bits(value.to_bits() + 1);
        for (threshold, before, at) in [(1.0, 0, 0), (1.25, 1, 2), (1.5, 2, 3), (1.75, 3, 4)] {
            assert_eq!(load_level(below(threshold), 1), before);
            assert_eq!(load_level(threshold, 1), at);
        }
        assert_eq!(load_level(above(1.0), 1), 1);
        assert_eq!(load_level(0.0, 0), 0);
        assert_eq!(load_level(1.0, 0), 4);
        for (threshold, level) in [(0.75, 1), (0.5, 2), (0.25, 3), (0.1, 4)] {
            assert_eq!(endurance_level(above(threshold)), level - 1);
            assert_eq!(endurance_level(threshold), level);
        }
        let mut body = BodyHealth::default();
        body.condition.initialize_passive_xp();
        assert_eq!(carry_capacity(&body), 12);
        body.condition
            .traits
            .extend(["base:strong".into(), "base:stout".into()]);
        assert_eq!(carry_capacity(&body), 18);
    }

    #[test]
    fn optional_sleep_keeps_only_the_last_awake_update_after_the_dedicated_reset() {
        let sandbox = crate::population::Sandbox::parse("DayLength = 3,\nStatsDecrease = 1,");
        let mut rng = Rng::new(73);
        for (sleep_allowed, sleep_needed) in [(false, false), (true, false), (false, true)] {
            let rules = Rules {
                sleep_allowed,
                sleep_needed,
                rates: StatRates::parse(
                    "FatigueIncrease = 0.0000345,\nImobileEnduranceIncrease = 0.000031,",
                ),
                ..Rules::default()
            };
            for speed in [1.0, 3.0] {
                let mut body = BodyHealth::default();
                body.condition.stats[ENDURANCE] = 0.9;
                body.condition.stats[FATIGUE] = 0.9;
                body.condition.medication[0] = [6600.0, 1.0];
                let tick = REFERENCE_UPDATE_MULTIPLIER * speed;
                let expected = 0.0000345 * 2.0 * tick * 0.5 * 0.3;
                for elapsed in [0.024, 2.4, 24.0, 240.0] {
                    let before = body.condition.medication[0][0];
                    progress(
                        &mut body,
                        0.0,
                        elapsed * speed,
                        &sandbox,
                        &rules,
                        Exertion {
                            single_update_multiplier: tick,
                            ..Default::default()
                        },
                        &mut rng,
                    );
                    assert!(body.condition.medication[0][0] < before);
                    assert!((body.condition.stats[FATIGUE] - expected).abs() < 1e-8);
                }
                progress(
                    &mut body,
                    0.0,
                    24.0,
                    &sandbox,
                    &rules,
                    Exertion {
                        activity: Activity::Asleep,
                        single_update_multiplier: tick,
                        ..Default::default()
                    },
                    &mut rng,
                );
                assert_eq!(body.condition.stats[FATIGUE], 0.0);
            }
        }
    }

    #[test]
    fn awake_fatigue_scales_with_stock_endurance_day_length_traits_and_sitting() {
        let sandbox = crate::population::Sandbox::parse("DayLength = 4,\nStatsDecrease = 2,");
        let rules = Rules {
            sleep_allowed: true,
            sleep_needed: true,
            rates: StatRates::parse("FatigueIncrease = 0.0000345,"),
            ..Rules::default()
        };
        let mut rng = Rng::new(42);
        for (activity, in_vehicle, initial_endurance, trait_name, expected_scale) in [
            (Activity::Rest, false, 0.70, "", 0.30),
            (Activity::Rest, false, 0.50, "", 0.50),
            (Activity::Seated, false, 0.70, "", 0.20),
            (Activity::Seated, true, 0.70, "", 0.30),
            (Activity::Seated, false, 0.70, "base:needslesssleep", 0.14),
            (Activity::Rest, false, 0.70, "base:needsmoresleep", 0.39),
        ] {
            let mut body = BodyHealth::default();
            body.condition.stats[ENDURANCE] = initial_endurance;
            body.condition.stats[FATIGUE] = 0.35;
            if !trait_name.is_empty() {
                body.condition.traits.push(trait_name.into());
            }
            progress(
                &mut body,
                0.0,
                240.0,
                &sandbox,
                &rules,
                Exertion {
                    activity,
                    in_vehicle,
                    load: 4,
                    ..Exertion::default()
                },
                &mut rng,
            );
            let expected = 0.35 + 0.0000345 * 480.0 * 1.6 / 3.0 * expected_scale;
            let actual = body.condition.stats[FATIGUE];
            assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
        }
    }

    #[test]
    fn heavy_load_changes_walking_and_recovery_without_treating_all_modes_alike() {
        let mut condition = Condition::default();
        condition.initialize_passive_xp();
        condition.stats[ENDURANCE] = 0.9;
        let rates = StatRates::parse("");
        let sandbox = crate::population::Sandbox::default();
        let effect = |condition: &Condition, activity, load, sneaking| {
            endurance_change(
                condition,
                24.0,
                &sandbox,
                &rates,
                Exertion {
                    activity,
                    load,
                    sneaking,
                    god_mode: false,
                    unlimited_endurance: false,
                    body_updates: 5,
                    single_update_multiplier: REFERENCE_UPDATE_MULTIPLIER,
                    in_vehicle: false,
                    clothing_discomfort: 0.0,
                    dragging_corpse: false,
                    corpse_sickness_rate: 0.0,
                    newly_visible_zombies: 0,
                    wound_clothing: Default::default(),
                },
            )
        };
        let idle = effect(&condition, Activity::Rest, 1, false);
        assert!((idle - 0.000_892_8).abs() < 1e-9);
        assert_eq!(effect(&condition, Activity::Rest, 2, false), 0.0);
        assert_eq!(effect(&condition, Activity::Rest, 4, false), 0.0);
        assert_eq!(effect(&condition, Activity::Walk, 0, false), idle / 4.0);
        assert_eq!(effect(&condition, Activity::Walk, 2, false), 0.0);
        let walking = effect(&condition, Activity::Walk, 4, false);
        assert!((walking + 0.001_265_846_4).abs() < 1e-8);
        assert_eq!(effect(&condition, Activity::Seated, 4, false), idle * 5.0);
        assert_eq!(effect(&condition, Activity::Asleep, 4, false), idle * 2.0);
        let run = effect(&condition, Activity::Run, 0, false);
        assert!((effect(&condition, Activity::Run, 4, false) - run * 2.8).abs() < 1e-9);
        let sprint = effect(&condition, Activity::Sprint, 3, false);
        assert!((effect(&condition, Activity::Sprint, 3, true) - sprint * 1.5).abs() < 1e-8);
        condition.stats[ENDURANCE] = 0.5;
        assert!(effect(&condition, Activity::Walk, 4, false) < walking);
    }

    #[test]
    fn alarmed_caps_discomfort_and_removes_excess_load_stress() {
        let sandbox = crate::population::Sandbox::default();
        let rates = StatRates::parse("");
        let tick = REFERENCE_UPDATE_MULTIPLIER / STATUS_TIME_SCALE;
        let update = |panic, previous, clothing, activity| {
            let mut condition = Condition::default();
            condition.stats[PANIC] = panic;
            condition.stats[DISCOMFORT] = previous;
            let exertion = Exertion {
                activity,
                clothing_discomfort: clothing,
                ..Exertion::default()
            };
            progress_discomfort(&mut condition, tick, &sandbox, &rates, exertion);
            (condition.stats[DISCOMFORT], condition.stats[STRESS])
        };
        let seated = Activity::Seated;
        assert!(update(29.99, 40.0, 1.5, seated).0 > 40.0);
        let alarmed = update(30.0, 40.0, 1.5, seated);
        assert!((alarmed.0 - 39.496).abs() < 1e-5);
        assert_eq!(alarmed, update(100.0, 40.0, 0.19, seated));
        assert!(alarmed.1 > 0.0);
        assert_eq!(update(30.0, 19.0, 1.5, seated), (19.0, 0.0));
        assert_eq!(update(30.0, 0.0, 0.1, seated), update(0.0, 0.0, 0.1, seated));
        assert_eq!(update(65.0, 0.0, 1.5, Activity::Asleep).0, 19.0);
    }

    #[test]
    fn discomfort_uses_vehicle_load_and_recovers_faster_than_it_rises() {
        let sandbox = crate::population::Sandbox::default();
        let rates = StatRates::parse("");
        let mut condition = Condition::default();
        let mut exertion = Exertion {
            activity: Activity::Seated,
            load: 4,
            ..Exertion::default()
        };
        let tick = REFERENCE_UPDATE_MULTIPLIER / STATUS_TIME_SCALE;
        let update = |condition: &mut Condition, exertion| {
            progress_discomfort(condition, tick, &sandbox, &rates, exertion);
        };
        update(&mut condition, exertion);
        assert_eq!(condition.stats[DISCOMFORT], 0.0);
        exertion.in_vehicle = true;
        update(&mut condition, exertion);
        assert!((condition.stats[DISCOMFORT] - 0.06).abs() < 1e-6);
        assert_eq!(condition.stats[STRESS], 0.0);

        condition.stats[DISCOMFORT] = 20.0;
        update(&mut condition, exertion);
        assert!((condition.stats[DISCOMFORT] - 20.048).abs() < 1e-5);
        assert!(condition.stats[STRESS] > 0.0);
        exertion.in_vehicle = false;
        update(&mut condition, exertion);
        assert!((condition.stats[DISCOMFORT] - 20.048 * 0.976).abs() < 1e-5);
    }

    #[test]
    fn exertion_trait_precedence_and_fitness_apply_across_load_levels() {
        let sandbox = crate::population::Sandbox::default();
        let rates = StatRates::parse("");
        for (traits, factor) in [
            (&[][..], 1.4 * 0.7),
            (&["base:overweight"][..], 2.9 * 0.7),
            (&["base:athletic"][..], 0.8 * 0.7),
            (&["base:asthmatic"][..], 1.4),
            (&["base:athletic", "base:overweight", "base:asthmatic"][..], 0.8),
        ] {
            let mut condition = Condition::default();
            condition.traits = traits.iter().map(|name| (*name).to_owned()).collect();
            for (fitness, pace) in [(0, 0.90), (5, 0.60), (10, 0.43)] {
                condition.set_skill_level("Fitness", fitness);
                for (load, scale) in [(0, 1.0), (1, 1.5), (2, 1.9), (3, 2.3), (4, 2.8)] {
                    for (activity, rate) in [(Activity::Run, 0.000052), (Activity::Sprint, 0.000455)] {
                        let exertion = Exertion { activity, load, ..Default::default() };
                        let actual = endurance_change(&condition, 24.0, &sandbox, &rates, exertion);
                        let expected = -rate * 2.3 * 0.5 * 24.0 * factor * pace * scale;
                        assert!((actual - expected).abs() < 3e-8, "{traits:?} {fitness} {load}: {actual} vs {expected}");
                    }
                }
            }
        }
    }

    #[test]
    fn walking_while_dragging_a_corpse_keeps_the_gait_adjustment_after_sprint_drain() {
        let mut condition = Condition::default();
        condition.initialize_passive_xp();
        let sandbox = crate::population::Sandbox::default();
        let rates = StatRates::parse("");
        for load in 0..=4 {
            for sneaking in [false, true] {
                let delta = |activity, dragging_corpse, stamina| {
                    let mut condition = condition.clone();
                    condition.stats[ENDURANCE] = stamina;
                    condition.stats[FATIGUE] = 0.25;
                    let exertion = Exertion {
                        activity,
                        dragging_corpse,
                        load,
                        sneaking,
                        body_updates: 5,
                        ..Exertion::default()
                    };
                    endurance_change(&condition, 24.0, &sandbox, &rates, exertion)
                };
                let sprint = delta(Activity::Sprint, false, 1.0);
                assert!(sprint < 0.0);
                let recovery = if load <= 1 { 0.000_892_8 * 0.25 * 0.75 } else { 0.0 };
                let exhausted = 0.000052 / 7.0 * 5.0 * if sneaking { 1.5 } else { 1.0 };
                assert!((delta(Activity::Walk, true, 0.501) - (sprint + recovery)).abs() < 1e-8);
                assert!((delta(Activity::Walk, true, 0.50) - (sprint - exhausted)).abs() < 1e-8);
                assert_eq!(delta(Activity::Run, true, 0.50), sprint);
                assert_eq!(delta(Activity::Rest, true, 1.0), delta(Activity::Rest, false, 1.0));
            }
        }
    }

    #[test]
    fn corpse_dragging_adds_discomfort_until_release() {
        let mut condition = Condition::default();
        let update = |condition: &mut Condition, dragging_corpse| {
            progress_discomfort(
                condition,
                REFERENCE_UPDATE_MULTIPLIER / STATUS_TIME_SCALE,
                &crate::population::Sandbox::default(),
                &StatRates::parse(""),
                Exertion { dragging_corpse, ..Exertion::default() },
            );
        };
        update(&mut condition, true);
        let dragging = condition.stats[DISCOMFORT];
        assert!(dragging > 0.0);
        update(&mut condition, false);
        assert!(condition.stats[DISCOMFORT] < dragging);
    }

    #[test]
    fn sleeping_discomfort_combines_clothing_wetness_cold_and_intoxication() {
        let mut condition = Condition::default();
        condition.stats[nec_proto::health::TEMPERATURE] = 29.0;
        condition.stats[WETNESS] = 40.0; // Stock's second wet level is strictly above 40.
        condition.stats[INTOXICATION] = 50.0;
        progress_discomfort(
            &mut condition,
            REFERENCE_UPDATE_MULTIPLIER / STATUS_TIME_SCALE,
            &crate::population::Sandbox::default(),
            &StatRates::parse(""),
            Exertion {
                activity: Activity::Asleep,
                clothing_discomfort: 0.2,
                ..Exertion::default()
            },
        );
        assert!((condition.stats[DISCOMFORT] - 45.0).abs() < 1e-5);
    }

    #[test]
    fn heavy_load_event_uses_stock_general_damage_and_torso_stiffness() {
        let mut body = BodyHealth::default();
        let event = LoadInjury::new(4, 0.8, 0.7);
        event.apply(&mut body);
        assert!((body.overall() - (100.0 - 0.132)).abs() < 0.000_1);
        assert!((body.part(Part::HandL) - (100.0 - 0.132 / 17.0 / 0.1)).abs() < 0.000_1);
        assert!((body.part_mut(Part::TorsoUpper).stiffness - 0.1155).abs() < 1e-7);
        assert_eq!(body.part_mut(Part::TorsoLower).stiffness, event.stiffness);
        assert_eq!(body.part_mut(Part::Head).stiffness, 0.0);
        let stiffness = body.part_mut(Part::TorsoLower).stiffness;
        LoadInjury::new(3, 0.8, 0.0).apply(&mut body);
        assert!((body.overall() - (100.0 - 0.198)).abs() < 0.000_1);
        assert_eq!(body.part_mut(Part::TorsoLower).stiffness, stiffness);
        body.part_mut(Part::TorsoLower).stiffness = 99.99;
        event.apply(&mut body);
        assert_eq!(body.part_mut(Part::TorsoLower).stiffness, 100.0);
    }

    #[test]
    fn severe_needs_thresholds_and_capacity_match_stock_equality_and_trait_order() {
        let mut body = BodyHealth::default();
        let condition = &mut body.condition;
        condition.initialize_passive_xp();
        for (stat, thresholds) in [
            (HUNGER, [0.15f32, 0.25, 0.45, 0.70]),
            (THIRST, [0.12, 0.25, 0.70, 0.84]),
        ] {
            for (stage, limit) in thresholds.into_iter().enumerate() {
                condition.stats[stat] = limit;
                let levels = needs_levels(condition);
                assert_eq!(
                    if stat == HUNGER { levels.0 } else { levels.1 },
                    stage as u8
                );
                condition.stats[stat] = f32::from_bits(limit.to_bits() + 1);
                let levels = needs_levels(condition);
                assert_eq!(
                    if stat == HUNGER { levels.0 } else { levels.1 },
                    stage as u8 + 1
                );
            }
        }
        assert_eq!(carry_capacity(&body), 8);
        body.condition.traits.push("base:strong".into());
        assert_eq!(carry_capacity(&body), 12);
        body.condition.stats[HUNGER] = 0.3;
        body.condition.stats[THIRST] = 0.3;
        assert_eq!(carry_capacity(&body), 15);
    }

    #[test]
    fn carry_reducers_sickness_uses_strict_bounds_and_maximum_apparent_infection() {
        let mut condition = Condition::default();
        for (level, threshold) in [0.25f32, 0.50, 0.75, 0.90].into_iter().enumerate() {
            condition.stats[SICKNESS] = threshold;
            assert_eq!(sickness_level(&condition), level as u8);
            condition.stats[SICKNESS] = f32::from_bits(threshold.to_bits() + 1);
            assert_eq!(sickness_level(&condition), level as u8 + 1);
        }
        condition.stats[SICKNESS] = 0.01;
        for stat in [FOOD_SICKNESS, ZOMBIE_FEVER, ZOMBIE_INFECTION] {
            condition.stats[stat] = 25.0;
            assert_eq!(sickness_level(&condition), 1);
            condition.stats[stat] = 0.0;
        }
        condition.stats[FOOD_SICKNESS] = 50.0;
        condition.stats[ZOMBIE_FEVER] = 40.0;
        condition.stats[ZOMBIE_INFECTION] = 30.0;
        assert_eq!(sickness_level(&condition), 2);
        condition.stats[SICKNESS] = 0.26;
        assert_eq!(sickness_level(&condition), 3);
        condition.stats[SICKNESS] = -1.0;
        assert_eq!(sickness_level(&condition), 1);
        for stat in [FOOD_SICKNESS, ZOMBIE_FEVER, ZOMBIE_INFECTION] {
            condition.stats[stat] = -99.0;
        }
        condition.stats[SICKNESS] = 0.26;
        assert_eq!(sickness_level(&condition), 1);
        condition.stats[ZOMBIE_INFECTION] = 150.0;
        assert_eq!(sickness_level(&condition), 4);
    }

    #[test]
    fn bleeding_distributes_stock_weighted_loss_and_dressing_stops_it() {
        let sandbox = crate::population::Sandbox::default();
        let mut body = BodyHealth::default();
        let hand = body.part_mut(Part::HandL);
        hand.bleeding = true;
        hand.bleeding_time = 10.0;
        let step = |body: &mut BodyHealth| {
            progress(
                body,
                0.0,
                140.0,
                &sandbox,
                &Rules::default(),
                Exertion::default(),
                &mut Rng::new(42),
            );
        };
        step(&mut body);
        assert!((body.overall() - 99.542_86).abs() < 0.0001);
        assert!((body.part(Part::FootL) - 99.865_55).abs() < 0.0001);
        assert!((body.part_mut(Part::HandL).bleeding_time - 9.9944).abs() < 0.0001);

        let hand = body.part_mut(Part::HandL);
        hand.bandaged = true;
        hand.bleeding = false;
        hand.bandage_life = 5.0;
        let overall = body.overall();
        step(&mut body);
        assert_eq!(body.overall(), overall);
        let hand = body.part_mut(Part::HandL);
        assert!((hand.bleeding_time - 9.9384).abs() < 0.0001);
        assert!((hand.bandage_life - 4.916).abs() < 0.0001);
        assert!(!hand.bleeding);
    }

    #[test]
    fn neck_or_four_bleeding_parts_add_the_stock_severe_health_loss() {
        let limb_parts = [
            Part::HandL,
            Part::HandR,
            Part::ForeArmL,
            Part::ForeArmR,
            Part::UpperArmL,
        ];
        let sandbox = crate::population::Sandbox::default();
        let tick = REFERENCE_UPDATE_MULTIPLIER;
        for (limbs, neck, dressed_neck, severe) in [
            (0, true, false, true),
            (0, true, true, false),
            (3, false, false, false),
            (3, true, true, false),
            (4, false, false, true),
            (5, false, false, true),
        ] {
            let mut body = BodyHealth::default();
            for part in &mut body.condition.body.parts {
                part.health = 95.0;
            }
            for &part in &limb_parts[..limbs] {
                let wound = body.part_mut(part);
                wound.bleeding = true;
                wound.bleeding_time = 10.0;
            }
            if neck {
                let wound = body.part_mut(Part::Neck);
                wound.bleeding_time = 10.0;
                wound.bleeding = !dressed_neck;
                wound.bandaged = dressed_neck;
                wound.bandage_life = 5.0;
            }
            progress(
                &mut body,
                0.0,
                tick / 2.0,
                &sandbox,
                &Rules::default(),
                Exertion { body_updates: 1, ..Exertion::default() },
                &mut Rng::new(42),
            );

            let local_bleeds = limbs + 5 * usize::from(neck && !dressed_neck);
            let timed_loss = 0.285_714_3 * 0.005_714_285_7 * local_bleeds as f32 * tick;
            let severe_loss = if severe { 0.0165 * tick } else { 0.0 };
            let expected = 95.0 + 0.002 * tick / 17.0
                - (timed_loss + severe_loss) / 17.0 / 0.20;
            assert!((body.part(Part::FootL) - expected).abs() < 0.00002,
                "limbs={limbs}, neck={neck}, dressed_neck={dressed_neck}");
        }
    }

    #[test]
    fn wound_progression_preserves_hold_open_floors_and_clears_healed_infection() {
        let mut rng = Rng::new(42);
        let mut antibiotics = 0.0;
        let exertion = Exertion::default();
        let mut wound = BodyPart {
            bandaged: true,
            bandage_life: 5.0,
            infected_wound: true,
            wound_infection: 2.0,
            alcohol_level: 0.5,
            scratch_time: 10.0,
            ..BodyPart::default()
        };
        progress_wound(
            &mut wound,
            Part::HandL,
            280.0,
            &mut antibiotics,
            exertion,
            &mut rng,
        );
        assert!((wound.wound_infection - 1.944).abs() < 1e-6);
        assert!((wound.alcohol_level - 0.444).abs() < 1e-6);
        assert!((wound.scratch_time - 9.958).abs() < 1e-6);
        assert!((wound.bandage_life - 4.9216).abs() < 1e-6);
        wound.scratch_time = 0.0001;
        wound.bleeding_time = 0.1;
        wound.stitch_xp = false;
        progress_wound(
            &mut wound,
            Part::HandL,
            4.8,
            &mut antibiotics,
            exertion,
            &mut rng,
        );
        assert_eq!(wound.bleeding_time, 0.0);
        assert_eq!(wound.wound_infection, 0.0);
        assert!(!wound.infected_wound);
        assert!(wound.stitch_xp);

        let mut deep = BodyPart {
            deep_wounded: true,
            deep_wound_time: 3.0,
            ..BodyPart::default()
        };
        progress_wound(
            &mut deep,
            Part::HandR,
            4.8,
            &mut antibiotics,
            exertion,
            &mut rng,
        );
        assert_eq!(deep.deep_wound_time, 3.0);
        assert!(deep.deep_wounded);
    }

    #[test]
    fn carry_reducers_use_the_bleeding_bit_and_clamp_the_count_with_neck_override() {
        let mut body = BodyHealth::default();
        body.condition.initialize_passive_xp();
        let covered = body.part_mut(Part::ForeArmL);
        covered.bandaged = true;
        covered.bleeding_time = 120.0;
        assert_eq!(bleeding_level(&body.condition), 0);
        body.part_mut(Part::HandL).bleeding = true;
        assert_eq!(bleeding_level(&body.condition), 1);
        assert_eq!(carry_capacity(&body), 12);
        body.part_mut(Part::HandR).bleeding = true;
        assert_eq!(bleeding_level(&body.condition), 2);
        assert_eq!(carry_capacity(&body), 11);
        for wound in &mut body.condition.body.parts {
            wound.bleeding = true;
        }
        body.part_mut(Part::Neck).bleeding = false;
        assert_eq!(bleeding_level(&body.condition), 4);
        for wound in &mut body.condition.body.parts {
            wound.bleeding = false;
        }
        body.part_mut(Part::Neck).bleeding = true;
        assert_eq!(bleeding_level(&body.condition), 4);
        assert_eq!(carry_capacity(&body), 11);
    }

    #[test]
    fn carry_reducers_use_weighted_injury_and_active_pills_without_changing_parts() {
        let mut body = BodyHealth::default();
        body.condition.initialize_passive_xp();
        for (index, (groin, torso, loss)) in [
            (50.0, 100.0, 20.0),
            (50.0, 50.0, 40.0),
            (50.0, 0.0, 60.0),
            (12.5, 0.0, 75.0),
        ]
        .into_iter()
        .enumerate()
        {
            body.part_mut(Part::Groin).health = groin;
            body.part_mut(Part::TorsoLower).health = torso;
            assert_eq!(body.overall(), 100.0 - loss);
            let before = 12 - (index as i32 - 1).max(0);
            assert_eq!(carry_capacity(&body), before);
            body.add_damage(Part::HandL, 1.0);
            assert_eq!(carry_capacity(&body), 12 - index as i32);
            body.part_mut(Part::HandL).health = 100.0;
            assert_eq!(carry_capacity(&body), before);
        }
        body.condition.body = Default::default();
        let parts = body.condition.body.clone();
        for (count, overall, capacity) in [(9, 100.0, 12), (10, 60.0, 12), (11, 20.0, 9)] {
            body.condition.sleeping_pills = count;
            assert_eq!(body.overall(), overall);
            assert_eq!(carry_capacity(&body), capacity);
            assert_eq!(body.condition.body, parts);
        }
        body.condition.sleeping_pills = 12;
        assert_eq!(body.overall(), 0.0);
        assert_eq!(body.condition.body, parts);
    }

    #[test]
    fn carry_reducers_add_before_clamping_and_ordered_trait_scaling() {
        let mut body = BodyHealth::default();
        body.condition.initialize_passive_xp();
        body.condition.stats[HUNGER] = 1.0;
        body.condition.stats[THIRST] = 1.0;
        body.condition.stats[FOOD_SICKNESS] = 100.0;
        body.part_mut(Part::HandL).bleeding = true;
        body.part_mut(Part::HandR).bleeding = true;
        body.reduce_general_health(80.0);
        assert_eq!(carry_capacity(&body), 1);
        body.condition.traits.push("base:strong".into());
        body.condition.initialize_passive_xp();
        assert_eq!(carry_capacity(&body), 10);
        body.condition.traits[0] = "base:weak".into();
        body.condition.initialize_passive_xp();
        let strength = body.condition.strength_xp;
        assert_eq!(carry_capacity(&body), 0);
        body.condition.body = Default::default();
        for stat in [HUNGER, THIRST, FOOD_SICKNESS] {
            body.condition.stats[stat] = 0.0;
        }
        assert_eq!(carry_capacity(&body), 4);
        assert_eq!(body.condition.strength_xp, strength);
    }

    #[test]
    fn severe_needs_damage_stacks_and_is_not_gated_by_heavy_load_health_floor() {
        let step = |hunger, thirst| {
            let mut body = BodyHealth::default();
            body.reduce_general_health(30.0);
            body.condition.stats[HUNGER] = hunger;
            body.condition.stats[THIRST] = thirst;
            let before = body.overall();
            progress(
                &mut body,
                0.0,
                24.0,
                &crate::population::Sandbox::default(),
                &Rules::default(),
                Exertion {
                    body_updates: 10,
                    ..Exertion::default()
                },
                &mut Rng::new(0),
            );
            assert_eq!(body.part_mut(Part::TorsoUpper).stiffness, 0.0);
            before - body.overall()
        };
        assert!(step(0.70, 0.84) < 0.0);
        assert!((step(0.71, 0.84) - 0.01584).abs() < 0.0001);
        assert!((step(0.70, 0.85) - 0.07920).abs() < 0.0001);
        assert!((step(0.71, 0.85) - 0.09504).abs() < 0.0001);
    }

    #[test]
    fn severe_sickness_requires_food_or_enabled_wound_infection_above_knox() {
        let cases = [
            (90.0, 0.0, 0.0, 0.0, false),
            (95.0, 0.0, 0.0, 0.0, true),
            (0.0, 95.0, 0.0, 1.0, false),
            (0.0, 95.0, 5.0, 0.0, false),
            (0.0, 95.0, 4.75, 1.0, false),
            (0.0, 95.0, 5.0, 1.0, true),
            (98.0, 95.0, 5.0, 1.0, true),
            (0.0, 100.0, 6.0, 1.0, false),
        ];
        for (food, knox, local_infection, factor, takes_damage) in cases {
            let mut body = BodyHealth::default();
            body.condition.stats[FOOD_SICKNESS] = food;
            body.condition.stats[ZOMBIE_INFECTION] = knox;
            for part in [Part::HandL, Part::HandR] {
                let wound = body.part_mut(part);
                wound.wound_infection = local_infection;
                wound.infected_wound = local_infection > 0.0;
            }
            let sandbox = Sandbox::parse(&format!("WoundInfectionFactor = {factor},"));
            progress(
                &mut body,
                0.0,
                2.4,
                &sandbox,
                &Rules::default(),
                Exertion {
                    body_updates: 1,
                    ..Exertion::default()
                },
                &mut Rng::new(0),
            );
            let expected = if takes_damage { 0.0792 } else { 0.0 };
            assert!(
                (100.0 - body.overall() - expected).abs() < 0.0001,
                "{food}, {knox}, {local_infection}, {factor}"
            );
        }
    }

    #[test]
    fn poison_uses_the_sick_moodle_and_applies_weighted_damage() {
        for (poison, sickness, expected) in [
            (30.0, 0.0, 0.0),
            (10.0, 0.3, 0.0),
            (20.0, 0.3, 0.0336),
            (60.0, 0.3, 0.0504),
        ] {
            let mut body = BodyHealth::default();
            body.condition.stats[POISON] = poison;
            body.condition.stats[SICKNESS] = sickness;
            progress(
                &mut body,
                0.0,
                2.4,
                &Sandbox::default(),
                &Rules::default(),
                Exertion {
                    body_updates: 1,
                    ..Exertion::default()
                },
                &mut Rng::new(0),
            );
            assert!((100.0 - body.overall() - expected).abs() < 0.0001);
            for part in [Part::HandL, Part::Neck] {
                let weighted_loss = (100.0 - body.part(part)) * part.damage_modifier();
                assert!((weighted_loss - expected / Part::ALL.len() as f32).abs() < 0.00001);
            }
        }
    }

    #[test]
    fn panic_recovery_uses_body_updates_and_capped_survival_months() {
        for (hours, desensitized, updates, expected) in [
            (0.0, false, 0, 90.0),
            (0.0, false, 10, 88.2),
            (720.0, false, 10, 86.4),
            (7200.0, false, 10, 79.2),
            (0.0, true, 1, 0.0),
        ] {
            let mut body = BodyHealth::default();
            body.condition.hours_survived = hours;
            body.condition.stats[PANIC] = 90.0;
            if desensitized {
                body.condition.traits.push("base:desensitized".into());
            }
            progress(
                &mut body,
                0.0,
                24.0,
                &Sandbox::default(),
                &Rules::default(),
                Exertion {
                    body_updates: updates,
                    ..Exertion::default()
                },
                &mut Rng::new(0),
            );
            assert!((body.condition.stats[PANIC] - expected).abs() < 0.00001);
        }
    }

    #[test]
    fn new_zombie_sightings_apply_stock_panic_modifiers_before_recovery() {
        for (trait_name, sightings, in_vehicle, beta, updates, expected) in [
            ("", 1, false, 0.0, 1, 7.0),
            ("", 1, true, 0.0, 1, 0.0),
            ("", 3, true, 0.0, 1, 7.0),
            ("", 1, false, 0.3, 1, 4.9),
            ("", 1, false, 0.0, 3, 6.64),
            ("base:cowardly", 1, false, 0.0, 1, 14.0),
            ("base:brave", 1, false, 0.0, 1, 2.1),
            ("base:desensitized", 3, false, 0.0, 1, 0.0),
        ] {
            let mut body = BodyHealth::default();
            body.condition.traits.push(trait_name.into());
            body.condition.medication[1] = [100.0, beta];
            if beta == 0.0 {
                body.condition.medication[1] = [0.0; 2];
            }
            progress(
                &mut body,
                0.0,
                2.4,
                &Sandbox::default(),
                &Rules::default(),
                Exertion {
                    newly_visible_zombies: sightings,
                    body_updates: updates,
                    in_vehicle,
                    ..Exertion::default()
                },
                &mut Rng::new(0),
            );
            let panic = body.condition.stats[PANIC];
            assert!((panic - expected).abs() < 0.00001, "{trait_name}: {panic} != {expected}");
        }
    }

    #[test]
    fn wound_pain_uses_the_weighted_target_and_ages_food_pain_relief_per_body_update() {
        let mut body = BodyHealth::default();
        body.part_mut(Part::HandL).cut_time = 36.0;
        body.condition.stats[PAIN] = 80.0;
        body.condition.body.pain_reduction = 10.0;
        let sandbox = Sandbox::default();
        let rules = Rules::default();
        let mut rng = Rng::new(0);
        progress(
            &mut body,
            0.0,
            2.4,
            &sandbox,
            &rules,
            Exertion {
                body_updates: 1,
                ..Exertion::default()
            },
            &mut rng,
        );
        assert_eq!(body.condition.stats[PAIN], 35.0);
        assert!((body.condition.body.pain_reduction - 9.976).abs() < 0.000001);
    }

    #[test]
    fn pain_recovery_and_painkiller_expiry_follow_stock_body_ticks() {
        let sandbox = Sandbox::default();
        let rules = Rules::default();
        let mut rng = Rng::new(0);
        for (start, remaining_medication, updates, expected) in [
            (0.0, 0.0, 1, 0.09),
            (45.0, 0.0, 1, 44.25),
            (45.0, 1.0, 1, 44.93),
            (45.0, 1.0, 2, 44.930_14),
        ] {
            let mut body = BodyHealth::default();
            body.part_mut(Part::HandL).cut_time = 36.0;
            body.condition.stats[PAIN] = start;
            body.condition.medication[3] = [remaining_medication, 0.15];
            progress(
                &mut body,
                0.0,
                2.4 * updates as f32,
                &sandbox,
                &rules,
                Exertion {
                    body_updates: updates,
                    ..Exertion::default()
                },
                &mut rng,
            );
            let pain = body.condition.stats[PAIN];
            assert!((pain - expected).abs() < 0.00001, "{pain} != {expected}");
            assert_eq!(body.condition.medication[3][0], 0.0);
        }
    }

    #[test]
    fn corpse_exposure_prevents_recovery_and_stacks_with_poison() {
        let rates = StatRates {
            food_sickness: 0.0015,
            ..StatRates::default()
        };
        let rules = Rules {
            rates: rates.clone(),
            ..Rules::default()
        };
        assert_eq!(rules.corpse_sickness_rate(5, 3), 0.0);
        assert_eq!(rules.corpse_sickness_rate(25, 1), 0.0);
        let raw = rules.corpse_sickness_rate(25, 3);
        assert!((raw - 0.0021).abs() < 0.000001);
        assert_eq!(rules.corpse_sickness_rate(100, 3), raw);
        let mut condition = Condition::default();
        condition.traits.push("base:Resilient".into());
        let reduced = corpse_sickness_after_protection(&condition, raw, 25.0);
        assert!((reduced - 0.00118125).abs() < 0.000001);
        assert_eq!(corpse_sickness_after_protection(&condition, raw, 100.0), 0.0);
        condition.stats[FOOD_SICKNESS] = 10.0;
        progress_illness(&mut condition, &rates, 1, None, raw);
        assert!((condition.stats[FOOD_SICKNESS] - 10.01008).abs() < 0.000001);
        progress_illness(&mut condition, &rates, 1, None, 0.0);
        assert!((condition.stats[FOOD_SICKNESS] - 10.00288).abs() < 0.000001);
        condition.stats[POISON] = 20.0;
        progress_illness(&mut condition, &rates, 1, None, raw);
        assert!((condition.stats[FOOD_SICKNESS] - 10.03216).abs() < 0.000002);
    }

    #[test]
    fn poison_decay_and_sickness_growth_follow_body_updates_and_food_moodle() {
        let rates = StatRates {
            food_sickness: 0.0015,
            poison: 0.001,
            ..StatRates::default()
        };
        let mut condition = Condition::default();
        condition.stats[POISON] = 80.0;
        condition.body.food_healing = 3201.0;
        assert_eq!(progress_illness(&mut condition, &rates, 2, None, 0.0), 0.0);
        assert!((condition.stats[POISON] - 79.98965).abs() < 0.00001);
        assert!((condition.stats[FOOD_SICKNESS] - 0.096).abs() < 0.00001);
        condition.stats[POISON] = 0.0;
        assert_eq!(progress_illness(&mut condition, &rates, 1, None, 0.0), 0.0);
        assert!((condition.stats[FOOD_SICKNESS] - 0.0888).abs() < 0.00001);
    }

    #[test]
    fn severe_needs_healing_bands_keep_food_and_sleep_in_their_stock_order() {
        let healed = |hunger, thirst, activity, food, god_mode| {
            let mut body = BodyHealth::default();
            body.part_mut(Part::Head).health = 30.0;
            body.condition.body.food_healing = food;
            progress_needs_health(
                &mut body,
                hunger,
                thirst,
                0,
                0.0,
                10.0,
                Exertion {
                    activity,
                    god_mode,
                    ..Exertion::default()
                },
            );
            (
                body.part(Part::Head) - 30.0,
                body.condition.body.food_healing,
            )
        };
        for (hunger, thirst, expected) in [(0, 0, 0.02), (2, 0, 0.013), (2, 3, 0.008)] {
            let (healing, _) = healed(hunger, thirst, Activity::Rest, 0.0, false);
            assert!((healing - expected).abs() < 0.00001);
        }
        let (awake, remaining) = healed(4, 0, Activity::Rest, 4.0, false);
        assert!((awake - (0.06 - 0.0033 / 17.0 / 0.60)).abs() < 0.00001);
        assert_eq!(remaining, 0.0);
        let (asleep, remaining) = healed(4, 0, Activity::Asleep, 4.0, false);
        assert!((asleep + 0.0033 / 17.0 / 0.60).abs() < 0.00001);
        assert_eq!(remaining, 0.0);
        assert!((healed(3, 0, Activity::Asleep, 4.0, false).0 - 0.26).abs() < 0.00001);
        assert_eq!(healed(4, 4, Activity::Rest, 4.0, true), (0.0, 4.0));
    }

    #[test]
    fn sickness_healing_uses_the_highest_applicable_awake_band() {
        let multiplier = REFERENCE_UPDATE_MULTIPLIER;
        let food = 4.0;
        let food_bonus = 0.015 * food;
        let standard = 0.002 * multiplier + food_bonus;
        let reduced = 0.0013 * multiplier + food_bonus;
        let severely_reduced = 0.0008 * multiplier + food_bonus;
        let sleep = 0.02 * multiplier + food_bonus;
        let hunger_damage = 0.0165 / 50.0 * multiplier / 17.0 / 0.60;
        let thirst_damage = 0.0165 / 10.0 * multiplier / 17.0 / 0.60;
        for (sickness, hunger, thirst, activity, expected) in [
            (0.0, 0.0, 0.0, Activity::Rest, standard),
            (0.50, 0.0, 0.0, Activity::Rest, standard),
            (0.75, 0.0, 0.0, Activity::Rest, reduced),
            (0.90, 0.0, 0.0, Activity::Rest, severely_reduced),
            (1.0, 0.0, 0.0, Activity::Rest, standard),
            (0.90, 0.3, 0.0, Activity::Rest, severely_reduced),
            (0.75, 0.0, 0.8, Activity::Rest, severely_reduced),
            (1.0, 0.3, 0.0, Activity::Rest, reduced),
            (0.75, 0.8, 0.0, Activity::Rest, food_bonus - hunger_damage),
            (0.90, 0.0, 0.9, Activity::Rest, food_bonus - thirst_damage),
            (0.90, 0.0, 0.0, Activity::Asleep, sleep),
            (1.0, 0.0, 0.0, Activity::Asleep, sleep),
            (0.90, 0.8, 0.0, Activity::Asleep, -hunger_damage),
            (0.90, 0.0, 0.9, Activity::Asleep, -thirst_damage),
        ] {
            let mut body = BodyHealth::default();
            body.part_mut(Part::Head).health = 30.0;
            body.condition.stats[SICKNESS] = sickness;
            body.condition.stats[HUNGER] = hunger;
            body.condition.stats[THIRST] = thirst;
            body.condition.body.food_healing = food;
            progress(
                &mut body,
                0.0,
                2.4,
                &crate::population::Sandbox::default(),
                &Rules::default(),
                Exertion {
                    activity,
                    body_updates: 1,
                    ..Exertion::default()
                },
                &mut Rng::new(0),
            );
            let healed = body.part(Part::Head) - 30.0;
            assert!(
                (healed - expected).abs() < 0.00001,
                "sickness {sickness}, hunger {hunger}, thirst {thirst}, {activity:?}: {healed} != {expected}"
            );
            assert_eq!(body.condition.body.food_healing, 0.0);
        }
    }

    #[test]
    fn sickness_healing_uses_the_stage_before_food_sickness_decays() {
        let mut body = BodyHealth::default();
        body.part_mut(Part::Head).health = 30.0;
        body.condition.stats[FOOD_SICKNESS] = 51.0;
        let mut rules = Rules::default();
        rules.rates.food_sickness = 1.0 / REFERENCE_UPDATE_MULTIPLIER;
        let mut rng = Rng::new(0);
        for (expected_sickness, rate) in [(50.0, 0.0013), (49.0, 0.002)] {
            let health_before = body.part(Part::Head);
            progress(
                &mut body,
                0.0,
                1.0,
                &crate::population::Sandbox::default(),
                &rules,
                Exertion {
                    body_updates: 1,
                    ..Exertion::default()
                },
                &mut rng,
            );
            assert_eq!(body.condition.stats[FOOD_SICKNESS], expected_sickness);
            let healed = body.part(Part::Head) - health_before;
            assert!((healed - rate * REFERENCE_UPDATE_MULTIPLIER).abs() < 0.00001);
        }
    }

    #[test]
    fn sleep_fatigue_splits_elapsed_time_at_the_strict_threshold() {
        let mut condition = Condition::default();
        condition.stats[FATIGUE] = 0.65;
        assert!((sleeping_fatigue(&condition, 1.0) - 0.51).abs() < 1e-7);
        let crossed = sleeping_fatigue(&condition, 3.0);
        assert!((crossed - (0.30 - 0.5 * 0.30 / 7.0)).abs() < 1e-7);
        condition.stats[FATIGUE] = sleeping_fatigue(&condition, 2.0);
        assert!((sleeping_fatigue(&condition, 1.0) - crossed).abs() < 1e-7);
        condition.stats[FATIGUE] = 0.30;
        assert!((sleeping_fatigue(&condition, 1.0) - (0.30 - 0.30 / 7.0)).abs() < 1e-7);

        condition.stats[FATIGUE] = 0.24;
        condition.traits = vec!["base:needsmoresleep".into()];
        assert!((sleeping_fatigue(&condition, 1.0) - (0.24 - 0.30 / (7.0 * 1.18))).abs() < 1e-7);
        condition
            .traits
            .extend(["base:needslesssleep", "base:nightowl", "base:insomniac"].map(str::to_owned));
        let rate = 0.30 / (7.0 * 0.75) * 1.40 * 0.50;
        assert!((sleeping_fatigue(&condition, 1.0) - (0.24 - rate)).abs() < 1e-7);
        assert_eq!(sleeping_fatigue(&condition, 10.0), 0.0);
    }

    #[test]
    fn intoxication_decays_on_body_updates() {
        let sandbox = crate::population::Sandbox::default();
        let mut body = BodyHealth::default();
        body.condition.stats[INTOXICATION] = 10.1;
        let mut rng = Rng::new(0);
        for (body_updates, expected) in [(0, 10.1), (10, 9.8984), (1000, 0.0)] {
            progress(
                &mut body,
                0.01,
                24.0,
                &sandbox,
                &Rules::default(),
                Exertion { body_updates, ..Exertion::default() },
                &mut rng,
            );
            assert!((body.condition.stats[INTOXICATION] - expected).abs() < 1e-5);
        }
    }

    #[test]
    fn god_mode_body_updates_reset_injuries_without_resetting_survival_progress() {
        let mut body = BodyHealth::default();
        body.condition.hours_survived = 80.0;
        body.condition.body.thermal = Some(Default::default());
        body.condition.stats[HUNGER] = 0.9;
        body.condition.body.has_cold = true;
        for part in [Part::Head, Part::HandL] {
            body.add_damage(part, 30.0);
            body.part_mut(part).bleeding = true;
            progress(
                &mut body, 0.25, 1.0, &crate::population::Sandbox::default(),
                &Rules::default(), Exertion { god_mode: true, body_updates: 1, ..Default::default() },
                &mut Rng::new(0),
            );
            assert_eq!(body.overall(), 100.0);
            assert!(!body.part_mut(part).bleeding);
            assert_eq!(body.condition.stats[HUNGER], 0.0);
            assert!(!body.condition.body.has_cold);
        }
        assert_eq!(body.condition.hours_survived, 80.5);
    }

    #[test]
    fn nicotine_withdrawal_starts_after_one_timer_unit_and_caps() {
        let sandbox = crate::population::Sandbox::default();
        let rules = Rules::default();
        let mut body = BodyHealth::default();
        body.condition.traits.push("base:smoker".into());
        body.condition.smoke_timer = 0.9993;
        let mut rng = Rng::new(0);
        let mut advance = |body: &mut BodyHealth, activity, god_mode| {
            progress(
                body, 0.0, 0.0, &sandbox, &rules,
                Exertion { activity, body_updates: 3, god_mode, ..Exertion::default() },
                &mut rng,
            );
        };
        advance(&mut body, Activity::Asleep, false);
        advance(&mut body, Activity::Rest, true);
        assert_eq!(body.condition.smoke_timer, 0.9993);
        assert_eq!(body.condition.stats[NICOTINE_WITHDRAWAL], 0.0);
        advance(&mut body, Activity::Rest, false);
        assert!((body.condition.stats[NICOTINE_WITHDRAWAL] - 0.00006).abs() < 1e-8);

        body.condition.smoke_timer = 10.0;
        body.condition.stats[NICOTINE_WITHDRAWAL] = 0.5;
        advance(&mut body, Activity::Rest, false);
        assert!((body.condition.stats[NICOTINE_WITHDRAWAL] - 0.50018).abs() < 1e-7);
        body.condition.stats[NICOTINE_WITHDRAWAL] = NICOTINE_WITHDRAWAL_MAX - 0.00001;
        advance(&mut body, Activity::Rest, false);
        assert_eq!(body.condition.smoke_timer, 10.0);
        assert_eq!(body.condition.stats[NICOTINE_WITHDRAWAL], NICOTINE_WITHDRAWAL_MAX);
    }

    #[test]
    fn sleeping_pill_doses_outlast_the_sedative_and_clear_one_at_a_time() {
        let sandbox = crate::population::Sandbox::default();
        let rules = Rules {
            sleep_allowed: true,
            sleep_needed: true,
            ..Rules::default()
        };
        let mut body = BodyHealth::default();
        body.condition.sleeping_pills = 2;
        body.condition.sleeping_pill_hours = 1.5;
        body.condition.medication[0] = [1.0, 0.1];
        body.condition = Condition::decode_saved(&body.condition.encode_saved()).unwrap();

        let mut rng = Rng::new(0);
        for (hours, expected) in [(0.5, 2), (0.25, 1), (2.0, 0)] {
            progress(
                &mut body,
                hours,
                2.0,
                &sandbox,
                &rules,
                Exertion::default(),
                &mut rng,
            );
            assert_eq!(body.condition.medication[0][0], 0.0);
            assert_eq!(body.condition.sleeping_pills, expected);
        }
        assert_eq!(body.condition.sleeping_pill_hours, 0.0);
    }

    #[test]
    fn all_stats_and_endurance_presets_scale_their_own_rates() {
        let rates = StatRates::parse(include_str!("../../../assets/lua/shared/defines.lua"));
        let mut baseline = BodyHealth::default().condition;
        baseline.initialize_passive_xp();
        baseline.stats[FATIGUE] = 0.0;
        baseline.stats[HUNGER] = 0.0;
        baseline.stats[THIRST] = 0.0;
        baseline.stats[ENDURANCE] = 0.9;
        let activity = |activity| Exertion {
            activity,
            ..Default::default()
        };
        let run = |sandbox: &crate::population::Sandbox| {
            endurance_change(&baseline, 24., sandbox, &rates, activity(Activity::Run))
        };
        let running = run(&Default::default());
        assert!(running < 0.);
        for (i, stats) in [2., 1.6, 1., 0.8, 0.65].into_iter().enumerate() {
            for (j, regen) in [1.8, 1.3, 1., 0.7, 0.4].into_iter().enumerate() {
                let sandbox = crate::population::Sandbox::parse(&format!(
                    "DayLength = 2,\nStatsDecrease = {},\nEndRegen = {},",
                    i + 1,
                    j + 1
                ));
                let mut c = baseline.clone();
                progress_needs(&mut c, 24., &sandbox, &rates, false, Activity::Rest, 1.);
                assert!((c.stats[THIRST] - 0.000008 * 24. * stats).abs() < 1e-8);
                let mut hunger = 0.0;
                for _ in 0..24 {
                    hunger += (1. - hunger) * 0.0000096 * stats;
                }
                assert!((c.stats[HUNGER] - hunger).abs() < 1e-8);
                let rest = 0.000031 * 24. * 1.2 * regen;
                for (mode, factor) in [
                    (Activity::Rest, 1.),
                    (Activity::Seated, 5.),
                    (Activity::Walk, 0.25),
                    (Activity::Asleep, 3.),
                ] {
                    let actual = endurance_change(&baseline, 24., &sandbox, &rates, activity(mode));
                    assert!(
                        (actual - rest * factor).abs() < 1e-8,
                        "{actual} {rest} {factor}"
                    );
                }
                assert_eq!(run(&sandbox), running);
            }
        }
    }

    #[test]
    fn awake_needs_follow_day_length_appetite_traits_and_activity() {
        let rules = Rules {
            rates: StatRates::parse(include_str!("../../../assets/lua/shared/defines.lua")),
            ..Rules::default()
        };
        let sample = |day, decrease, activity, fed, traits: &[&str]| {
            let sandbox = crate::population::Sandbox {
                day_length: day,
                stats_decrease: decrease,
                ..Default::default()
            };
            let mut body = BodyHealth::default();
            body.condition.traits = traits.iter().map(|name| format!("base:{name}")).collect();
            body.condition.stats[HUNGER] = 0.25;
            body.condition.stats[THIRST] = 0.0;
            body.condition.body.food_healing = if fed { 200.0 } else { 0.0 };
            progress(
                &mut body,
                0.0,
                24.0,
                &sandbox,
                &rules,
                Exertion {
                    activity,
                    ..Default::default()
                },
                &mut Rng::new(0),
            );
            (body.condition.stats[HUNGER], body.condition.stats[THIRST])
        };
        for (day, scale) in [(2, 48.0), (3, 24.0), (4, 16.0), (5, 12.0)] {
            let (h, t) = sample(day, 3, Activity::Rest, false, &[]);
            assert!(
                (h - (0.25 + 0.75 * 0.0000096 * scale)).abs() < 1e-7,
                "{day} {h}"
            );
            assert!((t - 0.000008 * scale).abs() < 1e-8, "{day} {t}");
        }
        let (h, t) = sample(
            3,
            1,
            Activity::Walk,
            false,
            &["heartyappetite", "highthirst"],
        );
        assert!((h - (0.25 + 0.75 * 0.0000096 * 48.0 * 1.5)).abs() < 1e-6);
        assert!((t - 0.000008 * 48.0 * 2.0).abs() < 1e-8);
        let (h, t) = sample(3, 4, Activity::Run, false, &["lighteater", "lowthirst"]);
        assert!((h - (0.25 + 0.75 * 0.0000064 * 19.2 * 0.75)).abs() < 1e-7);
        assert!((t - 0.000008 * 19.2 * 0.5).abs() < 1e-8);
        assert_eq!(sample(3, 3, Activity::Rest, true, &[]).0, 0.25);
        let running_fed = sample(3, 3, Activity::Run, true, &[]).0;
        assert!((running_fed - (0.25 + 0.75 * 0.0000192 * 24.0)).abs() < 1e-7);
    }

    #[test]
    fn sleep_stats_use_stock_sandbox_and_trait_factors_and_suspend_active_medicine() {
        use crate::population::Sandbox;
        let sandbox = Sandbox::parse("DayLength = 2,\nStatsDecrease = 1,\nEndRegen = 2,");
        let mut body = BodyHealth::default();
        body.condition.initialize_passive_xp();
        body.condition.stats[ENDURANCE] = 0.15;
        body.condition.stats[FATIGUE] = 0.40;
        body.condition.stats[HUNGER] = 0.10;
        body.condition.stats[THIRST] = 0.10;
        body.condition.stats[PANIC] = 80.0;
        body.condition.medication[0] = [200.0, 1.0];
        body.condition.medication[1] = [200.0, 1.0];
        body.condition.sleeping_pills = 2;
        body.condition.traits = ["base:highthirst", "base:heartyappetite"]
            .map(str::to_owned)
            .into();
        let rules = Rules {
            sleep_allowed: true,
            sleep_needed: true,
            rates: StatRates::parse("FatigueIncrease = 0.0000345,"),
            ..Rules::default()
        };
        let mut rng = Rng::new(0);
        for in_vehicle in [false, true] {
            let mut sleeper = body.clone();
            progress(
                &mut sleeper,
                0.5,
                48.0,
                &sandbox,
                &rules,
                Exertion {
                    activity: Activity::Asleep,
                    body_updates: 10,
                    in_vehicle,
                    ..Exertion::default()
                },
                &mut rng,
            );
            let condition = &sleeper.condition;
            let ordinary = if in_vehicle { 0.0 } else { 1.0 - 0.85 * 0.40 };
            let recovered = 0.000031 * 1.3 * 1.2 * 96.0 * (2.0 + ordinary);
            assert!((condition.stats[ENDURANCE] - (0.15 + recovered)).abs() < 1e-6);
            assert!((condition.stats[FATIGUE] - 0.33).abs() < 1e-6);
            assert!((condition.stats[THIRST] - 0.100384).abs() < 1e-6);
            assert!((condition.stats[HUNGER] - 0.1002592).abs() < 1e-6);
            assert!((condition.stats[PANIC] - 76.4).abs() < 1e-5);
            assert_eq!(condition.medication[0], [0.0; 2]);
            assert_eq!(condition.medication[1], [0.0; 2]);
            assert_eq!(condition.sleeping_pills, 2);
            assert_eq!(condition.sleeping_pill_hours, 0.5);
        }

        body.condition.body.food_healing = 1.0;
        progress(
            &mut body,
            0.5,
            48.0,
            &sandbox,
            &rules,
            Exertion {
                activity: Activity::Asleep,
                body_updates: 1,
                ..Exertion::default()
            },
            &mut rng,
        );
        assert_eq!(body.condition.stats[HUNGER], 0.10);
        assert_eq!(body.condition.body.food_healing, 0.0);
    }

    #[test]
    fn antidepressant_duration_starts_after_the_first_dose_delay() {
        let mut body = BodyHealth::default();
        body.condition.medication[2] = [6_600.0, 0.3];
        body.condition.antidepressant_delay = 10_000.0;
        body.condition.stats[UNHAPPINESS] = 25.0;
        let sandbox = crate::population::Sandbox::default();
        let rules = Rules::default();
        let mut rng = Rng::new(42);
        for ticks in [8_000.0, 1_990.0] {
            progress(
                &mut body,
                0.0,
                ticks,
                &sandbox,
                &rules,
                Exertion::default(),
                &mut rng,
            );
            assert_eq!(body.condition.medication[2][0], 6_600.0);
            assert_eq!(body.condition.stats[UNHAPPINESS], 25.0);
        }

        progress(
            &mut body,
            0.0,
            20.0,
            &sandbox,
            &rules,
            Exertion::default(),
            &mut rng,
        );
        assert_eq!(body.condition.medication[2][0], 6_590.0);
        assert!((body.condition.stats[UNHAPPINESS] - 24.7).abs() < 0.01);
    }
}
