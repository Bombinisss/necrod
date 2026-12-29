//! Zombie skin overlays and garment wear from the stock outfit and combat paths.

use super::{OutfitAppearance, OutfitGarment, OutfitRng};
use crate::body_damage::{coverage, Part};
use crate::inventory::ItemCatalog;
use crate::loot::Rng;
use nec_proto::classes::ItemVisual;
use nec_proto::lifecycle::SwingHit;

const PARTS: usize = 18;
const BACK: usize = 17;

struct WearRoll<'a> {
    catalog: &'a ItemCatalog,
    outfit: &'a mut OutfitRng,
    general: &'a mut Rng,
    degradation: u8,
}

const BANDAGES: [&str; 17] = [
    "LeftHand",
    "RightHand",
    "LeftLowerArm",
    "RightLowerArm",
    "LeftUpperArm",
    "RightUpperArm",
    "Chest",
    "Abdomen",
    "Head",
    "Neck",
    "Groin",
    "LeftUpperLeg",
    "RightUpperLeg",
    "LeftLowerLeg",
    "RightLowerLeg",
    "LeftFoot",
    "RightFoot",
];

fn mark(bytes: &mut Vec<u8>, part: usize, value: f32) {
    if bytes.is_empty() {
        bytes.resize(PARTS, 0);
    }
    add_byte(&mut bytes[part], value);
}

fn add_byte(byte: &mut u8, value: f32) {
    *byte = ((f32::from(*byte) / 255.0 + value).clamp(0.0, 1.0) * 255.0) as u8;
}

pub(super) fn garment_coverage(names: &[String]) -> [bool; PARTS] {
    let mut covered = [false; PARTS];
    for name in names {
        if matches!(name.as_str(), "Bag" | "Back") {
            covered[BACK] = true;
        }
        for part in coverage(name) {
            covered[part as usize] = true;
        }
    }
    covered
}

impl OutfitGarment {
    pub(crate) fn stain(&self, layer: usize, catalog: &ItemCatalog) -> Option<f32> {
        let script = &catalog.by_clothing_item(&self.stem)?.script;
        let coverage = garment_coverage(&script.blood_location);
        let total = coverage.iter().filter(|covered| **covered).count();
        let sum: u32 = self.visual.arrays[layer]
            .iter()
            .zip(coverage)
            .filter(|(_, covered)| *covered)
            .map(|(value, _)| u32::from(*value))
            .sum();
        (sum > 0 && total > 0).then(|| sum as f32 * 100.0 / (255.0 * total as f32))
    }
}

impl OutfitAppearance {
    fn apply_mark(
        &mut self,
        layer: usize,
        part: usize,
        value: f32,
        all_layers: bool,
        roll: &mut WearRoll<'_>,
    ) {
        if all_layers {
            add_byte(&mut self.marks.skin[layer][part], 0.05);
            if penetration_stops(self.marks.skin[layer][part], layer, roll) {
                return;
            }
        }
        for garment in self.garments.iter_mut().rev() {
            let Some(info) = roll.catalog.by_clothing_item(&garment.stem) else {
                continue;
            };
            if !garment_coverage(&info.script.blood_location)[part]
                || garment.visual.arrays[2]
                    .get(part)
                    .is_some_and(|hole| *hole != 0)
            {
                continue;
            }
            mark(&mut garment.visual.arrays[layer], part, value);
            if !all_layers || penetration_stops(garment.visual.arrays[layer][part], layer, roll) {
                return;
            }
        }
        if !all_layers {
            add_byte(&mut self.marks.skin[layer][part], 0.05);
        }
    }

    fn hole(&mut self, part: usize, catalog: &ItemCatalog) {
        for garment in self.garments.iter_mut().rev() {
            let Some(info) = catalog.by_clothing_item(&garment.stem) else {
                continue;
            };
            if garment_coverage(&info.script.blood_location)[part]
                && garment.visual.arrays[2]
                    .get(part)
                    .is_none_or(|hole| *hole == 0)
            {
                if info.script.can_have_holes {
                    mark(&mut garment.visual.arrays[2], part, 1.0);
                }
                return;
            }
        }
        self.marks.skin[2][part] = 255;
    }

