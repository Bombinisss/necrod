//! Build 42 body damage, condition, and medical synchronization.

use crate::player::{BODY_PART_COUNT, FRESH_STATS, STAT_COUNT};
use crate::writer::{put_f32, put_f64, put_i16, put_i32, put_i64};
use crate::{write_utf, DecodeError, Reader};
use std::collections::BTreeMap;

pub mod fitness;
pub mod thermal;
use thermal::ThermalState;

pub const BANDAGE_MASK: u64 = 0xc001966b8e;
pub const BOREDOM: usize = 1;
pub const DISCOMFORT: usize = 2;
pub const ENDURANCE: usize = 3;
pub const FATIGUE: usize = 4;
pub const FITNESS: usize = 5;
pub const FOOD_SICKNESS: usize = 6;
pub const HUNGER: usize = 7;
pub const INTOXICATION: usize = 9;
pub const NICOTINE_WITHDRAWAL: usize = 11;
pub const NICOTINE_WITHDRAWAL_MAX: f32 = 0.51;
pub const THIRST: usize = 19;
pub const PAIN: usize = 12;
pub const PANIC: usize = 13;
pub const POISON: usize = 14;
pub const SICKNESS: usize = 16;
pub const STRESS: usize = 17;
pub const TEMPERATURE: usize = 18;
pub const UNHAPPINESS: usize = 20;
pub const WETNESS: usize = 21;
pub const ZOMBIE_INFECTION: usize = 23;
pub const ZOMBIE_FEVER: usize = 22;

#[derive(Debug, Clone, PartialEq)]
pub struct BodyPart {
    pub health: f32,
    pub bandaged: bool,
    pub bitten: bool,
    pub bleeding: bool,
    pub bleeding_stemmed: bool,
    pub cauterized: bool,
    pub scratched: bool,
    pub stitched: bool,
    pub deep_wounded: bool,
    pub infected: bool,
    pub fake_infected: bool,
    pub bandage_life: f32,
    pub scratch_time: f32,
    pub bite_time: f32,
    pub alcoholic_bandage: bool,
    pub wound_infection: f32,
    pub infected_wound: bool,
    pub bleeding_time: f32,
    pub deep_wound_time: f32,
    pub glass: bool,
    pub stitch_time: f32,
    pub alcohol_level: f32,
    pub additional_pain: f32,
    pub bandage_type: String,
    pub bandage_xp: bool,
    pub stitch_xp: bool,
    pub splint_xp: bool,
    pub fracture_time: f32,
    pub splint: bool,
    pub splint_factor: f32,
    pub bullet: bool,
    pub burn_time: f32,
    pub need_burn_wash: bool,
    pub last_burn_wash: f32,
    pub splint_item: String,
    pub plantain: f32,
    pub comfrey: f32,
    pub garlic: f32,
    pub cut: bool,
    pub cut_time: f32,
    pub stiffness: f32,
    pub wetness: f32,
}

impl Default for BodyPart {
    fn default() -> Self {
        Self {
            health: 100.0,
            bandaged: false,
            bitten: false,
            bleeding: false,
            bleeding_stemmed: false,
            cauterized: false,
            scratched: false,
            stitched: false,
            deep_wounded: false,
            infected: false,
            fake_infected: false,
            bandage_life: 0.0,
            scratch_time: 0.0,
            bite_time: 0.0,
            alcoholic_bandage: false,
            wound_infection: 0.0,
            infected_wound: false,
            bleeding_time: 0.0,
            deep_wound_time: 0.0,
            glass: false,
            stitch_time: 0.0,
            alcohol_level: 0.0,
            additional_pain: 0.0,
            bandage_type: String::new(),
            bandage_xp: true,
            stitch_xp: true,
            splint_xp: true,
            fracture_time: 0.0,
            splint: false,
            splint_factor: 0.0,
            bullet: false,
            burn_time: 0.0,
            need_burn_wash: false,
            last_burn_wash: 0.0,
            splint_item: String::new(),
            plantain: 0.0,
            comfrey: 0.0,
            garlic: 0.0,
            cut: false,
            cut_time: 0.0,
            stiffness: 0.0,
            wetness: 0.0,
        }
    }
}

