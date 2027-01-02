use super::{At, Game, Place, Record, Rng, Species};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Pregnancy {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) father_genome: Vec<Vec<u8>>,
    pub elapsed_days: i32,
    pub(super) boundary: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LitterSize(i16, i16);

impl Default for LitterSize {
    fn default() -> Self {
        Self(1, 1)
    }
}

impl LitterSize {
    pub(super) fn parse(source: &str) -> Option<Self> {
        let (min, max) = source.split_once(',')?;
        let min = min.trim().parse().ok()?;
        let max = max.trim().parse().ok()?;
        (1 <= min && min <= max && max <= 128).then_some(Self(min, max))
    }

    fn draw(self, mother: i32, due_day: i64) -> i16 {
        let seed = 0x6c69_7474_6572_0001 ^ (mother as u64).rotate_left(32) ^ due_day as u64;
        self.0 + Rng::new(seed).below(u32::from((self.1 - self.0 + 1) as u16)) as i16
    }
}

pub(super) fn growth_day(age: f64, born: f64) -> i64 {
    ((age - born).max(0.0) / 24.0).floor() as i64
}

impl Pregnancy {
    pub(super) fn start(age: f64, born: f64) -> Self {
        Self {
            father_genome: Vec::new(),
            elapsed_days: 0,
            boundary: growth_day(age, born),
        }
    }

    pub(super) fn advance(&mut self, age: f64, born: f64) {
        let day = growth_day(age, born);
        if day > self.boundary {
            let days = day.saturating_sub(self.boundary).min(i64::from(i32::MAX)) as i32;
            self.elapsed_days = self.elapsed_days.saturating_add(days);
            self.boundary = day;
        }
    }
}