    fn blood(
        &mut self,
        part: Option<usize>,
        count: usize,
        all_layers: bool,
        roll: &mut WearRoll<'_>,
    ) {
        let (min, max) = match roll.degradation {
            2 => (0.001, 0.01),
            3 => (0.05, 0.10),
            4 => (0.01, 0.05),
            _ => (0.0, 0.0),
        };
        for _ in 0..count {
            let part = part.unwrap_or_else(|| roll.outfit.below(PARTS));
            let value = min + (max - min) * roll.outfit.unit();
            self.apply_mark(0, part, value, all_layers, roll);
        }
    }

    fn dirt(
        &mut self,
        part: Option<usize>,
        count: usize,
        all_layers: bool,
        roll: &mut WearRoll<'_>,
    ) {
        for _ in 0..count {
            let part = part.unwrap_or_else(|| roll.outfit.below(PARTS));
            let value = 0.01 + 0.99 * random_fraction(roll.general);
            self.apply_mark(1, part, value, all_layers, roll);
        }
    }

    /// IsoGridSquare.addCorpse applies ten extra rounds after dressing.
    /// RandomizedWorldBase.createRandomDeadBody adds blood without
    /// IsoGridSquare.addCorpse's additional holes or dirt.
    pub fn story_corpse_blood(&mut self, count: usize, degradation: u8, catalog: &ItemCatalog, rng: &mut Rng) {
        let mut outfit = OutfitRng::new(rng.next_u64());
        let mut roll = WearRoll { catalog, outfit: &mut outfit, general: rng, degradation };
        self.blood(None, count * 28, true, &mut roll);
    }

    pub fn hockey_story_wear(&mut self, degradation: u8, catalog: &ItemCatalog, rng: &mut Rng) {
        let mut outfit = OutfitRng::new(rng.next_u64());
        let mut roll = WearRoll { catalog, outfit: &mut outfit, general: rng, degradation };
        self.blood(Some(Part::Head as usize), 13, true, &mut roll);
        for _ in 0..10 {
            self.blood(None, 13, true, &mut roll);
            let dirt = roll.general.below(3) as usize;
            self.dirt(None, dirt, true, &mut roll);
        }
    }

    pub fn corpse_wear(&mut self, degradation: u8, catalog: &ItemCatalog, rng: &mut Rng) {
        let mut outfit = OutfitRng::new(rng.next_u64());
        let mut roll = WearRoll { catalog, outfit: &mut outfit, general: rng, degradation };
        for _ in 0..10 {
            self.hole(roll.outfit.below(PARTS), catalog);
            // IsoGameCharacter.addBlood uses 20 for bitten plus 8 for a zombie.
            self.blood(None, 28, false, &mut roll);
            let count = 5 + roll.outfit.below(5);
            self.dirt(None, count, false, &mut roll);
        }
    }

    pub(super) fn spawn_wear(
        &mut self,
        degradation: u8,
        age_days: f32,
        catalog: &ItemCatalog,
        wounds: &[&str],
        rng: &mut OutfitRng,
        general_rng: &mut Rng,
    ) {
        // Body-only overlays have a distinct list in HumanVisual, separate from worn items.
        for _ in 0..5 {
            if rng.below(5) == 0 && !wounds.is_empty() {
                self.overlay(wounds[rng.below(wounds.len())], catalog);
            }
        }
        for _ in 0..5 {
            if rng.below(10) == 0 {
                let part = BANDAGES[general_rng.below(BANDAGES.len() as u32) as usize];
                self.overlay(&format!("Bandage_{part}_Blood"), catalog);
            }
        }
        if degradation == 1 {
            return;
        }
        let scale = ((f32::from(degradation) - 1.0) / 2.0).powi(2);
        let age = (age_days / 30.0 * scale) as usize;
        let all_layers = scale >= 1.0;
        let mut roll = WearRoll {
            catalog,
            outfit: rng,
            general: general_rng,
            degradation,
        };
        self.blood(None, 28, false, &mut roll);
        let dirt = (((roll.general.below(15) + 5) as usize + age.min(24)) as f32 * scale) as usize;
        self.dirt(None, dirt, all_layers, &mut roll);
        let chance = 8usize.saturating_sub(age);
        for _ in 0..age.clamp(5, 10) * scale as usize {
            if roll.outfit.below(chance) == 0 {
                self.blood(None, 28, false, &mut roll);
            }
            if roll.outfit.below(chance / 2) == 0 {
                let dirt = 5 + roll.outfit.below(5);
                self.dirt(None, dirt, all_layers, &mut roll);
            }
        }
        for blood in [true, false] {
            for _ in 0..age.clamp(8, 16) * scale as usize {
                if roll.outfit.below(chance / 2) == 0 {
                    let part = roll.outfit.below(PARTS);
                    self.hole(part, catalog);
                    if blood {
                        self.blood(Some(part), 13, false, &mut roll);
                    } else {
                        self.dirt(Some(part), 1, all_layers, &mut roll);
                    }
                }
            }
        }
    }