impl BodyPart {
    fn write_save(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.cut));
        out.push(u8::from(self.bitten));
        out.push(u8::from(self.scratched));
        out.push(u8::from(self.bandaged));
        out.push(u8::from(self.bleeding));
        out.push(u8::from(self.deep_wounded));
        out.push(u8::from(self.fake_infected));
        out.push(u8::from(self.infected));
        put_f32(out, self.health);
        if self.bandaged {
            put_f32(out, self.bandage_life);
        }
        out.push(u8::from(self.infected_wound));
        if self.infected_wound {
            put_f32(out, self.wound_infection);
        }
        put_f32(out, self.cut_time);
        put_f32(out, self.bite_time);
        put_f32(out, self.scratch_time);
        put_f32(out, self.bleeding_time);
        put_f32(out, self.alcohol_level);
        put_f32(out, self.additional_pain);
        put_f32(out, self.deep_wound_time);
        out.push(u8::from(self.glass));
        out.push(u8::from(self.bandage_xp));
        out.push(u8::from(self.stitched));
        put_f32(out, self.stitch_time);
        out.push(u8::from(self.stitch_xp));
        out.push(u8::from(self.splint_xp));
        put_f32(out, self.fracture_time);
        out.push(u8::from(self.splint));
        if self.splint {
            put_f32(out, self.splint_factor);
        }
        out.push(u8::from(self.bullet));
        put_f32(out, self.burn_time);
        out.push(u8::from(self.need_burn_wash));
        put_f32(out, self.last_burn_wash);
        write_utf(out, &self.splint_item);
        write_utf(out, &self.bandage_type);
        put_f32(out, self.cut_time);
        put_f32(out, self.wetness);
        put_f32(out, self.stiffness);
        put_f32(out, self.comfrey);
        put_f32(out, self.garlic);
        put_f32(out, self.plantain);
    }

    fn read_save(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let mut part = Self {
            cut: reader.bool()?,
            bitten: reader.bool()?,
            scratched: reader.bool()?,
            bandaged: reader.bool()?,
            bleeding: reader.bool()?,
            deep_wounded: reader.bool()?,
            fake_infected: reader.bool()?,
            infected: reader.bool()?,
            health: reader.f32()?,
            ..Self::default()
        };
        if part.bandaged {
            part.bandage_life = reader.f32()?;
        }
        part.infected_wound = reader.bool()?;
        if part.infected_wound {
            part.wound_infection = reader.f32()?;
        }
        part.cut_time = reader.f32()?;
        part.bite_time = reader.f32()?;
        part.scratch_time = reader.f32()?;
        part.bleeding_time = reader.f32()?;
        part.alcohol_level = reader.f32()?;
        part.additional_pain = reader.f32()?;
        part.deep_wound_time = reader.f32()?;
        part.glass = reader.bool()?;
        part.bandage_xp = reader.bool()?;
        part.stitched = reader.bool()?;
        part.stitch_time = reader.f32()?;
        part.stitch_xp = reader.bool()?;
        part.splint_xp = reader.bool()?;
        part.fracture_time = reader.f32()?;
        part.splint = reader.bool()?;
        if part.splint {
            part.splint_factor = reader.f32()?;
        }
        part.bullet = reader.bool()?;
        part.burn_time = reader.f32()?;
        part.need_burn_wash = reader.bool()?;
        part.last_burn_wash = reader.f32()?;
        part.splint_item = reader.utf()?;
        part.bandage_type = reader.utf()?;
        part.cut_time = reader.f32()?;
        part.wetness = reader.f32()?;
        part.stiffness = reader.f32()?;
        part.comfrey = reader.f32()?;
        part.garlic = reader.f32()?;
        part.plantain = reader.f32()?;
        Ok(part)
    }

    fn write_tag(&self, tag: u8, out: &mut Vec<u8>) {
        match tag {
            1 => put_f32(out, self.health),
            2 => out.push(u8::from(self.bandaged)),
            3 => out.push(u8::from(self.bitten)),
            4 => out.push(u8::from(self.bleeding)),
            5 => out.push(u8::from(self.bleeding_stemmed)),
            6 => out.push(u8::from(self.cauterized)),
            7 => out.push(u8::from(self.scratched)),
            8 => out.push(u8::from(self.stitched)),
            9 => out.push(u8::from(self.deep_wounded)),
            10 => out.push(u8::from(self.infected)),
            11 => out.push(u8::from(self.fake_infected)),
            12 => put_f32(out, self.bandage_life),
            13 => put_f32(out, self.scratch_time),
            14 => put_f32(out, self.bite_time),
            15 => out.push(u8::from(self.alcoholic_bandage)),
            16 => put_f32(out, self.wound_infection),
            17 => out.push(u8::from(self.infected_wound)),
            18 => put_f32(out, self.bleeding_time),
            19 => put_f32(out, self.deep_wound_time),
            20 => out.push(u8::from(self.glass)),
            21 => put_f32(out, self.stitch_time),
            22 => put_f32(out, self.alcohol_level),
            23 => put_f32(out, self.additional_pain),
            24 => write_utf(out, &self.bandage_type),
            25 => out.push(u8::from(self.bandage_xp)),
            26 => out.push(u8::from(self.stitch_xp)),
            27 => out.push(u8::from(self.splint_xp)),
            28 => put_f32(out, self.fracture_time),
            29 => out.push(u8::from(self.splint)),
            30 => put_f32(out, self.splint_factor),
            31 => out.push(u8::from(self.bullet)),
            32 => put_f32(out, self.burn_time),
            33 => out.push(u8::from(self.need_burn_wash)),
            34 => put_f32(out, self.last_burn_wash),
            35 => write_utf(out, &self.splint_item),
            36 => put_f32(out, self.plantain),
            37 => put_f32(out, self.comfrey),
            38 => put_f32(out, self.garlic),
            39 => out.push(u8::from(self.cut)),
            40 => put_f32(out, self.cut_time),
            41 => put_f32(out, self.stiffness),
            _ => {}
        }
    }

    fn changed(&self, previous: &Self, tag: u8) -> bool {
        match tag {
            1 => different_float(self.health, previous.health),
            2 => self.bandaged != previous.bandaged,
            3 => self.bitten != previous.bitten,
            4 => self.bleeding != previous.bleeding,
            5 => self.bleeding_stemmed != previous.bleeding_stemmed,
            6 => self.cauterized != previous.cauterized,
            7 => self.scratched != previous.scratched,
            8 => self.stitched != previous.stitched,
            9 => self.deep_wounded != previous.deep_wounded,
            10 => self.infected != previous.infected,
            11 => self.fake_infected != previous.fake_infected,
            12 => different_float(self.bandage_life, previous.bandage_life),
            13 => different_float(self.scratch_time, previous.scratch_time),
            14 => different_float(self.bite_time, previous.bite_time),
            15 => self.alcoholic_bandage != previous.alcoholic_bandage,
            16 => different_float(self.wound_infection, previous.wound_infection),
            17 => self.infected_wound != previous.infected_wound,
            18 => different_float(self.bleeding_time, previous.bleeding_time),
            19 => different_float(self.deep_wound_time, previous.deep_wound_time),
            20 => self.glass != previous.glass,
            21 => different_float(self.stitch_time, previous.stitch_time),
            22 => different_float(self.alcohol_level, previous.alcohol_level),
            23 => different_float(self.additional_pain, previous.additional_pain),
            24 => self.bandage_type != previous.bandage_type,
            25 => self.bandage_xp != previous.bandage_xp,
            26 => self.stitch_xp != previous.stitch_xp,
            27 => self.splint_xp != previous.splint_xp,
            28 => different_float(self.fracture_time, previous.fracture_time),
            29 => self.splint != previous.splint,
            30 => different_float(self.splint_factor, previous.splint_factor),
            31 => self.bullet != previous.bullet,
            32 => different_float(self.burn_time, previous.burn_time),
            33 => self.need_burn_wash != previous.need_burn_wash,
            34 => different_float(self.last_burn_wash, previous.last_burn_wash),
            35 => self.splint_item != previous.splint_item,
            36 => different_float(self.plantain, previous.plantain),
            37 => different_float(self.comfrey, previous.comfrey),
            38 => different_float(self.garlic, previous.garlic),
            39 => self.cut != previous.cut,
            40 => different_float(self.cut_time, previous.cut_time),
            41 => different_float(self.stiffness, previous.stiffness),
            _ => false,
        }
    }
}

