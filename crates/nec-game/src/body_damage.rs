//! `BodyDamage.AddRandomDamageFromZombie` as `M5-ZOMBIES.md` 6c2 states it: the damage roll,
//! the 17 parts (enum order = the wire index of `Bite.bodyPart`) with their multipliers, the
//! chance arithmetic of the seven fixed steps (skin traits, behind / side with the
//! `RearVulnerability` refund, `zombie.inactive`), the outcome ladder with `cantBite`, the
//! part choice for a `partIndex < 0`, the 35-name `BloodClothingType` table with clothing
//! blocks and holes, the clamp of a part at `[0, 100]`, overall health as the weighted sum,
//! and drag-down.

use crate::loot::Rng;

/// `BodyPartType` (without `MAX`) in **declaration order**, which is the wire index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    HandL,
    HandR,
    ForeArmL,
    ForeArmR,
    UpperArmL,
    UpperArmR,
    TorsoUpper,
    TorsoLower,
    Head,
    Neck,
    Groin,
    UpperLegL,
    UpperLegR,
    LowerLegL,
    LowerLegR,
    FootL,
    FootR,
}

impl Part {
    pub const ALL: [Part; 17] = [
        Part::HandL,
        Part::HandR,
        Part::ForeArmL,
        Part::ForeArmR,
        Part::UpperArmL,
        Part::UpperArmR,
        Part::TorsoUpper,
        Part::TorsoLower,
        Part::Head,
        Part::Neck,
        Part::Groin,
        Part::UpperLegL,
        Part::UpperLegR,
        Part::LowerLegL,
        Part::LowerLegR,
        Part::FootL,
        Part::FootR,
    ];

    /// The part a `Bite.bodyPart` index names; `MAX` (17) and negatives are not parts.
    pub fn from_index(index: i8) -> Option<Part> {
        usize::try_from(index)
            .ok()
            .and_then(|i| Self::ALL.get(i))
            .copied()
    }

    /// The `damageModifier` column of the spec's table.
    pub fn damage_modifier(self) -> f32 {
        match self {
            Part::HandL | Part::HandR => 0.10,
            Part::ForeArmL | Part::ForeArmR => 0.20,
            Part::UpperArmL | Part::UpperArmR => 0.30,
            Part::TorsoUpper => 0.35,
            Part::TorsoLower | Part::Groin => 0.40,
            Part::UpperLegL | Part::UpperLegR => 0.30,
            Part::LowerLegL | Part::LowerLegR | Part::FootL | Part::FootR => 0.20,
            Part::Head => 0.60,
            Part::Neck => 0.70,
        }
    }

    pub fn bleeding_modifier(self) -> f32 {
        match self {
            Part::HandL | Part::HandR | Part::FootL | Part::FootR => 0.2,
            Part::ForeArmL | Part::ForeArmR | Part::LowerLegL | Part::LowerLegR => 0.3,
            Part::UpperArmL | Part::UpperArmR | Part::UpperLegL | Part::UpperLegR => 0.4,
            Part::TorsoUpper | Part::Groin => 0.5,
            Part::TorsoLower => 0.9,
            Part::Head => 1.0,
            Part::Neck => 1.5,
        }
    }

    pub fn pain_modifier(self) -> f32 {
        match self {
            Part::HandL | Part::HandR | Part::FootL | Part::FootR => 0.5,
            Part::ForeArmL | Part::ForeArmR | Part::UpperArmL | Part::UpperArmR
            | Part::LowerLegL | Part::LowerLegR => 0.6,
            Part::TorsoUpper | Part::Groin | Part::UpperLegL | Part::UpperLegR => 0.7,
            Part::TorsoLower => 0.78,
            Part::Head | Part::Neck => 0.8,
        }
    }
}

/// Step 1: `rand(0..999) / 1000 * (rand(0..9) + 10)`: 0 to 19, mean 7.24.
pub fn roll_damage(rng: &mut Rng) -> f32 {
    let fraction = rng.below(1000) as f32 / 1000.0;
    fraction * (rng.below(10) + 10) as f32
}

/// Each part's health, 100 at the start.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BodyHealth {
    pub condition: nec_proto::health::Condition,
    pub on_fire: bool,
}

impl BodyHealth {
    fn slot(part: Part) -> usize {
        Part::ALL
            .iter()
            .position(|p| *p == part)
            .expect("every part is listed")
    }

    pub fn part(&self, part: Part) -> f32 {
        self.condition.body.parts[Self::slot(part)].health
    }

    pub fn part_mut(&mut self, part: Part) -> &mut nec_proto::health::BodyPart {
        &mut self.condition.body.parts[Self::slot(part)]
    }

