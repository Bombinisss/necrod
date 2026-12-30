//! Stock ISMilkAnimal checks stress before the draw. ISShearAnimal checks
//! after each successful shear. Both release the animal to flee.
use super::{vermin::Flight, ContainerId, Game, ItemEdit, ItemRef, PacketType, Record, Target};
use nec_proto::health::perk_level;

fn shear_breaks(stress: f32, skill: u8, acceptance: f32, roll: u32) -> bool {
    stress > 0.4 && skill <= 7 && (roll as f32) < stress * 100.0 - 5.0 * (skill as f32 + acceptance)
}

fn draw_points(skill: u8, fraction: f32) -> f32 {
    let level = f32::from(skill);
    (6.0 - 6.0 * level + 4.0 * level * fraction) / 8.0
}

impl Game {
    pub(super) fn milk_breaks(&self, actor: i16, id: i16) -> bool {
        // ISMilkAnimal:stress overwrites the calculated chance with 120.
        self.animals
            .records
            .get(&id)
            .is_some_and(|a| a.stress > 0.4)
            && self
                .bodies
                .get(&actor)
                .is_some_and(|b| perk_level(b.condition.husbandry_xp, false) <= 7)
    }

    // IsoCell.ProcessItems runs once per five real seconds on a dedicated
    // server. AnimalInventoryItem.update advances just one server frame.
    pub(super) fn tick_held_stress(&mut self) {
        let held: Vec<_> = self
            .hands
            .iter()
            .filter_map(|(&actor, &(item, _))| {
                if item < 0 || !self.positions.contains_key(&actor) {
                    return None;
                }
                let id = self.get_carried_animal(actor)?;
                let a = &self.animals.records[&id];
                (a.place == super::Place::Item(item)
                    && a.health > 0.
                    && self.animals.species.get(&a.kind).is_some_and(|s| !a.is_wild(s)))
                .then(|| (actor, item, id, a.clone()))
            })
            .collect();
        for (actor, item, id, mut a) in held {
            let bag = ContainerId::PlayerInventory { player: actor };
            if self.own_inventory_item(actor, &bag, item).is_none() {
                continue;
            }
            // Normal speed on the stock 10 Hz dedicated server.
            const FRAME: f32 = 4.8;
            let old = a.stress;
            self.change_animal_stress(&mut a, -FRAME / 3000.);
            let rate = if a.hunger > 0.8 || a.thirst > 0.8 {
                1. / 50000.
            } else {
                -1. / 5500.
            };
            self.change_animal_stress(&mut a, FRAME * rate);
            if a.stress != old {
                let _ = self.commit_animal(id, a, &[], vec![]);
            }
        }
    }

    pub(super) fn hutch_roosting(&self, species: &super::Species) -> bool {
        let (enter, exit) = species.hutch_hours;
        let hour = (self.world_age + 7.).rem_euclid(24.) as u8;
        if enter < exit {
            (enter..exit).contains(&hour)
        } else {
            hour >= enter || hour < exit
        }
    }

    pub(super) fn update_hutch_stress(&self, a: &mut Record, species: &super::Species, hours: f32) {
        // IsoHutch.updateAnimalInside uses normal stress during roosting
        // hours and a separate confinement increase outside those hours.
        if self.hutch_roosting(species) {
            self.update_ground_stress(a, species, hours);
        } else {
            let ticks = hours * 120. * self.sandbox.minutes_per_day() as f32;
            self.change_animal_stress(a, ticks / 15000.);
        }
    }

    pub(super) fn update_trailer_stress(&self, a: &mut Record, hours: f32, kmh: f32) {
        // IsoAnimal.updateStress tests the signed speed and adds each cause once.
        let causes = u8::from(kmh > 5.0) + u8::from(a.hunger > 0.8 || a.thirst > 0.8);
        let rate = if causes == 0 {
            -1.0 / 5500.0
        } else {
            f32::from(causes) / 50000.0
        };
        self.change_animal_stress(
            a,
            hours * 120.0 * self.sandbox.minutes_per_day() as f32 * rate,
        );
    }

