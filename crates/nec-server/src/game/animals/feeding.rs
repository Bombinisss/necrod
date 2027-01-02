//! ISFeedAnimalFromHand and ISGiveWaterToAnimal, one committed action or sip.
use super::{animal, Game, ItemEdit, ItemRef, PacketType, Record, Species, Target};
use nec_proto::{classes::FoodTail, fluid::FluidContainer, health::perk_level};

/// AnimalData.eatItem uses a different thirst change for a partial portion.
/// Return true when the item must be removed.
fn eat(a: &mut Record, species: &Species, food: &mut FoodTail) -> Result<bool, &'static str> {
    let hunger = super::super::medical::evolved::effective_hunger(food);
    if hunger >= 0. || !hunger.is_finite() || a.hunger < 0. {
        return Err("food does not meet animal needs");
    }
    let need = a.hunger / species.hunger_boost;
    let thirst = food.effective_thirst();
    if hunger.abs() <= need {
        a.hunger = (a.hunger + hunger * species.hunger_boost).max(0.);
        a.thirst = (a.thirst + thirst).clamp(0., 1.);
        return Ok(true);
    }
    let left = thirst.abs() - a.thirst / species.thirst_boost;
    a.hunger = 0.;
    a.thirst = (a.thirst + thirst * species.thirst_boost).clamp(0., 1.);
    let remaining = food.hunger_change.unwrap_or_default() * ((hunger + need) / hunger);
    food.hunger_change = Some(remaining);
    if thirst != 0. {
        food.thirst_change = (left > 0.).then_some(-left);
    }
    Ok(remaining > -0.01)
}

// AnimalData.eatItem takes random mouthfuls until both needs are at
// most 0.1. Even the last short mouthful applies the whole stat step.
fn milk_meal(
    a: &mut Record,
    species: &Species,
    fluid: &mut FluidContainer,
    rng: &mut super::Rng,
) -> Result<(), &'static str> {
    if fluid.amount() <= 0.
        || !fluid.ingredients().all(|(name, _)| {
            name == Some("AnimalMilk")
                || name.is_some() && species.juvenile && name == species.breed_milk.as_deref()
        })
        || fluid.ingredients().count() != 1
    {
        return Err("unavailable or incompatible milk");
    }
    while fluid.amount() > 0. && (a.hunger > 0.1 || a.thirst > 0.1) {
        let volume = (0.2 + 0.3 * rng.below(1_000_000) as f32 / 1_000_000.) / species.hunger_boost;
        fluid
            .consume(volume.min(fluid.amount()))
            .ok_or("cannot consume milk")?;
        a.hunger = (a.hunger - 0.2).max(0.);
        a.thirst = (a.thirst - 0.2).max(0.);
    }
    Ok(())
}