    pub fn ambulance_dressings(&mut self, catalog: &ItemCatalog, rng: &mut Rng) {
        for _ in 0..7 {
            if rng.below(2) == 0 {
                let part = BANDAGES[rng.below(BANDAGES.len() as u32) as usize];
                self.overlay(&format!("Bandage_{part}_Blood"), catalog);
            }
        }
    }

    pub fn overlay(&mut self, stem: &str, catalog: &ItemCatalog) {
        let Some(info) = catalog.by_clothing_item(stem) else {
            return;
        };
        self.marks.overlays.push(ItemVisual {
            full_type: info.full_type.clone(),
            clothing_item_name: stem.to_owned(),
            tint: Some([255; 3]),
            ..ItemVisual::default()
        });
    }

    /// Reproduce the blood branch using a reported reaction, or a hit flag
    /// when the stock animation reaction is absent. The victim's critical
    /// roll and the stock process's RNG state are unavailable.
    pub fn apply_hit(
        &mut self,
        (hit, reaction): (&SwingHit, &str),
        blunt: Option<bool>,
        degradation: u8,
        catalog: &ItemCatalog,
        general_rng: &mut Rng,
    ) {
        let critical_head =
            hit.hit_head > 0 || matches!(reaction, "ShotHeadFwd" | "ShotHeadFwd02" | "ShotHeadBwd");
        let (part, count) = if critical_head {
            (Part::Head as usize, 28)
        } else if let Some(part) = reaction_part(reaction, hit.hit_legs, general_rng) {
            (part as usize, 13)
        } else if let Some(blunt) = blunt {
            (
                Part::UpperArmL as usize + general_rng.below(6) as usize,
                if blunt { 9 } else { 28 },
            )
        } else {
            return;
        };
        let mut rng = OutfitRng::new(general_rng.next_u64());
        let mut roll = WearRoll {
            catalog,
            outfit: &mut rng,
            general: general_rng,
            degradation,
        };
        self.blood(Some(part), count, true, &mut roll);
    }
}

fn reaction_part(reaction: &str, hit_legs: bool, rng: &mut Rng) -> Option<Part> {
    let limb = |upper, lower, rng: &mut Rng| if rng.below(2) == 0 { lower } else { upper };
    Some(match reaction {
        "ShotChest" | "ShotChestL" | "ShotChestR" | "ShotChestStepL" | "ShotChestStepR" => {
            Part::TorsoUpper
        }
        "ShotBelly" | "ShotBellyStep" => Part::TorsoLower,
        "ShotShoulderL" | "ShotShoulderStepL" => limb(Part::UpperArmL, Part::ForeArmL, rng),
        "ShotShoulderR" | "ShotShoulderStepR" => limb(Part::UpperArmR, Part::ForeArmR, rng),
        "ShotLegL" => limb(Part::UpperLegL, Part::LowerLegL, rng),
        "ShotLegR" => limb(Part::UpperLegR, Part::LowerLegR, rng),
        _ if hit_legs => Part::ALL[Part::UpperLegL as usize + rng.below(4) as usize],
        _ => return None,
    })
}

fn random_fraction(rng: &mut Rng) -> f32 {
    (rng.next_u64() >> 40) as f32 / 16_777_216.0
}

fn penetration_stops(value: u8, layer: usize, roll: &mut WearRoll<'_>) -> bool {
    let chance = 100 - usize::from(value) * 100 / 255;
    if layer == 0 {
        roll.outfit.below(chance) == 0
    } else {
        roll.general.below(chance as u32) == 0
    }
}
