use super::{animal_random_range, pens, Game, Place, Record, Rng, Species};

pub(super) fn roosting((enter, exit): (u8, u8), hour: u8) -> bool {
    if enter < exit {
        (enter..exit).contains(&hour)
    } else {
        hour >= enter || hour < exit
    }
}

fn denominator(female: bool, juvenile: bool) -> u32 {
    if !female {
        150
    } else if juvenile {
        45
    } else {
        90
    }
}

impl Game {
    // Capture the departure even if the option is disabled. Like stock,
    // the option in effect when the zone loads governs the elapsed hours.
    pub(super) fn predator_hours(
        &self,
        bird: &mut Record,
        species: &Species,
        observed: bool,
        age: f64,
    ) -> u64 {
        if species.hutch_hours == (0, 0) || bird.is_wild(species) {
            bird.pen_left_hour = None;
            return 0;
        }
        let hour = age.floor() as u64;
        match bird.place {
            Place::Hutch(at) => u64::from(
                observed
                    && (bird.shelter_unloaded_at.is_some() || bird.updated.floor() < age.floor())
                    && self.hutch_door_open(at),
            ),
            // Vehicles.Update.TrailerAnimalFood replays complete hours only.
            Place::Trailer(_) if observed => bird
                .shelter_unloaded_at
                .map_or(0, |left| (age - left).floor() as u64),
            Place::Ground if pens::area(&self.animals.pens, bird.at()).is_some() => {
                if observed {
                    bird.pen_left_hour
                        .take()
                        .map_or(0, |left| hour.saturating_sub(left))
                } else {
                    bird.pen_left_hour
                        .get_or_insert(bird.updated.floor() as u64);
                    0
                }
            }
            _ => {
                bird.pen_left_hour = None;
                0
            }
        }
    }

    pub(super) fn predator_strikes(
        &self,
        bird: &Record,
        species: &Species,
        age: f64,
        hours: u64,
    ) -> bool {
        if hours == 0
            || !self.animals.rules.meta_predator
            || species.hutch_hours == (0, 0)
            || bird.is_wild(species)
            || bird.health <= 0.
            || bird.invincible
        {
            return false;
        }
        let odds = denominator(bird.is_female(species), species.juvenile);
        // Keep the roll stable across failed transactions. Synthetic days
        // change born even when the editor leaves the clock stationary.
        let seed = self.zombie_seed
            ^ (bird.id as u64).rotate_left(31)
            ^ bird.born.to_bits().rotate_left(11);
        (0..hours).rev().any(|offset| {
            let at = age.floor() as i64 - offset as i64;
            roosting(species.hutch_hours, (at + 7).rem_euclid(24) as u8)
                && Rng::new(seed ^ at as u64).below(odds) == 0
        })
    }

    pub(super) fn commit_predator_death(
        &mut self,
        id: i16,
        mut bird: Record,
        age: f64,
    ) -> Result<(), &'static str> {
        let mut rng = Rng::new(self.zombie_seed ^ age.to_bits() ^ bird.id as u64);
        bird.updated = age;
        bird.health = 0.;
        let at = match bird.place {
            Place::Hutch(at) => {
                let state = self.staged_hutch_dirt(at, [10 + rng.below(10), 0]);
                let writes = state
                    .as_ref()
                    .map(|s| s.write(at))
                    .transpose()?
                    .into_iter()
                    .collect();
                self.commit_animal(id, bird, &[], writes)?;
                if let Some(state) = state {
                    self.publish_hutch_state(at, state);
                }
                self.publish_animal(id, true);
                (at.0, at.1 + 1, at.2)
            }
            Place::Ground => {
                let at = bird.at();
                self.commit_animal_body(id, bird, -1, None, vec![])?;
                at
            }
            _ => return Err("unexposed animal"),
        };
        self.add_typed_floor_blood((0..20).map(|_| {
            (
                [
                    at.0 as f32 + animal_random_range(&mut rng, -0.8, 0.8),
                    at.1 as f32 + animal_random_range(&mut rng, -0.8, 0.8),
                    at.2 as f32,
                ],
                rng.below(8) as u8,
                None,
            )
        }));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::with_hen;
    use super::*;

