//! Candidate selection and persisted breeding cooldowns for loaded livestock.
use super::{
    needs::Needs, pens, Game, Key, Place, Pregnancy, Record, Rng, Species, StoreWrite,
};

impl Record {
    fn fertility_value(&self, species: &Species, age: f64, genes: Needs) -> f32 {
        let value = if genes.sterile {
            0.
        } else if genes.fertile {
            100.
        } else if genes.poor_fertility {
            1.
        } else {
            genes.fertility.unwrap_or(0.)
        };
        value * (1. - genes.geriatric_fraction(species, self.age_days(age)))
    }
}

impl Game {
    fn parent_genes(&self, animal: &Record) -> Needs {
        self.animals
            .needs
            .get(&animal.id)
            .copied()
            .or_else(|| Needs::read(animal, false).ok())
            .unwrap_or_default()
    }

    fn eligible_male(&self, male: &Record, dam: &Record, age: f64) -> bool {
        let Some(species) = self.animals.species.get(&male.kind) else {
            return false;
        };
        if male.is_female(species)
            || !matches!(male.place, Place::Ground | Place::Hutch(_))
            || species.mate.as_deref() != Some(&dam.kind)
            || !male.can_mate_by_age(species, age, true)
            || !pens::connected(&self.animals.pens, male.at(), dam.at())
        {
            return false;
        }
        let key = format!("m8:sire:{}", male.id);
        self.inventory
            .store()
            .meta(&key)
            .and_then(|b| b.try_into().ok())
            .map(f64::from_be_bytes)
            .is_none_or(|until| age >= until)
    }

    pub(super) fn attempt_mating(
        &self,
        dam: &mut Record,
        species: &Species,
        age: f64,
        seed: u64,
    ) -> Option<StoreWrite> {
        if self.animals.pens.is_empty()
            || !dam.is_female(species)
            || !matches!(dam.place, Place::Ground | Place::Hutch(_))
            || dam.pregnancy.is_some()
            || dam.fertility.is_some()
            || species.young.is_none()
            || (species.pregnant_period.is_none() && species.eggs.is_none())
            || !dam.can_mate_by_age(species, age, true)
            || dam.next_pregnancy.is_some_and(|until| until > age)
        {
            return None;
        }
        let mut season = species.rivalry;
        season.disabled = false;
        if season.end != 0 && !season.active(self.clock().month as u8, self.animals.rules.tick_seasons) {
            return None;
        }
        let mother = self.parent_genes(dam);
        if species.geriatric_age > 0
            && mother.geriatric_fraction(species, dam.age_days(age)) > 1. / 3.
        {
            return None;
        }
        let mut candidates: Vec<_> = self
            .animals
            .records
            .values()
            .filter(|male| self.eligible_male(male, dam, age))
            .collect();
        candidates.sort_unstable_by_key(|male| male.id);
        let mut rng = Rng::new(seed);
        let male = candidates.get(rng.below(candidates.len() as u32) as usize)?;
        let father = self.parent_genes(male);
        let chance = male.fertility_value(&self.animals.species[&male.kind], age, father)
            * dam.fertility_value(species, age, mother)
            * 100.;
        // IsoAnimal.fertilize resets the male timer even when the roll fails.
        if (rng.below(100) as f32) <= chance {
            if species.pregnant_period.is_some() {
                let mut pregnancy = Pregnancy::start(age, dam.born);
                pregnancy.father_genome = male.genome.clone();
                dam.inactive_pregnancy = None;
                dam.pregnancy = Some(pregnancy);
            } else {
                dam.try_avian_fertilization(male, species, age);
            }
        }
        Some(StoreWrite::put(
            Key::Meta(format!("m8:sire:{}", male.id)),
            (age.floor() + 24.).to_be_bytes().to_vec(),
        ))
    }
}
