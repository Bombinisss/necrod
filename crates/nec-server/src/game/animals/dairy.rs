use super::{
    milk_kind, needs::Needs, Game, ItemEdit, ItemRef, PacketType, Place, Record, Rng, Species,
    Target,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub(super) struct Lactation {
    pub(super) capacity: f32,
    pub(super) active: bool,
    pub(super) last: f64,
    #[serde(default)]
    pub(super) removed: u8,
}

impl Record {
    pub(super) fn producing_milk(&self, s: &Species) -> bool {
        s.milk > 0.0 && self.lactation.map_or(self.milk > 0.0, |l| l.active)
    }
    pub(super) fn milk_state(&self, s: &Species, g: Needs) -> Lactation {
        // Old saves had quantity but no production clock or individual capacity.
        self.lactation.unwrap_or(Lactation {
            capacity: (s.min_milk * g.max_milk.unwrap_or(1.0)).max(self.milk),
            active: self.milk > 0.0 && !g.no_milk,
            last: self.updated,
            removed: 0,
        })
    }
    pub(super) fn overfull(&self, s: &Species, g: Needs) -> bool {
        self.producing_milk(s) && self.milk > 1.15 * s.milk * g.max_milk.unwrap_or(1.0)
    }
    pub(super) fn begin_lactation(&mut self, s: &Species, g: Needs, now: f64) {
        if s.milk <= 0.0 {
            return;
        }
        let mut state = self.milk_state(s, g);
        state.active = self.lactation_allowed(s, g, now);
        state.last = now;
        self.lactation = Some(state);
    }
    fn lactation_allowed(&self, species: &Species, genes: Needs, now: f64) -> bool {
        !genes.no_milk && f64::from(genes.geriatric_fraction(species, self.age_days(now))) <= 0.8
    }

    pub(super) fn dairy_hour(
        &mut self,
        s: &Species,
        g: Needs,
        now: f64,
        young: bool,
        rate: f32,
        loss: f32,
    ) {
        let max = s.milk * g.max_milk.unwrap_or(1.0);
        let mut state = self.milk_state(s, g);
        if self.pregnancy.is_some()
            && super::growth_day(now, self.born) > super::growth_day(now - 1.0, self.born)
        {
            let allowed = self.lactation_allowed(s, g, now);
            if allowed && !state.active {
                state.last = now;
            }
            state.active = allowed;
        }
        let inc = state.capacity / 20.0
            * g.milk_inc.map_or(1.0, |v| {
                v * rate * (0.4 / self.stress.max(0.4)) * if g.poor_milk { 0.2 } else { 1.0 }
            });
        if state.active {
            self.milk = (self.milk + inc).min(state.capacity);
            if self.pregnancy.is_none() && !young && now - state.last > 21.0 * 24.0 {
                state.active = false;
            }
        } else if self.milk > 0.0 {
            self.milk = (self.milk - inc / 2.0).max(0.0);
            let mut rng = Rng::new(self.id as u64 ^ now.to_bits());
            state.grow_capacity(max, &mut rng);
        }
        self.lactation = Some(state);
        if !self.invincible && max > 0.0 && self.overfull(s, g) {
            self.health -= loss * self.milk / max;
        }
    }
}

impl Lactation {
    pub(super) fn grow_capacity(&mut self, max: f32, rng: &mut Rng) {
        if self.capacity < max {
            self.capacity =
                (self.capacity + 0.01 + 0.02 * (rng.below(10000) as f32 / 10000.0)).min(max);
        }
    }
}

impl Game {
    pub(super) fn start_lactation(&self, a: &mut Record, s: &Species, now: f64) {
        let g = self.animals.needs.get(&a.id).copied().unwrap_or_default();
        a.begin_lactation(s, g, now);
    }
    pub(super) fn milk_once(
        &mut self,
        actor: i16,
        id: i16,
        mut a: Record,
        s: &Species,
        bucket: ItemRef,
    ) -> Result<(), &'static str> {
        if a.place != Place::Ground
            || !matches!(a.kind.as_str(), "cow" | "ewe")
            || !self.near_site(actor, a.at(), 3.0)
        {
            return Err("animal cannot be milked");
        }
        if self.milk_breaks(actor, id) {
            return self.spill_milk(actor, id, a, bucket);
        }
        if a.milk < 0.1 {
            return Err("not enough milk");
        }
        let item = self
            .own_inventory_item(actor, &bucket.0, bucket.1)
            .ok_or("missing milk container")?;
        let mut fluid = self
            .inventory_fluid(&item)
            .ok_or("missing fluid container")?;
        let amount = self.fill_room(actor, bucket.1, &fluid).min(0.1);
        let before = fluid.amount();
        fluid
            .add_pure(milk_kind(&a.kind), amount)
            .ok_or("no room for milk")?;
        let delta = fluid.amount() - before;
        if delta <= 0.0 {
            return Err("milk not transferred");
        }
        let next = fluid.write_item(&item).ok_or("cannot save milk")?;
        let script = &self
            .inventory
            .catalog()
            .info(next.registry_id())
            .ok_or("unknown container")?
            .script;
        let (packet, update) = super::super::medical::consumption::fluid_item_update(
            actor, &bucket.0, &next, script, &fluid,
        );
        let edit = ItemEdit {
            container: bucket.0,
            remove: Some(bucket.1),
            insert: Some(next),
        };
        let g = self.animals.needs.get(&a.id).copied().unwrap_or_default();
        let max = s.milk * g.max_milk.unwrap_or(1.0);
        let mut state = a.milk_state(s, g);
        state.active = true;
        state.last = self.world_age;
        state.grow_capacity(max, &mut self.craft_wear_rng);
        state.removed = state.removed.saturating_add(1);
        if state.removed >= 50 {
            state.removed = 0;
            state.capacity = (state.capacity + max * 0.001).min(max * 1.3);
        }
        a.lactation = Some(state);
        a.milk = (a.milk - delta).max(0.0);
        let mut body = self
            .bodies
            .get(&actor)
            .cloned()
            .ok_or("missing caretaker")?;
        let gain = 2 + self.craft_wear_rng.below(3);
        self.award_xp(actor, &mut body.condition, "Husbandry", gain as f32);
        self.milk_draw_stress(&mut a, body.condition.husbandry_xp);
        let profile = self.profile_write(actor, &body).ok_or("missing profile")?;
        self.commit_animal(id, a, &[edit], vec![profile])?;
        let xp = body.condition.player_xp(actor);
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), packet, update);
        self.push(Target::Player(actor), PacketType::PlayerXp, xp);
        self.sync_carry_change(actor);
        self.publish_animal(id, true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::{
        needs::Speed, tests::with_hen, AnimalRules, ItemRef, Job, Operation,
    };
    use nec_proto::inventory::ContainerId;
    #[test]
    fn hourly_milk_uses_actual_capacity_and_drains_only_after_the_last_active_hour() {
        let mut game = with_hen();
        let mut species = game.animals.species["hen"].clone();
        species.milk = 50.0;
        species.min_milk = 10.0;
        let mut cow = game.animals.records[&1].clone();
        cow.milk = 0.25;
        cow.lactation = Some(Lactation {
            capacity: 10.,
            last: 0.,
            active: true,
            removed: 0,
        });
        cow.stress = 0.;
        let mut g = Needs::default();
        g.max_milk = Some(0.75);
        g.milk_inc = Some(0.5);
        game.animals.needs.insert(cow.id, g);
        cow.updated = 2.;
        game.hourly_needs(&mut cow, &species, true, Speed(1.), 3., false);
        assert_eq!(cow.milk, 0.5);
        cow.dairy_hour(&species, g, 504., false, 1., 0.01);
        assert!(cow.producing_milk(&species));
        cow.dairy_hour(&species, g, 505., true, 1., 0.01);
        assert!(cow.producing_milk(&species));
        cow.dairy_hour(&species, g, 506., false, 1., 0.01);
        assert!(!cow.producing_milk(&species));
        assert_eq!(cow.milk, 1.25);
        cow.dairy_hour(&species, g, 507., false, 1., 0.01);
        assert_eq!(cow.milk, 1.125);
        game.start_lactation(&mut cow, &species, 508.);
        let cap = cow.lactation.unwrap().capacity;
        assert!(cap > 10. && cap <= 10.03);
        cow.stress = 0.8;
        g.poor_milk = true;
        cow.dairy_hour(&species, g, 509., false, 5., 0.01);
        assert!((cow.milk - (1.125 + cap / 80.)).abs() < 0.00001);
    }
    #[test]
    fn dry_ewe_keeps_residual_milk_in_full_save_only() {
        let game = with_hen();
        let mut species = game.animals.species["hen"].clone();
        species.kind = "ewe".into();
        species.milk = 20.;
        let mut ewe = Record::newborn(1, "ewe".into(), (10, 10, 0), -5280.);
        ewe.milk = 0.8125;
        ewe.lactation = Some(Lactation {
            active: false,
            last: 12.,
            capacity: 3.,
            removed: 17,
        });
        let view = ewe.view(1, &species, nec_proto::animal::Location::Ground, 20., false);
        let mut expected = vec![0];
        expected.extend(0.8125_f32.to_be_bytes());
        expected.extend(3_f32.to_be_bytes());
        expected.extend(17_i32.to_be_bytes());
        assert!(view
            .save()
            .windows(expected.len())
            .any(|row| row == expected));
        assert_eq!(view.last_milk_millis, Game::world_calendar_ms(12.));
        let mut start = game.start;
        start.month = 12;
        let carried = ewe.view_at(1, &species, nec_proto::animal::Location::Carried, 20., false, start);
        use chrono::TimeZone;
        let stamp = chrono::Local.with_ymd_and_hms(1993, 12, 8, 19, 0, 0).latest().unwrap().timestamp_millis();
        assert_eq!(carried.last_milk_millis, stamp);
        assert!(carried.save().windows(8).any(|bytes| bytes == stamp.to_be_bytes()));
        let mut first = Vec::new();
        view.network(false, &mut first);
        ewe.milk = 0.75;
        let mut next = Vec::new();
        ewe.view(1, &species, nec_proto::animal::Location::Ground, 20., false)
            .network(false, &mut next);
        assert_eq!(first, next);
        ewe.lactation.as_mut().unwrap().active = true;
        let mut active = Vec::new();
        let mut view = ewe.view(1, &species, nec_proto::animal::Location::Ground, 20., false);
        view.network(false, &mut active);
        // Stock sends amount and last-milk time to nearby keepers, but
        // NetworkPlayerAI reserves the extra capacity float for AnimalCheats.
        let flags = |wire: &[u8]| u16::from_be_bytes([wire[0],wire[1]]) & (32 | 1024);
        assert_eq!(flags(&first), 0);
        assert_eq!(flags(&active), 32);
        assert_eq!(active.len(), next.len() + 12);
        view.show_milk_capacity = true;
        let mut staff = Vec::new();
        view.network(false, &mut staff);
        assert_eq!(flags(&staff), 32 | 1024);
        assert_eq!(staff.len(), next.len() + 16);
        assert_eq!(&staff[staff.len()-16..staff.len()-12], &3_f32.to_be_bytes());
        view.producing_milk = false;
        let mut dry_staff = Vec::new();
        view.network(false, &mut dry_staff);
        assert_eq!(flags(&dry_staff), 1024);
        assert_eq!(dry_staff.len(), next.len() + 4);
    }

    #[test]
    fn fifty_draw_capacity_clock_and_nursing_survive_sqlite_restart() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-dairy-{}.db", std::process::id()));
        let open = || {
            let store = Box::new(nec_persist::SqliteStore::open(&path).unwrap());
            let mut game = Game::new(data.inventory(store, 81));
            game.set_world(data.world.clone());
            game.load_topology(Some(&media)).unwrap();
            game.load_animals(Some(&media), "", AnimalRules::default())
                .unwrap();
            game
        };
        let mut game = open();
        let at = (10641, 9463, 0);
        let s = game.animals.species["ewe"].clone();
        let mut ewe = Record::newborn(1, "ewe".into(), at, -5280.);
        ewe.stress = 0.;
        ewe.milk = 1.;
        ewe.lactation = Some(Lactation {
            capacity: s.milk,
            active: true,
            last: 0.,
            removed: 49,
        });
        game.commit_animal(1, ewe, &[], vec![]).unwrap();
        drop(game);
        let mut game = open();
        let ewe = game.animals.records[&1].clone();
        assert_eq!(ewe.lactation.unwrap().removed, 49);
        game.world_age = 12.;
        game.prepare_character(1, "keeper", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10640.5, 9463.5, 0.));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let reg = game.inventory.catalog().lookup("Base.Bucket").unwrap();
        let uid = game.inventory.allocate_container_id();
        let item = game.inventory.build_item(reg, uid).unwrap();
        game.inventory.insert_item(&bag, item).unwrap();
        game.milk_once(1, 1, ewe, &s, ItemRef(bag, uid)).unwrap();
        let mut lamb = Record::newborn(2, "lamb".into(), at, 12.);
        lamb.mother = Some(1);
        game.commit_animal(2, lamb, &[], vec![]).unwrap();
        drop(game);
        let mut game = open();
        let mut ewe = game.animals.records[&1].clone();
        let state = ewe.lactation.unwrap();
        assert_eq!((state.last, state.removed), (12., 0));
        assert!((state.capacity - s.milk * 1.001).abs() < 0.00001);
        assert!((ewe.milk - 0.9).abs() < 0.00001);
        ewe.updated = 516.;
        game.hourly_needs(&mut ewe, &s, false, Speed(1.), 517., false);
        assert!(ewe.producing_milk(&s));
        game.animals.records.get_mut(&2).unwrap().kind = "ram".into();
        ewe.updated = 517.;
        game.hourly_needs(&mut ewe, &s, false, Speed(1.), 518., false);
        assert!(!ewe.producing_milk(&s));
        game.commit_animal(1, ewe, &[], vec![]).unwrap();
        drop(game);
        let game = open();
        assert!(!game.animals.records[&1].producing_milk(&s));
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn milk_all_without_a_bucket_uses_first_compatible_type_even_when_full() {
        use crate::game::animals::maturity::tests::request;
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), "", AnimalRules::default())
            .unwrap();
        game.prepare_character(1, "one", 0, &[], &[], &[]).unwrap();
        game.positions.insert(1, (10640.5, 9463.5, 0.));
        let mut ewe = Record::newborn(1, "ewe".to_owned(), (10641, 9463, 0), -5280.);
        ewe.milk = 0.85;
        ewe.stress = 0.;
        game.commit_animal(1, ewe, &[], vec![]).unwrap();
        let bag = ContainerId::PlayerInventory { player: 1 };
        let milk = |all| {
            request(
                "ISMilkAnimal",
                &[("animal", 17, &1_i16.to_be_bytes()), ("all", 5, &[all])],
            )
        };
        assert!(game.prepare_animal_action(1, &milk(1)).is_err());
        let mut ids = Vec::new();
        for kind in ["Base.MugWhite", "Base.MugWhite", "Base.Bucket"] {
            let reg = game.inventory.catalog().lookup(kind).unwrap();
            let uid = game.inventory.allocate_container_id();
            let item = game.inventory.build_item(reg, uid).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
            ids.push(uid);
        }
        assert!(game.prepare_animal_action(1, &milk(0)).is_err());
        let mut job = game.prepare_animal_action(1, &milk(1)).unwrap();
        for step in 1..=4 {
            assert_eq!(game.advance_animal_action(1, &mut job).unwrap(), step < 4);
        }
        let mut retry = game.prepare_animal_action(1, &milk(1)).unwrap();
        assert!(!game.advance_animal_action(1, &mut retry).unwrap());
        assert!((game.animals.records[&1].milk - 0.45).abs() < 0.00001);
        for (uid, expected) in ids.into_iter().zip([0.2, 0.2, 0.]) {
            let item = game.own_inventory_item(1, &bag, uid).unwrap();
            let f = game.inventory_fluid(&item).unwrap();
            assert_eq!(f.amount(), expected);
            assert!(f.ingredients().all(|(name, _)| name == Some("SheepMilk")));
        }
    }

    #[test]
    fn milking_interleaves_actors_and_commits_only_transferred_volume() {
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
        let mut a = Record::newborn(1, "cow".to_owned(), (10641, 9463, 0), -10000.);
        a.milk = 0.25;
        a.lactation = Some(Lactation {
            capacity: 10.,
            last: 0.,
            active: true,
            removed: 0,
        });
        game.commit_animal(1, a, &[], vec![]).unwrap();
        let mut jobs = vec![];
        for actor in [1, 2] {
            game.prepare_character(
                actor,
                if actor == 1 { "one" } else { "two" },
                0,
                &[],
                &[],
                &[],
            )
            .unwrap();
            game.positions.insert(actor, (10640.5, 9463.5, 0.0));
            let bag = ContainerId::PlayerInventory { player: actor };
            let reg = game.inventory.catalog().lookup("Base.Bucket").unwrap();
            let uid = game.inventory.allocate_container_id();
            let item = game.inventory.build_item(reg, uid).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
            jobs.push(Job {
                id: 1,
                target: Some(("cow".into(), Place::Ground)),
                operation: Operation::Milk(ItemRef(bag, uid), false),
                duration: -1,
            });
        }
        fail();
        assert!(game.advance_animal_action(1, &mut jobs[0]).is_err());
        assert_eq!(game.animals.records[&1].milk, 0.25);
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.);
        assert!(game.advance_animal_action(1, &mut jobs[0]).unwrap());
        assert!(!game.advance_animal_action(2, &mut jobs[1]).unwrap());
        assert!(!game.advance_animal_action(1, &mut jobs[0]).unwrap());
        let cow = &game.animals.records[&1];
        assert!((cow.milk - 0.05).abs() < 0.00001);
        assert_eq!(cow.lactation.unwrap().removed, 2);
        for actor in [1, 2] {
            let Operation::Milk(ItemRef(ref bag, uid), _) = jobs[actor as usize - 1].operation
            else {
                panic!()
            };
            let item = game.own_inventory_item(actor, bag, uid).unwrap();
            let fluid = game.inventory_fluid(&item).unwrap();
            assert_eq!(fluid.amount(), 0.1);
            assert!(fluid.ingredients().all(|(name, _)| name == Some("CowMilk")));
            assert!(game.bodies[&actor].condition.husbandry_xp > 0.);
        }
    }
}
