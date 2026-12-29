use super::{authored_number, At, Game, Place, Record, Rng, Species};
use nec_proto::{animal::AnimalGene, Reader};
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stage {
    pub days: i32,
    pub female: String,
    pub male: String,
}

fn field<'a>(source: &'a str, key: &str) -> Option<&'a str> {
    source.lines().find_map(|line| {
        let (name, value) = line.split("--").next()?.split_once('=')?;
        (name.trim() == key).then(|| value.trim().trim_end_matches(';').trim())
    })
}

fn empty_table(value: Option<&str>) -> bool {
    value
        .and_then(|value| value.strip_prefix('{')?.strip_suffix('}'))
        .is_some_and(|contents| contents.trim().is_empty())
}

fn days(number: f32) -> Option<i32> {
    (number > 0.0 && number < i32::MAX as f32 && number.fract() == 0.0).then_some(number as i32)
}

pub(super) fn animal_number(source: &str, kind: &str, members: &[&str], key: &str) -> Option<f32> {
    authored_number(animal_field(source, kind, members, key)?)
}

pub(super) fn animal_field<'a>(source: &'a str, kind: &str, members: &[&str], key: &str) -> Option<&'a str> {
    let mut kind = kind;
    let mut visited = HashSet::new();
    while visited.insert(kind) {
        let value = field(
            source,
            &format!("AnimalDefinitions.animals[\"{kind}\"].{key}"),
        )?;
        let Some(reference) = value.strip_prefix("AnimalDefinitions.animals[\"") else {
            return Some(value);
        };
        let (name, property) = reference.split_once("\"].")?;
        if !members.contains(&name) || property != key {
            return None;
        }
        kind = name;
    }
    None
}

