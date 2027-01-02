//! AnimalData.hourGrow and the dedicated GameTime.getMultiplier thresholds.
use super::{poultry_genetics, Game, Place, Record, Rng, Species};
use nec_game::condition::REFERENCE_BODY_UPDATES_PER_SECOND;

#[derive(Default, Clone, Copy)]
pub(super) struct Needs {
    pub(super) fertility: Option<f32>,
    pub(super) age_to_grow: Option<f32>,
    pub(super) meat_ratio: Option<f32>,
    pub(super) egg_size: Option<f32>,
    pub(super) small_eggs: bool,
    pub(super) no_eggs: bool,
    pub(super) sterile: bool,
    pub(super) fertile: bool,
    pub(super) poor_fertility: bool,
    pub(super) die_at_birth: bool,
    life: Option<f32>,
    poor_life: bool,
    pub(super) dwarf: bool,
    pub(super) max_weight: Option<f32>,
    pub(super) skinny: bool,
    pub(super) max_size: Option<f32>,
    hunger: Option<f32>,
    thirst: Option<f32>,
    pub(super) stress: Option<f32>,
    pub(super) strength: Option<f32>,
    pub(super) high_stress: bool,
    pub(super) max_milk: Option<f32>,
    pub(super) milk_inc: Option<f32>,
    pub(super) poor_milk: bool,
    pub(super) no_milk: bool,
    pub(super) max_wool: Option<f32>,
    wool_inc: Option<f32>,
    poor_wool: bool,
    no_wool: bool,
    gluttonous: bool,
    high_thirst: bool,
    pub(super) fidget: bool,
}

impl Needs {
    fn lifespan(self, species: &Species) -> i32 {
        let mut days = species.geriatric_age;
        if self.poor_life {
            days /= 3;
        }
        if self.dwarf {
            days /= 2;
        }
        (days as f32 * (1.25 - self.life.unwrap_or(1.0) / 4.0)) as i32
    }

    pub(super) fn geriatric_fraction(self, species: &Species, days: i32) -> f32 {
        let max = self.lifespan(species) as f32;
        if max <= 0.0 {
            return 0.0;
        }
        let start = max / 10.0 * 7.0;
        ((days as f32 - start) / (max - start)).clamp(0.0, 1.0)
    }

    pub(super) fn read(record: &Record, restored: bool) -> Result<Self, &'static str> {
        let mut needs = Self::default();
        for bytes in &record.genome {
            let mut reader = nec_proto::Reader::new(bytes);
            let gene = nec_proto::animal::AnimalGene::read(&mut reader)
                .map_err(|_| "invalid animal genome")?;
            reader.finish().map_err(|_| "invalid animal genome tail")?;
            if gene.alleles[0].disorder == gene.alleles[1].disorder {
                match gene.alleles[0].disorder.as_str() {
                    "poorlife" => needs.poor_life = true,
                    "sterile" => needs.sterile = true,
                    "fertile" => needs.fertile = true,
                    "poorfertility" => needs.poor_fertility = true,
                    "dieatbirth" => needs.die_at_birth = true,
                    "skinny" => needs.skinny = true,
                    "smalleggs" => needs.small_eggs = true,
                    "noeggs" => needs.no_eggs = true,
                    "dwarf" => needs.dwarf = true,
                    "highstress" => needs.high_stress = true,
                    "poormilk" => needs.poor_milk = true,
                    "nomilk" => needs.no_milk = true,
                    "poorwool" => needs.poor_wool = true,
                    "nowool" => needs.no_wool = true,
                    "fidget" => needs.fidget = true,
                    "gluttonous" => needs.gluttonous = true,
                    "highthirst" => needs.high_thirst = true,
                    _ => {}
                }
            }
            let dest = if gene.name.eq_ignore_ascii_case("lifeExpectancy") {
                &mut needs.life
            } else if gene.name.eq_ignore_ascii_case("ageToGrow") {
                &mut needs.age_to_grow
            } else if gene.name.eq_ignore_ascii_case("meatRatio") {
                &mut needs.meat_ratio
            } else if gene.name.eq_ignore_ascii_case("eggSize") {
                &mut needs.egg_size
            } else if gene.name.eq_ignore_ascii_case("fertility") {
                &mut needs.fertility
            } else if gene.name.eq_ignore_ascii_case("hungerResistance") {
                &mut needs.hunger
            } else if gene.name.eq_ignore_ascii_case("thirstResistance") {
                &mut needs.thirst
            } else if gene.name.eq_ignore_ascii_case("maxSize") {
                &mut needs.max_size
            } else if gene.name.eq_ignore_ascii_case("maxWeight") {
                &mut needs.max_weight
            } else if gene.name.eq_ignore_ascii_case("stress") {
                &mut needs.stress
            } else if gene.name.eq_ignore_ascii_case("strength") {
                &mut needs.strength
            } else if gene.name.eq_ignore_ascii_case("maxMilk") {
                &mut needs.max_milk
            } else if gene.name.eq_ignore_ascii_case("milkInc") {
                &mut needs.milk_inc
            } else if gene.name.eq_ignore_ascii_case("maxWool") {
                &mut needs.max_wool
            } else if gene.name.eq_ignore_ascii_case("woolInc") {
                &mut needs.wool_inc
            } else {
                continue;
            };
            let index = if restored {
                usize::from(!gene.alleles[0].used)
            } else {
                let mut rng =
                    Rng::new(record.id as u32 as u64 ^ (gene.id as u32 as u64).rotate_left(19));
                poultry_genetics::select_live_allele(&gene, &mut rng)
            };
            *dest = Some(gene.alleles[index].value);
        }
        Ok(needs)
    }
}

