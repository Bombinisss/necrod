//! Stock landing thresholds and health-loss arithmetic. Event validation, random
//! rolls, inventory drops and injuries are handled by the server, not here.

use crate::body_damage::{BodyHealth, Part};
use crate::loot::Rng;

pub const ISO_ACCELERATION: f32 = 5.001_041_4;

pub fn impact_from_height(height: f32) -> f32 {
    ISO_ACCELERATION * (height * 2.0 / ISO_ACCELERATION).sqrt()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    None,
    Light,
    Hard,
    Severe,
    Lethal,
}

pub fn severity(impact: f32) -> Severity {
    if impact >= impact_from_height(3.5) {
        Severity::Lethal
    } else if impact >= impact_from_height(2.5) {
        Severity::Severe
    } else if impact >= impact_from_height(1.5) {
        Severity::Hard
    } else if impact >= impact_from_height(0.35) {
        Severity::Light
    } else {
        Severity::None
    }
}

/// Inputs are authoritative server values and already-resolved stock random rolls.
pub struct LandingInputs {
    pub impact: f32,
    pub carried_weight: f32,
    pub capacity: f32,
    pub fitness: u8,
    pub nimble: u8,
    pub natural_floor: bool,
    /// 1.4 for obese/emaciated, 1.2 for overweight/very underweight, otherwise 1.
    pub weight_trait_multiplier: f32,
    /// Stock rolls uniformly between 0.5 and 1.0.
    pub randomizer: f32,
    pub unscratch: bool,
    pub climbing: bool,
    pub ragdoll: bool,
}

/// Health loss before stock's subsequent injury roll. The caller must only use
/// this after validating the complete fall and performing the avoidance rolls.
pub fn health_reduction(input: &LandingInputs, body: &BodyHealth) -> f32 {
    if input.climbing || input.ragdoll || input.impact < impact_from_height(0.5) {
        return 0.0;
    }
    let alpha = input.impact / impact_from_height(1.5);
    let mut damage = alpha * alpha * 115.0 * input.randomizer;
    damage *= (input.carried_weight / input.capacity).min(1.8);
    if input.natural_floor {
        damage *= 0.8;
    }
    damage *= input.weight_trait_multiplier;
    damage *= (1.0 - f32::from(input.fitness) * 0.05).max(0.1);
    damage *= (1.0 - f32::from(input.nimble) * 0.05).max(0.1);
    if severity(input.impact) == Severity::Lethal {
        if input.unscratch {
            damage *= 0.05;
        } else {
            damage = 1000.0;
        }
    } else if input.unscratch {
        damage = 0.0;
    }
    for part in Part::ALL {
        let wound = &body.condition.body.parts[Part::ALL.iter().position(|p| *p == part).unwrap()];
        let factors = match part {
            Part::Head => (1.01, 1.01, 1.05),
            Part::UpperLegL | Part::UpperLegR | Part::LowerLegL | Part::LowerLegR => {
                (1.01, 1.2, 2.5)
            }
            Part::FootL | Part::FootR => (1.01, 1.05, 1.75),
            Part::UpperArmL | Part::UpperArmR | Part::ForeArmL | Part::ForeArmR => {
                (1.01, 1.15, 1.5)
            }
            Part::HandL | Part::HandR => (1.01, 1.05, 1.25),
            Part::Neck | Part::TorsoUpper | Part::TorsoLower | Part::Groin => (1.01, 1.2, 2.2),
        };
        damage *= if wound.fracture_time > 0.0 {
            factors.2
        } else if wound.deep_wounded {
            factors.1
        } else if wound.bitten
            || wound.scratched
            || wound.bleeding
            || wound.bite_time > 0.0
            || wound.scratch_time > 0.0
            || wound.cut_time > 0.0
            || wound.bullet
            || wound.burn_time > 0.0
        {
            factors.0
        } else {
            1.0
        };
    }
    damage
}

#[derive(Debug, Clone, PartialEq)]
pub struct LandingOutcome {
    pub health_reduction: f32,
    pub injuries: Vec<LandingInjury>,
    pub hard_impact: bool,
    pub try_drop_helmet: bool,
}

