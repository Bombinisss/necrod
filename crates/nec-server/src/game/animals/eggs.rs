mod floor;
mod trailer;
pub(super) mod incubation;

use super::pregnancy::growth_day;
use super::{At, Game, ItemEdit, Place, Record, Species, Target};
use crate::game::animal_fixtures::{Hutch, HutchHost, NestEgg};
pub(super) use incubation::Fertility;
use nec_proto::{inventory::ContainerId, PacketType};

const NEST_CAPACITY: usize = 10;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Nesting {
    pub index: u8,
    until: f64,
}

#[derive(Clone, Debug)]
pub(super) struct EggLayer {
    pub item: String,
    pub eggs_per_day: i32,
    pub laying_month: i32,
    pub hatch_hours: i32,
    pub fertility_hours: i32,
    pub child: Option<String>,
}

impl Game {
    fn fresh_nest_egg(&mut self, layer: &EggLayer) -> Result<NestEgg, &'static str> {
        let registry = self
            .inventory
            .catalog()
            .lookup(&layer.item)
            .ok_or("egg registry missing")?;
        let id = self.inventory.allocate_container_id();
        let item = self
            .inventory
            .build_item(registry, id)
            .ok_or("could not make egg item")?;
        if item.food().is_none() {
            return Err("nest egg must be a Food item");
        }
        Ok(NestEgg {
            bytes: item.into_bytes(),
            incubated_hour: None,
        })
    }

    pub(super) fn migrate_nest_eggs(&mut self) -> Result<(), &'static str> {
        let pending: Vec<_> = self
            .animals
            .records
            .iter()
            .filter(|(_, record)| {
                record.egg_day.is_none()
                    && record.eggs > 0
                    && matches!(record.place, Place::Hutch(_))
            })
            .map(|(&id, record)| (id, record.clone()))
            .collect();
        for (id, mut record) in pending {
            let Some(species) = self.animals.species.get(&record.kind).cloned() else {
                continue;
            };
            if let Some((at, state)) = self.stage_nest_eggs(&mut record, &species, false)? {
                self.commit_animal(id, record, &[], vec![state.write(at)?])?;
                self.publish_hutch_state(at, state);
            }
        }
        Ok(())
    }

    // IsoHutch.addAnimalInNestBox reserves the first unoccupied box.
    // The egg only becomes collectible after updateAnimalInside finishes.
    // IsoHutch.addAnimalInNestBox scans from zero regardless of which
    // empty box was clicked. The command carries no nest index.
    pub(super) fn begin_nesting(&mut self, at: At) -> Option<Nesting> {
        let eggs = self.hutch_eggs(at);
        let index = eggs.iter().enumerate().position(|(i, nest)| {
            nest.len() < NEST_CAPACITY && !self.animals.records.values().any(|other| {
                matches!(other.place, Place::Hutch(site) if site == at)
                    && other.nesting.is_some_and(|seat| usize::from(seat.index) == i)
            })
        })?;
        let ticks = 350 + self.craft_wear_rng.below(250);
        Some(Nesting {
            index: index as u8,
            until: self.world_age + f64::from(ticks) / (120. * self.sandbox.minutes_per_day()),
        })
    }

    pub(super) fn tick_nesting(
        &mut self,
        record: &mut Record,
        species: &Species,
        observed: bool,
        due: bool,
    ) -> Result<Option<(At, Hutch)>, &'static str> {
        if let Some(seat) = record.nesting {
            if self.world_age < seat.until {
                return Ok(None);
            }
            let result = self.stage_nest_eggs(record, species, true)?;
            record.nesting = None;
            return Ok(result);
        }
        if let (Place::Hutch(at), Some(layer)) = (&record.place, &species.eggs) {
            let at = *at;
            let day = growth_day(self.world_age, record.born);
            if observed && due && day >= 30 && self.hutch_supports_species(at, &record.kind)
                && (record.egg_day != Some(day) || record.eggs < layer.eggs_per_day)
                && !(record.egg_day.is_none() && record.eggs > 0)
            {
                record.nesting = self.begin_nesting(at);
                if record.nesting.is_none() {
                    record.yield_at = self.world_age;
                }
                return Ok(None);
            }
        }
        self.stage_nest_eggs(record, species, due)
    }

    /// An existing resident count can migrate to its original nest. New eggs
    /// live in the master hutch independently of the hen who laid them.
    pub(super) fn stage_nest_eggs(
        &mut self,
        record: &mut Record,
        species: &Species,
        due_to_lay: bool,
    ) -> Result<Option<(At, Hutch)>, &'static str> {
        let Some(layer) = &species.eggs else {
            return Ok(None);
        };
        let day = growth_day(self.world_age, record.born);
        let Place::Hutch(at) = record.place else {
            if record.egg_day != Some(day) {
                record.egg_day = Some(day);
                record.eggs = 0;
            }
            return Ok(None);
        };
        let Some(host) = self.hutch_identity(at) else {
            return Ok(None);
        };
        if !self.hutch_supports_species(at, &record.kind) {
            return Ok(None);
        }
        if record.egg_day.is_none() && record.eggs > 0 {
            let mut state = self.hutch_egg_state(at, host)?;
            let nest = &mut state.eggs[record.id as usize % 4];
            let count = (record.eggs as usize).min(NEST_CAPACITY.saturating_sub(nest.len()));
            for _ in 0..count {
                nest.push(self.fresh_nest_egg(layer)?);
            }
            record.eggs -= count as i32;
            if record.eggs == 0 {
                record.egg_day = Some(day);
            }
            return Ok((count > 0).then_some((at, state)));
        }
        if record.egg_day != Some(day) {
            record.egg_day = Some(day);
            record.eggs = 0;
        }
        if !due_to_lay || record.eggs >= layer.eggs_per_day || day < 30 {
            return Ok(None);
        }
        let mut state = self.hutch_egg_state(at, host)?;
        let nest = match record.nesting {
            Some(seat) => state.eggs.get_mut(usize::from(seat.index))
                .filter(|nest| nest.len() < NEST_CAPACITY),
            None => state.eggs.iter_mut().find(|nest| nest.len() < NEST_CAPACITY),
        };
        let Some(nest) = nest else {
            return Ok(None);
        };
        let mut egg = self.fresh_nest_egg(layer)?;
        self.fertilize_nest_egg(&mut egg, record, species, layer)?;
        nest.push(egg);
        record.eggs += 1;
        Ok(Some((at, state)))
    }

    pub(super) fn check_collect_nest_egg(
        &self,
        actor: i16,
        at: At,
        nest: usize,
        host: HutchHost,
    ) -> Result<Hutch, &'static str> {
        if self.dead.contains(&actor)
            || !self.near_site(actor, at, 3.0)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err("hutch is not nearby or usable");
        }
        let state = self.hutch_egg_state(at, host)?;
        if state.eggs.get(nest).is_none_or(Vec::is_empty) {
            return Err("nest contains no eggs");
        }
        Ok(state)
    }

    pub(super) fn collect_nest_egg(
        &mut self,
        actor: i16,
        at: At,
        nest: usize,
        host: HutchHost,
    ) -> Result<(), &'static str> {
        let mut state = self.check_collect_nest_egg(actor, at, nest, host)?;
        let item = state.eggs[nest]
            .remove(0)
            .item()
            .map_err(|_| "invalid saved nest egg")?;
        let mut body = self.bodies.get(&actor).cloned().ok_or("no actor profile")?;
        self.award_xp(actor, &mut body.condition, "Husbandry", 1.0);
        let profile = self
            .profile_write(actor, &body)
            .ok_or("no durable actor profile")?;
        let edit = ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: None,
            insert: Some(item),
        };
        self.inventory
            .apply_item_edits(std::slice::from_ref(&edit), vec![state.write(at)?, profile])
            .map_err(|_| "could not commit egg collection")?;
        self.publish_hutch_state(at, state);
        self.publish_item_edits(actor, vec![edit]);
        let xp = body.condition.player_xp(actor);
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), PacketType::PlayerXp, xp);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animals::{tests::with_hen, AnimalRules};
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::SqliteStore;
    use nec_proto::{
        inventory::TransactionState,
        item::ItemRecord,
        map_object::ObjectBody,
        services::{put_i16, put_i32, put_utf},
        timed_action::NetTimedAction,
        Reader,
    };
    use std::path::Path;

    fn action(id: u8, kind: &str, args: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![id, 1, 0, 0];
        put_utf(&mut out, kind);
        put_utf(&mut out, "");
        put_i32(&mut out, args.len() as i32);
        for arg in args {
            out.extend(arg);
        }
        out
    }

    fn field(name: &str, tag: u8, value: &[u8]) -> Vec<u8> {
        let mut out = vec![1];
        put_utf(&mut out, name);
        out.push(tag);
        out.extend(value);
        out
    }

    fn egg_arguments(actor: i16, at: At, index: i16, nest: i32) -> [Vec<u8>; 3] {
        let [hi, lo] = actor.to_be_bytes();
        let mut object = vec![1];
        put_i16(&mut object, index);
        put_i32(&mut object, at.0);
        put_i32(&mut object, at.1);
        object.push(at.2 as u8);
        [
            field("character", 8, &[hi, lo, 0]),
            field("nestbox", 20, &nest.to_be_bytes()),
            field("hutch", 7, &object),
        ]
    }

    fn request(id: u8, actor: i16, at: At, index: i16, nest: i32) -> Vec<u8> {
        action(id, "ISHutchGrabEgg", &egg_arguments(actor, at, index, nest))
    }

    fn nests(reader: &mut Reader, sitter: bool) -> Vec<Vec<i32>> {
        assert_eq!(reader.u8().unwrap(), 4);
        (0..4)
            .map(|_| {
                let amount = reader.u8().unwrap();
                let items = (0..amount)
                    .map(|_| {
                        let size = reader.i32().unwrap() as usize;
                        nec_proto::item::ItemRecord::from_bytes(reader.take(size).unwrap().to_vec())
                            .unwrap()
                            .id()
                    })
                    .collect();
                if sitter {
                    assert!(!reader.bool().unwrap());
                }
                items
            })
            .collect()
    }

    fn assert_carried_eggs(carried: &[ItemRecord], laid: &[ItemRecord]) {
        assert_eq!(carried.len(), laid.len());
        for (carried, laid) in carried.iter().zip(laid) {
            assert_eq!(carried.id(), laid.id());
            let mut food = laid.food().unwrap();
            if food.fertilized.is_none() {
                let stored = carried.food().unwrap();
                food.last_aged = stored.last_aged;
                food.last_frozen_update = stored.last_frozen_update;
            }
            assert_eq!(carried, &laid.with_food(&food).unwrap());
        }
    }

    #[test]
    fn burning_a_linked_hutch_releases_the_hen_and_drops_eggs_once() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        for built in [false, true] {
            let path = std::env::temp_dir().join(format!("necrod-hutch-burn-{}-{built}.db", std::process::id()));
            let open = || {
                let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
                let (store, fail) = store_with_failure_injection(Box::new(SqliteStore::open(&path).unwrap()));
                let mut game = Game::new(data.inventory(store, 23));
                game.set_world(data.world.clone());
                game.load_topology(Some(&assets)).unwrap();
                game.load_fires("").unwrap();
                game.load_animals(Some(&assets), &data.game_map, AnimalRules::default()).unwrap();
                (game, fail, data)
            };
            let (mut game, fail, data) = open();
            let at = if built { (10760, 9423, 0) } else { (10713, 9392, 0) };
            if built {
                let sprite = data.world.tiles().sprite_id("location_farm_accesories_01_50").unwrap();
                game.build_animal_fixture(1, at, sprite, "ChickenHutch", 100, &[], Vec::new()).unwrap();
            }
            let host = game.hutch_identity(at).unwrap();
            let mut state = game.hutch_egg_state(at, host).unwrap();
            let layer = game.animals.species["hen"].eggs.clone().unwrap();
            let mut ids = Vec::new();
            for nest in [0, 1] {
                let egg = game.fresh_nest_egg(&layer).unwrap();
                ids.push(egg.item().unwrap().id());
                state.eggs[nest].push(egg);
            }
            let mut hen = super::super::Record::newborn(1, "hen".into(), at, 0.);
            hen.place = Place::Hutch(at);
            hen.hutch_slot = Some(0);
            game.commit_animal(1, hen, &[], vec![state.write(at).unwrap()]).unwrap();
            game.publish_hutch_state(at, state);
            let slave = (at.0 + 1, at.1 - 1, 0);
            assert!(game.hutch_roots_at(slave).contains(&at));
            fail();
            assert!(game.burn_impact_square(slave, vec![]).is_err());
            assert_eq!(game.hutch_identity(at), Some(host));
            assert_eq!(game.animals.records[&1].place, Place::Hutch(at));
            game.burn_impact_square(slave, vec![]).unwrap();
            game.burn_impact_square(at, vec![]).unwrap();
            assert!(game.hutch_identity(at).is_none());
            drop(game);
            drop(data);
            let (mut game, _, data) = open();
            for square in [at, slave, (at.0, at.1 - 1, 0), (at.0 + 1, at.1, 0)] {
                assert!(game.hutch_roots_at(square).is_empty());
                let ash = data.world.tiles().sprite_id("floors_burnt_01_1").unwrap();
                let count = game.site(square).unwrap().sprites.iter().filter(|&&s| s == ash).count()
                    + game.objects_on_site(square).iter().filter(|row| row.sprite == ash).count();
                assert_eq!(count, 1, "ash at {square:?}, built={built}");
            }
            let hen = &game.animals.records[&1];
            assert_eq!(hen.place, Place::Ground);
            assert_eq!(hen.at(), (at.0, at.1 + 1, 0));
            assert!(hen.hutch_slot.is_none());
            let floor = ContainerId::Floor { x: at.0, y: at.1, z: 0, squares: vec![] };
            let dropped = game.inventory.items_in(&floor).unwrap();
            assert_eq!(dropped.len(), 2);
            assert!(dropped.iter().all(|item| ids.contains(&item.id())));
            drop(game);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn nest_cleanup_preserves_survivors_and_obeys_removal_delay() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 23));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.load_animals(Some(&assets), &data.game_map, AnimalRules::default()).unwrap();
        let at = (10_760, 9_423, 0);
        let sprite = data.world.tiles().sprite_id("location_farm_accesories_01_50").unwrap();
        game.build_animal_fixture(1, at, sprite, "ChickenHutch", 100, &[], Vec::new()).unwrap();
        let host = game.hutch_identity(at).unwrap();
        let layer = game.animals.species["hen"].eggs.clone().unwrap();
        let mut state = game.hutch_egg_state(at, host).unwrap();
        let mut ids = Vec::new();
        for (index, age) in [(0, 22.5), (0, 21.5), (0, 23.), (1, 1.), (2, 22.)] {
            let mut egg = game.fresh_nest_egg(&layer).unwrap();
            let item = egg.item().unwrap();
            let mut food = item.food().unwrap();
            assert_eq!(food.off_age_max, Some(21));
            food.last_aged = 48.;
            food.age = age;
            egg.bytes = item.with_food(&food).unwrap().into_bytes();
            ids.push(item.id());
            state.eggs[index].push(egg);
        }
        game.publish_hutch_state(at, state);
        game.sandbox.rotten_food_removal_days = -1;
        game.tick_nest_incubation(48.);
        assert_eq!(game.hutch_eggs(at)[0].len(), 3);
        game.sandbox.rotten_food_removal_days = 1;
        assert!(game.animals.records.is_empty());
        game.world_age = 48.;
        game.tick_animals(300);
        let nests = game.hutch_eggs(at);
        assert_eq!(nests[0].len(), 1);
        assert_eq!(nests[0][0].id(), ids[1]);
        assert_eq!(nests[1][0].id(), ids[3]);
        assert_eq!(nests[2][0].id(), ids[4]);
        // Exactly 21 days plus the one-day grace period survives.
        // The next husbandry update must remove it even though the next
        // hourly age checkpoint has not been reached.
        game.world_age = 48.01;
        game.tick_animals(400);
        assert_eq!(game.hutch_eggs(at)[2][0].id(), ids[4]);
        game.world_age = 48.026;
        game.tick_animals(500);
        assert!(game.hutch_eggs(at)[2].is_empty());
        assert_eq!(game.hutch_eggs(at)[0][0].id(), ids[1]);
        game.tick_nest_incubation(49.);
        assert!(game.hutch_eggs(at)[2].is_empty());
        game.sandbox.rotten_food_removal_days = 0;
        game.tick_nest_incubation(49.);
        assert!(game.hutch_eggs(at)[0].is_empty());
        assert_eq!(game.hutch_eggs(at)[1][0].id(), ids[3]);
        // The largest permitted delay wraps in Java, after isRotten().
        game.sandbox.rotten_food_removal_days = i32::MAX;
        let mut state = game.hutch_egg_state(at, host).unwrap();
        let mut egg = game.fresh_nest_egg(&layer).unwrap();
        let item = egg.item().unwrap();
        let mut food = item.food().unwrap();
        food.age = 22.;
        food.last_aged = 49.;
        egg.bytes = item.with_food(&food).unwrap().into_bytes();
        state.eggs[0].push(egg);
        game.publish_hutch_state(at, state);
        game.tick_nest_incubation(50.);
        assert!(game.hutch_eggs(at)[0].is_empty());
        assert_eq!(game.hutch_eggs(at)[1][0].id(), ids[3]);
    }

    #[test]
    fn native_nestbox_indices_bind_to_the_ordered_actor_and_exact_hutch() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 23));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.load_animals(Some(&assets), &data.game_map, AnimalRules::default())
            .unwrap();
        let at = (10_760, 9_423, 0);
        let sprite = data
            .world
            .tiles()
            .sprite_id("location_farm_accesories_01_50")
            .unwrap();
        game.build_animal_fixture(1, at, sprite, "ChickenHutch", 100, &[], Vec::new())
            .unwrap();
        let host = game.hutch_identity(at).unwrap();
        let index = game.hutch_host(at).unwrap().0 as i16;
        let layer = game.animals.species["hen"].eggs.clone().unwrap();
        for (player, name) in [(1, "firstnest"), (2, "lastnest")] {
            game.prepare_character(player, name, 0, &[], &[], &[])
                .unwrap();
            game.positions.insert(player, (10_760.5, 9_423.5, 0.0));
        }
        let mut state = game.hutch_egg_state(at, host).unwrap();
        for nest in [0, 3] {
            state.eggs[nest].push(game.fresh_nest_egg(&layer).unwrap());
        }
        game.inventory
            .apply_item_edits(&[], vec![state.write(at).unwrap()])
            .unwrap();
        game.publish_hutch_state(at, state);
        let initial = game.hutch_eggs(at);
        let player = |id| ContainerId::PlayerInventory { player: id };
        let send = |game: &mut Game, wire: &[u8]| {
            game.on_net_timed_action("127.0.0.1:22141".parse().unwrap(), 1, wire);
            NetTimedAction::decode(&game.outbox.last().unwrap().payload)
                .unwrap()
                .state
        };
        let [character, nest, hutch] = egg_arguments(1, at, index, 3);
        let missing_bytes = field("nestbox", 20, &[0, 0, 0]);
        let numeric = field("nestbox", 0, &3_i32.to_be_bytes());
        let wrong_slot = field("character", 8, &[0, 1, 1]);
        let malformed = [
            request(1, 1, at, index, -1),
            request(1, 1, at, index, 4),
            request(1, 2, at, index, 3),
            request(1, 1, at, index + 20, 3),
            action(1, "ISHutchGrabEgg", &[character.clone(), missing_bytes]),
            action(
                1,
                "ISHutchGrabEgg",
                &[character.clone(), numeric, hutch.clone()],
            ),
            action(
                1,
                "ISHutchGrabEgg",
                &[character.clone(), hutch.clone(), nest.clone()],
            ),
            action(1, "ISHutchGrabEgg", &[wrong_slot, nest, hutch.clone()]),
            action(
                1,
                "ISHutchGrabAnimal",
                &[character, field("index", 20, &0_i32.to_be_bytes()), hutch],
            ),
        ];
        for bytes in malformed {
            assert_eq!(send(&mut game, &bytes), TransactionState::Reject);
        }
        assert!(game.timed.is_empty());
        assert_eq!(game.hutch_eggs(at), initial);
        assert!(game.inventory.items_in(&player(1)).unwrap().is_empty());
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.0);

        assert_eq!(
            send(&mut game, &request(2, 1, at, index, 0)),
            TransactionState::Accept
        );
        game.skew_ms = 850;
        game.tick();
        assert!(game.hutch_eggs(at)[0].is_empty());
        assert_eq!(game.hutch_eggs(at)[3], initial[3]);
        assert_carried_eggs(&game.inventory.items_in(&player(1)).unwrap(), &initial[0]);
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.25);

        let selected = request(3, 1, at, index, 3);
        assert_eq!(send(&mut game, &selected), TransactionState::Accept);
        game.collect_nest_egg(2, at, 3, host).unwrap();
        assert_carried_eggs(&game.inventory.items_in(&player(2)).unwrap(), &initial[3]);
        let HutchHost::Built(old) = host else {
            panic!("built chicken hutch")
        };
        let next = game.next_object_id().unwrap();
        let mut changed = game.objects_on_site(at);
        changed.iter_mut().find(|row| row.id == old).unwrap().id = next;
        game.commit_topology(at, changed, &[], Vec::new()).unwrap();
        let replacement = game.hutch_identity(at).unwrap();
        assert_ne!(replacement, host);
        assert_eq!(game.hutch_host(at).unwrap().0 as i16, index);
        let mut state = game.hutch_egg_state(at, replacement).unwrap();
        let new_egg = game.fresh_nest_egg(&layer).unwrap();
        let new_item = new_egg.item().unwrap();
        state.eggs[3].push(new_egg);
        game.inventory
            .apply_item_edits(&[], vec![state.write(at).unwrap()])
            .unwrap();
        game.publish_hutch_state(at, state);
        game.outbox.clear();
        game.skew_ms = 1_700;
        game.tick();
        assert!(game
            .outbox
            .iter()
            .any(|out| out.kind == PacketType::NetTimedAction
                && NetTimedAction::decode(&out.payload)
                    .is_ok_and(|reply| reply.id == 3 && reply.state == TransactionState::Reject)));
        assert_eq!(game.hutch_eggs(at)[3], [new_item.clone()]);
        assert_carried_eggs(&game.inventory.items_in(&player(1)).unwrap(), &initial[0]);
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.25);
        assert_eq!(send(&mut game, &selected), TransactionState::Accept);
        game.skew_ms = 2_550;
        game.tick();
        assert!(game.hutch_eggs(at)[3].is_empty());
        assert_carried_eggs(
            &game.inventory.items_in(&player(1)).unwrap(),
            &[initial[0][0].clone(), new_item],
        );
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.5);
    }

    #[test]
    fn instant_egg_clock_uses_the_selected_nest_and_commits_one_egg_per_event() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 23));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.load_animals(Some(&assets), &data.game_map, AnimalRules::default()).unwrap();
        let at = (10_760, 9_423, 0);
        let sprite = data.world.tiles().sprite_id("location_farm_accesories_01_50").unwrap();
        game.build_animal_fixture(1, at, sprite, "ChickenHutch", 100, &[], Vec::new()).unwrap();
        let host = game.hutch_identity(at).unwrap();
        let index = game.hutch_host(at).unwrap().0 as i16;
        game.console_command("adduser keeper necrod-fixture");
        let login = nec_proto::Login {
            username: "keeper".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, "127.0.0.1".parse().unwrap(), &login).unwrap();
        game.prepare_character(1, "keeper", 0, &[], &[], &[]).unwrap();
        game.player_ready(1, (10_760.5, 9_423.5, 0.));
        game.mark_services_joined(1);
        let layer = game.animals.species["hen"].eggs.clone().unwrap();
        let mut state = game.hutch_egg_state(at, host).unwrap();
        for nest in [0, 0, 1] {
            state.eggs[nest].push(game.fresh_nest_egg(&layer).unwrap());
        }
        game.inventory.apply_item_edits(&[], vec![state.write(at).unwrap()]).unwrap();
        game.publish_hutch_state(at, state);
        let initial = game.hutch_eggs(at);
        let prepare = |g: &mut Game, nest| {
            let packet = NetTimedAction::decode(&request(1, 1, at, index, nest)).unwrap();
            g.prepare_animal_action(1, &packet.request.unwrap()).unwrap()
        };
        let toggle = |g: &mut Game| {
            g.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 13]);
        };
        toggle(&mut game);
        assert_eq!(prepare(&mut game, 0).duration, -1);
        game.console_command("setrole keeper admin");
        assert_eq!(prepare(&mut game, 0).interval(), Some(800));
        toggle(&mut game);
        assert_eq!(prepare(&mut game, 1).duration, 120);
        let job = prepare(&mut game, 0);
        assert_eq!((job.duration, job.first_delay()), (140, Some(20)));
        game.on_net_timed_action("127.0.0.1:22141".parse().unwrap(), 1, &request(1, 1, at, index, 0));
        let first = game.timed[0].due_ms;
        let crate::game::Effect::Animal(active) = &game.timed[0].effect else { panic!() };
        let deadline = active.egg_deadline().unwrap();
        game.finish_after_animals(first);
        assert_eq!(game.hutch_eggs(at)[0], initial[0][1..]);
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.25);
        game.finish_after_animals(first + 20);
        assert_eq!(game.timed.len(), 1);
        let end = game.timed[0].due_ms;
        assert_eq!(end, deadline);
        game.finish_after_animals(end - 1);
        assert_eq!(game.timed.len(), 1);
        game.finish_after_animals(end);
        assert!(game.timed.is_empty());
        assert!(game.hutch_eggs(at)[0].is_empty());
        assert_eq!(game.hutch_eggs(at)[1], initial[1]);
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.5);
        game.console_command("setrole keeper user");
        let job = prepare(&mut game, 1);
        assert_eq!((job.duration, job.first_delay()), (-1, Some(800)));
    }

    #[test]
    fn stock_nest_keeps_eggs_without_hen_and_collectors_get_the_same_id_and_scaled_xp() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let path = std::env::temp_dir().join(format!("necrod-nest-eggs-{}.db", std::process::id()));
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
        let at: At = (10_760, 9_423, 0);
        let sprite = data
            .world
            .tiles()
            .sprite_id("location_farm_accesories_01_50")
            .unwrap();
        game.build_animal_fixture(1, at, sprite, "ChickenHutch", 100, &[], Vec::new())
            .unwrap();
        let mut hen = with_hen().animals.records[&1].clone();
        hen.place = Place::Hutch(at);
        hen.position = [10_760.5, 9_423.5, 0.0];
        hen.egg_day = None;
        hen.eggs = 2;
        let id = 1;
        game.commit_animal(id, hen, &[], Vec::new()).unwrap();
        drop(game);
        let (mut game, fail) = open();
        let original = game.hutch_eggs(at)[1].clone();
        assert_eq!(original.len(), 2);
        assert_ne!(original[0].id(), original[1].id());
        assert!(original
            .iter()
            .all(|egg| egg.id() >= 0 && egg.food().is_some_and(|food| food.fertilized.is_none())));
        let mut hen = game.animals.records[&1].clone();
        hen.place = Place::Ground;
        game.commit_animal(id, hen, &[], Vec::new()).unwrap();
        assert_eq!(game.hutch_eggs(at)[1], original);
        let (index, _) = game.hutch_host(at).unwrap();
        assert_eq!(
            game.commit_topology(at, Vec::new(), &[], Vec::new()),
            Err("empty the hutch nests first")
        );
        for (id, name) in [(1, "eggkeeper"), (2, "eggrival")] {
            game.prepare_character(id, name, 0, &[], &[], &[]).unwrap();
            game.slots.insert(id, 0);
            game.positions.insert(id, (10_760.5, 9_423.5, 0.0));
        }
        let (wx, wy) = (at.0.div_euclid(8), at.1.div_euclid(8));
        let terrain = data.world.chunk(wx, wy).unwrap();
        let objects = game.dynamic_chunk_objects(wx, wy, &terrain);
        let (_, _, ObjectBody::Custom { body, .. }) = objects
            .iter()
            .find(|(pos, _, body)| {
                (i32::from(pos.x), i32::from(pos.y), pos.z, pos.index)
                    == (at.0.rem_euclid(8), at.1.rem_euclid(8), 0, index)
                    && body.class_id() == 38
            })
            .unwrap()
        else {
            unreachable!()
        };
        let mut read = Reader::new(body);
        read.take(12).unwrap();
        read.utf().unwrap();
        read.take(27).unwrap();
        let expected = original.iter().map(|egg| egg.id()).collect::<Vec<_>>();
        assert_eq!(nests(&mut read, true)[1], expected);
        let stock = request(13, 1, at, index as i16, 1);
        let parsed = NetTimedAction::decode(&stock).unwrap().request.unwrap();
        assert_eq!(parsed.object.unwrap().index, index as i16);
        let rejected = game.prepare_animal_action(1, &parsed).unwrap();
        fail();
        assert_eq!(
            game.finish_animal_action(1, rejected),
            Err("could not commit egg collection")
        );
        assert_eq!(game.hutch_eggs(at)[1], original);
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.0);
        let send = |game: &mut Game, actor, bytes: &[u8]| {
            let peer = if actor == 1 {
                "127.0.0.1:62211"
            } else {
                "127.0.0.1:62212"
            };
            game.on_net_timed_action(peer.parse().unwrap(), actor, bytes);
        };
        send(&mut game, 1, &stock);
        game.outbox.clear();
        game.skew_ms = 850;
        game.tick();
        assert_eq!(game.hutch_eggs(at)[1], [original[1].clone()]);
        for actor in [1, 2] {
            let packet = game
                .outbox
                .iter()
                .find(|packet| {
                    packet.kind == PacketType::SyncIsoObject
                        && packet.target == Target::Player(actor)
                })
                .unwrap();
            let sync = nec_proto::inventory::SyncIsoObject::decode(&packet.payload).unwrap();
            assert_eq!(sync.class_id, nec_proto::map_object::CLASS_HUTCH);
            let mut read = Reader::new(&sync.body);
            read.take(10).unwrap();
            assert_eq!(nests(&mut read, false)[1], [original[1].id()]);
        }
        send(&mut game, 1, &NetTimedAction::reject(13, 0).encode());
        assert_eq!(game.hutch_eggs(at)[1].len(), 1);
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.25);
        let accepted = request(14, 1, at, index as i16, 1);
        send(&mut game, 1, &accepted);
        assert_eq!(
            NetTimedAction::decode(&game.outbox.last().unwrap().payload)
                .unwrap()
                .state,
            TransactionState::Accept
        );
        send(&mut game, 2, &request(14, 2, at, index as i16, 1));
        assert_eq!(
            NetTimedAction::decode(&game.outbox.last().unwrap().payload)
                .unwrap()
                .state,
            TransactionState::Accept
        );
        game.skew_ms = 1_700;
        game.tick();
        assert!(game.hutch_eggs(at)[1].is_empty());
        let bag = ContainerId::PlayerInventory { player: 1 };
        let collected = game.inventory.items_in(&bag).unwrap();
        assert_carried_eggs(&collected, &original);
        let last = nec_proto::inventory::encode_add_items(&bag, &collected[1..]);
        assert!(game.outbox.iter().any(|packet| packet.kind
            == PacketType::AddInventoryItemToContainer
            && packet.target == Target::Player(1)
            && packet.payload == last));
        assert!(game
            .inventory
            .items_in(&ContainerId::PlayerInventory { player: 2 })
            .unwrap()
            .is_empty());
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.5);
        assert_eq!(game.bodies[&2].condition.husbandry_xp, 0.0);
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::PlayerXp
                && packet.target == Target::Player(1)
                && packet
                    .payload
                    .windows("Husbandry".len())
                    .any(|part| part == b"Husbandry")));
        drop(game);
        let (mut reopened, _) = open();
        let saved_inventory = reopened
            .inventory
            .store()
            .get(&nec_persist::Key::PlayerInventory {
                username: "eggkeeper".into(),
                slot: 0,
            })
            .unwrap();
        assert_eq!(
            nec_proto::item::ItemContainerData::decode(&saved_inventory)
                .unwrap()
                .items,
            collected
        );
        reopened.resume_profile(1, "eggkeeper", 0).unwrap();
        assert!(reopened.hutch_eggs(at)[1].is_empty());
        let ids = |items: &[ItemRecord]| items.iter().map(ItemRecord::id).collect::<Vec<_>>();
        assert_eq!(
            ids(&reopened.inventory.items_in(&bag).unwrap()),
            ids(&collected)
        );
        assert_eq!(reopened.bodies[&1].condition.husbandry_xp, 0.5);
        let mut hen = reopened.animals.records[&1].clone();
        hen.place = Place::Hutch(at);
        hen.eggs = 0;
        hen.yield_at = reopened.world_age;
        let species = reopened.animals.species[&hen.kind].clone();
        let mut seated = hen.clone();
        assert!(reopened.tick_nesting(&mut seated, &species, true, true).unwrap().is_none());
        let seat = seated.nesting.unwrap();
        assert_eq!(seat.index, 0);
        assert!(seat.until > reopened.world_age);
        assert_eq!(reopened.animal_location(1, &seated), Some(nec_proto::animal::Location::Hutch(0, 255)));
        let previous = reopened.animals.records.insert(id, seated.clone()).unwrap();
        let mut other = hen.clone();
        other.id += 100;
        assert!(reopened.tick_nesting(&mut other, &species, true, true).unwrap().is_none());
        assert_eq!(other.nesting.unwrap().index, 1);
        reopened.animals.records.insert(id, previous);
        let mut restored: Record = serde_json::from_slice(&serde_json::to_vec(&seated).unwrap()).unwrap();
        assert!(reopened.tick_nesting(&mut restored, &species, true, false).unwrap().is_none());
        assert!(reopened.hutch_eggs(at)[0].is_empty());
        let old = reopened.world_age;
        // Check the persisted deadline and the last instant before it.
        let deadline = restored.nesting.unwrap().until;
        assert_eq!(deadline, seat.until);
        reopened.world_age = deadline.next_down();
        assert!(reopened.tick_nesting(&mut restored, &species, true, false).unwrap().is_none());
        reopened.world_age = deadline;
        let (_, staged) = reopened.tick_nesting(&mut restored, &species, true, false).unwrap().unwrap();
        assert_eq!(staged.eggs[0].len(), 1);
        assert!(restored.nesting.is_none());
        reopened.world_age = old;
        reopened.commit_animal(id, hen, &[], Vec::new()).unwrap();
        reopened.world_age += 0.6;
        reopened.tick_animals(2_000);
        let laid = reopened.hutch_eggs(at)[0].clone();
        assert_eq!(laid.len(), 1);
        assert_eq!(
            laid[0].registry_id(),
            reopened.inventory.catalog().lookup("Base.Egg").unwrap()
        );
        assert!(original.iter().all(|egg| egg.id() != laid[0].id()));
        reopened.world_age += 0.6;
        reopened.tick_animals(3_000);
        assert_eq!(reopened.hutch_eggs(at)[0], laid);
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }
}