pub(super) fn production_modifier(value: u8) -> f32 {
    match value {
        1 => 30.0,
        2 => 5.0,
        3 => 2.5,
        5 => 0.7,
        6 => 0.2,
        _ => 1.0,
    }
}

pub(super) fn modifier(value: &str) -> f32 {
    match value {
        "1" => 4.0,
        "2" => 2.0,
        "3" => 1.5,
        "5" => 0.7,
        "6" => 0.2,
        _ => 1.0,
    }
}

#[derive(Clone, Copy)]
pub(in crate::game) struct Speed(pub(in crate::game) f32);
impl Speed {
    fn needs(self, rate: f32) -> f32 {
        if self.0 > 40.0 {
            rate / (self.0 / 100.0)
        } else {
            rate
        }
    }
    pub(super) fn health(self) -> f32 {
        if self.0 > 50.0 {
            (1000.0 - self.0).abs() / 1000.0
        } else {
            1.0
        }
    }
    pub(super) fn wander_interval(self) -> u64 {
        if self.0 > 60.0 {
            10
        } else {
            1
        }
    }
}

impl Game {
    pub(in crate::game) fn animal_speed(&self) -> Speed {
        // GameServer starts at 10 fps and adjusts with the measured frame
        // rate. Use its reference rate so network traffic cannot change needs.
        if !(self.clock_fast_forward && self.animal_speed_exemption()) {
            return Speed(1.0);
        }
        let minutes = self.sandbox.minutes_per_day() as f32;
        let speed = self.sleep_fast_forward_multiplier() as f32 / (30.0 / minutes);
        Speed(speed * (60.0 / REFERENCE_BODY_UPDATES_PER_SECOND as f32) * 0.8)
    }

    // IsoHutch.updateAnimalHealthInside rolls once per owner update,
    // independently of the hourly recovery gate in AnimalData.updateHealth.
    pub(super) fn hutch_exposure(&mut self, record: &mut Record, elapsed: f32) {
        if record.invincible { return; }
        let Place::Hutch(at) = record.place else { return };
        let dirt = if record.nesting.is_some() {
            self.hutch_nest_dirt(at)
        } else {
            self.hutch_floor_dirt(at)
        };
        if dirt <= 20.0 {
            return;
        }
        let ticks = (elapsed.min(0.1) * self.sandbox.minutes_per_day() as f32 * 25.).round() as u32;
        let period = 250 - dirt as u32;
        for _ in 0..ticks {
            if self.spawn_roll() % period == 0 {
                // At the reference 10 Hz the normal game multiplier is 4.8.
                record.health = (record.health - 0.01 * (dirt / 1000.) * 4.8).max(0.);
            }
        }
    }