/// Resolve a landing using stock's avoidance and damage rolls. The caller must
/// validate the event first and commit the returned body with inventory changes.
pub fn resolve_landing(
    input: &mut LandingInputs,
    body: &mut BodyHealth,
    injury_severity: u8,
    bone_fractures: bool,
    rng: &mut Rng,
    before_damage: impl FnOnce(bool, &mut BodyHealth, &mut Rng),
) -> LandingOutcome {
    let damaging = !input.climbing && !input.ragdoll && input.impact >= impact_from_height(0.5);
    if !damaging {
        return LandingOutcome {
            health_reduction: 0.0,
            injuries: Vec::new(),
            hard_impact: false,
            try_drop_helmet: false,
        };
    }
    input.unscratch = rng.below(80u32.saturating_sub(u32::from(input.nimble)).max(1)) == 0;
    input.randomizer = 0.5 + crate::condition::random_unit(rng) * 0.5;
    if input.natural_floor && !input.unscratch {
        input.unscratch = rng.below(65u32.saturating_sub(u32::from(input.nimble)).max(1)) == 0;
    }
    let hard = input.impact >= impact_from_height(1.5);
    // Stock rolls for the falling clothing before applying damage and injuries.
    before_damage(hard, body, rng);
    let damage = health_reduction(input, body);
    body.reduce_general_health(damage);
    let injuries = roll_injuries(input, damage, bone_fractures, body, injury_severity, rng);
    LandingOutcome {
        health_reduction: damage,
        injuries,
        hard_impact: hard,
        try_drop_helmet: true,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjuryKind {
    Fracture,
    DeepWound,
    Stiffness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LandingInjury {
    pub part: Part,
    pub kind: InjuryKind,
}

/// Apply stock's fracture, deep-wound or stiffness outcome to one body part.
/// `injury_severity` is the stock sandbox setting (1, 2 or 3).
pub fn apply_injury(
    body: &mut BodyHealth,
    injury: LandingInjury,
    injury_severity: u8,
    rng: &mut Rng,
) {
    use crate::condition::{has_trait, random_unit};
    let fast = has_trait(&body.condition, "fasthealer");
    let slow = has_trait(&body.condition, "slowhealer");
    let severity = match injury_severity {
        1 => 0.5,
        3 => 1.5,
        _ => 1.0,
    };
    let wound = body.part_mut(injury.part);
    match injury.kind {
        InjuryKind::Fracture => {
            let healing = if fast {
                0.6
            } else if slow {
                1.8
            } else {
                1.0
            };
            wound.fracture_time = (50 + rng.below(30)) as f32 * healing * severity;
        }
        InjuryKind::Stiffness => wound.stiffness = 100.0,
        InjuryKind::DeepWound => {
            let normal = 15.0 + 5.0 * random_unit(rng);
            let duration = if fast {
                11.0 + 4.0 * random_unit(rng)
            } else if slow {
                20.0 + 12.0 * random_unit(rng)
            } else {
                normal
            };
            wound.deep_wound_time = duration * severity;
            wound.deep_wounded = true;
            wound.bleeding = true;
            wound.bleeding_stemmed = false;
            wound.cauterized = false;
            wound.bandaged = false;
            wound.stitched = false;
            let mut roll = |min: f32, max: f32| min + (max - min) * random_unit(rng);
            let mut bleeding = 0.0;
            if wound.scratched {
                bleeding += roll(wound.scratch_time * 0.3, wound.scratch_time * 0.6);
            }
            if wound.cut {
                bleeding += roll(wound.cut_time * 0.7, wound.cut_time);
            }
            if wound.burn_time > 0.0 {
                bleeding += roll(wound.burn_time * 0.3, wound.burn_time * 0.6);
            }
            bleeding += roll(wound.deep_wound_time * 0.7, wound.deep_wound_time);
            if wound.glass {
                bleeding += roll(5.0, 10.0);
            }
            if wound.bullet {
                bleeding += roll(5.0, 10.0);
            }
            if wound.bitten {
                bleeding += roll(7.5, 15.0);
            }
            wound.bleeding_time = bleeding * severity * injury.part.bleeding_modifier();
            wound.bleeding = wound.bleeding_time > 0.0;
        }
    }
}

/// Apply each injury before rolling the next one, as stock wound setters
/// consume random draws for their duration and bleeding.
fn roll_injuries(
    input: &LandingInputs,
    health_reduction: f32,
    bone_fractures: bool,
    body: &mut BodyHealth,
    injury_severity: u8,
    rng: &mut Rng,
) -> Vec<LandingInjury> {
    if health_reduction <= 0.0 || rng.below(100) as f32 >= health_reduction {
        return Vec::new();
    }
    let alpha = input.impact / impact_from_height(1.5);
    let mut chance = (alpha * alpha * 55.0) as i32;
    // A positive load divided by zero capacity narrows to i32::MAX
    // in Java. Its subsequent integer additions wrap.
    if input.capacity - input.carried_weight < 2.0 {
        chance = (chance as f32 + input.carried_weight / input.capacity * 20.0) as i32;
    }
    if input.weight_trait_multiplier >= 1.4 {
        chance = chance.wrapping_add(20);
    } else if input.weight_trait_multiplier >= 1.2 {
        chance = chance.wrapping_add(10);
    }
    if input.fitness > 4 {
        chance = (chance as f32 - f32::from(input.fitness - 4) * 1.5) as i32;
    }
    chance = (chance as f32 - f32::from(input.nimble) * 1.5) as i32;
    let severe = input.impact >= impact_from_height(2.5);
    let hard = input.impact >= impact_from_height(1.5);
    let first_is_leg = !severe && (!hard || rng.below(2) != 0);
    let count = if severe { 2 } else { 1 };
    (0..count)
        .map(|index| {
            let start = if index == 0 && first_is_leg { 11 } else { 0 };
            let part = Part::ALL[start + rng.below((17 - start) as u32) as usize];
            let kind = if (rng.below(100) as i32) < chance && bone_fractures {
                InjuryKind::Fracture
            } else if (rng.below(100) as i32) < chance.wrapping_add(10) {
                InjuryKind::DeepWound
            } else {
                InjuryKind::Stiffness
            };
            let injury = LandingInjury { part, kind };
            apply_injury(body, injury, injury_severity, rng);
            injury
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loaded_zero_capacity_landing_uses_stock_integer_overflow_rules() {
        let mut input = inputs(1.5);
        input.capacity = 0.0;
        for (weight_trait, fractures, expected) in [
            (1.0, true, InjuryKind::Fracture),
            (1.0, false, InjuryKind::Stiffness),
            (1.2, true, InjuryKind::Stiffness),
            (1.4, true, InjuryKind::Stiffness),
        ] {
            input.weight_trait_multiplier = weight_trait;
            let injuries = roll_injuries(
                &input, 100.0, fractures, &mut BodyHealth::default(), 2, &mut Rng::new(1),
            );
            assert_eq!(injuries.len(), 1);
            assert_eq!(injuries[0].kind, expected);
        }
    }

    fn inputs(height: f32) -> LandingInputs {
        LandingInputs {
            impact: impact_from_height(height),
            carried_weight: 10.0,
            capacity: 10.0,
            fitness: 0,
            nimble: 0,
            natural_floor: false,
            weight_trait_multiplier: 1.0,
            randomizer: 1.0,
            unscratch: false,
            climbing: false,
            ragdoll: false,
        }
    }

    #[test]
    fn stock_threshold_boundaries() {
        for (height, expected) in [
            (0.35, Severity::Light),
            (1.5, Severity::Hard),
            (2.5, Severity::Severe),
            (3.5, Severity::Lethal),
        ] {
            assert_eq!(severity(impact_from_height(height)), expected);
            assert_ne!(severity(impact_from_height(height) - 0.001), expected);
        }
        assert_eq!(health_reduction(&inputs(0.49), &BodyHealth::default()), 0.0);
    }

    #[test]
    fn stock_health_multipliers_and_avoidance() {
        let mut body = BodyHealth::default();
        let mut i = inputs(1.5);
        assert!((health_reduction(&i, &body) - 115.0).abs() < 0.001);
        i.natural_floor = true;
        i.fitness = 4;
        i.nimble = 2;
        i.weight_trait_multiplier = 1.2;
        body.part_mut(Part::LowerLegL).fracture_time = 10.0;
        assert!((health_reduction(&i, &body) - 115.0 * 0.8 * 0.8 * 0.9 * 1.2 * 2.5).abs() < 0.001);
        i.unscratch = true;
        assert_eq!(health_reduction(&i, &body), 0.0);
        i = inputs(3.5);
        assert_eq!(health_reduction(&i, &BodyHealth::default()), 1000.0);
        i.unscratch = true;
        assert!(health_reduction(&i, &BodyHealth::default()) > 0.0);
        i.climbing = true;
        assert_eq!(health_reduction(&i, &body), 0.0);
    }

    #[test]
    fn existing_injuries_apply_one_stock_multiplier_per_part_in_severity_order() {
        let input = inputs(1.5);
        for (parts, deep, fracture) in [
            (&[Part::Head][..], 1.01, 1.05),
            (&[Part::UpperLegL, Part::UpperLegR, Part::LowerLegL, Part::LowerLegR], 1.2, 2.5),
            (&[Part::FootL, Part::FootR], 1.05, 1.75),
            (&[Part::UpperArmL, Part::UpperArmR, Part::ForeArmL, Part::ForeArmR], 1.15, 1.5),
            (&[Part::HandL, Part::HandR], 1.05, 1.25),
            (&[Part::Neck, Part::TorsoUpper, Part::TorsoLower, Part::Groin], 1.2, 2.2),
        ] {
            for &part in parts {
                let mut body = BodyHealth::default();
                let check = |body: &BodyHealth, multiplier: f32| {
                    let loss = health_reduction(&input, body);
                    assert!((loss - 115.0 * multiplier).abs() < 0.001, "{part:?}: {loss}");
                };
                body.part_mut(part).stiffness = 75.0;
                check(&body, 1.0);
                body.part_mut(part).cut_time = 3.0;
                body.part_mut(part).bleeding = true;
                check(&body, 1.01);
                body.part_mut(part).deep_wounded = true;
                check(&body, deep);
                body.part_mut(part).fracture_time = 3.0;
                check(&body, fracture);
            }
        }
        let mut body = BodyHealth::default();
        body.part_mut(Part::HandR).deep_wounded = true;
        body.part_mut(Part::TorsoLower).fracture_time = 1.0;
        body.part_mut(Part::FootL).burn_time = 1.0;
        let expected = 115.0 * 1.05 * 2.2 * 1.01;
        assert!((health_reduction(&input, &body) - expected).abs() < 0.001);
    }

    #[test]
    fn load_caps_before_ground_weight_and_skill_modifiers_and_lethal_avoidance() {
        let body = BodyHealth::default();
        let mut input = inputs(1.5);
        input.fitness = 10;
        input.nimble = 10;
        input.randomizer = 0.5;
        input.natural_floor = true;
        for factor in [1.0, 1.2, 1.4] {
            input.weight_trait_multiplier = factor;
            for (load, ratio) in [(0.0, 0.0), (5.0, 0.5), (18.0, 1.8), (30.0, 1.8)] {
                input.carried_weight = load;
                let expected = 115.0 * 0.5 * ratio * 0.8 * factor * 0.5 * 0.5;
                assert!((health_reduction(&input, &body) - expected).abs() < 0.001);
            }
        }
        input.impact = impact_from_height(3.5);
        input.unscratch = true;
        let expected = 3.5 / 1.5 * 115.0 * 0.5 * 1.8 * 0.8 * 1.4 * 0.25 * 0.05;
        assert!((health_reduction(&input, &body) - expected).abs() < 0.001);
        input.ragdoll = true;
        assert_eq!(health_reduction(&input, &body), 0.0);
    }

    #[test]
    fn landing_injury_scope_and_fracture_option() {
        for seed in 0..100 {
            let mut rng = Rng::new(seed);
            let mut body = BodyHealth::default();
            let light = roll_injuries(&inputs(1.0), 100.0, false, &mut body, 2, &mut rng);
            assert_eq!(light.len(), 1);
            assert!(Part::ALL[11..].contains(&light[0].part));
            assert_ne!(light[0].kind, InjuryKind::Fracture);
            let severe = roll_injuries(&inputs(2.5), 100.0, false, &mut body, 2, &mut rng);
            assert_eq!(severe.len(), 2);
            assert!(severe.iter().all(|i| i.kind != InjuryKind::Fracture));
        }
        assert!(roll_injuries(&inputs(1.0), 0.0, true, &mut BodyHealth::default(), 2, &mut Rng::new(1)).is_empty());
    }

    #[test]
    fn severe_landing_rolls_each_fracture_duration_before_the_next_part() {
        let mut expected = Rng::new(42);
        expected.below(100); // Injury admission.
        let expected = [(); 2].map(|()| {
            let part = Part::ALL[expected.below(17) as usize];
            expected.below(100); // Each fracture roll succeeds at this load and height.
            let duration = (50 + expected.below(30)) as f32;
            (LandingInjury { part, kind: InjuryKind::Fracture }, duration)
        });
        let mut body = BodyHealth::default();
        let injuries = roll_injuries(&inputs(2.5), 100.0, true, &mut body, 2, &mut Rng::new(42));
        assert_eq!(injuries.as_slice(), expected.map(|(injury, _)| injury));
        let (second, duration) = expected[1];
        assert_eq!(body.part_mut(second.part).fracture_time, duration);
    }

    #[test]
    fn healer_traits_and_injury_severity_scale_landing_wounds_together() {
        for (name, factor, low, high) in [
            ("fasthealer", 0.6, 11.0, 15.0),
            ("slowhealer", 1.8, 20.0, 32.0),
        ] {
            for (severity, scale) in [(1, 0.5), (2, 1.0), (3, 1.5)] {
                let mut body = BodyHealth::default();
                body.condition.traits.push(format!("base:{name}"));
                let mut rng = Rng::new(72);
                let mut expected = rng.clone();
                let part = Part::LowerLegL;
                let fracture = LandingInjury { part, kind: InjuryKind::Fracture };
                apply_injury(&mut body, fracture, severity, &mut rng);
                let raw = (50 + expected.below(30)) as f32;
                assert_eq!(body.part_mut(part).fracture_time, raw * factor * scale);

                let cut = LandingInjury { part, kind: InjuryKind::DeepWound };
                apply_injury(&mut body, cut, severity, &mut rng);
                crate::condition::random_unit(&mut expected);
                let raw = low + (high - low) * crate::condition::random_unit(&mut expected);
                assert_eq!(body.part_mut(part).deep_wound_time, raw * scale);
            }
        }
    }

    #[test]
    fn landing_injuries_update_body_and_sandbox_severity() {
        let mut body = BodyHealth::default();
        let mut rng = Rng::new(42);
        let leg = LandingInjury {
            part: Part::UpperLegL,
            kind: InjuryKind::Fracture,
        };
        apply_injury(&mut body, leg, 3, &mut rng);
        assert!((75.0..120.0).contains(&body.part_mut(leg.part).fracture_time));
        let arm = LandingInjury {
            part: Part::ForeArmR,
            kind: InjuryKind::DeepWound,
        };
        body.part_mut(arm.part).bandaged = true;
        apply_injury(&mut body, arm, 1, &mut rng);
        let wound = body.part_mut(arm.part);
        assert!((7.5..10.0).contains(&wound.deep_wound_time));
        assert!(wound.deep_wounded && wound.bleeding && wound.bleeding_time > 0.0);
        assert!(!wound.bandaged);
        body.condition.traits.push("base:fasthealer".to_owned());
        let mut expected = Rng::new(19);
        crate::condition::random_unit(&mut expected); // The normal roll is replaced.
        let duration = 11.0 + 4.0 * crate::condition::random_unit(&mut expected);
        apply_injury(&mut body, arm, 2, &mut Rng::new(19));
        assert_eq!(body.part_mut(arm.part).deep_wound_time, duration);
        let hand = LandingInjury {
            part: Part::HandL,
            kind: InjuryKind::Stiffness,
        };
        apply_injury(&mut body, hand, 2, &mut rng);
        assert_eq!(body.part_mut(hand.part).stiffness, 100.0);
    }

    #[test]
    fn resolving_landing_updates_body_and_selects_stock_item_effect() {
        let mut rng = Rng::new(15);
        let mut body = BodyHealth::default();
        let before = body.overall();
        let mut gear_roll = None;
        let outcome = resolve_landing(&mut inputs(1.5), &mut body, 2, true, &mut rng, |hard, _, rng| {
            assert!(hard);
            gear_roll = Some(rng.below(100));
        });
        let mut expected = Rng::new(15);
        expected.below(80);
        crate::condition::random_unit(&mut expected);
        assert_eq!(gear_roll, Some(expected.below(100)));
        assert!(outcome.hard_impact);
        assert!(outcome.try_drop_helmet);
        assert!(outcome.health_reduction > 0.0);
        assert!(body.overall() < before);
        let light = resolve_landing(
            &mut inputs(0.7),
            &mut BodyHealth::default(),
            2,
            true,
            &mut rng,
            |_, _, _| {},
        );
        assert!(!light.hard_impact && light.try_drop_helmet);
        let nondamaging = resolve_landing(
            &mut inputs(0.4),
            &mut BodyHealth::default(),
            2,
            true,
            &mut rng,
            |_, _, _| panic!("nondamaging landings do not roll for gear"),
        );
        assert!(!nondamaging.hard_impact && !nondamaging.try_drop_helmet);
    }
}