pub(super) fn minimum_age(source: &str, kind: &str, members: &[&str], group: &str, young: &str) -> i32 {
    let Some(value) = animal_field(source, kind, members, "minAge") else { return 0 };
    let reference = format!(r#"AnimalDefinitions.stages["{group}"].stages["{young}"].ageToGrow"#);
    let value = if value == reference { field(source, &reference) } else { Some(value) };
    value.and_then(authored_number).unwrap_or_default() as i32
}

pub(super) fn mating_days(source: &str, kind: &str, members: &[&str]) -> Option<i32> {
    days(animal_number(source, kind, members, "minAgeForBaby")?)
}

pub(super) fn size_days(source: &str, group: &str, kind: &str) -> Option<i32> {
    let key = format!(r#"AnimalDefinitions.stages["{group}"].stages["{kind}"].ageToGrow"#);
    days(authored_number(field(source, &key)?)?)
}

pub(super) fn authored_stage(
    source: &str,
    group: &str,
    female: &str,
    male: &str,
    young: &str,
) -> Option<Stage> {
    let table = format!("AnimalDefinitions.stages[\"{group}\"].stages");
    let stage = |kind: &str| format!("{table}[\"{kind}\"]");
    let young_row = stage(young);
    for kind in [young, female, male] {
        let def = format!("AnimalDefinitions.animals[\"{kind}\"]");
        if !empty_table(field(source, &def))
            || field(source, &format!("{def}.stages")) != Some(table.as_str())
            || !empty_table(field(source, &stage(kind)))
        {
            return None;
        }
    }
    for adult in [female, male] {
        let row = stage(adult);
        if field(source, &format!("{row}.nextStage")).is_some()
            || field(source, &format!("{row}.nextStageMale")).is_some()
        {
            return None;
        }
        days(authored_number(field(
            source,
            &format!("{row}.ageToGrow"),
        )?)?)?;
    }
    let next_female = field(source, &format!("{young_row}.nextStage"))?
        .strip_prefix('"')?
        .strip_suffix('"')?;
    let next_male = field(source, &format!("{young_row}.nextStageMale"))?
        .strip_prefix('"')?
        .strip_suffix('"')?;
    if next_female != female
        || next_male != male
        || female == male
        || [female, male].contains(&young)
    {
        return None;
    }
    Some(Stage {
        days: days(authored_number(field(
            source,
            &format!("{young_row}.ageToGrow"),
        )?)?)?,
        female: next_female.to_owned(),
        male: next_male.to_owned(),
    })
}

pub(super) fn age_value(record: &Record) -> f32 {
    record
        .genome
        .iter()
        .find_map(|bytes| {
            let mut read = Reader::new(bytes);
            let gene = AnimalGene::read(&mut read).ok()?;
            read.finish().ok()?;
            let allele = gene.expressed();
            (gene.name == "agetogrow"
                && allele.name == gene.name
                && allele.value.is_finite()
                && allele.value >= 0.0)
                .then_some(allele.value)
        })
        .unwrap_or(1.0)
}

#[cfg(test)]
pub(super) mod tests;

pub(super) fn adjusted_days(base: i32, value: f32) -> Option<i32> {
    let threshold = base as f32 * ((0.25_f32 - value / 4.0_f32) + 1.0_f32);
    days(threshold.trunc())
}

// Keep the birth clock and the previous age available for daily growth.
// A maturity transition can commit before the regular needs tick advances updated.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct AgeBonus {
    through: f64,
    previous: u64,
    hours: u64,
}

impl Record {
    fn accrue_age(&mut self, now: f64, rate: u32, away: bool) {
        let from = self.age_bonus.as_ref().map_or(self.updated, |b| b.through.max(self.updated));
        if rate <= 1 || now <= from {
            return;
        }
        // IsoAnimal.updateStatsAway scales hours, AnimalData scales completed days.
        let units = if away {
            (now.floor() - from.floor()) as u64
        } else {
            (self.age_days(now) - self.age_days(from)).max(0) as u64 * 24
        };
        if units > 0 {
            let previous = self.age_bonus.as_ref().map_or(0, |b| b.hours);
            self.age_bonus = Some(AgeBonus {
                through: now,
                previous,
                hours: previous.saturating_add(units.saturating_mul(u64::from(rate - 1))),
            });
        }
    }

    pub(super) fn is_female(&self, species: &Species) -> bool {
        self.female.unwrap_or(species.female)
    }

    pub(super) fn age_hours(&self, world_age: f64) -> f64 {
        // AnimalData.update advances when the clock hour changes.
        // DesignationZone.loading likewise subtracts integer hour stamps.
        // The base and accelerated hours must count the same boundaries.
        let elapsed = (world_age.floor() - self.born.floor()).max(0.0);
        let bonus = self.age_bonus.as_ref().map_or(0, |b| {
            if world_age < b.through { b.previous } else { b.hours }
        });
        elapsed + f64::from(self.initial_age_days) * 24.0 + bonus as f64
    }

    pub(super) fn age_days(&self, world_age: f64) -> i32 {
        (self.age_hours(world_age) / 24.0) as i32
    }

    pub(super) fn can_mate_by_age(
        &self,
        species: &Species,
        world_age: f64,
        old_minimum: bool,
    ) -> bool {
        if species.juvenile || !self.health.is_finite() || self.health <= 0.0 {
            return false;
        }
        if self.promoted || species.min_age_for_baby.is_some() {
            return species
                .min_age_for_baby
                .and_then(|base| adjusted_days(base, age_value(self)))
                .is_some_and(|days| self.age_days(world_age) >= days);
        }
        !old_minimum || world_age - self.born > 30.0 * 24.0
    }

    pub(super) fn due_maturity(&self, species: &Species, world_age: f64) -> bool {
        species
            .stage
            .as_ref()
            .and_then(|stage| adjusted_days(stage.days, age_value(self)))
            .is_some_and(|days| self.age_days(world_age) >= days)
    }

    pub(super) fn size(&self, species: &Species) -> f32 {
        if let Some(caught) = &self.trapped {
            return caught.size;
        }
        self.body_size.unwrap_or_else(|| {
            let genes = super::needs::Needs::read(self, false).unwrap_or_default();
            species
                .size_bounds(genes)
                .map_or(1.0, |(min, max)| 0.1_f32.clamp(min, max))
        })
    }

    pub(super) fn clamp_size(&mut self, species: &Species, genes: super::needs::Needs) {
        if self.trapped.is_none() {
            if let Some((min, max)) = species.weight_bounds(genes) {
                if let Some(days) = species.size_days.and_then(|d| adjusted_days(d, age_value(self))) {
                    let elapsed = (self.age_days(self.updated) - species.min_age).max(0);
                    let initial = min + (max - min) / days as f32 * elapsed as f32;
                    self.body_weight = Some(self.body_weight.unwrap_or(initial).clamp(min, max));
                }
            }
        }
        if let Some((min, max)) = species.size_bounds(genes) {
            // AnimalData.initSize ends with setSize(0.1), even for adults.
            self.body_size = Some(self.body_size.unwrap_or(0.1).clamp(min, max));
        }
    }

    pub(super) fn grow_size(&mut self, species: &Species, genes: super::needs::Needs, day: i32, area: Option<u64>) {
        let start = self
            .size_day
            .unwrap_or_default()
            .max(self.age_days(self.updated));
        if day <= start || self.trapped.is_some() {
            return;
        }
        let Some((min, max)) = species.size_bounds(genes) else {
            return;
        };
        let Some(days) = species
            .size_days
            .and_then(|days| adjusted_days(days, age_value(self)))
        else {
            return;
        };
        // AnimalData.growUp scales both increments, never the animal's age.
        let divisor = if area.is_some_and(|tiles| tiles < species.min_enclosure) { 8 } else { 1 };
        let grow = |mut value: f32, lo: f32, hi: f32| {
            let step = (hi - lo) / days as f32 / divisor as f32 * self.health.clamp(0., 1.);
            for _ in 0..(day - start).min(days.saturating_mul(divisor)) {
                value = (value + step).clamp(lo, hi);
                if value == hi {
                    break;
                }
            }
            value
        };
        self.body_size = Some(grow(self.size(species), min, max));
        if let Some((lo, hi)) = species.weight_bounds(genes) {
            self.body_weight = Some(grow(self.body_weight.unwrap_or(lo), lo, hi));
        }
        self.size_day = Some(day);
    }

    pub(super) fn trailer_size(&self, species: &Species) -> f32 {
        species.trailer_base_size * self.size(species)
    }
}

impl Species {
    fn weight_bounds(&self, genes: super::needs::Needs) -> Option<(f32, f32)> {
        let (lo, hi) = self.weight_range?;
        let allele = genes.max_weight.filter(|v| v.is_finite() && *v > 0.);
        let divisor = if genes.skinny && allele.is_some() { 3. } else { 1. };
        let scale = allele.unwrap_or(1.);
        Some((lo / divisor * scale, hi / divisor * scale))
    }

    pub(super) fn size_bounds(&self, genes: super::needs::Needs) -> Option<(f32, f32)> {
        let def = self.carried_definition?;
        let allele = genes.max_size.filter(|v| v.is_finite() && *v > 0.);
        let divisor = if genes.dwarf && allele.is_some() {
            if self.juvenile {
                1.5
            } else {
                2.2
            }
        } else {
            1.
        };
        let scale = allele.unwrap_or(1.);
        Some((
            def.min_size / divisor * scale,
            def.max_size / divisor * scale,
        ))
    }
}

impl Game {
    pub(super) fn grow_in_pen(&self, record: &mut Record, species: &Species, genes: super::needs::Needs, age: f64) {
        let area = matches!(record.place, super::Place::Ground)
            .then(|| super::pens::area(&self.animals.pens, record.at())).flatten();
        record.grow_size(species, genes, record.age_days(age), area);
    }

    pub(super) fn newborn_animal(&self, id: i16, kind: String, at: At, age: f64) -> Record {
        let mut record = Record::newborn(id, kind, at, age);
        self.init_juvenile(&mut record);
        record
    }

    pub(super) fn init_juvenile(&self, record: &mut Record) {
        if let Some(species) = self
            .animals
            .species
            .get(&record.kind)
            .filter(|species| species.juvenile)
        {
            let seed =
                self.zombie_seed ^ 0x6a75_7665_6e69_6c65 ^ (record.id as u64).rotate_left(32);
            let female = species
                .fixed_juvenile_sex
                .unwrap_or_else(|| Rng::new(seed).below(2) == 0);
            record.female = Some(female);
            record.initial_age_days = 1;
        }
    }

    pub(super) fn stage_animal_maturity(&self, record: &mut Record) -> bool {
        let Some(species) = self.animals.species.get(&record.kind) else {
            return false;
        };
        if !record.health.is_finite()
            || record.health <= 0.0
            || record.carcass.is_some()
            || !record.due_maturity(species, self.world_age)
        {
            return false;
        }
        let Some(stage) = &species.stage else {
            return false;
        };
        let female = record.is_female(species);
        let kind = if female { &stage.female } else { &stage.male };
        let Some(adult) = self.animals.species.get(kind).filter(|adult| {
            !adult.juvenile && adult.breed == species.breed && adult.female == female
        }) else {
            return false;
        };
        match record.place {
            Place::Ground if self.supports_ground_newborn(record.at()) => {}
            Place::Trailer(durable) => {
                let Some(position) = self.loaded_animal_trailer_position(durable) else {
                    return false;
                };
                record.position = position;
            }
            _ => return false,
        }
        let genes = self
            .animals
            .needs
            .get(&record.id)
            .copied()
            .or_else(|| super::needs::Needs::read(record, false).ok())
            .unwrap_or_default();
        if record.age_days(self.world_age) > record.age_days(record.updated) {
            self.grow_in_pen(record, species, genes, self.world_age);
        }
        let juvenile_size = record.size(species);
        record.body_size = None;
        record.body_weight = None;
        record.size_day = Some(record.age_days(self.world_age));
        record.clamp_size(adult, genes);
        if let (Some((min, max)), Some((_, adult_max))) =
            (species.size_bounds(genes), adult.size_bounds(genes))
        {
            // AnimalData.grow carries only growth beyond 70% to the new stage.
            if max > min {
                let extra = (juvenile_size - min) / (max - min) - 0.7;
                if extra > 0. {
                    record.body_size = Some((record.size(adult) * (1. + extra)).min(adult_max));
                }
            }
        }
        record.kind = adult.kind.clone();
        record.female = Some(female);
        record.promoted = true;
        record.lactation = None;
        record.milk = 0.0;
        record.wool = 0.0;
        record.eggs = 0;
        record.egg_day = Some(super::growth_day(self.world_age, record.born));
        record.yield_at = self.world_age + 24.0;
        record.pregnant_until = None;
        record.pregnancy = None;
        record.fertility = None;
        true
    }

    pub(super) fn advance_animal_age(&self, record: &mut Record, species: &Species, observed: bool) {
        let rate = self.animals.rules.age_rate;
        if rate <= 1 || record.is_wild(species) {
            return;
        }
        let away = matches!(record.place, Place::Ground)
            && (!observed || record.unloaded_hour.is_some())
            && super::pens::area(&self.animals.pens, record.at()).is_some();
        record.accrue_age(self.world_age, rate, away);
    }

    pub(super) fn tick_animal_maturity(&mut self) -> HashSet<i16> {
        let due: Vec<_> = self
            .animals
            .records
            .iter()
            .filter_map(|(&id, record)| {
                let species = self.animals.species.get(&record.kind)?;
                if !matches!(record.place, Place::Ground | Place::Trailer(_)) {
                    return None;
                }
                if species.juvenile && self.animals.rules.age_rate > 1 {
                    let mut staged = record.clone();
                    let observed = self.animals.known.values().any(|ids| ids.contains(&id));
                    self.advance_animal_age(&mut staged, species, observed);
                    return staged.due_maturity(species, self.world_age).then_some((id, staged));
                }
                record.due_maturity(species, self.world_age).then(|| (id, record.clone()))
            })
            .collect();
        let mut attempted = HashSet::new();
        for (id, mut record) in due {
            if self.stage_animal_maturity(&mut record) {
                attempted.insert(id);
                if self
                    .commit_animal(id, record, &[], vec![self.world_age_write()])
                    .is_ok()
                {
                    self.publish_mature_animal(id);
                }
            }
        }
        attempted
    }
}