    // AnimalData.update compares the last clock hour with the current
    // one. Only DesignationZoneAnimal.doMeta replays every missed hour.
    // Keep this separate from the timestamp used by the breeding timers.
    pub(super) fn tick_animal_needs(
        &self, record: &mut Record, species: &Species, observed: bool,
        speed: Speed, age: f64, sitting: bool,
    ) {
        if matches!(record.place, Place::Hutch(_) | Place::Trailer(_)) && !record.is_wild(species) {
            if !observed {
                record.shelter_unloaded_at.get_or_insert(record.updated);
                return;
            }
            if let Some(left) = record.shelter_unloaded_at.take() {
                // A reloaded IsoHutch starts with lastHourCheck = -1.
                // Vehicles.Update.TrailerAnimalFood instead replays only
                // complete elapsed hours with hourGrow(true).
                let hutch = matches!(record.place, Place::Hutch(_));
                let hours = if hutch { 1. } else { (age - left).floor().clamp(0., 168.) };
                let updated = record.updated;
                record.updated = age.floor() - hours;
                self.hourly_needs(record, species, hutch, speed, age, false);
                record.updated = updated;
                return;
            }
        }
        if matches!(record.place, Place::Ground) && !record.is_wild(species) {
            if !observed {
                record.unloaded_hour.get_or_insert((record.updated.floor() as u64 % 24) as u8);
                return;
            }
            if let Some(previous) = record.unloaded_hour.take() {
                if previous == (age.floor() as u64 % 24) as u8 {
                    return;
                }
                let updated = record.updated;
                record.updated = age.floor() - 1.0;
                self.hourly_needs(record, species, true, speed, age, sitting);
                record.updated = updated;
                return;
            }
        } else {
            record.unloaded_hour = None;
        }
        self.hourly_needs(record, species, observed, speed, age, sitting);
    }

