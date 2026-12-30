//! Native eating uses an idle action before the draw. Unloaded care
//! instead consumes larger portions and only relieves hunger.
use super::{vermin::Flight, Game, Place, Record, Species};
use std::collections::{HashMap, HashSet};

pub(super) struct Visit {
    pub(super) mother: i16,
    pub(super) eating: bool,
    due: f64,
    goal: Option<(i32, i32)>,
    route: Flight,
}

impl Game {
    pub(super) fn nursing_mother(
        &self,
        id: i16,
        child: &Record,
        s: &Species,
        observed: bool,
        called: bool,
    ) -> Option<i16> {
        let trailer = matches!(child.place, Place::Trailer(_));
        let can_nurse = if trailer {
            observed && s.need_mom
        } else {
            s.eat_from_mother
        };
        if !s.juvenile
            || !can_nurse
            || child.health <= 0.
            || (!(observed && called && !trailer)
                && child.hunger < if observed { s.hunger_trigger } else { 0.1 })
            || !matches!(child.place, Place::Ground | Place::Trailer(_))
            || child.tied.is_some()
            || self.animals.leads.contains_key(&id)
            || self.animals.flights.contains_key(&id)
        {
            return None;
        }
        let durable = child.mother?;
        let (&parent, mom) = self.animals.records.iter().find(|(_, a)| a.id == durable)?;
        if id == parent
            || mom.health <= 0.
            || mom.place != child.place
            || !self
                .animals
                .species
                .get(&mom.kind)
                .is_some_and(|s| s.milk > 0.)
            || self.animals.flights.contains_key(&parent)
            || self.animals.leads.contains_key(&parent)
        {
            return None;
        }
        if !observed {
            return (f64::from(mom.milk) > 0.1).then_some(parent);
        }
        if (!trailer && child.at().2 != mom.at().2)
            || f64::from(mom.milk) < 0.02
            || self.timed.iter().any(|action| {
                matches!(&action.effect, crate::game::Effect::Animal(job)
                if job.id == parent || job.id == id)
            })
        {
            return None;
        }
        Some(parent)
    }

    // BaseAnimalBehavior.tryToEatFromMom calls the other babies once.
    // They skip the hunger trigger but still need a valid mother and milk.
    fn call_siblings(&self, requests: &mut Vec<(i16, i16, bool)>) {
        let mut calls = HashMap::new();
        for &(id, parent, live) in requests.iter() {
            if live && !self.animals.nursing.contains_key(&id) {
                if let Some(mom) = self
                    .animals
                    .records
                    .get(&parent)
                    .filter(|a| a.place == Place::Ground)
                {
                    calls.insert(mom.id, parent);
                }
            }
        }
        if calls.is_empty() {
            return;
        }
        let queued: HashSet<_> = requests.iter().map(|r| r.0).collect();
        for (&id, child) in &self.animals.records {
            let Some(&parent) = child.mother.as_ref().and_then(|mom| calls.get(mom)) else {
                continue;
            };
            if !queued.contains(&id) && self.animals.known.values().any(|ids| ids.contains(&id)) {
                requests.push((id, parent, true));
            }
        }
    }