    /// `AddDamage` → `BodyPart.ReduceHealth`: the part is clamped at `[0, 100]`.
    pub fn add_damage(&mut self, part: Part, damage: f32) {
        let slot = &mut self.part_mut(part).health;
        *slot = (*slot - damage).clamp(0.0, 100.0);
    }

    /// `BodyDamage.ReduceGeneralHealth` distributes a health loss evenly after weighting.
    pub fn reduce_general_health(&mut self, damage: f32) {
        if damage > 0.0 {
            let share = damage / Part::ALL.len() as f32;
            for part in Part::ALL {
                self.add_damage(part, share / part.damage_modifier());
            }
        }
    }

    /// `BodyDamage.AddGeneralHealth` shares recovery across damaged parts only.
    pub fn add_general_health(&mut self, health: f32) {
        let parts = &mut self.condition.body.parts;
        let damaged = parts.iter().filter(|part| part.health < 100.0).count();
        if health > 0.0 && damaged > 0 {
            let share = health / damaged as f32;
            for part in parts {
                part.health = (part.health + share).clamp(0.0, 100.0);
            }
        }
    }

    /// `calculateOverallHealth` combines weighted part damage with the active pills term.
    pub fn overall(&self) -> f32 {
        let damage: f32 = Part::ALL
            .iter()
            .zip(&self.condition.body.parts)
            .map(|(part, wound)| (100.0 - wound.health) * part.damage_modifier())
            .sum();
        let pills = match self.condition.sleeping_pills {
            10 => 40.0,
            11 => 80.0,
            12.. => 100.0,
            _ => 0.0,
        };
        100.0 - (damage + pills).min(100.0)
    }
}

/// `meleeCombatMod` by weapon level (6c2): `-1` unarmed, `0` and anything below `-1` take the
/// `else` branch, all `-5`.
pub fn melee_combat_mod(weapon_level: i32) -> i32 {
    match weapon_level {
        ..=0 => -5,
        1 => -2,
        2 => 0,
        3 => 1,
        4 => 2,
        5 => 3,
        6 => 4,
        7 | 8 => 5,
        9 => 6,
        _ => 7,
    }
}

/// A (base, bite, laceration) change of 6c2's step 5.
type Triple = (i32, i32, i32);

/// Where the zombie is relative to the character it bites (`testDotSide`, 6c2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Front,
    Behind,
    Left,
    Right,
}

/// Stock `testDotSide`: classify the target relative to the looker's position and direction.
pub fn side(looker: (f32, f32), target: (f32, f32), angle: f32) -> Side {
    let (lx, ly) = (angle.cos(), angle.sin());
    let (dx, dy) = (target.0 - looker.0, target.1 - looker.1);
    let length = (dx * dx + dy * dy).sqrt();
    // `Vector2.normalize` of a zero vector stays zero.
    let (nx, ny) = if length > 0.0 {
        (dx / length, dy / length)
    } else {
        (0.0, 0.0)
    };
    let dot = nx * lx + ny * ly;
    if dot > 0.7 {
        Side::Front
    } else if dot < -0.5 {
        // (6c2 tests `dot < 0.0 and dot < -0.5` in one condition; the second implies the first.)
        Side::Behind
    } else if dx * ly - dy * lx > 0.0 {
        Side::Right
    } else {
        Side::Left
    }
}

/// What the ladder reads (6c2's table of inputs).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiteContext {
    /// The victim's equipped weapon's perk level, `-1` unarmed.
    pub weapon_level: i32,
    /// `getSurroundingAttackingZombies` for the victim; the model uses at least 1.
    pub zombies_attacking: u32,
    pub thick_skinned: bool,
    pub thin_skinned: bool,
    /// `neededZedToDragDown` when `ZombiesDragDown` is on, `None` when it is off.
    pub drag_down_at: Option<u32>,
    /// `testDotSide`.
    pub side: Side,
    /// Sandbox `RearVulnerability`: 1 full rear penalty, 2 half, 3 none.
    pub rear_vulnerability: u8,
    /// `zombie.inactive` (`GameTime.isZombieInactivityPhase()`).
    pub inactive: bool,
    /// `zombie.cantBite()`.
    pub cant_bite: bool,
    /// The zombie's `crawling` state (matters only for a `partIndex < 0`).
    pub crawling: bool,
}

/// `neededZedToDragDown`: 3, or 2 when `ZombieLore.Strength` is 1, or 6 when it is 3 (6c2).
pub fn zombies_needed_to_drag_down(strength: u8) -> u32 {
    match strength {
        1 => 2,
        3 => 6,
        _ => 3,
    }
}