fn different_float(value: f32, previous: f32) -> bool {
    (value == 0.0) != (previous == 0.0) || value as i32 != previous as i32
}

#[derive(Debug, Clone, PartialEq)]
pub struct BodyDamage {
    pub parts: [BodyPart; BODY_PART_COUNT],
    pub catch_a_cold: f32,
    pub has_cold: bool,
    pub cold_strength: f32,
    pub sneeze_time: i32,
    pub reduce_fake_infection: bool,
    pub food_healing: f32,
    pub pain_reduction: f32,
    pub cold_reduction: f32,
    pub infection_time: f32,
    pub infection_duration: f32,
    pub cold_damage_stage: f32,
    pub thermal: Option<ThermalState>,
}

impl Default for BodyDamage {
    fn default() -> Self {
        Self {
            parts: std::array::from_fn(|_| BodyPart::default()),
            catch_a_cold: 0.0,
            has_cold: false,
            cold_strength: 0.0,
            sneeze_time: -1,
            reduce_fake_infection: false,
            food_healing: 0.0,
            pain_reduction: 0.0,
            cold_reduction: 0.0,
            infection_time: -1.0,
            infection_duration: -1.0,
            cold_damage_stage: 0.0,
            thermal: None,
        }
    }
}

impl BodyDamage {
    fn write_fields(&self, out: &mut Vec<u8>) {
        for part in &self.parts {
            part.write_save(out);
        }
        self.write_main(out);
    }

    pub fn write_save(&self, out: &mut Vec<u8>) {
        self.write_fields(out);
        out.push(1);
        if let Some(thermal) = &self.thermal {
            thermal.write_stock(out);
        } else {
            ThermalState::default().write_stock(out);
        }
    }

    fn read_fields(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let mut body = Self::default();
        for part in &mut body.parts {
            *part = BodyPart::read_save(reader)?;
        }
        body.catch_a_cold = reader.f32()?;
        body.has_cold = reader.bool()?;
        body.cold_strength = reader.f32()?;
        body.sneeze_time = reader.i32()?;
        body.reduce_fake_infection = reader.bool()?;
        body.food_healing = reader.f32()?;
        body.pain_reduction = reader.f32()?;
        body.cold_reduction = reader.f32()?;
        body.infection_time = reader.f32()?;
        body.infection_duration = reader.f32()?;
        body.cold_damage_stage = reader.f32()?;
        Ok(body)
    }

    pub fn write_main(&self, out: &mut Vec<u8>) {
        put_f32(out, self.catch_a_cold);
        out.push(u8::from(self.has_cold));
        put_f32(out, self.cold_strength);
        put_i32(out, self.sneeze_time);
        out.push(u8::from(self.reduce_fake_infection));
        put_f32(out, self.food_healing);
        put_f32(out, self.pain_reduction);
        put_f32(out, self.cold_reduction);
        put_f32(out, self.infection_time);
        put_f32(out, self.infection_duration);
        put_f32(out, self.cold_damage_stage);
    }

    pub fn player_damage(&self, player: i16, max_weight: i32, sickness: f32) -> Vec<u8> {
        let mut out = player.to_be_bytes().to_vec();
        put_i32(&mut out, max_weight);
        put_f32(&mut out, sickness);
        self.write_save(&mut out);
        out
    }

    pub fn player_health(&self, player: i16) -> Vec<u8> {
        let mut out = player.to_be_bytes().to_vec();
        for part in &self.parts {
            put_f32(&mut out, part.health);
        }
        out
    }

    pub fn part_sync(&self, player: i16, part: u8, mask: u64) -> Vec<u8> {
        let mut out = player.to_be_bytes().to_vec();
        out.push(part);
        put_i64(&mut out, mask as i64);
        for tag in 1..=41 {
            if mask & (1 << (tag - 1)) != 0 {
                self.parts[usize::from(part)].write_tag(tag, &mut out);
            }
        }
        out
    }

