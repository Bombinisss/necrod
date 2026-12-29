use crate::body_damage::{BodyHealth, Part};
use nec_proto::health::{
    fitness::{EXERCISES, MUSCLE_GROUPS},
    perk_level, ENDURANCE, FATIGUE,
};

const LEG_PARTS: &[Part] = &[
    Part::UpperLegL,
    Part::UpperLegR,
    Part::LowerLegL,
    Part::LowerLegR,
];
const ARM_PARTS: &[Part] = &[
    Part::ForeArmL,
    Part::ForeArmR,
    Part::UpperArmL,
    Part::UpperArmR,
];
const GROUP_PARTS: [&[Part]; MUSCLE_GROUPS.len()] = [
    LEG_PARTS,
    ARM_PARTS,
    &[Part::TorsoUpper],
    &[Part::TorsoLower],
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Exercise {
    pub period_ms: u64,
    pub equipment: Option<&'static str>,
    heavy: bool,
    muscle_mask: u8,
    xp_multiplier: f32,
}

const LEGS: u8 = 1;
const ARMS: u8 = 2;
const CHEST: u8 = 4;
const ABS: u8 = 8;
const EXERCISE_DEFINITIONS: [Exercise; EXERCISES.len()] = [
    Exercise::new(3000, None, false, LEGS, 1.0),
    Exercise::new(1300, None, false, ARMS | CHEST, 1.0),
    Exercise::new(1300, None, false, ABS, 1.0),
    Exercise::new(2400, None, true, LEGS | ARMS | CHEST, 0.8),
    Exercise::new(2200, Some("Base.BarBell"), true, ARMS | CHEST, 1.2),
    Exercise::new(1500, Some("Base.DumbBell"), true, ARMS, 1.8),
    Exercise::new(1900, Some("Base.DumbBell"), true, ARMS, 1.8),
];

impl Exercise {
    const fn new(
        period_ms: u64,
        equipment: Option<&'static str>,
        heavy: bool,
        muscle_mask: u8,
        xp_multiplier: f32,
    ) -> Self {
        Self {
            period_ms,
            equipment,
            heavy,
            muscle_mask,
            xp_multiplier,
        }
    }

    pub fn lookup(name: &str) -> Option<usize> {
        EXERCISES.iter().position(|entry| *entry == name)
    }

    pub fn definition(index: usize) -> Self {
        EXERCISE_DEFINITIONS[index]
    }
}

pub fn repeat(
    body: &mut BodyHealth,
    index: usize,
    load: u8,
    calendar_ms: i64,
    experience: &crate::experience::Rules,
) {
    let definition = Exercise::definition(index);
    let condition = &mut body.condition;
    let history = &mut condition.fitness.exercises[index];
    let fitness_level = perk_level(condition.fitness_xp, true);
    let ln = f64::from(f32::from(fitness_level) / 5.0 + 4.0).ln();
    history.regularity = (history.regularity + (0.08 * 5.0f64.ln() / ln) as f32).clamp(0.0, 100.0);
    history.last_repetition_ms = Some(calendar_ms);
    let regularity = history.regularity;
    let heavy_factor = if definition.heavy { 1.3 } else { 1.0 };
    let endurance = 0.015 * (f64::from(regularity / 50.0 + 50.0).ln() / 51.0f64.ln()) as f32;
    condition.stats[ENDURANCE] =
        (condition.stats[ENDURANCE] - endurance * heavy_factor * f32::from(1 + load / 3)).max(0.0);

    let tired = [0.6, 0.7, 0.8, 0.9]
        .into_iter()
        .take_while(|&threshold| condition.stats[FATIGUE] > threshold)
        .count();
    let soreness = 0.5 * (120.0 - regularity) / 170.0 * heavy_factor * (1 + tired / 3) as f32;
    let mut strength_xp = 0.0;
    let mut fitness_xp = 0.0;
    for (index, ((muscle, strength), fitness)) in condition
        .fitness
        .muscles
        .iter_mut()
        .zip([0.0, 4.0, 2.0, 0.0])
        .zip([4.0, 0.0, 0.0, 2.0])
        .enumerate()
    {
        if definition.muscle_mask & (1 << index) != 0 {
            if muscle.amount == 0.0 {
                muscle.delay_ticks = 72;
            }
            muscle.amount = (muscle.amount + soreness).min(150.0);
            strength_xp += strength;
            fitness_xp += fitness;
        }
    }
    // Stock dedicated truncates the exercise reward before awarding passive XP.
    experience.award(
        condition,
        None,
        "Strength",
        (strength_xp * definition.xp_multiplier).trunc(),
    );
    experience.award(
        condition,
        None,
        "Fitness",
        (fitness_xp * definition.xp_multiplier).trunc(),
    );
}

pub fn advance(body: &mut BodyHealth, from_hours: f64, until_hours: f64, calendar_ms: i64) {
    let from = (from_hours * 6.0).floor() as u64;
    let until = (until_hours * 6.0).floor() as u64;
    let ticks = until.saturating_sub(from);
    if ticks == 0 {
        return;
    }
    for exercise in &mut body.condition.fitness.exercises {
        let Some(last) = exercise.last_repetition_ms else {
            continue;
        };
        let expired = calendar_ms.saturating_sub(last).saturating_sub(86_400_001);
        if expired > 0 {
            let expired_ticks = (1 + expired / 600_000) as u64;
            exercise.regularity -= 0.002 * ticks.min(expired_ticks) as f32;
        }
    }
    for (index, parts) in GROUP_PARTS.into_iter().enumerate() {
        let muscle = &mut body.condition.fitness.muscles[index];
        if muscle.amount <= 0.0 {
            continue;
        }
        let delay = u64::from(muscle.delay_ticks);
        muscle.delay_ticks = delay.saturating_sub(ticks) as u8;
        if ticks >= delay {
            let applications = (ticks - delay.max(1) + 1).min(muscle.amount.ceil() as u64);
            muscle.amount = (muscle.amount - applications as f32).max(0.0);
            for &part in parts {
                let wound = body.part_mut(part);
                wound.stiffness = (wound.stiffness + 2.5 * applications as f32).min(100.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::health::Condition;

    #[test]
    fn pushups_charge_stock_load_and_serialize_delayed_wound_pain() {
        let mut body = BodyHealth::default();
        body.condition.initialize_passive_xp();
        let mut heavy = body.clone();
        let index = Exercise::lookup("pushups").unwrap();
        let experience = crate::experience::Rules::default();
        repeat(&mut body, index, 2, 0, &experience);
        repeat(&mut heavy, index, 3, 0, &experience);
        let cost = 1.0 - body.condition.stats[ENDURANCE];
        assert!((cost - 0.014_925).abs() < 1e-6);
        assert!((1.0 - heavy.condition.stats[ENDURANCE] - 2.0 * cost).abs() < 1e-6);
        assert!((body.condition.fitness.exercises[index].regularity - 0.08).abs() < 1e-6);
        assert_eq!(body.condition.strength_xp, 37_506.0);
        assert_eq!(body.condition.fitness.muscles[1].delay_ticks, 72);
        assert_eq!(
            body.condition.body.parts[Part::ForeArmL as usize].stiffness,
            0.0
        );

        body.condition = Condition::decode_saved(&body.condition.encode_saved()).unwrap();
        advance(&mut body, 0.0, 11.9, 42_840_000);
        assert_eq!(body.condition.fitness.muscles[1].delay_ticks, 1);
        advance(&mut body, 11.9, 12.0, 43_200_000);
        assert_eq!(body.condition.fitness.muscles[1].amount, 0.0);
        assert_eq!(body.part_mut(Part::ForeArmL).stiffness, 2.5);
        assert_eq!(body.part_mut(Part::TorsoUpper).stiffness, 2.5);
        assert_eq!(body.part_mut(Part::TorsoLower).stiffness, 0.0);
    }
}