impl Game {
    // ISPetAnimal.serverStart schedules pettingFinished before the local
    // animation cancels the 400-unit action. The cooldown belongs to the
    // animal, so another keeper cannot earn a second award in that window.
    pub(super) fn pet_animal(&mut self, actor: i16, id: i16, mut a: Record) -> Result<(), &'static str> {
        if a.pet_timer > 0. {
            return Ok(());
        }
        let mut body = self.bodies.get(&actor).cloned().ok_or("missing caretaker")?;
        let level = perk_level(body.condition.husbandry_xp, false) as f32;
        let points = self.craft_wear_rng.below(4) as f32 - 11. - level;
        self.change_animal_stress(&mut a, points);
        let acceptance = self.animals.acceptance.get(&(id, actor)).copied()
            .unwrap_or_else(|| self.craft_wear_rng.below(20000) as f32 / 1000.);
        let acceptance = (acceptance + 2. + self.craft_wear_rng.below(5) as f32).min(100.);
        a.pet_timer = 15_000. + self.craft_wear_rng.below(10_000) as f32 - level * 200.;
        let gain = 5 + self.craft_wear_rng.below(5);
        self.award_xp(actor, &mut body.condition, "Husbandry", gain as f32);
        let profile = self.profile_write(actor, &body).ok_or("missing caretaker profile")?;
        self.commit_animal(id, a, &[], vec![profile])?;
        self.animals.acceptance.insert((id, actor), acceptance);
        let xp = body.condition.player_xp(actor);
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), PacketType::PlayerXp, xp);
        self.publish_animal(id, true);
        Ok(())
    }

    pub(in crate::game) fn trough_meal(
        &mut self,
        a: &Record,
        species: &Species,
        item: &super::ItemRecord,
    ) -> Option<(f32, f32, Option<super::ItemRecord>)> {
        let info = self.inventory.catalog().info(item.registry_id())?;
        if item
            .food()
            .as_ref()
            .is_some_and(super::super::item_stats::rotten)
            || !species.trough_food.iter().any(|kind| {
                kind == "All"
                    || kind == &info.full_type
                    || Some(kind) == info.script.animal_feed_type.as_ref()
                    || Some(kind) == info.script.food.food_type.as_ref()
            })
        {
            return None;
        }
        let mut after = a.clone();
        let leftover = self.solid_animal_meal(&mut after, species, item).ok()?;
        Some((a.hunger - after.hunger, a.thirst - after.thirst, leftover))
    }

    // Vehicle food is selected in inventory order. Unlike the mapped trough,
    // the stock vehicle paths check food/feed type without a freshness gate.
    fn eat_trailer_food(
        &mut self,
        a: &mut Record,
        species: &Species,
        cargo: &mut [Option<super::ItemRecord>],
        meta: bool,
    ) {
        let limit = if meta { 50 } else { 1 };
        let trigger = if meta { 0.1 } else { species.hunger_trigger };
        for _ in 0..limit {
            if a.health <= 0. || a.hunger < trigger || (meta && species.juvenile) {
                break;
            }
            let Some(slot) = cargo.iter_mut().find(|slot| {
                let Some(item) = slot else { return false };
                let Some(info) = self.inventory.catalog().info(item.registry_id()) else { return false };
                let food = item.food().is_some();
                (food || info.script.kind == "drainable") && species.trough_food.iter().any(|kind| {
                    Some(kind) == info.script.animal_feed_type.as_ref()
                        || food && Some(kind) == info.script.food.food_type.as_ref()
                })
            }) else { break };
            let Some(item) = slot.as_ref() else { break };
            let Ok(left) = self.solid_animal_meal(a, species, item) else { break };
            *slot = left;
        }
    }

    pub(super) fn trailer_meals(
        &mut self,
        record: &mut Record,
        species: &Species,
        speed: super::needs::Speed,
        age: f64,
        nursing: bool,
    ) -> Option<Vec<ItemEdit>> {
        let super::Place::Trailer(durable) = record.place else { return None };
        let away = record.shelter_unloaded_at;
        if away.is_none() && record.hunger < species.hunger_trigger && record.updated.floor() == age.floor() {
            return None;
        }
        let container = self.trailer_food_container(durable)?;
        let items = self.inventory.items_in(&container).ok()?;
        if items.is_empty() { return None }
        let mut cargo: Vec<_> = items.iter().cloned().map(Some).collect();
        if let Some(left) = away {
            let hours = (age - left).floor().clamp(0., 168.) as u32;
            let updated = record.updated;
            for remaining in (0..hours).rev() {
                let hour = age.floor() - f64::from(remaining);
                record.updated = hour - 1.;
                self.hourly_needs(record, species, false, speed, hour, false);
                if record.health <= 0. { break }
                self.eat_trailer_food(record, species, &mut cargo, true);
                if self.predator_strikes(record, species, hour, 1) {
                    record.health = 0.;
                    break;
                }
            }
            record.updated = updated;
            record.shelter_unloaded_at = None;
        } else {
            self.tick_animal_needs(record, species, true, speed, age, false);
            if !nursing {
                self.eat_trailer_food(record, species, &mut cargo, false);
            }
        }
        Some(items.into_iter().zip(cargo).filter_map(|(old, insert)| {
            if insert.as_ref().is_some_and(|new| new.as_bytes() == old.as_bytes()) {
                return None;
            }
            Some(ItemEdit { container: container.clone(), remove: Some(old.id()), insert })
        }).collect())
    }

    fn solid_animal_meal(
        &mut self,
        a: &mut Record,
        species: &Species,
        item: &super::ItemRecord,
    ) -> Result<Option<super::ItemRecord>, &'static str> {
        Ok(if let Some(mut food) = item.food() {
            if eat(a, species, &mut food)? {
                None
            } else {
                Some(item.with_food(&food).ok_or("cannot save partial food")?)
            }
        } else {
            if !self
                .inventory
                .catalog()
                .info(item.registry_id())
                .is_some_and(|info| info.script.kind == "drainable")
            {
                return Err("unsupported animal feed");
            }
            let uses = item.base_fields().and_then(|b| b.uses).unwrap_or(1);
            let available = uses as f32 * 0.1;
            let take = if available <= a.hunger {
                a.hunger = (a.hunger - available - 0.1 * uses as f32).max(0.);
                uses
            } else {
                let take = (a.hunger / 0.1).round() as i32;
                a.hunger = 0.;
                take
            };
            if take >= uses {
                let info = self
                    .inventory
                    .catalog()
                    .info(item.registry_id())
                    .ok_or("unknown feed")?;
                if let Some(name) = &info.script.replace_on_deplete {
                    let module = info.full_type.split_once('.').map_or("Base", |v| v.0);
                    let name = if name.contains('.') {
                        name.clone()
                    } else {
                        format!("{module}.{name}")
                    };
                    let registry = self
                        .inventory
                        .catalog()
                        .lookup(&name)
                        .ok_or("unknown empty feed bag")?;
                    let id = self.inventory.allocate_container_id();
                    Some(
                        self.inventory
                            .build_item(registry, id)
                            .ok_or("cannot create empty feed bag")?,
                    )
                } else {
                    None
                }
            } else {
                Some(
                    self.inventory
                        .catalog()
                        .with_item_uses(item, uses - take)
                        .ok_or("cannot save feed")?,
                )
            }
        })
    }

    pub(super) fn hand_care(
        &mut self,
        actor: i16,
        id: i16,
        mut a: Record,
        species: &Species,
        source: ItemRef,
        water: bool,
    ) -> Result<(), &'static str> {
        let carried = if let super::Place::Item(item_id) = a.place {
            if self.get_carried_animal(actor) != Some(id) {
                return Err("animal is not in the caretaker's hands");
            }
            let bag = super::ContainerId::PlayerInventory { player: actor };
            let held = self
                .own_inventory_item(actor, &bag, item_id)
                .ok_or("carried animal missing")?;
            Some((bag, held))
        } else {
            None
        };
        let item = self
            .own_inventory_item(actor, &source.0, source.1)
            .ok_or("care item missing")?;
        let mut body = self
            .bodies
            .get(&actor)
            .cloned()
            .ok_or("missing caretaker")?;
        let mut command = None;
        let mut acceptance = None;
        let mut sync = None;
        let (insert, gain) = if water {
            let mut fluid = self
                .inventory_fluid(&item)
                .filter(|f| f.amount() > 0. && f.water_source())
                .ok_or("animal needs water")?;
            fluid
                .consume(fluid.amount().min(0.05))
                .ok_or("no water to transfer")?;
            a.thirst = (a.thirst - 0.05 * species.thirst_boost).max(0.);
            let next = fluid.write_item(&item).ok_or("cannot save water")?;
            let script = &self
                .inventory
                .catalog()
                .info(next.registry_id())
                .ok_or("unknown container")?
                .script;
            sync = Some(super::super::medical::consumption::fluid_item_update(
                actor, &source.0, &next, script, &fluid,
            ));
            (Some(next), 2)
        } else {
            let next = if let Some(mut fluid) = self.inventory_fluid(&item) {
                milk_meal(&mut a, species, &mut fluid, &mut self.craft_wear_rng)?;
                let updated = fluid.write_item(&item).ok_or("cannot save milk")?;
                let script = &self
                    .inventory
                    .catalog()
                    .info(updated.registry_id())
                    .ok_or("unknown milk container")?
                    .script;
                sync = Some(super::super::medical::consumption::fluid_item_update(
                    actor, &source.0, &updated, script, &fluid,
                ));
                Some(updated)
            } else if !self.animal_feed(&item) {
                return Err("food does not meet animal needs");
            } else {
                self.solid_animal_meal(&mut a, species, &item)?
            };
            let gain = 4 + self.craft_wear_rng.below(6);
            let skill = perk_level(body.condition.husbandry_xp, false);
            let points = self.craft_wear_rng.below(3) as f32 - 4. - skill as f32 / 5.;
            self.change_animal_stress(&mut a, points);
            let current = self
                .animals
                .acceptance
                .get(&(id, actor))
                .copied()
                .unwrap_or_else(|| self.craft_wear_rng.below(20000) as f32 / 1000.);
            acceptance = Some((current + 1. + self.craft_wear_rng.below(3) as f32).min(100.));
            command = Some(animal::hand_feed(
                id,
                actor,
                next.as_ref()
                    .filter(|v| v.id() == item.id())
                    .unwrap_or(&item),
            ));
            (next, gain)
        };
        let edit = ItemEdit {
            container: source.0,
            remove: Some(source.1),
            insert,
        };
        self.award_xp(actor, &mut body.condition, "Husbandry", gain as f32);
        let hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let mut next_hands = hands;
        if let Some(left) = edit.insert.as_ref() {
            if let Some(food) = left.food() {
                let script = &self
                    .inventory
                    .catalog()
                    .info(left.registry_id())
                    .ok_or("unknown food")?
                    .script;
                // ItemStats leaves getHungChange stale on the equipped instance.
                // Stock AnimalData.eatItem calls syncItemFields for a leftover.
                sync = left
                    .food_field_sync(
                        actor,
                        &edit.container,
                        script.condition_max,
                        script.weight,
                        food.hunger_change.unwrap_or_default(),
                        self.inventory.catalog().weight(left),
                    )
                    .map(|payload| (PacketType::SyncItemFields, payload));
            }
        }
        // Stock replaces the equipped feed bag with the newly created empty bag.
        let replacement = edit.insert.as_ref().map_or(-1, |v| v.id());
        if hands.0 == source.1 {
            next_hands.0 = replacement;
        }
        if hands.1 == source.1 {
            next_hands.1 = replacement;
        }
        let profile = self
            .profile_write_with_hands(actor, &body, next_hands)
            .ok_or("missing caretaker profile")?;
        let mut edits = vec![edit];
        if let Some((container, held)) = carried {
            // AnimalInventoryItem owns a separate serialized animal. Keep the
            // original item header, identity and genome across every sip.
            let updated = animal::with_carried_needs(&held, a.hunger, a.thirst)
                .ok_or("invalid animal item")?;
            edits.push(ItemEdit {
                container,
                remove: Some(held.id()),
                insert: Some(updated),
            });
        }
        self.commit_animal(id, a, &edits, vec![profile])?;
        let held = if edits.len() > 1 { edits.pop() } else { None };
        let xp = body.condition.player_xp(actor);
        self.bodies.insert(actor, body);
        if let Some(value) = acceptance {
            self.animals.acceptance.insert((id, actor), value);
        }
        if let Some((kind, payload)) = sync {
            self.push(Target::Player(actor), kind, payload);
        } else {
            self.publish_item_edits(actor, edits);
        }
        self.push(Target::Player(actor), PacketType::PlayerXp, xp);
        if let Some(held) = held {
            self.publish_item_edits(actor, vec![held]);
            self.send_equip(actor, Target::Near);
        }
        if hands != next_hands {
            self.set_hotbar_aware_hands(actor, next_hands);
            self.send_equip(actor, Target::Near);
        }
        self.sync_carry_change(actor);
        if let Some(payload) = command {
            for who in self.known_animal_recipients(id) {
                self.push(
                    Target::Player(who),
                    PacketType::AnimalCommand,
                    payload.clone(),
                );
            }
        }
        self.publish_animal(id, true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::with_hen;
    use super::*;

    #[test]
    fn milk_meals_use_breed_needs_and_stock_volume_bounds() {
        let species = super::super::populate_species(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets"),
        );
        let lamb = &species["lamb"];
        assert_eq!(lamb.breed_milk.as_deref(), Some("SheepMilk"));
        let mut game = with_hen();
        let mut a = game.animals.records[&1].clone();
        a.hunger = 0.47;
        a.thirst = 0.39;
        let rng = &mut game.craft_wear_rng;
        for (animal, kind) in [
            (lamb, "CowMilk"),
            (lamb, "Water"),
            (&species["ewe"], "SheepMilk"),
        ] {
            let mut f = FluidContainer::filled(1., "", kind, 0.8).unwrap();
            assert!(milk_meal(&mut a, animal, &mut f, rng).is_err());
            assert_eq!((a.hunger, a.thirst, f.amount()), (0.47, 0.39, 0.8));
        }
        let mut f = FluidContainer::filled(1., "", "SheepMilk", 0.8).unwrap();
        milk_meal(&mut a, lamb, &mut f, rng).unwrap();
        assert!((a.hunger - 0.07).abs() < 1e-6);
        assert_eq!(a.thirst, 0.);
        let remaining = f.amount();
        assert!((0.599999..=0.720001).contains(&remaining));
        milk_meal(&mut a, lamb, &mut f, rng).unwrap();
        assert_eq!(f.amount(), remaining);
        a.thirst = 0.1;
        milk_meal(&mut a, lamb, &mut f, rng).unwrap();
        assert_eq!(f.amount(), remaining);
        a.thirst = 0.41;
        let mut short = FluidContainer::filled(1., "", "AnimalMilk", 0.01).unwrap();
        milk_meal(&mut a, lamb, &mut short, rng).unwrap();
        assert_eq!(short.amount(), 0.);
        assert!((a.thirst - 0.21).abs() < 1e-6);
        assert_eq!(a.hunger, 0.);
    }

    fn care_game() -> Game {
        use super::super::AnimalRules;
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 39));
        game.load_animals(Some(&media), "", AnimalRules::default())
            .unwrap();
        for actor in [1, 2] {
            let name = format!("keeper{actor}");
            game.prepare_character(actor, &name, 0, &[], &[], &[])
                .unwrap();
            game.positions.insert(actor, (10.5, 10.5, 0.));
        }
        game
    }

    #[test]
    fn petting_event_grants_once_before_client_cancel_and_cools_down_across_keepers() {
        use super::super::{Job, Operation};
        let mut game = care_game();
        let mut hen = with_hen().animals.records[&1].clone();
        hen.stress = 0.8;
        game.animals.records.insert(1, hen);
        game.animals.acceptance.insert((1, 1), 98.);
        let mut job = Job {
            id: 1,
            target: None,
            operation: Operation::Pet,
            duration: 8000,
        };
        let original = job.clone();
        assert_eq!(job.first_delay(), Some(3000));
        assert_eq!(job.interval(), Some(5000));
        game.cancel_animal_action(&job);
        assert_eq!(game.bodies[&1].condition.husbandry_xp, 0.);
        assert!(game.advance_animal_action(1, &mut job).unwrap());
        let xp = game.bodies[&1].condition.husbandry_xp;
        assert!(xp > 0.);
        assert_eq!(game.animals.acceptance[&(1, 1)], 100.);
        let animal = &game.animals.records[&1];
        assert!(animal.stress < 0.8);
        let timer = animal.pet_timer;
        assert!((15000.0..25000.0).contains(&timer));
        let mut json = serde_json::to_value(animal).unwrap();
        assert_eq!(serde_json::from_value::<Record>(json.clone()).unwrap().pet_timer, timer);
        json.as_object_mut().unwrap().remove("pet_timer");
        assert_eq!(serde_json::from_value::<Record>(json).unwrap().pet_timer, 0.);
        game.cancel_animal_action(&job);
        game.finish_animal_action(1, job).unwrap();
        game.finish_animal_action(2, original.clone()).unwrap();
        assert_eq!(game.animals.records[&1].pet_timer, timer);
        assert_eq!(game.bodies[&1].condition.husbandry_xp, xp);
        assert_eq!(game.bodies[&2].condition.husbandry_xp, 0.);
        game.animals.records.get_mut(&1).unwrap().pet_timer = 0.;
        game.finish_animal_action(2, original).unwrap();
        assert!(game.bodies[&2].condition.husbandry_xp > 0.);
    }

    #[test]
    fn trailer_preserves_partial_tuft_and_rechecks_after_each_missed_hour() {
        let mut game = care_game();
        let hen = game.animals.species["hen"].clone();
        let mut a = with_hen().animals.records[&1].clone();
        let make = |name, id| {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            game.inventory.build_item(registry, id).unwrap()
        };
        let other = make("Base.EmptySandbag", 10);
        let hay = make("Base.HayTuft", 11);
        let reserve = make("Base.HayTuft", 12);
        let mut cargo = [Some(other.clone()), Some(hay), Some(reserve.clone())];
        a.hunger = 0.54;
        game.eat_trailer_food(&mut a, &hen, &mut cargo, false);
        assert_eq!(a.hunger, 0.);
        let first = cargo[1].as_ref().unwrap();
        assert_eq!(first.id(), 11);
        assert!((first.food().unwrap().hunger_change.unwrap() + 0.06).abs() < 1e-6);
        a.hunger = 0.0995;
        game.eat_trailer_food(&mut a, &hen, &mut cargo, true);
        assert_eq!(a.hunger, 0.0995);
        for _ in 0..2 {
            a.hunger += 0.00075;
            game.eat_trailer_food(&mut a, &hen, &mut cargo, true);
        }
        let left = cargo[1].as_ref().unwrap();
        assert_eq!(left.id(), 11);
        assert!((left.food().unwrap().hunger_change.unwrap() + 0.048861105).abs() < 1e-6);
        assert_eq!(a.hunger, 0.00075);
        assert_eq!(cargo[0].as_ref().unwrap(), &other);
        assert_eq!(cargo[2].as_ref().unwrap(), &reserve);
        a.hunger = 0.9;
        let mut juvenile = hen.clone();
        juvenile.juvenile = true;
        game.eat_trailer_food(&mut a, &juvenile, &mut cargo, true);
        assert_eq!(a.hunger, 0.9);
        game.eat_trailer_food(&mut a, &hen, &mut cargo, true);
        assert!(cargo[1].is_none());
        assert_eq!(a.hunger, 0.);
        assert_eq!(cargo[2].as_ref().unwrap().id(), reserve.id());
    }

    #[test]
    fn trough_portions_respect_diet_spoilage_and_retain_identity() {
        let mut game = care_game();
        let hen = game.animals.species["hen"].clone();
        assert_eq!(
            (hen.hunger_boost, hen.thirst_boost, hen.eat_distance),
            (9., 15., 1.)
        );
        let mut a = with_hen().animals.records[&1].clone();
        a.hunger = 0.54;
        a.thirst = 0.51;
        let make = |name| {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            game.inventory.build_item(registry, 400_122).unwrap()
        };
        let hay = make("Base.HayTuft");
        let grass = make("Base.GrassTuft");
        let feed = make("Base.AnimalFeedBag");
        let other = make("Base.EmptySandbag");
        let (h, t, left) = game.trough_meal(&a, &hen, &hay).unwrap();
        assert_eq!((h, t), (0.54, 0.));
        let left = left.unwrap();
        assert_eq!(left.id(), hay.id());
        assert!((left.food().unwrap().hunger_change.unwrap() + 0.06).abs() < 1e-6);
        let (h, _, left) = game.trough_meal(&a, &hen, &grass).unwrap();
        assert_eq!(h, 0.54);
        assert!(left.is_none());
        let (_, _, left) = game.trough_meal(&a, &hen, &feed).unwrap();
        assert_eq!(left.unwrap().base_fields().unwrap().uses, Some(95));
        assert!(game.trough_meal(&a, &hen, &other).is_none());
        let mut spoiled = hay.food().unwrap();
        spoiled.age = 10.;
        spoiled.off_age_max = Some(8);
        assert!(game
            .trough_meal(&a, &hen, &hay.with_food(&spoiled).unwrap())
            .is_none());
        let mut picky = hen;
        picky.trough_food = vec!["Grass".into()];
        // Both tufts are AnimalFeedType=Grass in the installed scripts.
        assert!(game.trough_meal(&a, &picky, &hay).is_some());
        assert!(game.trough_meal(&a, &picky, &grass).is_some());
        assert!(game.trough_meal(&a, &picky, &feed).is_none());
        picky.trough_food = vec!["Base.GrassTuft".into()];
        assert!(game.trough_meal(&a, &picky, &hay).is_none());
        assert!(game.trough_meal(&a, &picky, &grass).is_some());
    }

    #[test]
    fn concurrent_keepers_share_one_meal_but_each_gives_a_sip() {
        use super::super::{put_i32, put_utf, ContainerId, TimedRequest};
        let request = |bag: &ContainerId, id, water| {
            let mut arguments = vec![0, 0, 0, 2, 1];
            put_utf(&mut arguments, "animal");
            arguments.extend([17, 0, 1, 1]);
            put_utf(&mut arguments, if water { "item" } else { "food" });
            arguments.push(6);
            arguments.extend(bag.encode());
            put_i32(&mut arguments, id);
            TimedRequest {
                kind: if water {
                    "ISGiveWaterToAnimal"
                } else {
                    "ISFeedAnimalFromHand"
                }
                .into(),
                arguments,
                name: String::new(),
                object: None,
                equip: None,
                wear_item: None,
                lock: None,
                health: None,
            }
        };
        let mut game = care_game();
        let mut a = with_hen().animals.records[&1].clone();
        a.hunger = 0.54;
        a.thirst = 0.51;
        game.commit_animal(1, a, &[], vec![]).unwrap();
        let mut feeds = Vec::new();
        let mut drinks = Vec::new();
        let mut bags = Vec::new();
        for actor in [1, 2] {
            let bag = ContainerId::PlayerInventory { player: actor };
            let feed_id = 420000 + 2 * i32::from(actor);
            for (name, id) in [
                ("Base.AnimalFeedBag", feed_id),
                ("Base.WaterBottle", feed_id + 1),
            ] {
                let registry = game.inventory.catalog().lookup(name).unwrap();
                let item = game.inventory.build_item(registry, id).unwrap();
                game.inventory.insert_item(&bag, item).unwrap();
            }
            feeds.push((
                actor,
                game.prepare_animal_action(actor, &request(&bag, feed_id, false))
                    .unwrap(),
            ));
            drinks.push((
                actor,
                game.prepare_animal_action(actor, &request(&bag, feed_id + 1, true))
                    .unwrap(),
            ));
            bags.push((actor, bag, feed_id));
        }
        for (actor, job) in feeds {
            game.finish_animal_action(actor, job).unwrap();
            assert!(game.bodies[&actor].condition.husbandry_xp > 0.);
        }
        for (actor, mut job) in drinks.into_iter().rev() {
            let xp = game.bodies[&actor].condition.husbandry_xp;
            assert!(!game.advance_animal_action(actor, &mut job).unwrap());
            assert!(game.bodies[&actor].condition.husbandry_xp > xp);
        }
        let hen = &game.animals.records[&1];
        assert_eq!((hen.hunger, hen.thirst), (0., 0.));
        for (actor, bag, id) in bags {
            assert!(game
                .prepare_animal_action(actor, &request(&bag, id, false))
                .is_err());
            assert!(game
                .prepare_animal_action(actor, &request(&bag, id + 1, true))
                .is_err());
            let feed = game.own_inventory_item(actor, &bag, id).unwrap();
            assert_eq!(
                feed.base_fields().unwrap().uses,
                Some(if actor == 1 { 95 } else { 100 })
            );
            let bottle = game.own_inventory_item(actor, &bag, id + 1).unwrap();
            assert!((game.inventory_fluid(&bottle).unwrap().amount() - 0.95).abs() < 1e-6);
        }
    }

    #[test]
    fn depleted_feed_replaces_only_the_equipped_bag_once() {
        use super::super::{ContainerId, Job, Operation, Place};
        let mut game = care_game();
        let bag = ContainerId::PlayerInventory { player: 1 };
        let empty = game
            .inventory
            .catalog()
            .lookup("Base.EmptySandbag")
            .unwrap();
        for (index, hunger) in [0.54, 0.5, 0.47].into_iter().enumerate() {
            let mut a = with_hen().animals.records[&1].clone();
            a.hunger = hunger;
            game.commit_animal(1, a, &[], vec![]).unwrap();
            let id = 410001 + index as i32;
            let feed = game.inventory.catalog().lookup("Base.GrassBag").unwrap();
            let item = game.inventory.build_item(feed, id).unwrap();
            game.inventory.insert_item(&bag, item).unwrap();
            game.hands.insert(1, (id, -1));
            let job = Job {
                id: 1,
                target: Some(("hen".into(), Place::Ground)),
                operation: Operation::Feed(ItemRef(bag.clone(), id)),
                duration: 3000,
            };
            game.finish_animal_action(1, job.clone()).unwrap();
            assert_eq!(game.animals.records[&1].hunger, 0.);
            let (new, off) = game.hands[&1];
            assert_ne!(new, id);
            assert_eq!(off, -1);
            assert_eq!(
                game.own_inventory_item(1, &bag, new).unwrap().registry_id(),
                empty
            );
            assert!(game.own_inventory_item(1, &bag, id).is_none());
            let xp = game.bodies[&1].condition.husbandry_xp;
            assert!(game.finish_animal_action(1, job).is_err());
            assert_eq!(game.bodies[&1].condition.husbandry_xp, xp);
            assert_eq!(
                game.inventory
                    .items_in(&bag)
                    .unwrap()
                    .iter()
                    .filter(|v| v.registry_id() == empty)
                    .count(),
                index + 1
            );
        }
    }

    #[test]
    fn held_care_preserves_item_and_both_hands_and_rejects_another_keeper() {
        use super::super::{ContainerId, Job, Operation, Place};
        let mut game = care_game();
        let mut a = with_hen().animals.records[&1].clone();
        a.hunger = 0.54;
        a.thirst = 0.51;
        game.commit_animal(1, a, &[], vec![]).unwrap();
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
        let Place::Item(held) = game.animals.records[&1].place else {
            panic!()
        };
        let bag = ContainerId::PlayerInventory { player: 1 };
        let before = game.own_inventory_item(1, &bag, held).unwrap();
        let feed = game
            .inventory
            .catalog()
            .lookup("Base.AnimalFeedBag")
            .unwrap();
        let feed = game.inventory.build_item(feed, 400001).unwrap();
        game.inventory.insert_item(&bag, feed).unwrap();
        let job = Job {
            id: 1,
            target: Some(("hen".into(), Place::Item(held))),
            operation: Operation::Feed(ItemRef(bag.clone(), 400001)),
            duration: 3000,
        };
        assert!(game.finish_animal_action(2, job.clone()).is_err());
        assert_eq!(game.animals.records[&1].hunger, 0.54);
        game.finish_animal_action(1, job).unwrap();
        assert_eq!(game.hands[&1], (held, held));
        let current = game.own_inventory_item(1, &bag, held).unwrap();
        assert_eq!(current.id(), before.id());
        let start = current.tail_offset().unwrap() + 32;
        let stat = |index: usize| {
            f32::from_be_bytes(
                current.as_bytes()[start + 4 * index..start + 4 * index + 4]
                    .try_into()
                    .unwrap(),
            )
        };
        assert_eq!(stat(nec_proto::health::HUNGER), 0.);
        assert_eq!(stat(nec_proto::health::THIRST), 0.51);
        assert_eq!(
            game.own_inventory_item(1, &bag, 400001)
                .unwrap()
                .base_fields()
                .unwrap()
                .uses,
            Some(95)
        );
    }

    #[test]
    fn trailer_food_rechecks_gate_and_clears_only_the_consumed_grip() {
        use super::super::{AnimalRules, ContainerId, Job, Operation, Place};
        use crate::game::VehicleRules;
        use nec_persist::{Key, MemoryStore, StoreWrite};
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 42));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_animals(Some(&media), &data.game_map, AnimalRules::default())
            .unwrap();
        let row = serde_json::json!({"durable":99,"spawn":"","script":"Base.Trailer_Livestock","position":[10642.,9458.,0.],
            "quaternion":[0.,0.,0.,1.],"skin":0,"condition":[100,100],"key_id":0,"ignition":null,"hotwired":false,"alarms":false,
            "headlights":false,"lightbar":0,"siren":0,"parts":{},"towing":null,"moved":false});
        game.inventory
            .store_mut()
            .commit(&[StoreWrite::put(
                Key::Meta("m8:vehicle:99".into()),
                serde_json::to_vec(&row).unwrap(),
            )])
            .unwrap();
        game.set_vehicle_content(
            data.vehicles.clone(),
            VehicleRules::default().overlay("CarSpawnRate = 1"),
        )
        .unwrap();
        game.prepare_character(1, "keeper", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10642., 9458., 0.));
        let chunk = super::super::animal_chunk_at(10642, 9458);
        game.vehicle_chunk(1, chunk.0, chunk.1);
        game.tick_vehicles();
        let mut a = Record::newborn(1, "ewe".into(), (10642, 9458, 0), 0.);
        a.place = Place::Trailer(99);
        a.hunger = 0.54;
        game.commit_animal(1, a, &[], vec![]).unwrap();
        let bag = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.HayTuft").unwrap();
        for id in [400001, 400002] {
            let hay = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&bag, hay).unwrap();
        }
        let job = |id| Job {
            id: 1,
            target: Some(("ewe".to_owned(), Place::Trailer(99))),
            operation: Operation::Feed(ItemRef(bag.clone(), id)),
            duration: 3000,
        };
        game.hands.insert(1, (400001, -1));
        assert!(game.finish_animal_action(1, job(400001)).is_err());
        assert_eq!(game.animals.records[&1].hunger, 0.54);
        game.positions.insert(1, (10641.5, 9455.5, 0.));
        game.finish_animal_action(1, job(400001)).unwrap();
        assert_eq!(game.hands[&1], (-1, -1));
        assert!(game.own_inventory_item(1, &bag, 400001).is_none());
        game.outbox.clear();
        game.hands.insert(1, (400002, -1));
        game.finish_animal_action(1, job(400002)).unwrap();
        assert_eq!(game.hands[&1], (400002, -1));
        assert!(game
            .outbox
            .iter()
            .any(|msg| msg.kind == PacketType::SyncItemFields && msg.target == Target::Player(1)));
        assert_eq!(game.animals.records[&1].hunger, 0.);
        let remaining = game
            .own_inventory_item(1, &bag, 400002)
            .unwrap()
            .food()
            .unwrap();
        assert!((remaining.hunger_change.unwrap() + 0.06).abs() < 1e-6);
    }

    #[test]
    fn short_water_source_still_applies_one_species_dose_and_awards_xp_once() {
        use crate::game::animals::ContainerId;
        use nec_proto::item::ItemRecord;
        let mut game = with_hen();
        let mut species = game.animals.species["hen"].clone();
        species.thirst_boost = 5.;
        let mut a = game.animals.records[&1].clone();
        a.thirst = 0.51;
        let bag = ContainerId::PlayerInventory { player: 1 };
        let bottle = FluidContainer::filled(1., "", "Water", 0.01)
            .unwrap()
            .write_item(&ItemRecord::fresh(3, 400_010))
            .unwrap();
        game.inventory.insert_item(&bag, bottle).unwrap();
        game.hand_care(1, 1, a, &species, ItemRef(bag.clone(), 400_010), true)
            .unwrap();
        let after = game.animals.records[&1].clone();
        assert!((after.thirst - 0.26).abs() < 1e-6);
        let xp = game.bodies[&1].condition.husbandry_xp;
        assert!(xp > 0.);
        assert!(game
            .hand_care(1, 1, after, &species, ItemRef(bag, 400_010), true)
            .is_err());
        assert_eq!(game.bodies[&1].condition.husbandry_xp, xp);
        assert!((game.animals.records[&1].thirst - 0.26).abs() < 1e-6);
    }

    #[test]
    fn ewe_consumes_one_tuft_and_preserves_a_partial_second() {
        let game = with_hen();
        let mut species = game.animals.species["hen"].clone();
        species.hunger_boost = 3.;
        species.thirst_boost = 5.;
        let mut a = game.animals.records[&1].clone();
        a.hunger = 0.54;
        a.thirst = 0.51;
        let mut hay = FoodTail {
            hunger_change: Some(-0.12),
            base_hunger: Some(-0.12),
            ..Default::default()
        };
        assert!(eat(&mut a, &species, &mut hay).unwrap());
        assert!((a.hunger - 0.18).abs() < 1e-6);
        assert!(!eat(&mut a, &species, &mut hay).unwrap());
        assert_eq!(a.hunger, 0.);
        assert!((hay.hunger_change.unwrap() + 0.06).abs() < 1e-6);
        assert_eq!(hay.base_hunger, Some(-0.12));
        // A second keeper who already started still completes without taking hay.
        let previous = hay.hunger_change;
        assert!(!eat(&mut a, &species, &mut hay).unwrap());
        assert_eq!(hay.hunger_change, previous);
        assert_eq!(a.hunger, 0.);
        a.hunger = 0.17;
        assert!(eat(&mut a, &species, &mut hay).unwrap());
        assert_eq!(a.thirst, 0.51);
    }

    #[test]
    fn partial_moist_food_scales_thirst_and_leaves_the_unused_amount() {
        let game = with_hen();
        let mut species = game.animals.species["hen"].clone();
        species.hunger_boost = 3.;
        species.thirst_boost = 5.;
        let mut a = game.animals.records[&1].clone();
        a.hunger = 0.15;
        a.thirst = 0.05;
        let mut food = FoodTail {
            hunger_change: Some(-0.12),
            thirst_change: Some(-0.03),
            ..Default::default()
        };
        assert!(!eat(&mut a, &species, &mut food).unwrap());
        assert_eq!(a.thirst, 0.);
        assert!((food.thirst_change.unwrap() + 0.02).abs() < 1e-6);
    }
}