    pub(super) fn update_ground_stress(
        &self,
        a: &mut Record,
        species: &super::Species,
        hours: f32,
    ) {
        // GameTime.update advances hours by multiplier / (120 * minutesPerDay).
        // Integrate IsoAnimal.updateStress over that same interval.
        let ticks = hours * 120.0 * self.sandbox.minutes_per_day() as f32;
        let mut rate = 0.0;
        if a.hunger > 0.8 || a.thirst > 0.8 {
            rate += 1.0 / 50000.0;
        }
        if species.stress_above_ground && a.position[2] > 0.0 {
            rate += 1.0 / 10000.0;
        }
        if species.stress_under_rain && self.precipitation() > 0.0 && !self.drying_snow() {
            let at = a.at();
            let enclosure = self.thermal_enclosure([at.0, at.1, at.2]);
            if !enclosure.roof && !self.built_roof_above(at) {
                rate += 1.0 / 40000.0;
            }
        }
        if rate == 0.0 {
            rate = -1.0 / 5500.0;
        }
        self.change_animal_stress(a, ticks * rate);
    }

    // IsoAnimal.milkAnimal rolls after XP. RandAbstract swaps reversed
    // endpoints, so experienced milkers can also reduce stress.
    pub(super) fn milk_draw_stress(&mut self, a: &mut Record, xp: f32) {
        let skill = perk_level(xp, false);
        if skill <= 5 && self.craft_wear_rng.below(u32::from(skill) + 3) == 0 {
            let fraction = self.craft_wear_rng.below(1 << 24) as f32 / (1 << 24) as f32;
            self.change_animal_stress(a, draw_points(skill, fraction));
        }
    }

    pub(super) fn change_animal_stress(&self, a: &mut Record, points: f32) {
        // IsoAnimal.changeStress checks the sign before applying gene modifiers.
        if a.invincible && points < 0.0 { return; }
        let genes = self.animals.needs.get(&a.id).copied().unwrap_or_default();
        let factor = if points > 0.0 {
            1.0 + genes.stress.unwrap_or_default()
        } else {
            genes.stress.unwrap_or(1.0)
        };
        let modifier = match (genes.high_stress, points < 0.0) {
            (true, true) => 10.0,
            (true, false) => 0.1,
            _ => 1.0,
        };
        a.stress = (a.stress + points * factor * modifier / 100.0).clamp(0.0, 1.0);
    }

    pub(super) fn shear_breaks(&mut self, actor: i16, id: i16, a: &Record, xp: f32) -> bool {
        let skill = perk_level(xp, false);
        if skill > 7 || a.stress <= 0.4 {
            return false;
        }
        let acceptance = *self
            .animals
            .acceptance
            .entry((id, actor))
            .or_insert_with(|| self.craft_wear_rng.below(20000) as f32 / 1000.0);
        shear_breaks(a.stress, skill, acceptance, self.craft_wear_rng.below(100))
    }

    pub(super) fn stage_escape(&mut self, a: &mut Record) -> Flight {
        let inc = (3 + self.craft_wear_rng.below(5)) as f32 / 5.0;
        self.change_animal_stress(a, inc);
        a.tied = None;
        let (x, y, _) = a.at();
        let mut delta = || self.craft_wear_rng.below(10) as i32 - 5;
        let (dx, dy) = (delta(), delta());
        Flight::new((x + dx, y + if dx == 0 && dy == 0 { 1 } else { dy }))
    }

    pub(super) fn start_escape(&mut self, id: i16, flight: Flight) {
        self.animals.leads.remove(&id);
        self.animals.idle.remove(&id);
        self.animals.flights.insert(id, flight);
    }