/// How far a hit got up the ladder, and what stopped it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// `rand(100) > base` did not match: the hit did not connect.
    Missed,
    Scratch,
    Laceration,
    Bite,
    /// A garment absorbed it (`rand(100) < defense`): no damage.
    Blocked,
    /// Drag-down: all chances forced to 0, `EndDeath`, the character is killed.
    DragDown,
}

/// The chances `(base, laceration, bite)` after steps 1, 2, 4, 5 and 7 of 6c2's fixed order
/// (step 3, drag-down, is in [`resolve`]; step 6, the part, is [`select_part`]). The spec lists
/// every triple as base / bite / laceration:
///
/// 1. start `15 + meleeCombatMod`, bite 85, laceration 65;
/// 2. `-10 / -30 / -15` per zombie beyond the first;
/// 4. `ThickSkinned` multiplies the base by 1.3 and `ThinSkinned` divides it, truncating;
/// 5. behind `-15 / -25 / -35`, left or right `-30 / -7 / -27`, then the `RearVulnerability`
///    refund (behind: all of it at 1, `+7 / +17 / +23` at 2; side: all of it at 1,
///    `+15 / +4 / +15` at 2); from behind with more than 2 attacking a further `-15` on the
///    bite and the laceration;
/// 7. an inactive zombie adds 20 to all three.
pub fn chances(ctx: &BiteContext) -> (i32, i32, i32) {
    let extra = ctx.zombies_attacking.max(1) as i32 - 1;
    let mut base = 15 + melee_combat_mod(ctx.weapon_level) - 10 * extra;
    let mut laceration = 65 - 15 * extra;
    let mut bite = 85 - 30 * extra;
    if ctx.thick_skinned {
        base = (base as f32 * 1.3) as i32;
    }
    if ctx.thin_skinned {
        base = (base as f32 / 1.3) as i32;
    }
    // (base, bite, laceration) changes
    let (penalty, refund_full, refund_half): (Triple, Triple, Triple) = match ctx.side {
        Side::Front => ((0, 0, 0), (0, 0, 0), (0, 0, 0)),
        Side::Behind => ((-15, -25, -35), (15, 25, 35), (7, 17, 23)),
        Side::Left | Side::Right => ((-30, -7, -27), (30, 7, 27), (15, 4, 15)),
    };
    let refund = match ctx.rear_vulnerability {
        1 => refund_full,
        2 => refund_half,
        _ => (0, 0, 0),
    };
    base += penalty.0 + refund.0;
    bite += penalty.1 + refund.1;
    laceration += penalty.2 + refund.2;
    if ctx.side == Side::Behind && ctx.zombies_attacking > 2 {
        bite -= 15;
        laceration -= 15;
    }
    if ctx.inactive {
        base += 20;
        bite += 20;
        laceration += 20;
    }
    (base, laceration, bite)
}

/// Step 6: the part of a bite whose packet said `partIndex < 0`, with 6c2's exact ranges
/// (all inclusive). `None` is "this attack deals no damage at all" (a crawler, half the time).
pub fn select_part(ctx: &BiteContext, rng: &mut Rng) -> Option<Part> {
    let pick =
        |rng: &mut Rng, low: u32, high: u32| Part::ALL[(low + rng.below(high - low + 1)) as usize];
    if ctx.crawling {
        if rng.below(2) != 0 {
            return None;
        }
        return Some(if rng.below(10) == 0 {
            pick(rng, 10, 16)
        } else {
            pick(rng, 11, 16)
        });
    }
    let mut part = if rng.below(10) == 0 {
        pick(rng, 0, 10)
    } else {
        pick(rng, 0, 9)
    };
    let behind = ctx.side == Side::Behind;
    let side = matches!(ctx.side, Side::Left | Side::Right);
    let neck_chance =
        10 * ctx.zombies_attacking.max(1) + if behind { 5 } else { 0 } + if side { 2 } else { 0 };
    if behind && rng.below(100) < neck_chance {
        part = Part::Neck;
    }
    if part == Part::Head || part == Part::Neck {
        let keep = if behind {
            90
        } else if side {
            80
        } else {
            70
        };
        if rng.below(100) > keep {
            part = pick(rng, 0, 7);
        }
    }
    Some(part)
}

/// A worn garment, as far as the bite model reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Garment {
    /// The parts its `BloodClothingType` list covers.
    pub parts: Vec<Part>,
    pub scratch_defense: f32,
    pub bullet_defense: f32,
    pub bite_defense: f32,
    /// `NeckProtectionModifier`; `None` when the script has none, which is the class default
    /// 1.0 (6c2): the neck is not scaled.
    pub neck_protection: Option<f32>,
    /// Parts where a blocked hit tore a hole (`addHoleFromZombieAttacks`): the garment
    /// defends nothing there any more.
    pub holes: Vec<Part>,
}

