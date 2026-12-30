use super::{At, EggLayer, Game, NestEgg, Place, Record, Species};
use crate::game::animals::poultry_genetics::{next_gene_id, Roster};
use crate::game::animals::STATE;
use nec_game::loot::Rng;
use nec_persist::{Key, StoreWrite};
use nec_proto::animal::{AnimalGene, MAX_ANIMAL_GENES};
use nec_proto::classes::Fertilized;
use nec_proto::Reader;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::game::animals) struct Fertility {
    pub elapsed_hours: i32,
    pub(in crate::game::animals) hour: i64,
    pub(in crate::game::animals) father_genome: Vec<Vec<u8>>,
}

fn hour(age: f64) -> i64 {
    age.floor() as i64
}

pub(in crate::game::animals) fn hatch_hours(authored: i32, selection: u8) -> i32 {
    let factor = [0.1_f32, 0.5, 0.7, 1.0, 2.5, 10.0][usize::from(selection.clamp(1, 6) - 1)];
    (authored as f32 * factor) as i32
}

fn decode_genome(rows: &[Vec<u8>]) -> Option<Vec<AnimalGene>> {
    if rows.is_empty() || rows.len() > MAX_ANIMAL_GENES {
        return None;
    }
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    rows.iter()
        .map(|bytes| {
            let mut read = Reader::new(bytes);
            let gene = AnimalGene::read(&mut read).ok()?;
            read.finish().ok()?;
            (!gene.name.is_empty()
                && names.insert(gene.name.clone())
                && ids.insert(gene.id)
                && gene.alleles.iter().all(|allele| {
                    allele.name == gene.name && allele.value.is_finite() && allele.ratio.is_finite()
                }))
            .then_some(gene)
        })
        .collect()
}

pub(in crate::game::animals) fn inherited_genome(
    mother: &[Vec<u8>], father: &[Vec<u8>], seed: u64, roster: Option<&Roster>,
) -> Option<Vec<AnimalGene>> {
    let mothers = decode_genome(mother)?;
    let fathers = if father.is_empty() { Vec::new() } else { decode_genome(father)? };
    let mut rng = Rng::new(seed);
    let mut ids = HashSet::new();
    let mut rows: Vec<_> = mothers.iter().map(|gene| {
        let sire = fathers.iter().find(|other| other.name == gene.name).unwrap_or(gene);
        AnimalGene {
            id: next_gene_id(&mut rng, &mut ids),
            name: gene.name.clone(),
            alleles: [
                gene.alleles[rng.below(2) as usize].clone(),
                sire.alleles[rng.below(2) as usize].clone(),
            ],
        }
    }).collect();
    if let Some(roster) = roster.filter(|r| rows.iter().all(|gene| r.contains(&gene.name))) {
        roster.finish_child(&mut rows, &mut rng);
    } else {
        for gene in &mut rows {
            gene.alleles[0].used = false;
            gene.alleles[1].used = false;
            gene.set_expressed(super::super::poultry_genetics::select_live_allele(gene, &mut rng));
        }
    }
    Some(rows)
}

impl Record {
    pub(in crate::game::animals) fn try_avian_fertilization(
        &mut self,
        mate: &Self,
        species: &Species,
        age: f64,
    ) {
        if species
            .eggs
            .as_ref()
            .is_none_or(|layer| layer.fertility_hours < 1 || layer.child.is_none())
            || decode_genome(&self.genome).is_none()
            || decode_genome(&mate.genome).is_none()
        {
            return;
        }
        self.inactive_fertility = None;
        self.fertility = Some(Fertility {
            elapsed_hours: 1,
            hour: hour(age),
            father_genome: mate.genome.clone(),
        });
    }

    pub(in crate::game::animals) fn advance_fertility(&mut self, species: &Species, age: f64) {
        let Some(fertility) = &mut self.fertility else {
            return;
        };
        let now = hour(age);
        if now > fertility.hour {
            let elapsed = (now - fertility.hour).min(i64::from(i32::MAX)) as i32;
            fertility.elapsed_hours = fertility.elapsed_hours.saturating_add(elapsed);
            fertility.hour = now;
        }
        if fertility.elapsed_hours > species.eggs.as_ref().map_or(0, |layer| layer.fertility_hours)
        {
            self.fertility = None;
        }
    }
}