    pub(super) fn spill_milk(
        &mut self,
        actor: i16,
        id: i16,
        mut a: Record,
        bucket: ItemRef,
    ) -> Result<(), &'static str> {
        let at = a.at();
        let item = self
            .own_inventory_item(actor, &bucket.0, bucket.1)
            .ok_or("missing milk container")?;
        let mut fluid = self
            .inventory_fluid(&item)
            .ok_or("missing fluid container")?;
        fluid.adjust_amount(0.).ok_or("cannot spill milk")?;
        let empty = fluid
            .write_item(&item)
            .ok_or("cannot empty milk container")?;
        let floor = ContainerId::Floor {
            x: at.0,
            y: at.1,
            z: at.2 as i8,
            squares: Vec::new(),
        };
        let base = self
            .inventory
            .ground_objects(at.0, at.1, at.2)
            .ok_or("missing ground")?;
        let index = base
            + self
                .inventory
                .items_in(&floor)
                .map_err(|_| "missing floor items")?
                .len();
        let edits = [
            ItemEdit {
                container: bucket.0,
                remove: Some(bucket.1),
                insert: None,
            },
            ItemEdit {
                container: floor,
                remove: None,
                insert: Some(empty.clone()),
            },
        ];
        let mut writes = Vec::new();
        let grip = self
            .hands
            .get(&actor)
            .copied()
            .filter(|&(l, r)| l == bucket.1 || r == bucket.1)
            .map(|(l, r)| {
                let clear = |v| if v == bucket.1 { -1 } else { v };
                (clear(l), clear(r))
            });
        if let Some(hands) = grip {
            writes.push(
                self.hand_profile_write(actor, hands)
                    .map_err(|_| "missing hand profile")?,
            );
        }
        let flight = self.stage_escape(&mut a);
        self.commit_animal(id, a, &edits, writes)?;
        self.start_escape(id, flight);
        let [remove, _] = edits;
        self.publish_item_edits(actor, vec![remove]);
        if let Some(hands) = grip {
            self.set_hotbar_aware_hands(actor, hands);
            self.send_equip(actor, Target::Near);
        }
        self.sync_carry_change(actor);
        let payload =
            super::super::ground_add_packet(self.inventory.world_hours(), at.0, at.1, at.2, index as i32, (0., 0., 0.), empty);
        self.announce_m8_square(at, PacketType::AddItemToMap, payload);
        // Clients choose their local breed voice from replicated stress.
        self.publish_animal(id, true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::{AnimalRules, Job, Operation, Place};
    use nec_proto::health::xp_for_perk_level;
    #[test]
    fn unobserved_animals_do_not_receive_live_stress_changes() {
        for place in [Place::Ground, Place::Hutch((10, 10, 0)), Place::Trailer(3)] {
            let mut game = crate::game::animals::tests::with_hen();
            game.animals.view.clear();
            game.animals.known.clear();
            game.positions.clear();
            let a = game.animals.records.get_mut(&1).unwrap();
            a.place = place;
            a.stress = 0.3;
            game.world_age += 2.;
            game.tick_animals(1000);
            let a = &game.animals.records[&1];
            assert_eq!(a.updated, game.world_age);
            assert_eq!(a.stress, 0.3);
        }
    }

    #[test]
    fn held_stress_uses_primary_owner_and_dedicated_item_cadence() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 39));
        game.load_animals(Some(&media), "", AnimalRules::default())
            .unwrap();
        assert_eq!(game.animals.species["hen"].hutch_hours, (20, 7));
        let desc = nec_proto::default_survivor_desc("keeper", "test");
        game.prepare_character(1, "keeper", 0, &[], &desc, &[])
            .unwrap();
        game.positions.insert(1, (10.5, 10.5, 0.));
        let mut hen = crate::game::animals::tests::with_hen().animals.records[&1].clone();
        hen.stress = 0.3;
        game.commit_animal(1, hen, &[], vec![]).unwrap();
        game.finish_animal_action(
            1,
            Job {
                id: 1,
                target: Some(("hen".into(), Place::Ground)),
                operation: Operation::Pickup,
                duration: 600,
            },
        )
        .unwrap();
        let Place::Item(item) = game.animals.records[&1].place else {
            panic!("missing hen")
        };
        game.animals.needs.entry(1).or_default().stress = Some(1.);
        game.tick_animals(0);
        let once = game.animals.records[&1].stress;
        assert!((once - (0.3 - 0.048 * (1. / 3000. + 1. / 5500.))).abs() < 0.0000001);
        game.tick_animals(5000);
        assert_eq!(game.animals.records[&1].stress, once);
        game.tick_animals(5001);
        let twice = game.animals.records[&1].stress;
        assert!(twice < once);
        game.hands.insert(1, (-1, item));
        game.tick_animals(10002);
        assert_eq!(game.animals.records[&1].stress, twice);
        game.hands.insert(1, (item, item));
        game.positions.clear();
        game.tick_animals(15003);
        assert_eq!(game.animals.records[&1].stress, twice);
    }

    #[test]
    fn hutch_stress_changes_at_authored_roost_boundaries() {
        let mut game = crate::game::animals::tests::with_hen();
        game.sandbox.day_length = 2;
        let mut a = game.animals.records[&1].clone();
        a.place = Place::Hutch(a.at());
        let mut species = game.animals.species["hen"].clone();
        game.animals.needs.entry(a.id).or_default().stress = Some(1.);
        for (start, end, hour, roosting) in [
            (20, 7, 19, false),
            (20, 7, 20, true),
            (20, 7, 0, true),
            (20, 7, 6, true),
            (20, 7, 7, false),
            (8, 16, 8, true),
            (8, 16, 16, false),
            (0, 0, 15, true),
        ] {
            species.hutch_hours = (start, end);
            game.world_age = 17. + f64::from(hour);
            a.stress = 0.3;
            a.hunger = 0.1;
            a.thirst = 0.1;
            game.update_hutch_stress(&mut a, &species, 1.);
            let delta = if roosting { -36. / 5500. } else { 72. / 15000. };
            assert!((a.stress - 0.3 - delta).abs() < 0.000001);
        }
    }

    #[test]
    fn trailer_stress_checks_signed_speed_and_counts_needs_only_once() {
        let mut game = crate::game::animals::tests::with_hen();
        game.sandbox.day_length = 2;
        let mut a = game.animals.records[&1].clone();
        game.animals.needs.entry(a.id).or_default().stress = Some(1.);
        for (speed, need, rate) in [
            (-6., 0.8, -1. / 5500.),
            (5., 0.8, -1. / 5500.),
            (5.01, 0.8, 1. / 50000.),
            (0., 0.81, 1. / 50000.),
            (6., 0.81, 2. / 50000.),
        ] {
            a.stress = 0.3;
            a.hunger = need;
            a.thirst = need;
            game.update_trailer_stress(&mut a, 1., speed);
            // IsoAnimal.changeStress doubles gains but not losses for allele 1.
            let scale = if rate > 0. { 72. } else { 36. };
            assert!((a.stress - (0.3 + scale * rate)).abs() < 0.000001);
        }
    }

    #[test]
    fn ground_stress_integrates_stock_time_genes_and_additive_causes() {
        let mut game = crate::game::animals::tests::with_hen();
        game.sandbox.day_length = 2;
        let mut a = game.animals.records[&1].clone();
        let mut species = game.animals.species["hen"].clone();
        species.stress_above_ground = true;
        species.stress_under_rain = true;
        game.farm_weather_fixture(0., false, true);
        a.stress = 0.6;
        a.hunger = 0.8;
        a.thirst = 0.8;
        game.animals.needs.entry(1).or_default().stress = Some(0.5);
        game.update_ground_stress(&mut a, &species, 1.);
        assert!((a.stress - (0.6 - 18. / 5500.)).abs() < 0.000001);
        let before = a.stress;
        a.hunger = 0.81;
        a.thirst = 0.81;
        a.position[2] = 1.;
        game.farm_weather_fixture(1., false, false);
        game.update_ground_stress(&mut a, &species, 1.);
        let expected = 54. * (1. / 50000. + 1. / 10000. + 1. / 40000.);
        assert!((a.stress - before - expected).abs() < 0.000001);
    }

    #[test]
    fn milk_draws_use_stock_signed_stress_and_genetic_modifiers() {
        assert_eq!(draw_points(0, 0.5), 0.75);
        assert_eq!(draw_points(1, 0.0), 0.0);
        assert_eq!(draw_points(2, 0.5), -0.25);
        assert_eq!(draw_points(5, 0.0), -3.0);
        let mut game = crate::game::animals::tests::with_hen();
        let mut a = game.animals.records[&1].clone();
        a.stress = 0.;
        let genes = game.animals.needs.entry(1).or_default();
        genes.stress = Some(0.5);
        genes.high_stress = true;
        game.change_animal_stress(&mut a, 1.);
        assert!((a.stress - 0.0015).abs() < 0.000001);
        game.change_animal_stress(&mut a, -1.);
        assert_eq!(a.stress, 0.);
        a.stress = 0.5;
        for _ in 0..64 {
            game.milk_draw_stress(&mut a, xp_for_perk_level(6, false));
        }
        assert_eq!(a.stress, 0.5);
        for _ in 0..64 {
            game.milk_draw_stress(&mut a, 0.);
        }
        assert!(a.stress > 0.5);
    }

    #[test]
    fn stock_shear_thresholds_include_skill_and_individual_acceptance() {
        assert!(!shear_breaks(0.4, 0, 0., 0));
        assert!(shear_breaks(1., 0, 0., 99));
        assert!(shear_breaks(0.8, 7, 3., 29));
        assert!(!shear_breaks(0.8, 7, 3., 30));
        assert!(!shear_breaks(1., 8, 0., 0));
    }
    #[test]
    fn interrupted_milking_moves_the_same_emptied_bucket_once_and_only_after_commit() {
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
        game.prepare_character(1, "keeper", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10640.5, 9463.5, 0.));
        let mut a = Record::newborn(1, "cow".into(), (10641, 9462, 0), -10000.);
        a.milk = 0.25;
        a.stress = 0.4;
        game.commit_animal(1, a, &[], vec![]).unwrap();
        assert!(!game.milk_breaks(1, 1));
        game.animals.records.get_mut(&1).unwrap().stress = 0.99;
        game.bodies.get_mut(&1).unwrap().condition.husbandry_xp = xp_for_perk_level(8, false);
        assert!(!game.milk_breaks(1, 1));
        game.bodies.get_mut(&1).unwrap().condition.husbandry_xp = xp_for_perk_level(7, false);
        assert!(game.milk_breaks(1, 1));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor {
            x: 10641,
            y: 9462,
            z: 0,
            squares: vec![],
        };
        let reg = game.inventory.catalog().lookup("Base.Bucket").unwrap();
        let uid = game.inventory.allocate_container_id();
        let item = game.inventory.build_item(reg, uid).unwrap();
        let mut fluid = game.inventory_fluid(&item).unwrap();
        fluid.add_pure("CowMilk", 0.2).unwrap();
        let bucket = fluid.write_item(&item).unwrap();
        game.inventory.insert_item(&bag, bucket.clone()).unwrap();
        game.hands.insert(1, (uid, -1));
        game.animals.leads.insert(1, 1);
        let mut job = Job {
            id: 1,
            target: Some(("cow".into(), Place::Ground)),
            operation: Operation::Milk(ItemRef(bag.clone(), uid), false),
            duration: -1,
        };
        let floor_before = game.inventory.items_in(&floor).unwrap().len();
        game.outbox.clear();
        fail();
        assert!(game.advance_animal_action(1, &mut job).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(game.hands[&1], (uid, -1));
        assert_eq!(game.animals.leads[&1], 1);
        assert!(game.animals.flights.is_empty());
        assert_eq!(game.own_inventory_item(1, &bag, uid).unwrap(), bucket);
        assert_eq!(game.inventory.items_in(&floor).unwrap().len(), floor_before);
        assert!(!game.advance_animal_action(1, &mut job).unwrap());
        assert!(game.animals.flights.contains_key(&1));
        assert!(game.animals.leads.is_empty());
        assert_eq!(game.hands[&1], (-1, -1));
        assert_eq!(game.animals.records[&1].milk, 0.25);
        assert_eq!(
            game.bodies[&1].condition.husbandry_xp,
            xp_for_perk_level(7, false)
        );
        assert!(game.own_inventory_item(1, &bag, uid).is_none());
        assert!(game.advance_animal_action(1, &mut job).is_err());
        let items = game.inventory.items_in(&floor).unwrap();
        assert_eq!(items.len(), floor_before + 1);
        let dropped = items.iter().find(|i| i.id() == uid).unwrap();
        assert_eq!(game.inventory_fluid(dropped).unwrap().amount(), 0.);
    }
}