    pub(super) fn hourly_needs(
        &self,
        record: &mut Record,
        species: &Species,
        observed: bool,
        speed: Speed,
        age: f64,
        sitting: bool,
    ) {
        let hours = (age.floor() - record.updated.floor()).clamp(0.0, 168.0) as usize;
        if hours == 0 || record.is_wild(species) {
            return;
        }
        let genes = self
            .animals
            .needs
            .get(&record.id)
            .copied()
            .or_else(|| Needs::read(record, false).ok())
            .unwrap_or_default();
        let rate = |base: f32, allele: Option<f32>, disorder: bool| {
            let base = allele.map_or(base, |value| {
                let base = if disorder { base * 10.0 } else { base };
                base * ((2.0 - value) * self.animals.rules.stats)
            });
            let mut amount = speed.needs(base);
            if !observed {
                amount *= self.animals.rules.meta_stats;
            }
            if sitting || matches!(record.place, Place::Hutch(_)) {
                amount *= 0.5;
            }
            amount
        };
        let hunger = rate(species.hunger_multiplier, genes.hunger, genes.gluttonous);
        let thirst = rate(species.thirst_multiplier, genes.thirst, genes.high_thirst);
        let base = species.health_loss_multiplier;
        let resistance = self
            .animals
            .live_resistance
            .get(&record.id)
            .copied()
            .unwrap_or_else(|| Self::select_animal_resistance(record).ok().flatten());
        let loss =
            |divisor| resistance.map_or(base, |r| base * (1.5 - r) / divisor * speed.health());
        let change = loss(3.0);
        let floor = match record.place {
            Place::Hutch(at) => Some(self.hutch_floor_dirt(at)),
            _ => None,
        };
        let dirty = floor.is_some_and(|value| value > 40.0);
        let dairy = species.milk > 0.0;
        let has_young = dairy
            && self.animals.records.values().any(|a| {
                a.mother == Some(record.id)
                    && a.health > 0.0
                    && self
                        .animals
                        .species
                        .get(&a.kind)
                        .is_some_and(|s| s.juvenile)
            });
        let max_wool = species.wool * genes.max_wool.unwrap_or(1.0);
        let wool_step = max_wool / 2400.0
            * genes.wool_inc.map_or(1.0, |inc| {
                let stress = 0.4 / record.stress.max(0.4);
                let disorder = if genes.poor_wool { 0.2 } else { 1.0 };
                inc * production_modifier(self.sandbox.animal_wool_inc) * stress * disorder
            });
        for hour in 1..=hours {
            // IsoHutch updates health before hunger and thirst. AnimalData
            // performs the two operations in the opposite order elsewhere.
            let hungry_before = record.hunger > 0.8 || record.thirst > 0.8;
            if !record.invincible {
                record.hunger = (record.hunger + hunger).clamp(0.0, 1.0);
                record.thirst = (record.thirst + thirst).clamp(0.0, 1.0);
            }
            let now = record.updated.floor() + hour as f64;
            let days = record.age_days(now);
            let hungry = if floor.is_some() && observed {
                hungry_before
            } else {
                record.hunger > 0.8 || record.thirst > 0.8
            };
            // IsoAnimal.isGeriatric uses days past the adult stage minimum.
            // AnimalData.checkOld instead uses the last 30% of total life.
            let old = species.geriatric_age > 0
                && f64::from(days) > f64::from(genes.lifespan(species) - species.min_age) * 0.8;
            if hungry && !record.invincible {
                record.health -= change;
            }
            if old && !record.invincible {
                record.health -= loss(30.0);
            }
            if !old && !hungry && !dirty && !record.overfull(species, genes) && record.health < 1.0
            {
                record.health = (record.health + change).min(1.0);
            }
            // The hutch owner adds a second, undivided recovery after the
            // hourly health update, even for hungry or thirsty residents.
            if observed && floor.is_some_and(|value| value < 20.0) {
                record.health = (record.health + loss(1.0)).min(1.0);
            }
            if record.health <= 0.0 {
                break;
            }
            if days > record.age_days(record.updated) {
                self.grow_in_pen(record, species, genes, now);
            }
            if dairy {
                record.dairy_hour(
                    species,
                    genes,
                    now,
                    has_young,
                    production_modifier(self.sandbox.animal_milk_inc),
                    loss(10.0),
                );
                if record.health <= 0.0 {
                    break;
                }
            }
            if max_wool > 0.0 && days >= 200 {
                record.wool = if genes.no_wool {
                    0.0
                } else {
                    (record.wool + wool_step).min(max_wool)
                };
            }
            if !record.invincible && !species.juvenile && genes.geriatric_fraction(species, days) >= 0.95 {
                record.health -= 0.1;
                if record.health <= 0.0 {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::with_hen;
    use super::*;

    #[test]
    fn stock_lifespan_and_health_cutoffs_stack_with_hunger_and_lactation() {
        let media = nec_game::find_media_dir().unwrap();
        let roster = crate::game::animals::populate_species(&media);
        let s = &roster["ewe"];
        assert_eq!((s.min_age, s.geriatric_age), (180, 3600));
        assert_eq!(roster["ram"].min_age, 180);
        let mut game = with_hen();
        game.animals.live_resistance.insert(1, Some(0.5));
        let g = Needs {
            life: Some(1.),
            ..Default::default()
        };
        game.animals.needs.insert(1, g);
        assert_eq!(g.lifespan(s), 3600);
        let short = Needs {
            poor_life: true,
            dwarf: true,
            life: Some(0.5),
            ..g
        };
        assert_eq!(short.lifespan(s), 675);
        for (day, hp, active) in [
            (2736, 0.75 + 0.01 / 3., true),
            (2737, 0.75 - 0.01 / 30., true),
            (3383, 0.75 - 0.01 / 30., true),
            (3385, 0.75 - 0.01 / 30., false),
            (3545, 0.75 - 0.01 / 30., false),
            (3546, 0.65 - 0.01 / 30., false),
        ] {
            let mut a = Record::newborn(1, "ewe".into(), (10, 10, 0), -f64::from(day) * 24.);
            a.updated = 0.;
            a.health = 0.75;
            game.start_lactation(&mut a, s, 0.);
            assert_eq!(a.producing_milk(s), active);
            game.hourly_needs(&mut a, s, true, Speed(1.), 1., false);
            assert!((a.health - hp).abs() < 0.000001, "{day} {}", a.health);
            a.health = 0.75;
            a.hunger = 1.;
            game.hourly_needs(&mut a, s, false, Speed(1.), 1., false);
            let hungry = hp.min(0.75) - 0.01 / 3.;
            assert!((a.health - hungry).abs() < 0.000001);
        }
    }

    #[test]
    fn fleece_requires_age_and_uses_hourly_genes_modifiers_and_disorders() {
        let mut game = with_hen();
        game.sandbox = nec_game::population::Sandbox::parse("AnimalWoolIncModifier = 2,");
        let mut a = game.animals.records[&1].clone();
        let mut species = game.animals.species["hen"].clone();
        species.wool = 20.0;
        a.born = 0.0;
        a.initial_age_days = 199;
        a.updated = 22.0;
        a.wool = 2.25;
        a.stress = 0.0;
        let mut genes = Needs {
            wool_inc: Some(0.5),
            max_wool: Some(0.75),
            ..Default::default()
        };
        game.animals.needs.insert(a.id, genes);
        game.hourly_needs(&mut a, &species, true, Speed(1.0), 24.0, false);
        assert_eq!(a.wool, 2.265625);
        a.updated = 24.0;
        a.stress = 0.8;
        genes.poor_wool = true;
        game.animals.needs.insert(a.id, genes);
        game.hourly_needs(&mut a, &species, false, Speed(1.0), 26.0, false);
        assert!((a.wool - 2.26875).abs() < 0.00001);
        a.updated = 26.0;
        a.wool = 14.999;
        game.hourly_needs(&mut a, &species, true, Speed(1.0), 27.0, false);
        assert_eq!(a.wool, 15.0);
        genes.no_wool = true;
        game.animals.needs.insert(a.id, genes);
        game.hourly_needs(&mut a, &species, true, Speed(1.0), 27.0, false);
        assert_eq!(a.wool, 0.0);
        game.animals.needs.insert(a.id, Needs::default());
        game.hourly_needs(&mut a, &species, true, Speed(1.0), 27.0, false);
        assert_eq!(a.wool, 20.0 / 2400.0);
    }

    #[test]
    fn carried_animal_save_uses_float_stress_points() {
        let game = with_hen();
        let hen = &game.animals.records[&1];
        let mut view = hen.view(
            1,
            &game.animals.species["hen"],
            nec_proto::animal::Location::Carried,
            5.0,
            false,
        );
        view.stress = 0.0;
        let calm = view.save();
        view.stress = 0.3125;
        let held = view.save();
        let start = calm.iter().zip(&held).position(|(a, b)| a != b).unwrap();
        assert_eq!(&held[start..start + 4], &31.25_f32.to_be_bytes());
        assert_eq!(&held[start + 4..], &calm[start + 4..]);
    }

    #[test]
    fn stock_animal_packet_truncates_fractional_needs() {
        let game = with_hen();
        let mut hen = game.animals.records[&1].clone();
        hen.health = 0.5162463;
        hen.thirst = 0.0059729656;
        hen.hunger = 0.019;
        hen.stress = 0.139;
        for full in [false, true] {
            let mut out = Vec::new();
            hen.view(
                1,
                &game.animals.species["hen"],
                nec_proto::animal::Location::Ground,
                5.0,
                false,
            )
            .network(full, &mut out);
            assert_eq!(&out[out.len() - 4..], &[13, 0, 1, 51]);
        }
    }

    #[test]
    fn loose_hens_resume_once_after_missing_three_clock_hours() {
        let mut game = with_hen();
        game.animals.live_resistance.insert(1, Some(0.5));
        let species = &game.animals.species["hen"];
        for (hunger, thirst, sign) in [(0.88, 0.02, -1.), (0.02, 0.88, -1.), (0.02, 0.02, 1.)] {
            let mut hen = game.animals.records[&1].clone();
            hen.health = 0.75;
            hen.hunger = hunger;
            hen.thirst = thirst;
            hen.updated = 2.2;
            for (age, observed, count) in [
                (3.1, true, 1.), (3.9, false, 1.), (5.5, false, 1.),
                (6.1, false, 1.), (6.3, true, 2.), (6.6, false, 2.),
                (6.8, true, 2.), (7.1, true, 3.),
            ] {
                game.tick_animal_needs(&mut hen, species, observed, Speed(1.), age, false);
                assert!((hen.health - (0.75 + sign * count / 30.)).abs() < 1e-6);
                hen.updated = age;
                hen = serde_json::from_slice(&serde_json::to_vec(&hen).unwrap()).unwrap();
            }
        }
    }

    #[test]
    fn reloaded_hutch_uses_owner_hour_and_trailer_uses_complete_elapsed_hours() {
        let mut game = with_hen();
        let species = game.animals.species["hen"].clone();
        let at = game.animals.records[&1].at();
        let mut state = crate::game::animal_fixtures::Hutch::default();
        state.dirt = Some([0., 0.]);
        game.publish_hutch_state(at, state);
        game.animals.live_resistance.insert(1, Some(0.5));
        for hutch in [true, false] {
            for hungry in [true, false] {
                let mut hen = game.animals.records[&1].clone();
                hen.place = if hutch { Place::Hutch(at) } else { Place::Trailer(2) };
                hen.updated = 2.3;
                hen.health = 0.4;
                hen.hunger = if hungry { 0.88 } else { 0.02 };
                hen.thirst = 0.02;
                let step = (if hutch { 0.1 } else { 0. }) + (if hungry { -1. } else { 1. }) / 30.;
                for (age, observed, owner_ticks, vehicle_ticks) in [
                    (3.15, true, 1., 1.), (3.3, false, 1., 1.), (5.9, false, 1., 1.),
                    (6.10, true, 2., 3.), (6.4, false, 2., 3.), (6.65, true, 3., 3.),
                    (7.2, true, 4., 4.),
                ] {
                    game.tick_animal_needs(&mut hen, &species, observed, Speed(1.), age, false);
                    let count = if hutch { owner_ticks } else { vehicle_ticks };
                    assert!((hen.health - (0.4 + step * count)).abs() < 1e-6, "{age} {hutch} {hungry}");
                    hen.updated = age;
                    hen = serde_json::from_slice(&serde_json::to_vec(&hen).unwrap()).unwrap();
                }
                if !hutch {
                    // A longer absence spanning three *complete* hours.
                    game.tick_animal_needs(&mut hen, &species, false, Speed(1.), 7.3, false);
                    hen.updated = 7.3;
                    game.tick_animal_needs(&mut hen, &species, true, Speed(1.), 10.25, false);
                    assert!((hen.health - (0.4 + step * 7.)).abs() < 1e-6);
                }
            }
        }
        let mut hen = game.animals.records[&1].clone();
        hen.place = Place::Hutch(at);
        hen.updated = 2.;
        hen.health = 0.4;
        hen.hunger = 0.8;
        game.tick_animal_needs(&mut hen, &species, true, Speed(1.), 3., false);
        assert!(hen.hunger > 0.8);
        assert!((hen.health - 0.53333336).abs() < 1e-6);
    }

    #[test]
    fn hourly_needs_distinguish_wild_hutch_meta_and_missing_alleles() {
        let mut game = with_hen();
        game.apply_animal_options(&[
            ("AnimalStatsModifier".to_owned(), "1".to_owned()),
            ("AnimalMetaStatsModifier".to_owned(), "2".to_owned()),
        ].into());
        let mut hen = game.animals.records[&1].clone();
        hen.health = 0.25;
        hen.hunger = 0.0;
        hen.thirst = 0.0;
        hen.updated = 2.0;
        hen.place = Place::Hutch(hen.at());
        let mut species = game.animals.species["hen"].clone();
        species.wild = true;
        game.hourly_needs(&mut hen, &species, false, Speed(500.0), 3.0, false);
        assert_eq!((hen.hunger, hen.thirst, hen.health), (0.0, 0.0, 0.25));
        species.wild = false;
        game.animals.needs.insert(
            hen.id,
            Needs {
                hunger: Some(1.0),
                gluttonous: true,
                ..Default::default()
            },
        );
        game.hourly_needs(&mut hen, &species, false, Speed(500.0), 3.0, false);
        // Meta doubles both rates, hutch halves them. No thirst or health
        // allele means stock bypasses the stat modifier and health divisor.
        assert!((hen.hunger - 0.004).abs() < 1e-7);
        assert!((hen.thirst - 0.0002).abs() < 1e-7);
        assert!((hen.health - 0.35).abs() < 1e-7);
        hen.thirst = 0.81;
        game.hourly_needs(&mut hen, &species, true, Speed(500.0), 3.0, false);
        // The extra clean-hutch recovery offsets the missing-allele loss.
        assert!((hen.health - 0.35).abs() < 1e-7);
    }

    #[test]
    fn hutch_health_compares_floor_thresholds_and_clean_bonus() {
        let mut game = with_hen();
        let species = game.animals.species["hen"].clone();
        let mut hen = game.animals.records[&1].clone();
        let at = hen.at();
        hen.place = Place::Hutch(at);
        hen.updated = 2.0;
        game.animals.live_resistance.insert(hen.id, Some(1.0));
        for (dirt, hunger, thirst, observed, expected) in [
            (0., 0.02, 0.02, true, 0.46666667),
            (19., 0.90, 0.02, true, 0.43333334),
            (19., 0.02, 0.90, true, 0.43333334),
            (20., 0.02, 0.02, true, 0.41666667),
            (40., 0.02, 0.02, true, 0.41666667),
            (41., 0.02, 0.02, true, 0.4),
            (90., 0.90, 0.90, true, 0.38333333),
            (0., 0.02, 0.02, false, 0.41666667),
        ] {
            let mut state = crate::game::animal_fixtures::Hutch::default();
            state.dirt = Some([dirt, 90.]);
            game.publish_hutch_state(at, state);
            hen.health = 0.4;
            hen.hunger = hunger;
            hen.thirst = thirst;
            game.hourly_needs(&mut hen, &species, observed, Speed(1.0), 3.0, false);
            assert!((hen.health - expected).abs() < 1e-6, "dirt={dirt} hp={}", hen.health);
        }
    }

    #[test]
    fn stock_speed_uses_three_strict_cutoffs() {
        assert_eq!(Speed(40.0).needs(2.0), 2.0);
        assert_eq!(Speed(50.0).needs(2.0), 4.0);
        assert_eq!(Speed(50.0).health(), 1.0);
        assert_eq!(Speed(60.0).health(), 0.94);
        assert_eq!(Speed(60.0).wander_interval(), 1);
        assert_eq!(Speed(60.1).wander_interval(), 10);
        assert_eq!(Speed(1000.0).health(), 0.0);
        assert_eq!(Speed(1500.0).health(), 0.5);
    }

    #[test]
    fn dedicated_hourly_hen_matches_recorded_stock_genes_and_health() {
        let mut game = with_hen();
        game.setup_m7_options(
            "UltraSpeedDoesnotAffectToAnimals=true\nFastForwardMultiplier=40",
            None,
            None,
        )
        .unwrap();
        assert_eq!(game.animal_speed().0, 1.0);
        game.clock_fast_forward = true;
        let fast = game.animal_speed();
        assert_eq!(fast.0, 576.0);
        let mut hen = game.animals.records[&1].clone();
        let species = &game.animals.species["hen"];
        hen.updated = 2.0;
        hen.health = 0.35;
        hen.hunger = 0.0;
        hen.thirst = 0.0;
        game.animals
            .live_resistance
            .insert(hen.id, Some(0.33225602));
        game.animals.needs.insert(
            hen.id,
            Needs {
                hunger: Some(0.5420065),
                thirst: Some(0.26050344),
                ..Default::default()
            },
        );
        game.hourly_needs(&mut hen, species, true, Speed(1.0), 2.99, false);
        assert_eq!(hen.health, 0.35);
        game.hourly_needs(&mut hen, species, true, Speed(1.0), 5.1, false);
        assert!((hen.health - 0.4667744).abs() < 1e-6);
        assert!((hen.hunger - 0.0021869903).abs() < 1e-8);
        assert!((hen.thirst - 0.00521849).abs() < 1e-8);
        hen.updated = 5.1;
        game.hourly_needs(&mut hen, species, true, fast, 6.1, false);
        assert!((hen.health - 0.48325303).abs() < 0.00006);
        assert!((hen.hunger - 0.0023134085).abs() < 1e-6);
        assert!((hen.thirst - 0.005520143).abs() < 1e-6);
    }
}