impl Game {
    pub(super) fn fertilize_nest_egg(
        &self,
        egg: &mut NestEgg,
        mother: &Record,
        species: &Species,
        layer: &EggLayer,
    ) -> Result<(), &'static str> {
        let (Some(fertility), Some(kind)) = (&mother.fertility, &layer.child) else {
            return Ok(());
        };
        let time = hatch_hours(layer.hatch_hours, self.sandbox.animal_egg_hatch);
        let item = egg.item().map_err(|_| "invalid new egg item")?;
        let Some(genome) = inherited_genome(
            &mother.genome,
            &fertility.father_genome,
            item.id() as u64,
            mother.roster(species),
        ) else {
            return Ok(());
        };
        if time <= 0 {
            return Ok(());
        }
        let mut food = item.food().ok_or("nest egg has no Food body")?;
        food.fertilized = Some(Fertilized {
            time_to_hatch: time,
            fertilized_time: 0,
            animal_hatch: kind.clone(),
            animal_hatch_breed: mother.breed(species).to_owned(),
            genome,
            mother_id: mother.id,
        });
        egg.bytes = item
            .with_food(&food)
            .ok_or("cannot save fertile egg")?
            .into_bytes();
        egg.incubated_hour = Some(hour(self.world_age));
        Ok(())
    }

    pub(in crate::game::animals) fn tick_nest_incubation(&mut self, age: f64) {
        for at in self.stocked_hutch_sites() {
            let _ = self.incubate_hutch_eggs(at, age);
        }
    }

    fn incubate_hutch_eggs(&mut self, at: At, age: f64) -> Result<(), &'static str> {
        let host = self.hutch_identity(at).ok_or("hutch is missing")?;
        let mut state = self.hutch_egg_state(at, host)?;
        let now = hour(age);
        let mut children = Vec::new();
        let mut next = self.animals.next;
        let mut slots = self.free_hutch_slots(at);
        let mut changed = false;
        for nest in &mut state.eggs {
            let eggs = std::mem::take(nest);
            for mut egg in eggs {
                let item = egg.item().map_err(|_| "invalid stored egg item")?;
                let Some(mut food) = item.food() else {
                    nest.push(egg);
                    continue;
                };
                let Some(fertility) = &mut food.fertilized else {
                    // Food.updateInHutch runs on ordinary eggs too. Only the
                    // owner removes them, strictly after the sandbox delay.
                    let delay = self.sandbox.rotten_food_removal_days;
                    if let Some(limit) = food.off_age_max.filter(|v| delay >= 0 && *v != 1_000_000_000) {
                        let hours = age as f32;
                        let elapsed = if (0.0..hours).contains(&food.last_aged) {
                            hours - food.last_aged
                        } else {
                            0.
                        };
                        if !food.is_frozen {
                            food.age = (f64::from(food.age)
                                + f64::from(elapsed) * f64::from(nec_game::inventory::food_rot_multiplier(self.sandbox.food_rot_speed)) / 24.) as f32;
                        }
                        if food.age > limit as f32 + delay as f32 {
                            changed = true;
                            continue;
                        }
                        if elapsed >= 1. || food.last_aged < 0. || food.last_aged > hours {
                            food.last_aged = hours;
                            egg.bytes = item.with_food(&food).ok_or("cannot age nest egg")?.into_bytes();
                            changed = true;
                        }
                    }
                    nest.push(egg);
                    continue;
                };
                if fertility.time_to_hatch <= 0 || fertility.fertilized_time < 0 {
                    nest.push(egg);
                    continue;
                }
                let previous_hour = egg.incubated_hour.unwrap_or(now);
                let steps = now
                    .saturating_sub(previous_hour)
                    .clamp(0, i64::from(i32::MAX)) as i32;
                fertility.fertilized_time = fertility
                    .fertilized_time
                    .saturating_add(steps)
                    .min(fertility.time_to_hatch);
                let room = if fertility.fertilized_time >= fertility.time_to_hatch
                    && self.valid_hatch_child(at, fertility)
                {
                    next.checked_add(1)
                        .and_then(|id| slots.next().map(|slot| (id, slot)))
                } else {
                    None
                };
                if let Some((id, slot)) = room {
                    let mut child =
                        self.newborn_animal(id, fertility.animal_hatch.clone(), at, age);
                    child.breed = Some(fertility.animal_hatch_breed.clone());
                    child.genome = fertility.genome.iter().map(AnimalGene::encode).collect();
                    child.mother = (fertility.mother_id > 0).then_some(fertility.mother_id);
                    child.place = Place::Hutch(at);
                    child.hutch_slot = Some(slot);
                    next = id;
                    children.push((id, child));
                    changed = true;
                    continue;
                }
                let current_hour = now.max(previous_hour);
                if egg.incubated_hour != Some(current_hour) {
                    egg.bytes = item
                        .with_food(&food)
                        .ok_or("cannot encode incubating egg")?
                        .into_bytes();
                    egg.incubated_hour = Some(current_hour);
                    changed = true;
                }
                nest.push(egg);
            }
        }
        if !changed {
            return Ok(());
        }
        let mut writes = vec![state.write(at)?];
        for (_, child) in &children {
            writes.push(child.write()?);
        }
        if next != self.animals.next {
            writes.push(StoreWrite::put(
                Key::Meta(STATE.to_owned()),
                next.to_be_bytes().to_vec(),
            ));
        }
        self.inventory
            .apply_item_edits(&[], writes)
            .map_err(|_| "could not commit nest incubation")?;
        if !children.is_empty() {
            self.animals.next = next;
            self.animals.records.extend(children);
            self.animals.next_relevance = 0;
        }
        self.publish_hutch_state(at, state);
        Ok(())
    }

    fn valid_hatch_child(&self, at: At, fertility: &Fertilized) -> bool {
        self.hutch_supports_species(at, &fertility.animal_hatch)
            && self
                .animals
                .species
                .get(&fertility.animal_hatch)
                .is_some_and(|species| {
                    species.young.is_none()
                        && species.eggs.is_none()
                        && matches!(species.kind.as_str(), "chick" | "turkeypoult")
                        && (species.breed == fertility.animal_hatch_breed || species.breeds.contains_key(&fertility.animal_hatch_breed))
                })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::{pregnancy::growth_day, tests::with_hen, AnimalRules};
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::SqliteStore;
    use nec_proto::{
        animal::{AnimalAllele, Location},
        inventory::ContainerId,
    };

    fn gene(id: i32, first: f32, second: f32) -> AnimalGene {
        let name = "maxsize".to_owned();
        let allele = |value, dominant| AnimalAllele {
            used: false,
            name: name.clone(),
            value,
            ratio: 0.75,
            dominant,
            disorder: String::new(),
        };
        AnimalGene {
            id,
            name: name.clone(),
            alleles: [allele(first, true), allele(second, false)],
        }
    }

    fn egg_info(game: &Game, at: At, nest: usize) -> Fertilized {
        game.hutch_eggs(at)[nest][0]
            .food()
            .unwrap()
            .fertilized
            .unwrap()
    }

    #[test]
    fn source_fertile_egg_keeps_real_genes_and_hatches_once_after_space_and_save_recover() {
        let assets = nec_game::find_media_dir().expect("stock media fixtures");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let path =
            std::env::temp_dir().join(format!("necrod-fertile-hutch-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, 23));
            game.set_world(data.world.clone());
            game.load_topology(Some(&assets)).unwrap();
            game.load_animals(Some(&assets), &data.game_map, AnimalRules::default())
                .unwrap();
            (game, fail)
        };
        let (mut game, _) = open();
        let at = (10_760, 9_423, 0);
        let sprite = data
            .world
            .tiles()
            .sprite_id("location_farm_accesories_01_50")
            .unwrap();
        game.build_animal_fixture(1, at, sprite, "ChickenHutch", 100, &[], Vec::new())
            .unwrap();
        let host = game.hutch_identity(at).unwrap();
        let species = game.animals.species["hen"].clone();
        let layer = species.eggs.as_ref().unwrap();
        assert_eq!(
            (
                layer.hatch_hours,
                layer.fertility_hours,
                layer.child.as_deref()
            ),
            (504, 336, Some("chick"))
        );
        assert_eq!(
            [1, 2, 3, 4, 5, 6].map(|selection| hatch_hours(layer.hatch_hours, selection)),
            [50, 252, 352, 504, 1260, 5040]
        );
        let start = game.world_age;
        let mut hen = with_hen().animals.records[&1].clone();
        hen.place = Place::Hutch(at);
        hen.position = [10_760.5, 9_423.5, 0.0];
        hen.hutch_slot = Some(0);
        hen.born = start - 2_400.0;
        hen.eggs = 0;
        hen.egg_day = Some(growth_day(start, hen.born));
        hen.genome = vec![gene(100, 0.5, 0.7).encode()];
        let mut male = hen.clone();
        male.kind = "cockerel".into();
        male.genome = vec![gene(101, 0.9, 1.1).encode()];
        hen.try_avian_fertilization(&male, &species, start);
        assert!(hen.pregnancy.is_none());
        assert_eq!(hen.fertility.as_ref().unwrap().elapsed_hours, 1);
        let view = hen.view(1, &species, Location::Ground, start, false);
        let mut update = Vec::new();
        view.network(true, &mut update);
        let mut read = Reader::new(&update);
        let flags = read.i16().unwrap();
        assert_eq!(flags & (2048 | 16), 2048);
        read.take(29).unwrap();
        read.utf().unwrap();
        read.utf().unwrap();
        read.take(9).unwrap();
        assert_eq!(read.i32().unwrap(), 1);
        let save = view.save();
        let mut read = Reader::new(&save);
        read.take(32 + nec_proto::player::STAT_COUNT * 4).unwrap();
        for _ in 0..3 {
            read.utf().unwrap();
        }
        read.take(13).unwrap();
        assert_eq!(read.i32().unwrap(), 1);
        let mother_gene = AnimalGene::read(&mut read).unwrap();
        assert_eq!(mother_gene, gene(100, 0.5, 0.7));
        read.take(31 + 14).unwrap();
        assert_eq!(read.i32().unwrap(), 1);
        assert!(read.bool().unwrap());
        let mut advancement = hen.clone();
        advancement.advance_fertility(&species, start + 1.1);
        assert_eq!(advancement.fertility.as_ref().unwrap().elapsed_hours, 2);
        advancement.advance_fertility(&species, start + 1.5);
        assert_eq!(advancement.fertility.as_ref().unwrap().elapsed_hours, 2);
        advancement.advance_fertility(&species, start + 336.0);
        assert!(advancement.fertility.is_none());

        let (_, mut state) = game
            .stage_nest_eggs(&mut hen, &species, true)
            .unwrap()
            .unwrap();
        let laid = state.eggs[0][0].item().unwrap();
        let laid_food = laid.food().unwrap();
        let original = laid_food.fertilized.clone().unwrap();
        assert_eq!(original.time_to_hatch, 504);
        assert_eq!(original.mother_id, hen.id);
        assert_eq!(original.animal_hatch, "chick");
        assert_eq!(original.fertilized_time, 0);
        let inherited = &original.genome[0];
        assert_eq!(
            [inherited.alleles[0].ratio, inherited.alleles[1].ratio],
            [0.0; 2]
        );
        use crate::game::animals::poultry_genetics::possible_child;
        assert!(mother_gene.alleles.iter().any(|a| possible_child(a,&inherited.alleles[0])));
        assert!(gene(101, 0.9, 1.1).alleles.iter().any(|a| possible_child(a,&inherited.alleles[1])));
        let mark = |item: &nec_proto::item::ItemRecord, elapsed| {
            let mut food = item.food().unwrap();
            food.fertilized.as_mut().unwrap().fertilized_time = elapsed;
            item.with_food(&food).unwrap()
        };
        state.eggs[0][0].bytes = mark(&laid, 502).into_bytes();
        let mut rival = laid.clone();
        rival.set_id(game.inventory.allocate_container_id());
        state.eggs[1].push(NestEgg {
            bytes: mark(&rival, 503).into_bytes(),
            incubated_hour: Some(hour(start)),
        });
        hen.place = Place::Ground;
        hen.hutch_slot = None;
        game.commit_animal(1, hen, &[], vec![state.write(at).unwrap()])
            .unwrap();
        game.publish_hutch_state(at, state);
        game.prepare_character(1, "incubator", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10_760.5, 9_423.5, 0.0));
        game.collect_nest_egg(1, at, 1, host).unwrap();
        let bag = ContainerId::PlayerInventory { player: 1 };
        assert_eq!(game.inventory.items_in(&bag).unwrap()[0].id(), rival.id());
        game.world_age = start + 1.1;
        game.incubate_hutch_eggs(at, game.world_age).unwrap();
        assert_eq!(egg_info(&game, at, 0).fertilized_time, 503);
        assert_eq!(game.animals.records.len(), 1);
        game.save_world_age();
        drop(game);

        let (mut game, fail) = open();
        game.incubate_hutch_eggs(at, game.world_age).unwrap();
        assert_eq!(egg_info(&game, at, 0).fertilized_time, 503);
        for slot in 0_u8..20 {
            let id = i16::from(slot) + 2;
            let mut resident = Record::newborn(id, "chick".into(), at, game.world_age);
            resident.place = Place::Hutch(at);
            resident.hutch_slot = Some(slot);
            game.commit_animal(id, resident, &[], Vec::new()).unwrap();
        }
        game.world_age = start + 2.1;
        game.incubate_hutch_eggs(at, game.world_age).unwrap();
        assert_eq!(game.animals.records.len(), 21);
        assert_eq!(egg_info(&game, at, 0).fertilized_time, 504);
        let mut free = game.animals.records[&2].clone();
        free.place = Place::Ground;
        free.hutch_slot = None;
        game.commit_animal(2, free, &[], Vec::new()).unwrap();
        fail();
        assert_eq!(
            game.incubate_hutch_eggs(at, game.world_age),
            Err("could not commit nest incubation")
        );
        assert_eq!(game.hutch_eggs(at)[0][0].id(), laid.id());
        assert_eq!(game.animals.records.len(), 21);
        game.incubate_hutch_eggs(at, game.world_age).unwrap();
        assert!(game.hutch_eggs(at).iter().all(Vec::is_empty));
        assert_eq!(game.animals.records.len(), 22);
        let child = &game.animals.records[&22];
        assert_eq!(child.mother, Some(1));
        assert_eq!(child.hutch_slot, Some(0));
        assert!(matches!(child.place, Place::Hutch(pos) if pos == at));
        assert_eq!(
            child.genome,
            original
                .genome
                .iter()
                .map(AnimalGene::encode)
                .collect::<Vec<_>>()
        );
        game.resume_profile(1, "incubator", 0).unwrap();
        game.positions.insert(1, (10_760.5, 9_423.5, 0.0));
        assert_eq!(
            game.collect_nest_egg(1, at, 0, host),
            Err("nest contains no eggs")
        );
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.25);
        game.save_world_age();
        drop(game);
        let (mut restored, _) = open();
        restored
            .incubate_hutch_eggs(at, restored.world_age)
            .unwrap();
        assert_eq!(restored.animals.records.len(), 22);
        assert_eq!(restored.animals.records[&22].mother, Some(1));
        assert!(restored.hutch_eggs(at).iter().all(Vec::is_empty));
        drop(restored);
        std::fs::remove_file(path).unwrap();
    }
}