    #[test]
    fn stock_roost_hours_sex_and_age_rolls() {
        let mut game = with_hen();
        let mut bird = game.animals.records[&1].clone();
        let mut species = game.animals.species["hen"].clone();
        assert_eq!(
            (0..24)
                .filter(|&h| roosting((20, 7), h))
                .collect::<Vec<_>>(),
            [0, 1, 2, 3, 4, 5, 6, 20, 21, 22, 23]
        );
        assert!(roosting((5, 8), 5) && !roosting((5, 8), 8));
        assert!(!game.predator_strikes(&bird, &species, 24., 2400));
        game.animals.rules.meta_predator = true;
        for (female, young, odds) in [
            (true, false, 90),
            (true, true, 45),
            (false, true, 150),
            (false, false, 150),
        ] {
            bird.female = Some(female);
            species.juvenile = young;
            let hits = (0..90000)
                .filter(|&seed| {
                    game.zombie_seed = seed;
                    assert!(!game.predator_strikes(&bird, &species, 12., 1));
                    game.predator_strikes(&bird, &species, 13., 1)
                })
                .count();
            let expected = 90000 / odds;
            assert!(
                hits.abs_diff(expected) < expected / 6,
                "{hits} vs {expected}"
            );
        }
        species.hutch_hours = (0, 0);
        assert!(!game.predator_strikes(&bird, &species, 24., 2400));
    }

    #[test]
    fn trailer_only_replays_full_hours_after_unload() {
        let game = with_hen();
        let hen = &game.animals.species["hen"];
        let mut bird = game.animals.records[&1].clone();
        bird.place = Place::Trailer(3);
        assert_eq!(game.predator_hours(&mut bird, hen, true, 14.), 0);
        bird.shelter_unloaded_at = Some(12.75);
        assert_eq!(game.predator_hours(&mut bird, hen, false, 19.), 0);
        assert_eq!(game.predator_hours(&mut bird, hen, true, 13.25), 0);
        assert_eq!(game.predator_hours(&mut bird, hen, true, 15.), 2);
    }

    #[test]
    fn hutch_death_keeps_slot_and_stages_dirt_with_resident() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = Game::new(data.inventory(store, 41));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(
            Some(&media),
            &data.game_map,
            super::super::AnimalRules::default(),
        )
        .unwrap();
        let at = (10764, 9425, 0);
        game.prepare_character(1, "keeper", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10764.5, 9424.5, 0.));
        let sprite = data
            .world
            .tiles()
            .sprite_id("location_farm_accesories_01_50")
            .unwrap();
        game.build_animal_fixture(1, at, sprite, "ChickenHutch", 100, &[], Vec::new())
            .unwrap();
        let mut bird = with_hen().animals.records[&1].clone();
        bird.place = Place::Hutch(at);
        bird.position = [10764.5, 9425.5, 0.];
        bird.hutch_slot = Some(0);
        bird.updated = 12.;
        game.commit_animal(1, bird.clone(), &[], vec![]).unwrap();
        let hen = game.animals.species["hen"].clone();
        assert_eq!(hen.hutch_hours, (20, 7));
        assert_eq!(game.predator_hours(&mut bird, &hen, true, 13.), 0);
        game.hutch_change(1, at, "door").unwrap();
        assert_eq!(game.predator_hours(&mut bird, &hen, false, 13.), 0);
        assert_eq!(game.predator_hours(&mut bird, &hen, true, 12.5), 0);
        assert_eq!(game.predator_hours(&mut bird, &hen, true, 13.), 1);
        bird.shelter_unloaded_at = Some(1.);
        assert_eq!(game.predator_hours(&mut bird, &hen, true, 12.5), 1);
        bird.shelter_unloaded_at = None;
        game.animals.rules.meta_predator = true;
        game.zombie_seed = (0..10000)
            .find(|&seed| {
                game.zombie_seed = seed;
                game.predator_strikes(&bird, &hen, 13., 1)
            })
            .unwrap();
        let count = |g: &Game| g.floor_blood_splats(10764 / 8, 9425 / 8).len();
        let dirt = game.hutch_floor_dirt(at);
        fail();
        assert!(game.commit_predator_death(1, bird.clone(), 13.).is_err());
        assert_eq!(game.hutch_floor_dirt(at), dirt);
        assert!(game.animals.records[&1].health > 0.);
        assert_eq!(count(&game), 0);
        game.commit_predator_death(1, bird, 13.).unwrap();
        let dead = &game.animals.records[&1];
        assert_eq!(dead.health, 0.);
        assert_eq!(dead.place, Place::Hutch(at));
        assert_eq!(dead.hutch_slot, Some(0));
        assert!((10.0..20.).contains(&(game.hutch_floor_dirt(at) - dirt)));
        assert_eq!(count(&game), 20);
    }
}