    pub(super) fn tick_nursing(&mut self, mut requests: Vec<(i16, i16, bool)>) {
        // Recheck the initiator after hourly updates. Only a sibling just
        // invited or a continuing visit can bypass the hunger threshold.
        requests.retain(|&(id, parent, observed)| {
            let Some(child) = self.animals.records.get(&id) else {
                return false;
            };
            let Some(species) = self.animals.species.get(&child.kind) else {
                return false;
            };
            let continuing = self
                .animals
                .nursing
                .get(&id)
                .is_some_and(|visit| visit.mother == parent);
            self.nursing_mother(id, child, species, observed, continuing) == Some(parent)
        });
        self.call_siblings(&mut requests);
        // A carried, promoted or unloaded child stops holding its mother
        // in place even when that child is skipped by the simulation loop.
        let active: HashSet<_> = requests
            .iter()
            .filter(|r| r.2)
            .map(|r| (r.0, r.1))
            .collect();
        self.animals
            .nursing
            .retain(|id, visit| active.contains(&(*id, visit.mother)));
        for (id, parent, observed) in requests {
            let Some(mut child) = self.animals.records.get(&id).cloned() else {
                continue;
            };
            let Some(species) = self.animals.species.get(&child.kind) else {
                continue;
            };
            let previous = self.animals.nursing.remove(&id);
            if self.nursing_mother(id, &child, species, observed, true) != Some(parent) {
                continue;
            }
            let boost = species.hunger_boost;
            let mut mom = self.animals.records[&parent].clone();
            let at = mom.at();
            if observed {
                let goal = (child.place == Place::Ground).then_some((at.0, at.1));
                let ticks = if child.hunger > 0.5 || child.thirst > 0.5 {
                    150.
                } else {
                    500.
                };
                let mut visit = previous
                    .filter(|v| v.mother == parent && v.goal == goal)
                    .unwrap_or_else(|| Visit {
                        mother: parent,
                        eating: false,
                        goal,
                        route: Flight::new((at.0, at.1)),
                        due: self.world_age + ticks / (120. * self.sandbox.minutes_per_day()),
                    });
                if self.world_age < visit.due {
                    self.animals.nursing.insert(id, visit);
                    continue;
                }
                // eatFromVehicle draws directly at the behavior check.
                if goal.is_some() {
                    let pos = child.at();
                    let dx = pos.0 - at.0;
                    let dy = pos.1 - at.1;
                    // Approach the mother before starting the animation. The
                    // two-square test in AnimalData is a completion tolerance.
                    if dx.abs() > 1 || dy.abs() > 1 {
                        let Some(step) = visit.route.step(pos, |from, to| {
                            !self.water_tile(to)
                                && self.animal_topology_obstacle(from, to).is_none()
                                && self.animal_topology_allows_standing(to)
                        }) else {
                            continue;
                        };
                        child.position = [step.0 as f32 + 0.5, step.1 as f32 + 0.5, step.2 as f32];
                        child.direction = if step.0 > pos.0 {
                            6
                        } else if step.0 < pos.0 {
                            2
                        } else if step.1 > pos.1 {
                            4
                        } else {
                            0
                        };
                        if self.commit_animal(id, child, &[], vec![]).is_ok() {
                            self.animals.idle.entry(id).or_default().moved = true;
                            self.animals.nursing.insert(id, visit);
                            self.publish_animal(id, false);
                        }
                        continue;
                    }
                    if !visit.eating {
                        visit.eating = true;
                        self.animals.nursing.insert(id, visit);
                        self.publish_animal(id, false);
                        continue;
                    }
                }
            }
            let dam = &self.animals.species[&mom.kind];
            let genes = self.animals.needs.get(&mom.id).copied().unwrap_or_default();
            let mut state = mom.milk_state(dam, genes);
            let max = dam.milk * genes.max_milk.unwrap_or(1.);
            loop {
                let roll = self.craft_wear_rng.below(1 << 20) as f32 / (1 << 20) as f32;
                let draw = if observed {
                    (0.2 + 0.3 * roll) / boost
                } else {
                    0.1 + 0.2 * roll
                };
                child.hunger = (child.hunger - 0.2).max(0.);
                if observed {
                    child.thirst = (child.thirst - 0.2).max(0.);
                }
                mom.milk = (mom.milk - draw).max(0.);
                state.grow_capacity(max, &mut self.craft_wear_rng);
                if state.active {
                    state.last = self.world_age;
                }
                if observed || child.hunger < 0.1 || f64::from(mom.milk) <= 0.1 {
                    break;
                }
            }
            mom.lactation = Some(state);
            let Ok(write) = mom.write() else { continue };
            if self.commit_animal(id, child, &[], vec![write]).is_ok() {
                self.animals.records.insert(parent, mom);
                self.publish_animal(parent, false);
                self.publish_animal(id, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::AnimalRules;
    #[test]
    fn trailer_nursing_requires_shared_loaded_context_and_skips_ground_actions() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.load_animals(Some(&media), "", AnimalRules::default())
            .unwrap();
        let mut mom = Record::newborn(101, "ewe".into(), (10641, 9463, 0), -5280.);
        mom.milk = 0.85;
        mom.place = Place::Trailer(77);
        game.commit_animal(1, mom, &[], vec![]).unwrap();
        let mut a = Record::newborn(102, "lamb".into(), (10647, 9463, 0), -240.);
        a.mother = Some(101);
        a.hunger = 0.25;
        a.thirst = 0.25;
        a.place = Place::Trailer(76);
        let s = &game.animals.species["lamb"];
        assert_eq!(game.animal_mother_online_id(&a), Some(1));
        for full in [false, true] {
            let mut view = a.view(2, s, nec_proto::animal::Location::Ground, 0., false);
            view.mother_online_id = game.animal_mother_online_id(&a);
            assert_eq!(view.mother_id, Some(101));
            view.name = "Lamb";
            let mut bytes = Vec::new();
            view.network(full, &mut bytes);
            let mut r = nec_proto::Reader::new(&bytes);
            let flags = r.i16().unwrap();
            assert_ne!(flags & 512, 0);
            r.take(29).unwrap();
            if flags & 2 != 0 { r.utf().unwrap(); }
            if full { r.utf().unwrap(); r.utf().unwrap(); }
            if flags & 6 != 0 { r.take(9).unwrap(); }
            if flags & 64 != 0 { r.f32().unwrap(); }
            assert_eq!(r.utf().unwrap(), "Lamb");
            assert_eq!(r.i16().unwrap(), 1);
            assert_eq!(r.i32().unwrap(), view.age_days);
        }
        assert_eq!(game.nursing_mother(2, &a, s, true, false), None);
        a.place = Place::Trailer(77);
        assert_eq!(game.nursing_mother(2, &a, s, false, false), None);
        assert_eq!(game.nursing_mother(2, &a, s, true, false), Some(1));
        let at = a.at();
        game.commit_animal(2, a, &[], vec![]).unwrap();
        game.world_age = 2.;
        game.tick_nursing(vec![(2, 1, true)]);
        assert!(!game.animals.nursing[&2].eating);
        assert_eq!(game.animals.records[&1].milk, 0.85);
        game.world_age = 2.5;
        game.tick_nursing(vec![(2, 1, true)]);
        let left = game.animals.records[&1].milk;
        assert!((0.75..=0.81).contains(&left));
        let child = &game.animals.records[&2];
        assert_eq!(child.at(), at);
        assert!((child.hunger - 0.05).abs() < 0.00001);
        assert_eq!(child.hunger, child.thirst);
        assert!(game.animals.nursing.is_empty());
        game.tick_nursing(vec![(2, 1, true)]);
        assert!(game.animals.nursing.is_empty());
        assert_eq!(game.animals.records[&1].milk, left);
    }

    #[test]
    fn one_hungry_lamb_calls_only_eligible_siblings_once() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), "", AnimalRules::default())
            .unwrap();
        let mut mom = Record::newborn(101, "ewe".into(), (10641, 9463, 0), -5280.);
        mom.milk = 0.85;
        game.commit_animal(1, mom, &[], vec![]).unwrap();
        for (id, x) in [
            (2, 10637),
            (3, 10644),
            (4, 10641),
            (5, 10641),
            (6, 10641),
            (7, 10641),
        ] {
            let mut a = Record::newborn(100 + id, "lamb".into(), (x, 9463, 0), -240.);
            a.hunger = if id == 2 { 0.25 } else { 0.02 };
            a.thirst = a.hunger;
            a.mother = Some(if id == 4 { 102 } else { 101 });
            if id == 5 {
                a.place = Place::Trailer(7);
            }
            if id == 6 {
                a.position[2] = 1.;
            }
            game.commit_animal(id, a, &[], vec![]).unwrap();
        }
        game.animals
            .known
            .insert(1, HashSet::from([1, 2, 3, 4, 5, 6]));
        let step = |game: &mut Game, age| {
            game.world_age = age;
            let requests = (2..=7)
                .filter_map(|id| {
                    let a = &game.animals.records[&id];
                    game.nursing_mother(
                        id,
                        a,
                        &game.animals.species[&a.kind],
                        true,
                        game.animals.nursing.contains_key(&id),
                    )
                    .map(|parent| (id, parent, true))
                })
                .collect();
            game.tick_nursing(requests);
        };
        step(&mut game, 2.);
        assert_eq!(game.animals.nursing.len(), 2);
        assert!(game.animals.nursing.contains_key(&3));
        step(&mut game, 2.5);
        assert_eq!(game.animals.records[&2].at(), (10638, 9463, 0));
        assert_eq!(game.animals.records[&3].at(), (10643, 9463, 0));
        assert_eq!(game.animals.records[&1].milk, 0.85);
        for i in 1..=4 {
            step(&mut game, 2.5 + i as f64 * 0.03);
        }
        assert!(game.animals.nursing.is_empty());
        assert_eq!(game.animals.records[&3].hunger, 0.);
        assert_eq!(game.animals.records[&3].thirst, 0.);
        assert!((game.animals.records[&2].hunger - 0.05).abs() < 0.00001);
        for id in 4..=7 {
            assert_eq!(game.animals.records[&id].hunger, 0.02);
        }
        let left = game.animals.records[&1].milk;
        assert!((0.65..=0.77).contains(&left));
        step(&mut game, 2.8);
        assert_eq!(game.animals.records[&1].milk, left);
    }