    pub fn write_medical_changes(&self, previous: &Self, out: &mut Vec<u8>) {
        for (index, (part, prior)) in self.parts.iter().zip(&previous.parts).enumerate() {
            let mut tags = (1..=41).filter(|&tag| part.changed(prior, tag)).peekable();
            if tags.peek().is_some() {
                out.extend([64, index as u8]);
                for tag in tags {
                    out.push(tag);
                    part.write_tag(tag, out);
                }
                out.push(65);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BookBonus {
    pub multiplier: f32,
    pub min: u8,
    pub max: u8,
}

/// Mutable owner condition, stored independently of item and connection identifiers.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub body: BodyDamage,
    pub stats: [f32; STAT_COUNT],
    pub nutrition: [f32; 5],
    /// Sleep, beta blocker, antidepressant and painkiller, each as effect and delta.
    pub medication: [[f32; 2]; 4],
    pub sleeping_pills: i32,
    pub sleeping_pill_hours: f64,
    pub asleep: bool,
    pub antidepressant_delay: f32,
    /// Stock gameplay-clock cooldown after a food-sickness remedy.
    pub edible_remedy_timer: f32,
    pub doctor_xp: f32,
    pub fishing_xp: f32,
    pub mechanics_xp: f32,
    pub farming_xp: f32,
    pub tracking_xp: f32,
    pub husbandry_xp: f32,
    pub strength_xp: f32,
    pub fitness_xp: f32,
    pub book_bonuses: BTreeMap<String, BookBonus>,
    pub read_books: BTreeMap<String, i32>,
    pub other_skill_xp: BTreeMap<String, f32>,
    pub fitness: fitness::Fitness,
    pub hours_survived: f64,
    pub zombie_kills: i32,
    pub smoke_timer: f32,
    pub reduce_infection_power: f32,
    pub traits: Vec<String>,
}

impl Default for Condition {
    fn default() -> Self {
        Self {
            body: BodyDamage::default(),
            stats: FRESH_STATS,
            nutrition: [800.0, 0.0, 0.0, 0.0, 80.0],
            medication: [[0.0, 1.0], [0.0; 2], [0.0; 2], [0.0; 2]],
            sleeping_pills: 0,
            sleeping_pill_hours: 0.0,
            asleep: false,
            antidepressant_delay: -1.0,
            edible_remedy_timer: 0.0,
            doctor_xp: 0.0,
            fishing_xp: 0.0,
            mechanics_xp: 0.0,
            farming_xp: 0.0,
            tracking_xp: 0.0,
            husbandry_xp: 0.0,
            strength_xp: 0.0,
            fitness_xp: 0.0,
            book_bonuses: BTreeMap::new(),
            read_books: BTreeMap::new(),
            other_skill_xp: BTreeMap::new(),
            fitness: Default::default(),
            hours_survived: 0.0,
            zombie_kills: 0,
            smoke_timer: 0.0,
            reduce_infection_power: 0.0,
            traits: Vec::new(),
        }
    }
}

const PASSIVE_XP: [f32; 10] = [
    1_500.0, 4_500.0, 10_500.0, 19_500.0, 37_500.0, 67_500.0, 127_500.0, 217_500.0, 337_500.0,
    487_500.0,
];
const STANDARD_XP: [f32; 10] = [
    75.0, 225.0, 525.0, 1275.0, 2775.0, 5775.0, 10275.0, 16275.0, 23775.0, 32775.0,
];

pub fn perk_level(xp: f32, passive: bool) -> u8 {
    let thresholds = if passive { PASSIVE_XP } else { STANDARD_XP };
    thresholds
        .iter()
        .filter(|&&threshold| xp >= threshold)
        .count() as u8
}

pub fn xp_for_perk_level(level: u8, passive: bool) -> f32 {
    let thresholds = if passive { &PASSIVE_XP } else { &STANDARD_XP };
    level
        .checked_sub(1)
        .map_or(0.0, |index| thresholds[usize::from(index.min(9))])
}

fn perk_thresholds(skill: &str) -> &[f32; 10] {
    if matches!(skill, "Strength" | "Fitness") {
        &PASSIVE_XP
    } else {
        &STANDARD_XP
    }
}

impl Condition {
    /// BodyDamage.RestoreToFullHealth preserves character progression,
    /// nutrition, treatment XP eligibility and surface wetness.
    pub fn restore_full_health(&mut self) {
        self.stats = FRESH_STATS;
        let body = &mut self.body;
        for part in &mut body.parts {
            *part = BodyPart {
                wetness: part.wetness,
                bandage_type: std::mem::take(&mut part.bandage_type),
                bandage_xp: part.bandage_xp,
                splint_xp: part.splint_xp,
                stitch_xp: part.stitch_xp,
                ..BodyPart::default()
            };
        }
        body.catch_a_cold = 0.0;
        body.has_cold = false;
        body.cold_strength = 0.0;
        body.sneeze_time = 0;
        body.infection_time = -1.0;
        body.infection_duration = -1.0;
        if let Some(state) = &mut body.thermal {
            state.setpoint = 37.0;
            state.metabolic_rate = ThermalState::default().metabolic_rate;
            state.metabolic_target = state.metabolic_rate;
            state.core_heat_delta = 0.0;
            state.body_heat_delta = 0.0;
            state.damage = 0.0;
            for (index, node) in state.nodes.iter_mut().enumerate() {
                node.temperature = if index == thermal::CORE { 37.0 } else { 35.0 };
                node.skin = 33.0;
                node.primary = 0.0;
                node.secondary = 0.0;
                node.heat_delta = 0.0;
            }
        }
    }

    pub fn initialize_passive_xp(&mut self) {
        let mut strength = 5i32;
        let mut fitness = 5i32;
        for trait_name in &self.traits {
            match trait_name.rsplit(':').next().unwrap_or_default() {
                "strong" => strength += 4,
                "stout" => strength += 2,
                "feeble" => strength -= 2,
                "weak" => strength -= 5,
                "athletic" => fitness += 4,
                "fit" => fitness += 2,
                "outofshape" => fitness -= 2,
                "unfit" => fitness -= 4,
                _ => {}
            }
        }
        let xp = |level: i32| {
            if level <= 0 {
                0.0
            } else {
                PASSIVE_XP[level.min(10) as usize - 1]
            }
        };
        self.strength_xp = xp(strength);
        self.fitness_xp = xp(fitness);
    }

    fn core_skill_xp_mut(&mut self, skill: &str) -> Option<&mut f32> {
        Some(match skill {
            "Strength" => &mut self.strength_xp,
            "Fitness" => &mut self.fitness_xp,
            "Doctor" => &mut self.doctor_xp,
            "Fishing" => &mut self.fishing_xp,
            "Mechanics" => &mut self.mechanics_xp,
            "Farming" => &mut self.farming_xp,
            "Tracking" => &mut self.tracking_xp,
            "Husbandry" => &mut self.husbandry_xp,
            _ => return None,
        })
    }

    pub fn set_skill_level(&mut self, skill: &str, level: u8) {
        let xp = xp_for_perk_level(level, matches!(skill, "Strength" | "Fitness"));
        if let Some(value) = self.core_skill_xp_mut(skill) {
            *value = xp;
        } else if xp == 0.0 {
            self.other_skill_xp.remove(skill);
        } else {
            self.other_skill_xp.insert(skill.to_owned(), xp);
        }
    }

    pub fn skill_xp(&self, skill: &str) -> f32 {
        match skill {
            "Strength" => self.strength_xp,
            "Fitness" => self.fitness_xp,
            "Doctor" => self.doctor_xp,
            "Fishing" => self.fishing_xp,
            "Mechanics" => self.mechanics_xp,
            "Farming" => self.farming_xp,
            "Tracking" => self.tracking_xp,
            "Husbandry" => self.husbandry_xp,
            _ => self.other_skill_xp.get(skill).copied().unwrap_or_default(),
        }
    }

    pub fn skill_level(&self, skill: &str) -> u8 {
        perk_level(self.skill_xp(skill), matches!(skill, "Fitness" | "Strength"))
    }

    pub fn add_skill_xp(&mut self, skill: &str, amount: f32) {
        if amount == 0.0 || !amount.is_finite() {
            return;
        }
        let total = match self.core_skill_xp_mut(skill) {
            Some(value) => value,
            None => self.other_skill_xp.entry(skill.to_owned()).or_default(),
        };
        let old = *total;
        let new = (old + amount).clamp(0.0, perk_thresholds(skill)[9]);
        *total = new;
        if let Some(bonus) = self.book_bonuses.get(skill) {
            let lower = xp_for_perk_level(bonus.min.saturating_sub(1), false);
            let upper = xp_for_perk_level(bonus.max, false);
            if (old >= lower && new < lower) || (old < upper && new >= upper) {
                self.book_bonuses.remove(skill);
            }
        }
    }

    pub(crate) fn write_stats(&self, out: &mut Vec<u8>) {
        for value in self.stats {
            put_f32(out, value);
        }
    }

    pub fn write_nutrition(&self, out: &mut Vec<u8>) {
        for value in self.nutrition {
            put_f32(out, value);
        }
    }

    fn write_traits(&self, out: &mut Vec<u8>) {
        put_i32(out, self.traits.len() as i32);
        for name in &self.traits {
            write_utf(out, name);
        }
    }

    pub(crate) fn write_xp(&self, out: &mut Vec<u8>) {
        self.write_traits(out);
        put_f32(out, 0.0);
        put_i32(out, 0);
        put_i32(out, 0);
        let mut skills = vec![
            ("Strength", self.strength_xp, true),
            ("Fitness", self.fitness_xp, true),
            ("Doctor", self.doctor_xp, false),
            ("Fishing", self.fishing_xp, false),
            ("Mechanics", self.mechanics_xp, false),
            ("Farming", self.farming_xp, false),
            ("Tracking", self.tracking_xp, false),
            ("Husbandry", self.husbandry_xp, false),
        ];
        skills.extend(
            self.other_skill_xp
                .iter()
                .map(|(name, &xp)| (name.as_str(), xp, false)),
        );
        put_i32(
            out,
            skills.iter().filter(|(_, xp, _)| *xp > 0.0).count() as i32,
        );
        for &(name, xp, _) in skills.iter().filter(|(_, xp, _)| *xp > 0.0) {
            write_utf(out, name);
            put_f32(out, xp);
        }
        let levels: Vec<_> = skills
            .into_iter()
            .map(|(name, xp, passive)| (name, perk_level(xp, passive)))
            .collect();
        put_i32(
            out,
            levels.iter().filter(|(_, level)| *level > 0).count() as i32,
        );
        for (name, level) in levels.into_iter().filter(|(_, level)| *level > 0) {
            write_utf(out, name);
            put_i32(out, i32::from(level));
        }
        self.write_bonuses(out);
    }

    fn write_bonuses(&self, out: &mut Vec<u8>) {
        put_i32(out, self.book_bonuses.len() as i32);
        for (perk, bonus) in &self.book_bonuses {
            write_utf(out, perk);
            put_f32(out, bonus.multiplier);
            out.extend([bonus.min, bonus.max]);
        }
    }

    pub(crate) fn write_books(&self, out: &mut Vec<u8>) {
        put_i32(out, self.read_books.len() as i32);
        for (name, pages) in &self.read_books {
            write_utf(out, name);
            put_i32(out, *pages);
        }
    }

    pub fn player_stats(&self, player: i16) -> Vec<u8> {
        let mut out = player.to_be_bytes().to_vec();
        self.write_stats(&mut out);
        self.write_nutrition(&mut out);
        put_f32(&mut out, self.smoke_timer);
        self.body.write_main(&mut out);
        out
    }

    pub fn player_effects(&self, player: i16) -> Vec<u8> {
        let mut out = player.to_be_bytes().to_vec();
        for (index, values) in self.medication.iter().enumerate() {
            for &value in values {
                put_f32(&mut out, value);
            }
            if index == 0 {
                // The stock receiver calls setSleepingPillsTaken, which adds
                // one dose when its intoxication stat is above 10.
                let setter_input = self
                    .sleeping_pills
                    .saturating_sub(i32::from(self.stats[INTOXICATION] > 10.0));
                put_i32(&mut out, setter_input);
            }
        }
        out
    }

    pub fn player_xp(&self, player: i16) -> Vec<u8> {
        let mut out = player.to_be_bytes().to_vec();
        self.write_xp(&mut out);
        out
    }

    /// The saved condition has its own version because the stock save is a wire format.
    pub fn encode_saved(&self) -> Vec<u8> {
        let has_fitness = self.fitness != fitness::Fitness::default();
        let has_other_skills = !self.other_skill_xp.is_empty();
        let has_sleeping_pills = self.sleeping_pills > 0;
        let reading = self.zombie_kills != 0 || !self.read_books.is_empty() || !self.book_bonuses.is_empty();
        let extended = has_sleeping_pills || self.asleep || reading;
        let mut out = vec![if self.zombie_kills != 0 {
            14
        } else if reading {
            13
        } else if self.asleep {
            12
        } else if has_sleeping_pills {
            11
        } else if has_other_skills {
            10
        } else if has_fitness {
            9
        } else if self.body.thermal.is_some() {
            8
        } else {
            7
        }];
        self.body.write_fields(&mut out);
        out.extend(
            self.body
                .parts
                .iter()
                .map(|part| u8::from(part.alcoholic_bandage)),
        );
        out.extend(
            self.body
                .parts
                .iter()
                .map(|part| u8::from(part.bleeding_stemmed)),
        );
        out.extend(self.body.parts.iter().map(|part| u8::from(part.cauterized)));
        self.write_stats(&mut out);
        self.write_nutrition(&mut out);
        for value in self.medication.into_iter().flatten() {
            put_f32(&mut out, value);
        }
        put_i32(&mut out, self.sleeping_pills);
        put_f32(&mut out, self.doctor_xp);
        put_f64(&mut out, self.hours_survived);
        put_f32(&mut out, self.smoke_timer);
        put_f32(&mut out, self.reduce_infection_power);
        self.write_traits(&mut out);
        put_f32(&mut out, self.strength_xp);
        put_f32(&mut out, self.fitness_xp);
        put_f32(&mut out, self.antidepressant_delay);
        put_f32(&mut out, self.fishing_xp);
        put_f32(&mut out, self.edible_remedy_timer);
        put_f32(&mut out, self.mechanics_xp);
        put_f32(&mut out, self.farming_xp);
        put_f32(&mut out, self.tracking_xp);
        put_f32(&mut out, self.husbandry_xp);
        if has_fitness || has_other_skills || extended {
            out.push(u8::from(self.body.thermal.is_some()));
        }
        if let Some(thermal) = &self.body.thermal {
            thermal.write_saved(&mut out);
        }
        if has_other_skills || extended {
            out.push(u8::from(has_fitness));
        }
        if has_fitness {
            self.fitness.write_saved(&mut out);
        }
        if has_other_skills || extended {
            put_i32(&mut out, self.other_skill_xp.len() as i32);
            for (name, xp) in &self.other_skill_xp {
                write_utf(&mut out, name);
                put_f32(&mut out, *xp);
            }
        }
        if extended {
            put_f64(&mut out, self.sleeping_pill_hours);
        }
        if reading {
            out.push(u8::from(self.asleep));
            self.write_bonuses(&mut out);
            self.write_books(&mut out);
        }
        if self.zombie_kills != 0 {
            put_i32(&mut out, self.zombie_kills);
        }
        out
    }

    pub fn decode_saved(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let version = reader.u8()?;
        if !(1..=14).contains(&version) {
            return Err(DecodeError::BadItem("unsupported condition record version"));
        }
        let mut condition = Self {
            body: BodyDamage::read_fields(&mut reader)?,
            ..Self::default()
        };
        for part in &mut condition.body.parts {
            part.alcoholic_bandage = reader.bool()?;
        }
        for part in &mut condition.body.parts {
            part.bleeding_stemmed = reader.bool()?;
        }
        for part in &mut condition.body.parts {
            part.cauterized = reader.bool()?;
        }
        for value in &mut condition.stats {
            *value = reader.f32()?;
        }
        for value in &mut condition.nutrition {
            *value = reader.f32()?;
        }
        for value in condition.medication.iter_mut().flatten() {
            *value = reader.f32()?;
        }
        condition.sleeping_pills = reader.i32()?;
        condition.doctor_xp = reader.f32()?;
        condition.hours_survived = reader.f64()?;
        condition.smoke_timer = reader.f32()?;
        condition.reduce_infection_power = reader.f32()?;
        let count = reader.i32()?;
        if !(0..=256).contains(&count) {
            return Err(DecodeError::BadItem("invalid trait count"));
        }
        for _ in 0..count {
            let mut name = reader.utf()?;
            // Older Necrod weight updates omitted the space in the stock ID.
            if name == "base:veryunderweight" {
                name = "base:very underweight".to_owned();
            }
            if name != "base:very underweight" || !condition.traits.contains(&name) {
                condition.traits.push(name);
            }
        }
        if version >= 2 {
            condition.strength_xp = reader.f32()?;
            condition.fitness_xp = reader.f32()?;
        } else {
            condition.initialize_passive_xp();
        }
        if version >= 3 {
            condition.antidepressant_delay = reader.f32()?;
        }
        if version >= 4 {
            condition.fishing_xp = reader.f32()?;
        }
        if version >= 5 {
            condition.edible_remedy_timer = reader.f32()?;
        }
        if version >= 6 {
            condition.mechanics_xp = reader.f32()?;
            condition.farming_xp = reader.f32()?;
            condition.tracking_xp = reader.f32()?;
        }
        if version >= 7 {
            condition.husbandry_xp = reader.f32()?;
        }
        if version == 8 || (version >= 9 && reader.bool()?) {
            condition.body.thermal = Some(ThermalState::read_saved(&mut reader)?);
        }
        if version == 9 || (version >= 10 && reader.bool()?) {
            condition.fitness = fitness::Fitness::read_saved(&mut reader)?;
        }
        if version >= 10 {
            let count = reader.i32()?;
            if !(0..=128).contains(&count) {
                return Err(DecodeError::BadItem("invalid saved skill count"));
            }
            for _ in 0..count {
                let name = reader.utf()?;
                let xp = reader.f32()?;
                if name.is_empty()
                    || name.len() > 64
                    || condition.core_skill_xp_mut(&name).is_some()
                    || !(0.0..=STANDARD_XP[9]).contains(&xp)
                    || condition.other_skill_xp.insert(name, xp).is_some()
                {
                    return Err(DecodeError::BadItem("invalid saved skill"));
                }
            }
        }
        if version >= 11 {
            condition.sleeping_pill_hours = reader.f64()?;
            if !(0.0..=2.0).contains(&condition.sleeping_pill_hours) {
                return Err(DecodeError::BadItem("invalid sleeping pill elapsed time"));
            }
        }
        condition.asleep = version == 12;
        if version >= 13 {
            condition.asleep = reader.bool()?;
            let count = reader.i32()?;
            if !(0..=256).contains(&count) {
                return Err(DecodeError::BadItem("invalid perk bonus count"));
            }
            for _ in 0..count {
                let perk = reader.utf()?;
                let bonus = BookBonus { multiplier: reader.f32()?, min: reader.u8()?, max: reader.u8()? };
                if perk.is_empty() || !(1..=10).contains(&bonus.min)
                    || !(bonus.min..=10).contains(&bonus.max)
                    || !bonus.multiplier.is_finite() || bonus.multiplier <= 0.0
                    || condition.book_bonuses.insert(perk, bonus).is_some()
                {
                    return Err(DecodeError::BadItem("invalid perk bonus"));
                }
            }
            let count = reader.i32()?;
            if !(0..=65535).contains(&count) {
                return Err(DecodeError::BadItem("invalid read book count"));
            }
            for _ in 0..count {
                let name = reader.utf()?;
                let pages = reader.i32()?;
                if name.is_empty() || pages < 0 || condition.read_books.insert(name, pages).is_some() {
                    return Err(DecodeError::BadItem("invalid book progress"));
                }
            }
        }
        if version >= 14 {
            condition.zombie_kills = reader.i32()?;
            if condition.zombie_kills < 0 {
                return Err(DecodeError::BadItem("negative zombie kill count"));
            }
        }
        reader.finish()?;
        Ok(condition)
    }
}

#[derive(Debug, Clone)]
pub struct SavedProfile {
    /// Player-selected CheatType ordinals, subject to the current role on login.
    pub self_cheats: crate::join::PlayerCheats,
    /// Server-assigned God Mode, invisibility and noclip, separate from self toggles.
    pub admin_overrides: [bool; 3],
    pub position: (f32, f32, f32),
    pub hands: (i32, i32),
    pub on_fire: bool,
    pub descriptor: Vec<u8>,
    pub visual: Vec<u8>,
    pub condition: Condition,
}

impl SavedProfile {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![6];
        for value in [self.position.0, self.position.1, self.position.2] {
            put_f32(&mut out, value);
        }
        let condition = self.condition.encode_saved();
        for value in [&self.descriptor, &self.visual, &condition] {
            put_i32(&mut out, value.len() as i32);
            out.extend(value);
        }
        put_i32(&mut out, self.hands.0);
        put_i32(&mut out, self.hands.1);
        out.push(u8::from(self.on_fire));
        out.extend(self.admin_overrides.map(u8::from));
        self.self_cheats.write(&mut out);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let version = reader.u8()?;
        if !(1..=6).contains(&version) {
            return Err(DecodeError::BadItem("unsupported player record version"));
        }
        let position = (reader.f32()?, reader.f32()?, reader.f32()?);
        if ![position.0, position.1, position.2]
            .into_iter()
            .all(f32::is_finite)
        {
            return Err(DecodeError::BadItem("invalid saved player position"));
        }
        let mut read_value = || {
            let size = usize::try_from(reader.i32()?).map_err(|_| DecodeError::UnexpectedEnd)?;
            reader.take(size)
        };
        let descriptor = read_value()?.to_vec();
        let visual = read_value()?.to_vec();
        let condition = Condition::decode_saved(read_value()?)?;
        let hands = if version >= 2 {
            (reader.i32()?, reader.i32()?)
        } else {
            (-1, -1)
        };
        let on_fire = version >= 3 && reader.bool()?;
        let mut admin_overrides = [false; 3];
        if version >= 4 {
            let count = if version == 4 { 2 } else { 3 };
            for flag in &mut admin_overrides[..count] {
                *flag = match reader.u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(DecodeError::BadItem("invalid player override")),
                };
            }
        }
        let mut self_cheats = crate::join::PlayerCheats::default();
        if version >= 6 {
            let count = reader.i32()?;
            if !(0..=self_cheats.0.len() as i32).contains(&count) {
                return Err(DecodeError::BadItem("invalid saved cheat count"));
            }
            for &id in reader.take(count as usize)? {
                let flag = self_cheats.0.get_mut(usize::from(id))
                    .ok_or(DecodeError::BadItem("unknown saved cheat"))?;
                if *flag {
                    return Err(DecodeError::BadItem("duplicate saved cheat"));
                }
                *flag = true;
            }
        }
        reader.finish()?;
        Ok(Self {
            self_cheats,
            admin_overrides,
            position,
            hands,
            on_fire,
            descriptor,
            visual,
            condition,
        })
    }
}

pub fn injuries(player: i16, speeds: [f32; 5]) -> Vec<u8> {
    let mut out = player.to_be_bytes().to_vec();
    for speed in speeds {
        put_f32(&mut out, speed);
    }
    out
}

pub fn read_medical_request(payload: &[u8]) -> Result<(i16, i16), DecodeError> {
    let mut reader = Reader::new(payload);
    let players = (reader.i16()?, reader.i16()?);
    reader.finish()?;
    Ok(players)
}

pub fn read_medical_subscription(payload: &[u8]) -> Result<(u8, i16, i16), DecodeError> {
    let mut reader = Reader::new(payload);
    let subscription = (reader.u8()?, reader.i16()?, reader.i16()?);
    reader.finish()?;
    Ok(subscription)
}

pub fn medical_request(from: i16, to: i16) -> Vec<u8> {
    [from.to_be_bytes(), to.to_be_bytes()].concat()
}

pub fn medical_view(
    viewer: i16,
    subject: i16,
    current: (&BodyDamage, [f32; 4]),
    previous: (&BodyDamage, [f32; 4]),
) -> Option<Vec<u8>> {
    let mut out = vec![2];
    put_i16(&mut out, viewer);
    put_i16(&mut out, subject);
    let (body, overall) = current;
    if overall
        .iter()
        .zip(previous.1)
        .any(|(&a, b)| different_float(a, b))
    {
        out.push(50);
        put_f32(&mut out, overall[0]);
        out.extend([overall[1] as u8, overall[2] as u8]);
        put_f32(&mut out, overall[3]);
    }
    body.write_medical_changes(previous.0, &mut out);
    if out.len() == 5 {
        return None;
    }
    out.push(65);
    Some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn saved_cheats_preserve_legacy_profiles_and_validate_ordinals() {
        let mut profile = SavedProfile {
            self_cheats: Default::default(),
            admin_overrides: [true, false, false],
            position: (0.0, 0.0, 0.0),
            hands: (-1, -1),
            on_fire: false,
            descriptor: vec![],
            visual: vec![],
            condition: Condition::default(),
        };
        let mut legacy = profile.encode();
        legacy[0] = 5;
        legacy.truncate(legacy.len() - 4);
        let original = SavedProfile::decode(&legacy).unwrap();
        assert_eq!(original.self_cheats, Default::default());
        assert_eq!(original.admin_overrides, profile.admin_overrides);
        profile.self_cheats.0[0] = true;
        profile.self_cheats.0[24] = true;
        let mut bytes = profile.encode();
        assert_eq!(SavedProfile::decode(&bytes).unwrap().self_cheats, profile.self_cheats);
        for invalid in [0, 25, 255] {
            *bytes.last_mut().unwrap() = invalid;
            assert!(SavedProfile::decode(&bytes).is_err());
        }
        bytes.pop();
        assert!(SavedProfile::decode(&bytes).is_err());
    }

    #[test]
    fn zombie_kill_credit_extends_existing_saved_conditions() {
        let mut condition = Condition::default();
        condition.asleep = true;
        condition.read_books.insert("Base.Book".into(), 5);
        let old = condition.encode_saved();
        assert_eq!(old[0], 13);
        assert_eq!(Condition::decode_saved(&old).unwrap().zombie_kills, 0);
        condition.zombie_kills = 513;
        let mut saved = condition.encode_saved();
        assert_eq!(saved[0], 14);
        assert_eq!(&saved[1..old.len()], &old[1..]);
        assert_eq!(Condition::decode_saved(&saved).unwrap(), condition);
        saved[old.len()..].copy_from_slice(&(-1i32).to_be_bytes());
        assert!(Condition::decode_saved(&saved).is_err());
        assert!(Condition::decode_saved(&saved[..old.len()]).is_err());
    }

    #[test]
    fn saved_weight_trait_uses_the_stock_resource_name_after_reload() {
        let mut condition = Condition::default();
        condition.traits = vec!["base:veryunderweight".into(), "mod:veryunderweight".into()];
        for duplicate in [false, true] {
            if duplicate {
                condition.traits.push("base:very underweight".into());
            }
            let restored = Condition::decode_saved(&condition.encode_saved()).unwrap();
            assert_eq!(restored.traits, ["base:very underweight", "mod:veryunderweight"]);
            assert_eq!(Condition::decode_saved(&restored.encode_saved()).unwrap(), restored);
        }
    }

    #[test]
    fn sleeping_condition_round_trips_and_older_records_start_awake() {
        let mut condition = Condition::default();
        assert!(!Condition::decode_saved(&condition.encode_saved()).unwrap().asleep);
        condition.asleep = true;
        assert_eq!(Condition::decode_saved(&condition.encode_saved()).unwrap(), condition);
        condition.sleeping_pills = 2;
        condition.sleeping_pill_hours = 1.5;
        assert_eq!(Condition::decode_saved(&condition.encode_saved()).unwrap(), condition);
    }

    #[test]
    fn player_effects_accounts_for_the_stock_receivers_intoxication_adjustment() {
        let mut condition = Condition::default();
        for (intoxication, count, wire_count) in [
            (10.0, 0, 0),
            (10.0, 10, 10),
            (10.01, 0, -1),
            (10.01, 10, 9),
        ] {
            condition.stats[INTOXICATION] = intoxication;
            condition.sleeping_pills = count;
            let payload = condition.player_effects(7);
            assert_eq!(i32::from_be_bytes(payload[10..14].try_into().unwrap()), wire_count);
        }
    }

    use super::*;

    #[test]
    fn live_thermal_nodes_extend_the_old_condition_without_changing_stock_field_order() {
        let mut condition = Condition::default();
        condition.stats[TEMPERATURE] = 34.25;
        condition.body.parts[0].wetness = 7.5;
        let legacy = condition.encode_saved();
        assert_eq!(legacy[0], 7);
        assert!(Condition::decode_saved(&legacy)
            .unwrap()
            .body
            .thermal
            .is_none());
        let mut state =
            ThermalState::from_legacy(condition.stats[TEMPERATURE], &condition.body.parts);
        assert_eq!(state.nodes[thermal::CORE].temperature, 34.25);
        assert!((state.nodes[0].body_wetness - 0.075).abs() < 0.00001);
        state.nodes[0].skin = 25.75;
        state.damage = 0.2;
        state.damage_duration = 3_000.0;
        state.remainder_ms = 73;
        condition.body.thermal = Some(state.clone());
        let saved = condition.encode_saved();
        assert_eq!(saved[0], 8);
        assert_eq!(&saved[1..legacy.len()], &legacy[1..]);
        assert_eq!(Condition::decode_saved(&saved).unwrap(), condition);
        let mut wire = Vec::new();
        state.write_stock(&mut wire);
        assert_eq!(wire.len(), 40 + BODY_PART_COUNT * 40);
        assert_eq!(&wire[32..36], &3_000.0_f32.to_be_bytes());
        assert_eq!(
            &wire[44..52],
            &[37.0_f32.to_be_bytes(), 25.75_f32.to_be_bytes()].concat()
        );
        let mut corrupt = saved.clone();
        corrupt[legacy.len() + 43] = 1;
        assert!(Condition::decode_saved(&corrupt).is_err());
        corrupt = saved;
        corrupt[legacy.len()..legacy.len() + 4].copy_from_slice(&f32::NAN.to_be_bytes());
        assert!(Condition::decode_saved(&corrupt).is_err());
    }

    #[test]
    fn injured_condition_round_trips_and_keeps_distinct_wound_flags() {
        let mut condition = Condition::default();
        let part = &mut condition.body.parts[3];
        part.health = 68.25;
        part.bandaged = true;
        part.alcoholic_bandage = true;
        part.bandage_life = 1.25;
        part.bandage_type = "Base.Bandage".into();
        part.scratch_time = 7.25;
        part.fracture_time = 27.5;
        part.infected_wound = true;
        part.wound_infection = 2.0;
        condition.body.infection_time = 1.25;
        condition.antidepressant_delay = 6_600.0;
        condition.edible_remedy_timer = 137.0;
        condition.hours_survived = 9.375;
        condition.add_skill_xp("Fishing", 77.0);
        condition.add_skill_xp("Mechanics", 128.0);
        condition.add_skill_xp("Farming", 82.0);
        condition.add_skill_xp("Tracking", 15.0);
        condition.add_skill_xp("Husbandry", 1.0);
        condition.traits.push("base:fasthealer".into());
        let saved = condition.encode_saved();
        assert_eq!(Condition::decode_saved(&saved).unwrap(), condition);
        let mut v6 = saved[..saved.len() - 4].to_vec();
        v6[0] = 6;
        let restored = Condition::decode_saved(&v6).unwrap();
        assert_eq!(restored.tracking_xp, 15.0);
        assert_eq!(restored.husbandry_xp, 0.0);
        let mut previous = saved[..saved.len() - 24].to_vec();
        previous[0] = 3;
        let restored = Condition::decode_saved(&previous).unwrap();
        assert_eq!(restored.fishing_xp, 0.0);
        assert_eq!(restored.mechanics_xp, 0.0);
        assert_eq!(restored.farming_xp, 0.0);
        assert_eq!(restored.tracking_xp, 0.0);
        assert_eq!(restored.edible_remedy_timer, 0.0);
        assert_eq!(
            restored.antidepressant_delay,
            condition.antidepressant_delay
        );
        assert!(Condition::decode_saved(&saved[..saved.len() - 1]).is_err());

        condition.set_skill_level("SmallBlade", 3);
        let saved_skills = condition.encode_saved();
        assert_eq!(saved_skills[0], 10);
        assert_eq!(Condition::decode_saved(&saved_skills).unwrap(), condition);
        assert_eq!(
            &condition.body.player_health(42)[14..18],
            &68.25f32.to_be_bytes()
        );
    }
}
