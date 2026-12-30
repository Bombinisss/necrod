//! Families are drawn before trailer cargo. The scene transaction reserves
//! the IDs so eggs and queued children keep the same parents on a retry.
use super::{
    eggs::incubation::inherited_genome, needs::Needs, Game, ItemRecord, Key, Pregnancy, Record,
    Rng, StoreWrite, STATE,
};
use crate::game::outdoor::Resident;
use nec_proto::classes::Fertilized;

impl Game {
    pub(in crate::game) fn prepare_trailer_family(
        &self,
        residents: &mut [Resident],
        writes: &mut Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let mut next = self.animals.next;
        let mut family: Vec<(usize, Record, i32, u64)> = Vec::new();
        for (index, resident) in residents.iter().enumerate() {
            let Resident::Animal {
                at,
                kind,
                breed,
                seed,
                trailer: Some(trailer),
                ..
            } = resident
            else {
                continue;
            };
            let species = self
                .animals
                .species
                .get(kind)
                .ok_or("missing trailer species")?;
            next = next.checked_add(1).ok_or("animal IDs exhausted")?;
            let mut rng = Rng::new(*seed);
            let mut a = self.newborn_animal(next, kind.clone(), *at, self.world_age);
            a.breed = Some(breed.clone());
            if species.juvenile {
                // In the stock rabbit group the second adult is a buck.
                // addBaby still uses that adult as the source of the child.
                let (_, dam, _, _) = family.last_mut().ok_or("trailer child without parent")?;
                let parent = &self.animals.species[&dam.kind];
                a.mother = Some(dam.id);
                if !dam.genome.is_empty() {
                    let father = dam
                        .pregnancy
                        .as_ref()
                        .map(|p| p.father_genome.as_slice())
                        .or_else(|| dam.fertility.as_ref().map(|f| f.father_genome.as_slice()))
                        .unwrap_or_default();
                    let genes =
                        inherited_genome(&dam.genome, father, rng.next_u64(), dam.roster(parent))
                            .ok_or("invalid trailer parent genes")?;
                    a.genome = genes
                        .iter()
                        .map(nec_proto::animal::AnimalGene::encode)
                        .collect();
                }
                dam.fertility = None;
                if let Some(p) = &mut dam.pregnancy {
                    p.father_genome.clear();
                }
                dam.begin_lactation(parent, Needs::read(dam, false)?, self.world_age);
            } else {
                self.stage_poultry_founder_genome(&mut a);
            }
            let span = species
                .size_days
                .and_then(|days| {
                    super::maturity::adjusted_days(days, super::maturity::age_value(&a))
                })
                .unwrap_or_default();
            let min = species.min_age_for_baby.unwrap_or_default();
            let days = (min + rng.below((span - 5).max(1) as u32) as i32).max(species.min_age);
            a.initial_age_days = 0;
            a.born = self.world_age - f64::from(days) * 24.;
            a.egg_day = Some(i64::from(days));
            if let Some((_, sire, _, _)) = family.first() {
                if !species.juvenile && a.is_female(species) && days >= min && rng.below(5) == 0 {
                    let pregnancy_days = 20 + rng.below(40) as i32;
                    let hours = 20 + rng.below(40) as i32;
                    if species.eggs.is_some() {
                        a.try_avian_fertilization(sire, species, self.world_age);
                        if let Some(f) = &mut a.fertility {
                            f.elapsed_hours = hours;
                        }
                    } else {
                        let mut p = Pregnancy::start(self.world_age, a.born);
                        p.elapsed_days = pregnancy_days;
                        p.father_genome = sire.genome.clone();
                        a.pregnancy = Some(p);
                    }
                }
            }
            family.push((index, a, *trailer, rng.next_u64()));
        }
        if !family.is_empty() {
            writes.push(StoreWrite::put(
                Key::Meta(STATE.into()),
                next.to_be_bytes().to_vec(),
            ));
        }
        for (index, animal, trailer, seed) in family {
            residents[index] = Resident::TrailerAnimal {
                animal: Box::new(animal),
                trailer,
                seed,
            };
        }
        Ok(())
    }