/// The parts a `BloodClothingType` name covers: 6c2's 35-name table, nestings expanded.
/// `Back` is in the table but is not one of the 17 parts a bite can name, so it is dropped
/// (`Bag` covers only the back and so covers nothing here). An unknown name covers nothing.
pub fn coverage(name: &str) -> Vec<Part> {
    use Part::*;
    let no_sleeves = || vec![TorsoUpper, TorsoLower];
    let shirt = || [no_sleeves(), vec![UpperArmL, UpperArmR]].concat();
    let long_sleeves = || [shirt(), vec![ForeArmL, ForeArmR]].concat();
    let jacket = || [long_sleeves(), vec![Neck]].concat();
    let shorts = || vec![Groin, UpperLegL, UpperLegR];
    match name {
        "Apron" => vec![TorsoUpper, TorsoLower, UpperLegL, UpperLegR],
        "ShirtNoSleeves" | "JumperNoSleeves" => no_sleeves(),
        "Shirt" => shirt(),
        "ShirtLongSleeves" | "Jumper" => long_sleeves(),
        "Jacket" => jacket(),
        "LongJacket" => [jacket(), shorts()].concat(),
        "ShortsShort" => shorts(),
        "Trousers" => [shorts(), vec![LowerLegL, LowerLegR]].concat(),
        "Shoes" => vec![FootL, FootR],
        "FullHelmet" | "Head" => vec![Head],
        "Hands" => vec![HandL, HandR],
        "Neck" => vec![Neck],
        "Groin" => vec![Groin],
        "UpperBody" => vec![TorsoUpper],
        "LowerBody" => vec![TorsoLower],
        "LowerLegs" => vec![LowerLegL, LowerLegR],
        "UpperLegs" => vec![UpperLegL, UpperLegR],
        "LowerArms" => vec![ForeArmL, ForeArmR],
        "UpperArms" => vec![UpperArmL, UpperArmR],
        "Hand_L" => vec![HandL],
        "Hand_R" => vec![HandR],
        "ForeArm_L" => vec![ForeArmL],
        "ForeArm_R" => vec![ForeArmR],
        "UpperArm_L" => vec![UpperArmL],
        "UpperArm_R" => vec![UpperArmR],
        "UpperLeg_L" => vec![UpperLegL],
        "UpperLeg_R" => vec![UpperLegR],
        "LowerLeg_L" => vec![LowerLegL],
        "LowerLeg_R" => vec![LowerLegR],
        "Foot_L" => vec![FootL],
        "Foot_R" => vec![FootR],
        _ => Vec::new(),
    }
}

/// Back is in the stock clothing coverage list but has no damage or thermal node.
pub fn covers_back(name: &str) -> bool {
    matches!(
        name,
        "ShirtNoSleeves" | "JumperNoSleeves" | "Shirt" | "ShirtLongSleeves"
            | "Jumper" | "Jacket" | "LongJacket" | "Bag"
    )
}

/// One garment's defence at `part`: `scratchDefense` (`biteDefense` for a bite), times
/// `neckProtectionModifier` at the neck; 0 when it does not cover the part or has a hole there.
fn garment_defense(g: &Garment, part: Part, bite: bool) -> f32 {
    defense_for_garment(
        g,
        part,
        if bite {
            g.bite_defense
        } else {
            g.scratch_defense
        },
    )
}

fn defense_for_garment(g: &Garment, part: Part, base: f32) -> f32 {
    if !g.parts.contains(&part) || g.holes.contains(&part) {
        return 0.0;
    }
    if part == Part::Neck {
        base * g.neck_protection.unwrap_or(1.0)
    } else {
        base
    }
}

/// `getBodyPartClothingDefense` (6c2): for each worn garment covering `part`, its defence
/// there, summed and clamped at 100. A garment with a hole at the part counts 0.
pub fn clothing_defense(garments: &[Garment], part: Part, bite: bool) -> f32 {
    garments
        .iter()
        .map(|g| garment_defense(g, part, bite))
        .sum::<f32>()
        .min(100.0)
}

pub fn clothing_bullet_defense(garments: &[Garment], part: Part) -> f32 {
    garments
        .iter()
        .map(|garment| defense_for_garment(garment, part, garment.bullet_defense))
        .sum::<f32>()
        .min(100.0)
}

/// What one landed hit did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiteResult {
    pub outcome: Outcome,
    /// Contact and the rolled attack type before the clothing defense roll.
    pub contact: Option<(Part, Outcome)>,
    /// The part and damage applied, if any.
    pub damage: Option<(Part, f32)>,
}