    #[test]
    fn nursing_rechecks_sibling_supply_and_rolls_back_both_animals() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), "", AnimalRules::default())
            .unwrap();
        let at = (10641, 9463, 0);
        let mut mom = Record::newborn(101, "ewe".into(), at, -5280.);
        mom.milk = 0.03;
        game.commit_animal(1, mom, &[], vec![]).unwrap();
        for id in [2, 3] {
            let mut child = Record::newborn(100 + id, "lamb".into(), at, -240.);
            child.mother = Some(101);
            child.hunger = 0.25;
            child.thirst = 0.25;
            game.commit_animal(id, child, &[], vec![]).unwrap();
        }
        let siblings = || vec![(2, 1, true), (3, 1, true)];
        game.world_age = 2.;
        game.tick_nursing(siblings());
        game.world_age = 2.5;
        game.tick_nursing(siblings());
        assert!(game.animals.nursing[&2].eating);
        game.world_age = 2.53;
        fail();
        game.tick_nursing(siblings());
        assert_eq!(game.animals.records[&2].mother, Some(101));
        assert_eq!(game.animals.records[&2].hunger, 0.25);
        assert_eq!(game.animals.records[&2].thirst, 0.25);
        assert_eq!(game.animals.records[&1].milk, 0.);
        assert!((game.animals.records[&3].hunger - 0.05).abs() < 0.00001);
        assert!((game.animals.records[&3].thirst - 0.05).abs() < 0.00001);
        assert_eq!(game.animals.records[&1].lactation.unwrap().last, 2.53);
        assert_eq!(game.animals.records[&1].lactation.unwrap().removed, 0);
        game.tick_nursing(siblings());
        assert!(game.animals.nursing.is_empty());
        assert_eq!(game.animals.records[&2].hunger, 0.25);

        game.animals.records.get_mut(&1).unwrap().milk = 1.;
        game.animals.records.get_mut(&2).unwrap().hunger = 0.45;
        game.tick_nursing(vec![(2, 1, false)]);
        assert!((0.4..=0.8).contains(&game.animals.records[&1].milk));
        assert!((game.animals.records[&2].hunger - 0.05).abs() < 0.00001);
        assert_eq!(game.animals.records[&2].thirst, 0.25);
        game.animals.records.get_mut(&2).unwrap().hunger = 0.25;
        game.animals.records.get_mut(&2).unwrap().place = Place::Trailer(7);
        game.tick_nursing(siblings());
        assert!(game.animals.nursing.is_empty());
    }
}