    pub(in crate::game) fn reserve_trailer_family(&mut self, queue: &[Resident]) {
        for entry in queue {
            if let Resident::TrailerAnimal { animal, .. } = entry {
                self.animals.next = self.animals.next.max(animal.id as i16);
            }
        }
    }

    pub(in crate::game) fn trailer_layer(&self, a: &Record) -> Option<&str> {
        let species = self.animals.species.get(&a.kind)?;
        if species.juvenile || !a.is_female(species) {
            return None;
        }
        self.road_egg_type(&a.kind)
    }

    pub(in crate::game) fn road_egg(
        &self,
        item: ItemRecord,
        residents: &[Resident],
        rng: &mut Rng,
    ) -> Result<ItemRecord, &'static str> {
        let layers: Vec<_> = residents
            .iter()
            .filter_map(|r| match r {
                Resident::TrailerAnimal { animal, .. } if self.trailer_layer(animal).is_some() => {
                    Some(animal.as_ref())
                }
                _ => None,
            })
            .collect();
        if layers.is_empty() {
            return Err("no road layers");
        }
        let dam = layers[rng.below(layers.len() as u32) as usize];
        let time = 2 + rng.below(18) as i32;
        self.animal_egg(item, dam, time)
    }

    pub(super) fn animal_egg(
        &self,
        item: ItemRecord,
        dam: &Record,
        time: i32,
    ) -> Result<ItemRecord, &'static str> {
        let Some(fertility) = &dam.fertility else {
            return Ok(item);
        };
        let species = &self.animals.species[&dam.kind];
        let layer = species.eggs.as_ref().ok_or("no trailer egg type")?;
        let mut food = item.food().ok_or("trailer egg without food data")?;
        let genes = self
            .animals
            .needs
            .get(&dam.id)
            .copied()
            .map_or_else(|| Needs::read(dam, false), Ok)?;
        let size = if genes.small_eggs {
            0.1
        } else {
            genes.egg_size.unwrap_or(1.)
        };
        food.base_hunger = Some(-0.07 * (1. + size / 2.));
        food.hunger_change = food.base_hunger;
        food.fertilized = Some(Fertilized {
            time_to_hatch: super::eggs::incubation::hatch_hours(
                layer.hatch_hours,
                self.sandbox.animal_egg_hatch,
            ),
            fertilized_time: time,
            animal_hatch: layer.child.clone().ok_or("missing trailer hatchling")?,
            animal_hatch_breed: dam.breed(species).to_owned(),
            mother_id: dam.id,
            genome: inherited_genome(
                &dam.genome,
                &fertility.father_genome,
                item.id() as u64,
                dam.roster(species),
            )
            .ok_or("invalid trailer egg genes")?,
        });
        item.with_food(&food).ok_or("invalid trailer egg")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::{animal::AnimalGene, Reader};

    fn resident(r: &Resident) -> &Record {
        let Resident::TrailerAnimal { animal, .. } = r else {
            panic!()
        };
        animal
    }
    fn parentage(child: &[AnimalGene], dam: &Record, sire: &Record) {
        assert_eq!(child.len(), dam.genome.len());
        assert!(!child.is_empty());
        for gene in child {
            for (allele, parent) in gene.alleles.iter().zip([dam, sire]) {
                let source = parent
                    .genome
                    .iter()
                    .map(|b| AnimalGene::read(&mut Reader::new(b)).unwrap())
                    .find(|g| g.name == gene.name)
                    .unwrap();
                assert!(
                    source
                        .alleles
                        .iter()
                        .any(|a| super::super::poultry_genetics::possible_child(a, allele)),
                    "{} {}",
                    parent.kind,
                    gene.name
                );
            }
        }
    }

    #[test]
    fn road_trailer_family_genes_eggs_and_reserved_ids() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 41));
        game.set_world(data.world.clone());
        game.load_animals(
            Some(&media),
            &data.game_map,
            super::super::AnimalRules::default(),
        )
        .unwrap();
        for (male, adult, breed) in [
            ("cockerel", "hen", "leghorn"),
            ("cockerel", "hen", "rhodeisland"),
            ("gobblers", "turkeyhen", "meleagris"),
            ("ram", "ewe", "friesian"),
            ("boar", "sow", "landrace"),
            ("rabdoe", "rabbuck", "swamp"),
        ] {
            let child = game.road_young_type(adult).unwrap().to_owned();
            let original = game.animals.next;
            let make = |kind: &str, seed| Resident::Animal {
                at: (11548, 9820, 0),
                kind: kind.into(),
                breed: breed.into(),
                seed,
                dead: false,
                trailer: Some(1),
                tied: None,
            };
            let mut positive = false;
            let mut negative = false;
            for seed in 1..128 {
                let mut residents = vec![make(male, 1), make(adult, seed)];
                let mut writes = vec![];
                game.prepare_trailer_family(&mut residents, &mut writes)
                    .unwrap();
                let sire = resident(&residents[0]);
                let dam = resident(&residents[1]);
                assert!(!dam.genome.is_empty(), "{adult} {breed}");
                assert!(!sire.genome.is_empty(), "{male} {breed}");
                let fertile = dam.fertility.is_some() || dam.pregnancy.is_some();
                positive |= fertile;
                negative |= !fertile;
                if let Some(p) = &dam.pregnancy {
                    assert_eq!(p.father_genome, sire.genome);
                    assert!((20..60).contains(&p.elapsed_days));
                }
                if let Some(egg_type) = game.trailer_layer(dam) {
                    let registry = game.inventory.catalog().lookup(egg_type).unwrap();
                    let item = game.inventory.build_item(registry, 47).unwrap();
                    let egg = game.road_egg(item, &residents, &mut Rng::new(89)).unwrap();
                    let food = egg.food().unwrap();
                    assert_eq!(food.fertilized.is_some(), fertile);
                    if let Some(f) = food.fertilized {
                        assert!((20..60).contains(&dam.fertility.as_ref().unwrap().elapsed_hours));
                        assert!((2..20).contains(&f.fertilized_time));
                        assert_eq!(f.mother_id, dam.id);
                        assert_eq!(f.animal_hatch_breed, breed);
                        assert_eq!(f.animal_hatch, child);
                        parentage(&f.genome, dam, sire);
                    }
                }
                let mut group = vec![make(male, 1), make(adult, seed), make(&child, 771)];
                game.prepare_trailer_family(&mut group, &mut vec![])
                    .unwrap();
                let pending = serde_json::to_vec(&group).unwrap();
                let restored: Vec<Resident> = serde_json::from_slice(&pending).unwrap();
                let baby = resident(&restored[2]);
                assert_eq!(baby.mother, Some(dam.id));
                assert!(resident(&restored[1]).fertility.is_none());
                let rows = baby
                    .genome
                    .iter()
                    .map(|b| AnimalGene::read(&mut Reader::new(b)).unwrap())
                    .collect::<Vec<_>>();
                parentage(&rows, dam, if fertile { sire } else { dam });
                assert_eq!(game.animals.next, original);
                if (positive || adult == "rabbuck") && negative {
                    assert_eq!(positive, adult != "rabbuck");
                    assert_eq!(
                        writes[0].value.as_deref(),
                        Some((original + 2).to_be_bytes().as_slice())
                    );
                    game.reserve_trailer_family(&restored);
                    assert_eq!(game.animals.next, original + 3);
                    break;
                }
            }
            assert_eq!(game.animals.next, original + 3, "{adult} {breed}");
        }
    }
}