/// Step 3, the part (step 6, when `part` is `None`) and the ladder of 6c2, then the damage roll:
///
/// ```text
/// if rand(100) > base:                          scratch
///     if rand(100) > laceration:                laceration
///     if rand(100) > bite and !cantBite:        bite
/// ```
///
/// (the laceration and bite tests are siblings under the first, as in the spec's pseudo-code).
/// Every outcome deals damage unless `rand(100) < defense` blocks it, `defense` being the
/// garments' for a scratch or laceration (`bite = false`) or a bite (`bite = true`); a block
/// tears a hole in the garments that defended. Drag-down (`surrounding >= needed`) kills.
pub fn resolve(
    ctx: &BiteContext,
    part: Option<Part>,
    surrounding: u32,
    garments: &mut [Garment],
    body: &mut BodyHealth,
    rng: &mut Rng,
) -> BiteResult {
    if ctx.drag_down_at.is_some_and(|needed| surrounding >= needed) {
        return BiteResult {
            outcome: Outcome::DragDown,
            contact: None,
            damage: None,
        };
    }
    let (base, laceration, bite) = chances(ctx);
    let Some(part) = part.or_else(|| select_part(ctx, rng)) else {
        return BiteResult {
            outcome: Outcome::Missed,
            contact: None,
            damage: None,
        };
    };
    let over = |chance: i32, rng: &mut Rng| rng.below(100) as i32 > chance;
    if !over(base, rng) {
        return BiteResult {
            outcome: Outcome::Missed,
            contact: None,
            damage: None,
        };
    }
    let mut outcome = Outcome::Scratch;
    if over(laceration, rng) {
        outcome = Outcome::Laceration;
    }
    if over(bite, rng) && !ctx.cant_bite {
        outcome = Outcome::Bite;
    }
    let bite_hit = outcome == Outcome::Bite;
    let defense = clothing_defense(garments, part, bite_hit);
    if (rng.below(100) as f32) < defense {
        // `addHoleFromZombieAttacks`: the garments that defended there now have a hole.
        for g in garments.iter_mut() {
            if garment_defense(g, part, bite_hit) > 0.0 {
                g.holes.push(part);
            }
        }
        return BiteResult {
            outcome: Outcome::Blocked,
            contact: Some((part, outcome)),
            damage: None,
        };
    }
    let damage = roll_damage(rng);
    body.add_damage(part, damage);
    BiteResult {
        outcome,
        contact: Some((part, outcome)),
        damage: Some((part, damage)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> BiteContext {
        BiteContext {
            weapon_level: -1,
            zombies_attacking: 1,
            thick_skinned: false,
            thin_skinned: false,
            drag_down_at: Some(3),
            side: Side::Front,
            rear_vulnerability: 3,
            inactive: false,
            cant_bite: false,
            crawling: false,
        }
    }

    #[test]
    fn the_roll_follows_the_formula_between_zero_and_nineteen() {
        let mut rng = Rng::new(7);
        let rolls: Vec<f32> = (0..20_000).map(|_| roll_damage(&mut rng)).collect();
        assert!(rolls.iter().all(|r| (0.0..19.0 + 1e-3).contains(r)));
        let mean = rolls.iter().sum::<f32>() / rolls.len() as f32;
        // 0.4995 * 14.5 = 7.24 (6c2).
        assert!((mean - 7.24).abs() < 0.2, "{mean}");
    }

    #[test]
    fn a_neck_hit_costs_the_bar_more_than_a_hand_hit() {
        // The spec's examples: a 19 to the neck costs 13.3, to a hand 1.9.
        let mut neck = BodyHealth::default();
        neck.add_damage(Part::Neck, 19.0);
        assert!((100.0 - neck.overall() - 13.3).abs() < 1e-3);
        let mut hand = BodyHealth::default();
        hand.add_damage(Part::HandL, 19.0);
        assert!((100.0 - hand.overall() - 1.9).abs() < 1e-3);
    }

    #[test]
    fn a_part_is_clamped_and_the_bar_is_capped_at_zero() {
        let mut body = BodyHealth::default();
        body.add_damage(Part::Head, 250.0);
        assert_eq!(body.part(Part::Head), 0.0);
        for part in Part::ALL {
            body.add_damage(part, 500.0);
        }
        // The multipliers sum to more than 1, so the bar is empty.
        assert_eq!(body.overall(), 0.0);
        assert_eq!(BodyHealth::default().overall(), 100.0);
    }

    #[test]
    fn the_part_index_is_the_enum_order_and_max_is_no_part() {
        assert_eq!(Part::from_index(0), Some(Part::HandL));
        assert_eq!(Part::from_index(8), Some(Part::Head));
        assert_eq!(Part::from_index(9), Some(Part::Neck));
        assert_eq!(Part::from_index(10), Some(Part::Groin));
        assert_eq!(Part::from_index(16), Some(Part::FootR));
        assert_eq!(Part::from_index(17), None);
        assert_eq!(Part::from_index(-1), None);
    }

    #[test]
    fn the_melee_table_and_drag_down_thresholds_are_the_specs() {
        let table: Vec<i32> = [-1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 15]
            .iter()
            .map(|l| melee_combat_mod(*l))
            .collect();
        assert_eq!(table, [-5, -2, 0, 1, 2, 3, 4, 5, 5, 6, 7, 7]);
        assert_eq!(melee_combat_mod(0), -5);
        assert_eq!(melee_combat_mod(-3), -5);
        assert_eq!(zombies_needed_to_drag_down(1), 2);
        assert_eq!(zombies_needed_to_drag_down(2), 3);
        assert_eq!(zombies_needed_to_drag_down(3), 6);
    }

    #[test]
    fn the_chances_follow_the_fixed_order_and_skin_truncates_the_base() {
        // Unarmed, one zombie: 15 - 5, laceration 65, bite 85.
        assert_eq!(chances(&ctx()), (10, 65, 85));
        // Three zombies: two extra: base -20, laceration -30, bite -60.
        let three = BiteContext {
            zombies_attacking: 3,
            ..ctx()
        };
        assert_eq!(chances(&three), (-10, 35, 25));
        let none = BiteContext {
            zombies_attacking: 0,
            ..ctx()
        };
        assert_eq!(chances(&none), (10, 65, 85));
        // Thick: 10 * 1.3 = 13; with a weapon of level 5 the base is 18 and 18 * 1.3 = 23.4 -> 23.
        let thick = BiteContext {
            thick_skinned: true,
            ..ctx()
        };
        assert_eq!(chances(&thick).0, 13);
        let armed = BiteContext {
            weapon_level: 5,
            thick_skinned: true,
            ..ctx()
        };
        assert_eq!(chances(&armed).0, 23);
        // Thin: 10 / 1.3 = 7.69 -> 7.
        let thin = BiteContext {
            thin_skinned: true,
            ..ctx()
        };
        assert_eq!(chances(&thin).0, 7);
    }

    fn shirt(scratch: f32, bite: f32) -> Garment {
        Garment {
            parts: coverage("Shirt"),
            scratch_defense: scratch,
            bullet_defense: 0.0,
            bite_defense: bite,
            neck_protection: None,
            holes: Vec::new(),
        }
    }

    #[test]
    fn the_ladder_shares_follow_the_chances_and_every_outcome_deals_damage() {
        let mut rng = Rng::new(11);
        let mut counts = [0u32; 4];
        let mut body = BodyHealth::default();
        for _ in 0..40_000 {
            let r = resolve(
                &ctx(),
                Some(Part::TorsoUpper),
                1,
                &mut [],
                &mut body,
                &mut rng,
            );
            let slot = match r.outcome {
                Outcome::Missed => 0,
                Outcome::Scratch => 1,
                Outcome::Laceration => 2,
                Outcome::Bite => 3,
                _ => unreachable!(),
            };
            counts[slot] += 1;
            // Only a miss deals nothing.
            assert_eq!(r.damage.is_some(), slot != 0);
        }
        let share = |n: u32| f64::from(n) / 40_000.0;
        // rand(100) > 10 is 89 %; then the laceration (> 65: 34 %) and bite (> 85: 14 %) tests
        // are independent siblings and a bite wins.
        assert!((share(counts[0]) - 0.11).abs() < 0.01);
        assert!((share(counts[3]) - 0.89 * 0.14).abs() < 0.01);
        assert!((share(counts[2]) - 0.89 * 0.86 * 0.34).abs() < 0.01);
        assert!((share(counts[1]) - 0.89 * 0.86 * 0.66).abs() < 0.01);
    }

    #[test]
    fn a_garment_covering_the_part_blocks_by_its_defense_and_others_do_not() {
        let mut rng = Rng::new(5);
        let mut body = BodyHealth::default();
        // Defense 100 blocks the first hit that connects, on a covered part, and tears a hole
        // there; the next hit at that part finds the garment defending nothing.
        let mut armour = [shirt(100.0, 100.0)];
        let mut blocked = false;
        for _ in 0..500 {
            let r = resolve(
                &ctx(),
                Some(Part::TorsoUpper),
                1,
                &mut armour,
                &mut body,
                &mut rng,
            );
            if r.outcome == Outcome::Blocked {
                blocked = true;
                assert_eq!(armour[0].holes, [Part::TorsoUpper]);
                assert_eq!(body, BodyHealth::default());
                break;
            }
        }
        assert!(blocked);
        assert_eq!(clothing_defense(&armour, Part::TorsoUpper, false), 0.0);
        assert_eq!(clothing_defense(&armour, Part::TorsoLower, false), 100.0);
        // A part the shirt does not cover is not protected.
        let mut hurt = false;
        for _ in 0..500 {
            hurt |= resolve(
                &ctx(),
                Some(Part::HandL),
                1,
                &mut armour,
                &mut body,
                &mut rng,
            )
            .damage
            .is_some();
        }
        assert!(hurt);
        // Scratch defence for a scratch, bite defence for a bite; the neck is scaled; capped at 100.
        let g = Garment {
            parts: coverage("Jacket"),
            scratch_defense: 30.0,
            bullet_defense: 0.0,
            bite_defense: 60.0,
            neck_protection: Some(0.5),
            holes: Vec::new(),
        };
        assert_eq!(
            clothing_defense(std::slice::from_ref(&g), Part::TorsoUpper, false),
            30.0
        );
        assert_eq!(
            clothing_defense(std::slice::from_ref(&g), Part::TorsoUpper, true),
            60.0
        );
        assert_eq!(
            clothing_defense(std::slice::from_ref(&g), Part::Neck, false),
            15.0
        );
        assert_eq!(
            clothing_defense(
                &[g.clone(), g.clone(), g.clone(), g],
                Part::TorsoUpper,
                true
            ),
            100.0
        );
        let no_modifier = Garment {
            neck_protection: None,
            ..shirt(40.0, 40.0)
        };
        // The class default is 1.0: the neck is not scaled.
        assert_eq!(clothing_defense(&[no_modifier], Part::Neck, false), 0.0);
        let jacket_no_modifier = Garment {
            parts: coverage("Jacket"),
            neck_protection: None,
            ..shirt(40.0, 40.0)
        };
        assert_eq!(
            clothing_defense(&[jacket_no_modifier], Part::Neck, false),
            40.0
        );
    }

    #[test]
    fn coverage_follows_the_specs_35_name_table() {
        use Part::*;
        assert_eq!(
            coverage("Shirt"),
            [TorsoUpper, TorsoLower, UpperArmL, UpperArmR]
        );
        assert!(coverage("ShirtLongSleeves").contains(&ForeArmL));
        assert_eq!(coverage("Jumper"), coverage("ShirtLongSleeves"));
        assert_eq!(coverage("JumperNoSleeves"), coverage("ShirtNoSleeves"));
        assert!(coverage("Jacket").contains(&Neck));
        assert!(!coverage("Shirt").contains(&Neck));
        let long_jacket = coverage("LongJacket");
        assert!(long_jacket.contains(&Neck) && long_jacket.contains(&Groin));
        assert!(long_jacket.contains(&UpperLegR) && !long_jacket.contains(&LowerLegL));
        assert_eq!(coverage("ShortsShort"), [Groin, UpperLegL, UpperLegR]);
        assert_eq!(coverage("Trousers").len(), 5);
        assert!(coverage("Trousers").contains(&LowerLegR));
        assert_eq!(coverage("Shoes"), [FootL, FootR]);
        assert_eq!(coverage("Apron").len(), 4);
        assert_eq!(coverage("LowerArms"), [ForeArmL, ForeArmR]);
        assert_eq!(coverage("Foot_R"), [FootR]);
        assert_eq!(coverage("Hand_L"), [HandL]);
        // `Back` is no body part a bite can name.
        assert!(coverage("Bag").is_empty());
        assert!(coverage("NotAType").is_empty());
    }

    #[test]
    fn the_side_test_uses_cos_sin_and_the_specs_thresholds() {
        use std::f32::consts::PI;
        let zombie = (0.0, 0.0);
        let player = (2.0, 0.0);
        // Looking along +x at a player on +x: front.
        assert_eq!(side(zombie, player, 0.0), Side::Front);
        // Looking away (angle pi): behind.
        assert_eq!(side(zombie, player, PI), Side::Behind);
        // Looking along +y (south): the player is off to one side. d = dx*ly - dy*lx = 2.
        assert_eq!(side(zombie, player, PI / 2.0), Side::Right);
        assert_eq!(side(zombie, player, -PI / 2.0), Side::Left);
        // dot exactly at the front threshold is not front.
        assert_ne!(side(zombie, player, 0.7_f32.acos() + 0.001), Side::Front);
    }

    #[test]
    fn behind_and_side_penalties_and_the_rear_refund() {
        let behind = |rv, attacking| BiteContext {
            side: Side::Behind,
            rear_vulnerability: rv,
            zombies_attacking: attacking,
            ..ctx()
        };
        // Front: (10, 65, 85). Behind, no refund (3): base -15, bite -25, laceration -35.
        assert_eq!(chances(&behind(3, 1)), (-5, 30, 60));
        // Refund 1 gives all of it back; 2 gives `+7 / +17 / +23`.
        assert_eq!(chances(&behind(1, 1)), (10, 65, 85));
        assert_eq!(chances(&behind(2, 1)), (2, 53, 77));
        // More than two attacking from behind: a further -15 on bite and laceration (plus the
        // two extra zombies' own drops: base -20, laceration -30, bite -60).
        assert_eq!(chances(&behind(3, 3)), (-25, -15, -15));
        let side = |rv| BiteContext {
            side: Side::Left,
            rear_vulnerability: rv,
            ..ctx()
        };
        assert_eq!(chances(&side(3)), (-20, 38, 78));
        assert_eq!(chances(&side(1)), (10, 65, 85));
        assert_eq!(chances(&side(2)), (-5, 53, 82));
    }

    #[test]
    fn an_inactive_zombie_adds_twenty_to_all_three() {
        let inactive = BiteContext {
            inactive: true,
            ..ctx()
        };
        assert_eq!(chances(&inactive), (30, 85, 105));
    }

    #[test]
    fn a_zombie_that_cannot_bite_never_bites() {
        let mut rng = Rng::new(3);
        let mut body = BodyHealth::default();
        let muzzled = BiteContext {
            cant_bite: true,
            ..ctx()
        };
        for _ in 0..5_000 {
            let r = resolve(
                &muzzled,
                Some(Part::TorsoUpper),
                1,
                &mut [],
                &mut body,
                &mut rng,
            );
            assert_ne!(r.outcome, Outcome::Bite);
        }
    }

    #[test]
    fn a_part_is_chosen_inside_the_specs_ranges() {
        let mut rng = Rng::new(9);
        // Standing from the front: hand..groin on one in ten, otherwise hand..neck, and a
        // head or neck survives with 70 % (so never a part outside 0..=10).
        let mut seen = std::collections::HashSet::new();
        for _ in 0..20_000 {
            seen.insert(select_part(&ctx(), &mut rng).unwrap());
        }
        assert_eq!(seen.len(), 11, "hand .. groin");
        assert!(!seen.contains(&Part::UpperLegL));
        // From behind with many attackers the neck chance is high.
        let behind = BiteContext {
            side: Side::Behind,
            zombies_attacking: 9,
            ..ctx()
        };
        let necks = (0..2_000)
            .filter(|_| select_part(&behind, &mut rng) == Some(Part::Neck))
            .count();
        assert!(necks > 1_000, "{necks}");
        // The neck chance is behind-only: from the front a neck is the 10 % draw kept at 70 %.
        let front_necks = (0..20_000)
            .filter(|_| select_part(&ctx(), &mut rng) == Some(Part::Neck))
            .count();
        assert!(front_necks < 20_000 / 5, "{front_necks}");
        // A crawler: half the time nothing, else upper leg .. foot (groin on one in ten).
        let crawler = BiteContext {
            crawling: true,
            ..ctx()
        };
        let mut nothing = 0;
        let mut parts = std::collections::HashSet::new();
        for _ in 0..20_000 {
            match select_part(&crawler, &mut rng) {
                None => nothing += 1,
                Some(part) => {
                    parts.insert(part);
                }
            }
        }
        assert!((nothing as f64 / 20_000.0 - 0.5).abs() < 0.02);
        assert_eq!(parts.len(), 7, "groin, upper legs, lower legs, feet");
        assert!(!parts.contains(&Part::TorsoLower));
    }

    #[test]
    fn enough_zombies_drag_the_character_down_and_nothing_is_rolled() {
        let mut rng = Rng::new(1);
        let mut body = BodyHealth::default();
        let r = resolve(&ctx(), Some(Part::Neck), 3, &mut [], &mut body, &mut rng);
        assert_eq!(r.outcome, Outcome::DragDown);
        assert_eq!(r.damage, None);
        assert_eq!(body, BodyHealth::default());
        // With ZombiesDragDown off it never happens.
        let off = BiteContext {
            drag_down_at: None,
            ..ctx()
        };
        let again = resolve(&off, Some(Part::Neck), 9, &mut [], &mut body, &mut rng);
        assert_ne!(again.outcome, Outcome::DragDown);
    }
}