impl Record {
    pub(super) fn migrate_pregnancy(&mut self, species: Option<&Species>, age: f64) {
        let Some(species) = species else {
            return;
        };
        let legacy = self.pregnant_until.take();
        if species.pregnant_period.is_none() {
            self.pregnancy = None;
            return;
        }
        if self.pregnancy.is_none() {
            if let Some(start) = legacy
                .filter(|deadline| deadline.is_finite())
                .map(|due| due - 2_000.0)
                .filter(|&start| start <= age)
            {
                let mut pregnancy = Pregnancy::start(start, self.born);
                pregnancy.advance(age, self.born);
                self.pregnancy = Some(pregnancy);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::{AnimalRules, PREFIX, STATE};
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::{Key, SqliteStore};
    use nec_proto::{animal::Location, Reader};
    use std::path::PathBuf;

    fn test_media() -> PathBuf {
        nec_game::find_media_dir().expect("stock media fixtures")
    }

    fn stock_pregnancy_fields(
        record: &Record,
        species: &Species,
        age: f64,
    ) -> (Option<i32>, Option<i32>) {
        let view = record.view(record.id as i16, species, Location::Ground, age, false);
        let mut wire = Vec::new();
        view.network(true, &mut wire);
        let mut read = Reader::new(&wire);
        let flags = read.i16().unwrap();
        read.take(29).unwrap();
        read.utf().unwrap();
        read.utf().unwrap();
        read.take(9).unwrap();
        if flags & 32 != 0 {
            read.take(12).unwrap();
        }
        if flags & 64 != 0 {
            read.take(4).unwrap();
        }
        let network = (flags & 16 != 0).then(|| read.i32().unwrap());
        let saved = view.save();
        let mut read = Reader::new(&saved);
        read.take(32 + nec_proto::player::STAT_COUNT * 4).unwrap();
        for _ in 0..3 {
            read.utf().unwrap();
        }
        assert_eq!(read.i32().unwrap(), 0); // no square mod data
        read.take(9).unwrap();
        assert_eq!(read.i32().unwrap(), 0); // no genome rows in this template
        assert!(!read.bool().unwrap());
        read.take(24).unwrap();
        assert_eq!(read.i32().unwrap(), record.mother.unwrap_or(-1));
        read.u8().unwrap();
        let saved = read.bool().unwrap().then(|| read.i32().unwrap());
        (network, saved)
    }

    #[test]
    fn authored_litter_rejects_invalid_ranges_and_draws_both_endpoints() {
        let litter = LitterSize::parse("5, 10").unwrap();
        let found: std::collections::BTreeSet<_> =
            (1..100).map(|id| litter.draw(id, 120)).collect();
        assert_eq!(found, (5..=10).collect());
        for invalid in ["", "5", "0,1", "-1,5", "10,5", "5,129", "5,10,11"] {
            assert_eq!(LitterSize::parse(invalid), None);
        }
    }

    #[test]
    fn stock_species_threshold_and_pregnancy_days_survive_reopen_and_birth_retry() {
        let media = test_media();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path =
            std::env::temp_dir().join(format!("necrod-mammal-days-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, 41));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
                .unwrap();
            (game, fail)
        };
        let (mut game, _) = open();
        let periods =
            ["cow", "ewe", "sow"].map(|kind| game.animals.species[kind].pregnant_period.unwrap());
        assert_eq!(periods, [280, 147, 120]);
        assert_eq!(
            ["cow", "ewe", "sow"].map(|kind| game.animals.species[kind].litter_size),
            [
                LitterSize::default(),
                LitterSize::default(),
                LitterSize(5, 10)
            ]
        );
        assert_eq!(
            [1, 2, 3, 4, 5, 6].map(|selection| pregnancy_days(periods[0], selection)),
            [8, 56, 196, 280, 560, 840]
        );
        assert_eq!(pregnancy_days(periods[1], 3), 102);
        assert_eq!(game.animals.species["hen"].pregnant_period, None);
        let at = (10_760, 9_423, 0);
        let started = game.world_age;
        let born = started - 2_400.0;
        let mut mother = Record {
            invincible: false,
            forced_hutch: None,
            next_pregnancy: None,
            id: 1,
            spawn: String::new(),
            kind: "cow".into(),
            position: [10_760.5, 9_423.5, 0.0],
            origin: at,
            wander: 0,
            direction: 0,
            place: Place::Ground,
            hutch_slot: None,
            nesting: None,
            genome: Vec::new(),
            name: String::new(),
            health: 1.0,
            hunger: 0.0,
            thirst: 0.0,
            stress: 0.0,
            pet_timer: 0.0,
            born,
            female: None,
            initial_age_days: 0,
            domesticated: false,
            age_bonus: None,
            unloaded_hour: None,
            pen_left_hour: None,
            shelter_unloaded_at: None,
            promoted: false,
            body_size: None,
            size_day: None,
            body_weight: None,
            breed: None,
            updated: started,
            next_dung: 900.0,
            pen_midnight: None,
            lactation: None,
            milk: 0.0,
            wool: 0.0,
            eggs: 0,
            egg_day: None,
            fertility: None,
            inactive_fertility: None,
            inactive_pregnancy: None,
            yield_at: 900.0,
            pregnant_until: None,
            pregnancy: Some(Pregnancy::start(started, born)),
            mother: None,
            tied: None,
            tether_paid: false,
            keeper_acceptance: Default::default(),
            story_stake: false,
            editor_skeleton: false,
            carcass: None,
            trapped: None,
        };
        let wire = |game: &Game| {
            stock_pregnancy_fields(
                &game.animals.records[&1],
                &game.animals.species["cow"],
                game.world_age,
            )
        };
        game.commit_animal(1, mother.clone(), &[], Vec::new())
            .unwrap();
        assert_eq!(wire(&game), (Some(0), Some(0)));
        let mut legacy = mother.clone();
        legacy.pregnancy = None;
        legacy.pregnant_until = Some(started + 2_000.0 - 72.0);
        legacy.migrate_pregnancy(Some(&game.animals.species["cow"]), started);
        assert_eq!(legacy.pregnancy.unwrap().elapsed_days, 3);
        mother.kind = "hen".into();
        mother.pregnant_until = Some(started - 1.0);
        mother.migrate_pregnancy(Some(&game.animals.species["hen"]), started);
        assert_eq!(
            stock_pregnancy_fields(&mother, &game.animals.species["hen"], started),
            (None, None)
        );
        game.world_age = started + 24.0;
        game.tick_animals(0);
        assert_eq!(wire(&game), (Some(1), Some(1)));
        game.save_world_age();
        drop(game);
        let (mut game, fail) = open();
        game.tick_animals(0);
        assert_eq!(wire(&game), (Some(1), Some(1)));
        game.sandbox.animal_pregnancy_time = 1;
        let mut unavailable = game.animals.records[&1].clone();
        unavailable.place = Place::Trailer(1000);
        game.commit_animal(1, unavailable, &[], Vec::new()).unwrap();
        game.world_age = started + 8.0 * 24.0;
        game.tick_animals(700);
        assert_eq!(wire(&game), (Some(8), Some(8)));
        assert_eq!(game.animals.records.len(), 1);
        let mut ready = game.animals.records[&1].clone();
        ready.place = Place::Ground;
        ready.health = 1.0;
        ready.hunger = 0.0;
        ready.thirst = 0.0;
        game.commit_animal(1, ready, &[], Vec::new()).unwrap();
        game.world_age += 0.6;
        fail();
        game.tick_animals(1_400);
        assert_eq!(game.animals.records.len(), 1);
        assert_eq!(wire(&game), (Some(8), Some(8)));
        assert!(game
            .inventory
            .store()
            .get(&Key::Meta(format!("{PREFIX}2")))
            .is_none());
        game.world_age += 0.06;
        game.tick_animals(1_500);
        assert_eq!(wire(&game), (None, None));
        assert_eq!(game.animals.records.len(), 2);
        assert_eq!(game.animals.records[&2].kind, "cowcalf");
        assert_eq!(game.animals.records[&2].mother, Some(1));
        assert_eq!(
            game.inventory.store().meta(STATE).unwrap(),
            2_i16.to_be_bytes()
        );
        game.save_world_age();
        drop(game);
        let (mut restored, _) = open();
        restored.world_age += 0.7;
        restored.tick_animals(2_000);
        assert_eq!(restored.animals.records.len(), 2);
        assert_eq!(wire(&restored), (None, None));
        drop(restored);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn sow_litter_commits_all_or_none_across_failed_placement_write_and_restart() {
        let media = test_media();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path =
            std::env::temp_dir().join(format!("necrod-sow-litter-{}.db", std::process::id()));
        let open = || {
            let (store, fail) =
                store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
            let mut game = Game::new(data.inventory(store, 41));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
                .unwrap();
            game.sandbox.animal_pregnancy_time = 4;
            (game, fail)
        };
        let (mut game, fail) = open();
        let at = (10_764, 9_423, 0);
        let age = game.world_age;
        let due = age + 0.75;
        let id = 99;
        let mut sow = Record::newborn(id, "sow".to_owned(), at, age);
        sow.born = due - 121.0 * 24.0;
        // Use disjoint founder alleles, so even the largest positive
        // mutation cannot make a maternal copy look like sire inheritance.
        let line = |value: f32| {
            let a = nec_proto::animal::AnimalAllele {
                used: false,
                name: "fertility".into(), value, ratio: 0., dominant: false, disorder: String::new(),
            };
            vec![nec_proto::animal::AnimalGene {
                id: 739, name: "fertility".into(), alleles: [a.clone(), a],
            }.encode()]
        };
        sow.genome = line(0.1);
        assert!(sow.roster(&game.animals.species["sow"]).is_some());
        sow.pregnancy = Some(Pregnancy {
            father_genome: line(0.9),
            elapsed_days: 119,
            boundary: 120,
        });
        sow.health = 0.5;
        game.commit_animal(id, sow, &[], Vec::new()).unwrap();
        game.world_age = due - 0.15;
        game.tick_animals(700);
        assert_eq!(game.animals.records.len(), 1);

        let species = game.animals.species["sow"].clone();
        let mut due_sow = game.animals.records[&id].clone();
        due_sow
            .pregnancy
            .as_mut()
            .unwrap()
            .advance(due, due_sow.born);
        let expected = species.litter_size.draw(i32::from(id), 121);
        assert_eq!(
            game.stage_mammal_birth(&due_sow, &species, due)
                .unwrap()
                .len(),
            expected as usize
        );
        due_sow
            .pregnancy
            .as_mut()
            .unwrap()
            .advance(due + 48.0, due_sow.born);
        assert_eq!(
            game.stage_mammal_birth(&due_sow, &species, due + 48.0)
                .unwrap()
                .len(),
            expected as usize
        );
        due_sow.health = 0.49;
        assert!(game
            .stage_mammal_birth(&due_sow, &species, due)
            .unwrap()
            .is_empty());

        let mut misplaced = game.animals.records[&id].clone();
        misplaced.position = [0.5, 0.5, 0.0];
        game.commit_animal(id, misplaced, &[], Vec::new()).unwrap();
        game.world_age = due + 0.4;
        game.tick_animals(1_400);
        assert_eq!(game.animals.records.len(), 1);
        assert_eq!(
            game.animals.records[&id]
                .pregnancy
                .as_ref()
                .unwrap()
                .elapsed_days,
            120
        );
        let mut placed = game.animals.records[&id].clone();
        placed.position = [at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0];
        game.commit_animal(id, placed, &[], Vec::new()).unwrap();
        game.animals.next = i16::MAX - 4;
        game.world_age += 0.6;
        game.tick_animals(2_100);
        assert_eq!(game.animals.records.len(), 1);
        assert!(game.animals.records[&id].pregnancy.is_some());
        game.animals.next = id;
        game.world_age += 0.6;
        fail();
        game.tick_animals(2_800);
        assert!(game.animals.records[&id].pregnancy.is_some());
        assert_eq!(game.animals.records.len(), 1);
        assert_eq!(game.animals.next, id);
        assert_eq!(
            game.inventory.store().meta(STATE).unwrap(),
            id.to_be_bytes()
        );
        assert_eq!(
            game.inventory.store().meta_entries(PREFIX).unwrap().len(),
            1
        );
        assert!(game.outbox.is_empty());

        game.save_world_age();
        drop(game);
        let (mut game, _) = open();
        game.world_age += 0.1;
        game.tick_animals(3_500);
        assert_eq!(game.animals.records.len(), 1 + expected as usize);
        assert!(game.animals.records[&id].pregnancy.is_none());
        assert_eq!(game.animals.next, id + expected);
        assert_eq!(
            game.inventory.store().meta(STATE).unwrap(),
            (id + expected).to_be_bytes()
        );
        for child_id in id + 1..=id + expected {
            let child = &game.animals.records[&child_id];
            assert_eq!(
                (child.id, child.mother),
                (i32::from(child_id), Some(i32::from(id)))
            );
            assert_eq!(child.kind, "piglet");
            let gene = nec_proto::animal::AnimalGene::read(&mut nec_proto::Reader::new(&child.genome[0])).unwrap();
            assert!(gene.alleles[0].value < 0.4 && gene.alleles[1].value > 0.8);
            assert_ne!(gene.id, 739);
            assert_eq!(child.at(), at);
            assert_eq!(child.born, game.world_age);
            assert_eq!(child.initial_age_days, 1);
            assert!(child.female.is_some());
        }

        let inherited = game.animals.records[&(id + 1)].genome.clone();
        let low_id = id + expected + 1;
        let mut low = Record::newborn(low_id, "sow".into(), at, game.world_age);
        low.born = game.world_age - 3_000.0;
        // AnimalData.updateHealth runs before checkPregnancy. Keep the
        // mother below the 0.5 boundary even when this step crosses an hour.
        low.health = 0.49;
        low.thirst = 0.81;
        low.pregnant_until = Some(game.world_age + 2_000.0 - 2_900.0);
        game.commit_animal(low_id, low, &[], Vec::new()).unwrap();
        game.save_world_age();
        drop(game);
        let (mut restored, _) = open();
        assert_eq!(restored.animals.records.len(), 2 + expected as usize);
        assert!(restored.animals.records[&low_id].pregnancy.is_some());
        assert_eq!(restored.animals.records[&(id + 1)].genome, inherited);
        restored.world_age += 0.6;
        restored.tick_animals(4_200);
        assert!(restored.animals.records[&low_id].health < 0.5);
        assert!(restored.animals.records[&low_id].pregnancy.is_none());
        assert_eq!(restored.animals.records.len(), 2 + expected as usize);
        assert_eq!(restored.animals.next, low_id);
        assert_eq!(
            restored.inventory.store().meta(STATE).unwrap(),
            low_id.to_be_bytes()
        );
        drop(restored);
        std::fs::remove_file(path).unwrap();
    }
}

pub(super) fn pregnancy_days(authored_days: i32, selection: u8) -> i32 {
    let multiplier = [0.01_f32, 0.2, 0.7, 1.0, 2.0, 3.0][usize::from(selection.clamp(1, 6) - 1)];
    ((authored_days as f32 * multiplier) as i32).max(8)
}

/// Supported stock definitions use literal numbers, products and sums.
pub(super) fn authored_number(source: &str) -> Option<f32> {
    let source = source.trim();
    if let Ok(number) = source.parse::<f32>() {
        return number.is_finite().then_some(number);
    }
    for operator in ['+', '*'] {
        let mut depth = 0_u32;
        for (index, symbol) in source.char_indices() {
            match symbol {
                '(' => depth = depth.saturating_add(1),
                ')' => depth = depth.checked_sub(1)?,
                found if depth == 0 && found == operator => {
                    let left = authored_number(&source[..index])?;
                    let right = authored_number(&source[index + 1..])?;
                    let result = if operator == '+' {
                        left + right
                    } else {
                        left * right
                    };
                    return result.is_finite().then_some(result);
                }
                _ => {}
            }
        }
    }
    authored_number(source.strip_prefix('(')?.strip_suffix(')')?)
}

impl Game {
    pub(super) fn supports_ground_newborn(&self, at: At) -> bool {
        self.site(at).is_some_and(|square| {
            self.map
                .as_ref()
                .is_some_and(|map| map.tiles().is_walkable_floor(&square.sprites))
        }) && !self.water_tile(at)
            && self.animal_topology_allows_standing(at)
    }

    pub(super) fn stage_mammal_birth(
        &self,
        mother: &Record,
        species: &Species,
        age: f64,
    ) -> Option<Vec<(i16, Record)>> {
        let pregnancy = mother.pregnancy.as_ref()?;
        let threshold =
            pregnancy_days(species.pregnant_period?, self.sandbox.animal_pregnancy_time);
        if pregnancy.elapsed_days < threshold || !matches!(mother.place, Place::Ground) {
            return None;
        }
        if mother.health < 0.5 {
            return Some(Vec::new());
        }
        let late_days = i64::from(pregnancy.elapsed_days - threshold);
        let due_day = pregnancy.boundary.saturating_sub(late_days);
        let count = species.litter_size.draw(mother.id, due_day);
        self.stage_animal_litter(mother, species, age, due_day, count)
    }

    // The editor adds exactly one offspring even outside a pregnancy.
    pub(super) fn stage_animal_litter(
        &self, mother: &Record, species: &Species, age: f64, due_day: i64, count: i16,
    ) -> Option<Vec<(i16, Record)>> {
        let father = mother.fertility.as_ref().map(|f| f.father_genome.as_slice())
            .or_else(|| mother.pregnancy.as_ref().map(|p| p.father_genome.as_slice()))
            .unwrap_or_default();
        let young = species
            .young
            .as_ref()
            .filter(|kind| self.animals.species.contains_key(*kind))?;
        let (x, y, z) = mother.at();
        let origin = (x, y, z);
        let at = [
            origin,
            (x + 1, y, z),
            (x - 1, y, z),
            (x, y + 1, z),
            (x, y - 1, z),
        ]
        .into_iter()
        .find(|&at| {
            self.supports_ground_newborn(at) && self.animal_topology_obstacle(origin, at).is_none()
        })?;
        let last = self.animals.next.checked_add(count)?;
        Some(
            (self.animals.next + 1..=last)
                .map(|id| {
                    let mut child = self.newborn_animal(id, young.clone(), at, age);
                    if !mother.genome.is_empty() {
                        let seed = self.zombie_seed ^ (mother.id as u64).rotate_left(32)
                            ^ (due_day as u64).rotate_left(16) ^ id as u64;
                        let rows = super::eggs::incubation::inherited_genome(
                            &mother.genome, father, seed, mother.roster(species),
                        )?;
                        child.genome = rows.iter().map(nec_proto::animal::AnimalGene::encode).collect();
                    }
                    let genes = super::needs::Needs::read(&child, false).ok()?;
                    if genes.die_at_birth { child.health = 0.; }
                    child.clamp_size(&self.animals.species[young], genes);
                    child.breed = mother.breed.clone();
                    child.mother = Some(mother.id);
                    child.invincible = mother.invincible;
                    Some((id, child))
                })
                .collect::<Option<Vec<_>>>()?,
        )
    }
}
