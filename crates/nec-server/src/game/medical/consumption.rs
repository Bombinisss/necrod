use crate::game::item_stats::{
    effective_endurance, effective_infection_power, effective_mood, effective_sickness, rotten,
    stale,
};
use super::{refused, Game, HealthAction, ItemEdit, ItemRecord, Job, Reject, Target};
use nec_game::{
    condition::{has_trait, random_unit},
    inventory::{ItemCatalog, ItemInfo},
    loot::Rng,
    scripts::FoodScript,
};
use nec_proto::{
    classes::FoodTail,
    fluid::FluidContainer,
    health::{
        Condition, BOREDOM, ENDURANCE, FATIGUE, FOOD_SICKNESS, HUNGER, INTOXICATION, PAIN, POISON,
        NICOTINE_WITHDRAWAL, NICOTINE_WITHDRAWAL_MAX, STRESS, THIRST, UNHAPPINESS,
    },
    inventory::ContainerId,
    timed_action::{ItemRef, NetTimedAction},
    PacketType,
};

const DRINK_STEP_MS: u64 = 100;
const SMOKING_RELAUNCH_MS: u64 = 5_000;

pub(in crate::game) struct SmokingRelaunch {
    item: ItemRef,
    action: HealthAction,
    portion: f32,
    cancelled_id: i8,
    expires_ms: u64,
    stage: SmokingRelaunchStage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SmokingRelaunchStage {
    Cancelled,
    TogglingDoor(i8),
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DrinkProgress {
    started_ms: u64,
    next_ms: u64,
    initial: f32,
    consumed: f32,
}

impl DrinkProgress {
    fn completion_progress(self, now: u64, duration: i64) -> f32 {
        // Stock dispatches a due drinkFluid event before complete() on the
        // same frame. Action.getProgress is unbounded and updateEat(1)
        // cannot put an overshot sip back into the container.
        if now < self.next_ms || duration <= 0 {
            return 1.0;
        }
        (now.saturating_sub(self.started_ms) as f32 / duration as f32).max(1.0)
    }
}

impl Game {
    // Stock UseAndSync keeps the original object for a partially used
    // drainable. Replacing it clears the hand and reorders duplicate items.
    pub(in crate::game) fn publish_consumed_items(
        &mut self,
        actor: i16,
        edits: impl IntoIterator<Item = ItemEdit>,
    ) {
        for edit in edits {
            if let Some(item) = edit.insert.as_ref().filter(|i| Some(i.id()) == edit.remove) {
                if let Some(info) = self.inventory.catalog().info(item.registry_id()) {
                    let stats = item_stats(&edit.container, item, &info.script);
                    self.push(Target::Player(actor), PacketType::ItemStats, stats);
                    continue;
                }
            }
            self.publish_item_edits(actor, vec![edit]);
        }
    }

    pub(in crate::game) fn remember_interrupted_smoking(&mut self, actor: i16, id: i8, job: &Job) {
        let Some(item) = &job.item else { return };
        if !matches!(job.action, HealthAction::Eat | HealthAction::Pills) {
            return;
        }
        let Ok((_, info)) = self.treatment_item(job) else { return };
        if info.script.food.consumes_nicotine && !info.script.food.ignition_sources.is_empty() {
            self.smoking_relaunch.insert(actor, SmokingRelaunch {
                item: item.clone(),
                action: job.action,
                portion: job.portion,
                cancelled_id: id,
                expires_ms: self.now_ms().saturating_add(SMOKING_RELAUNCH_MS),
                stage: SmokingRelaunchStage::Cancelled,
            });
        }
    }

    pub(in crate::game) fn track_smoking_relaunch(&mut self, actor: i16, id: i8, kind: &str) {
        let Some(resume) = self.smoking_relaunch.get_mut(&actor) else { return };
        use SmokingRelaunchStage::{Cancelled, Ready, TogglingDoor};
        match (resume.stage, kind) {
            (Cancelled, "ISOpenCloseDoor") if id != resume.cancelled_id => {
                resume.stage = TogglingDoor(id);
            }
            (TogglingDoor(door_id), "ISOpenCloseDoor") if door_id == id => {}
            (Ready, "ISEatFoodAction" | "ISTakePillAction") => {}
            _ => {
                self.smoking_relaunch.remove(&actor);
            }
        }
    }

    pub(in crate::game) fn complete_smoking_door_toggle(&mut self, actor: i16, id: i8, at: (i32, i32, i32)) {
        let Some(&(x, y, z)) = self.positions.get(&actor) else { return };
        let (x, y, z) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        if z == at.2 && x.abs_diff(at.0) <= 1 && y.abs_diff(at.1) <= 1 {
            if let Some(relaunch) = self.smoking_relaunch.get_mut(&actor) {
                if relaunch.stage == SmokingRelaunchStage::TogglingDoor(id) {
                    relaunch.stage = SmokingRelaunchStage::Ready;
                }
            }
        }
    }

    pub(in crate::game) fn start_tobacco_ignition(
        &mut self,
        actor: i16,
        action_id: i8,
        job: &Job,
    ) -> Result<Option<i64>, &'static str> {
        if !matches!(job.action, HealthAction::Eat | HealthAction::Pills) {
            return Ok(None);
        }
        let relaunch = self.smoking_relaunch.remove(&actor);
        let (_, info) = self.treatment_item(job).map_err(|_| "missing consumable")?;
        let food = &info.script.food;
        if !food.consumes_nicotine || food.ignition_sources.is_empty() {
            return Ok(None);
        }
        for action in &self.timed {
            if action.online_id == actor {
                if let super::Effect::Health(pending) = &action.effect {
                    if pending.item == job.item && pending.action == job.action {
                        if action.id == action_id && pending.portion == job.portion {
                            return Ok(Some(pending.duration));
                        }
                        return Err("this tobacco already has a smoking action in progress");
                    }
                }
            }
        }
        // Stock sends the same item and portion with a fresh action ID after the
        // door completes. The flag that skips the lighter charge stays on the client.
        if relaunch.is_some_and(|resume| {
            resume.stage == SmokingRelaunchStage::Ready
                && resume.expires_ms >= self.now_ms()
                && resume.cancelled_id != action_id
                && job.item.as_ref() == Some(&resume.item)
                && job.action == resume.action
                && job.portion == resume.portion
        }) {
            return Ok(None);
        }
        if self.vehicle_lighter_available(actor)
            || self.smoking_fire_available(actor)
            || self.smoking_stove_available(actor)
        {
            return Ok(None);
        }

        let root = ContainerId::PlayerInventory { player: actor };
        let items = self.inventory.items_in(&root).map_err(|_| "missing player inventory")?;
        let catalog = self.inventory.catalog();
        let module = info.full_type.split_once('.').map_or("Base", |(module, _)| module);
        let (source, record, uses) = food.ignition_sources.iter().find_map(|name| {
            let registry = if name.contains('.') {
                catalog.lookup(name)
            } else {
                catalog.lookup(&format!("{module}.{name}"))
            }?;
            find_tobacco_igniter(actor, registry, &root, &items)
        }).ok_or("smoking requires an available ignition source")?;
        let updated = catalog.with_item_uses(&record, uses - 1).ok_or("invalid ignition source")?;
        self.inventory.apply_item_edits(&[edited(source, updated)], Vec::new())
            .map_err(|_| "could not spend an ignition charge")?;
        // Stock applies the same setUsedDelta on the client when the action starts.
        // Sending an item update before Accept would spend the charge twice there.
        self.sync_carry_change(actor);
        Ok(None)
    }

    pub(in crate::game) fn inventory_fluid(&self, item: &ItemRecord) -> Option<FluidContainer> {
        let script = &self.inventory.catalog().info(item.registry_id())?.script;
        item_fluid(item, script)
    }

    pub(super) fn begin_drink(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<DrinkProgress, &'static str> {
        let ref_item = job.item.as_ref().ok_or("the drink has no item")?;
        if self.timed.iter().any(|action| {
            action.online_id == actor
                && matches!(&action.effect, super::Effect::Health(other)
                if other.drink.is_some() && other.item.as_ref() == Some(ref_item))
        }) {
            return Err("a drink from this item is already in progress");
        }
        let record = self
            .lookup_medical_item(ref_item)
            .ok_or("the drink is no longer owned")?;
        let item = self
            .inventory
            .catalog()
            .info(record.registry_id())
            .ok_or("unknown drink")?;
        let fluid = item_fluid(&record, &item.script).ok_or("the drink has no fluid")?;
        let started_ms = self.now_ms();
        Ok(DrinkProgress {
            started_ms,
            next_ms: started_ms + DRINK_STEP_MS,
            initial: fluid.amount(),
            consumed: 0.0,
        })
    }

    pub(in crate::game) fn tick_drink_actions(&mut self, now: u64) {
        let mut index = 0;
        while index < self.timed.len() {
            let action = &self.timed[index];
            let super::Effect::Health(job) = &action.effect else {
                index += 1;
                continue;
            };
            let Some(drink) = job.drink else {
                index += 1;
                continue;
            };
            if now < drink.next_ms || now >= action.due_ms {
                index += 1;
                continue;
            }
            let actor = action.online_id;
            let job = job.clone();
            let elapsed = now.saturating_sub(drink.started_ms);
            let fraction = (elapsed as f32 / job.duration.max(1) as f32).clamp(0.0, 1.0);
            match self.advance_drink(actor, &job, fraction) {
                Ok(consumed) => {
                    let super::Effect::Health(job) = &mut self.timed[index].effect else {
                        unreachable!()
                    };
                    job.drink = Some(DrinkProgress {
                        consumed,
                        next_ms: now + DRINK_STEP_MS,
                        ..drink
                    });
                    index += 1;
                }
                Err(error) => {
                    let action = self.timed.remove(index);
                    eprintln!("m6: drink action {} stopped: {error:?}", action.id);
                    self.push(
                        Target::Player(actor),
                        PacketType::NetTimedAction,
                        NetTimedAction::reject(action.id, actor).encode(),
                    );
                }
            }
        }
    }

    fn advance_drink(&mut self, actor: i16, job: &Job, progress: f32) -> Result<f32, Reject> {
        let drink = job
            .drink
            .ok_or_else(|| refused("a drink must have started"))?;
        let goal = drink.initial * job.portion * progress;
        let amount = goal - drink.consumed;
        if amount <= 0.0 {
            return Ok(drink.consumed);
        }
        if !self.medical_range(actor, actor) {
            return Err(refused("the drink owner is no longer active"));
        }
        let (reference, info) = self.treatment_item(job)?;
        let record = self
            .lookup_medical_item(&reference)
            .ok_or_else(|| refused("the drink is no longer owned"))?;
        let fluid =
            item_fluid(&record, &info.script).ok_or_else(|| refused("invalid drink state"))?;
        if (fluid.amount() - (drink.initial - drink.consumed)).abs() > 0.0001 {
            return Err(refused("the vessel contents changed during the drink"));
        }
        let amount = amount.min(fluid.amount());
        self.consume_drink(actor, reference, record, fluid, amount, false)?;
        Ok(drink.consumed + amount)
    }

    // IsoGameCharacter.autoDrink checks one root item per simulation update.
    // The preference travels in NetworkPlayerVariables, including changes made
    // through the bottle context menu while connected.
    pub(in crate::game) fn auto_drink(&mut self, actor: i16, flags: i16) -> Result<(), Reject> {
        use nec_proto::zombie::PlayerPosition;
        const AUTO_DRINK: i16 = 1 << 14;
        const CHARGING_OR_GRAPPLING: i16 = (1 << 5) | (1 << 6) | (1 << 12) | (1 << 13);
        let Some(body) = self.bodies.get(&actor) else { return Ok(()) };
        let thirst = body.condition.stats[THIRST];
        if thirst <= 0.1
            || flags & AUTO_DRINK == 0
            || flags & (PlayerPosition::ASLEEP | PlayerPosition::ON_FLOOR | CHARGING_OR_GRAPPLING) != 0
            || self.active_climbs.contains_key(&actor)
            || self.player_aiming_since.contains_key(&actor)
            || self.delayed_exits.contains_key(&actor)
            || !self.medical_range(actor, actor)
        {
            return Ok(());
        }
        let catalog = self.inventory.catalog();
        let source = self.inventory.loaded_player_items(actor).iter().find_map(|record| {
            let script = &catalog.info(record.registry_id())?.script;
            let fluid = item_fluid(record, script)?;
            if fluid.amount() < 0.12 || !fluid.ingredients().all(|(name, _)| {
                let Some(name) = name else { return false };
                catalog.fluid_properties(name).map_or_else(
                    || matches!(name, "Water" | "CarbonatedWater"),
                    |p| p.categories.iter().any(|c| c == "Water")
                        && (!p.hazardous || !self.sandbox.enable_tainted_water_text),
                )
            }) {
                return None;
            }
            Some((record.clone(), fluid))
        });
        let Some((record, fluid)) = source else { return Ok(()) };
        let reference = ItemRef {
            container: ContainerId::PlayerInventory { player: actor },
            id: record.id(),
        };
        let amount = (thirst * 2.0).min(fluid.amount());
        self.consume_drink(actor, reference, record, fluid, amount, true)
    }

    fn consume_drink(
        &mut self,
        actor: i16,
        reference: ItemRef,
        record: ItemRecord,
        mut fluid: FluidContainer,
        amount: f32,
        automatic: bool,
    ) -> Result<(), Reject> {
        let mut body = self.bodies[&actor].clone();
        let catalog = self.inventory.catalog();
        let mut dose = DrinkDose::default();
        let mut tainted_volume = 0.0;
        for (name, volume) in fluid.ingredients() {
            let name = name.ok_or_else(|| refused("unknown drink ingredient"))?;
            let fraction = volume / fluid.amount() * amount;
            match catalog.fluid_properties(name) {
                Some(properties) if drink_ingredient(name, properties) => {
                    dose.add(&properties.food, properties.alcohol, fraction);
                    if name == "TaintedWater" {
                        tainted_volume += fraction;
                    }
                }
                _ if matches!(name, "Water" | "CarbonatedWater") => {
                    dose.thirst -= 0.5 * fraction;
                }
                _ => return Err(refused("unsupported drink ingredient")),
            }
        }
        dose.apply(&mut body.condition);
        let poison = tainted_water_poison(&body.condition, tainted_volume);
        add_stat(&mut body.condition, POISON, poison, 100.0);
        fluid
            .consume(amount)
            .ok_or_else(|| refused("invalid amount to drink"))?;
        let updated = fluid
            .write_item(&record)
            .ok_or_else(|| refused("could not update the drink"))?;
        let info = catalog.info(record.registry_id()).ok_or_else(|| refused("unknown drink"))?;
        let (kind, update) =
            fluid_item_update(actor, &reference.container, &updated, &info.script, &fluid);
        let write = self.profile_write(actor, &body).ok_or_else(|| refused("missing drink owner"))?;
        self.inventory.apply_item_edits(&[edited(reference, updated)], vec![write])?;
        if automatic {
            // DrinkFluid sends this subset before SyncItemFields to the owner only.
            let fields = [BOREDOM, ENDURANCE, FATIGUE, HUNGER, INTOXICATION, STRESS, THIRST];
            let mask = fields.iter().fold(0i32, |bits, i| bits | (1 << i));
            let mut stats = actor.to_be_bytes().to_vec();
            stats.extend(mask.to_be_bytes());
            for i in fields {
                stats.extend(body.condition.stats[i].to_be_bytes());
            }
            self.push(Target::Player(actor), PacketType::SyncPlayerStats, stats);
        }
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), kind, update);
        self.sync_carry_change(actor);
        Ok(())
    }

    pub(super) fn consumption_duration(&mut self, job: &Job) -> i64 {
        let item = job
            .item
            .as_ref()
            .and_then(|reference| self.lookup_medical_item(reference));
        let script = item
            .as_ref()
            .and_then(|record| self.inventory.catalog().info(record.registry_id()))
            .map(|info| &info.script);
        match job.action {
            HealthAction::Pills => script
                .and_then(|data| data.eat_time)
                .filter(|&time| time > 0)
                .unwrap_or(165),
            HealthAction::Drink if script.is_some_and(|data| data.eat_type == "popcan") => 160,
            HealthAction::Drink => {
                let hunger = item
                    .as_ref()
                    .zip(script)
                    .and_then(|(item, script)| item_fluid(item, script))
                    .map_or(0.0, |fluid| {
                        fluid
                            .ingredients()
                            .filter_map(|(name, volume)| {
                                let properties =
                                    self.inventory.catalog().fluid_properties(name?)?;
                                Some(properties.food.hunger_change * volume)
                            })
                            .sum::<f32>()
                            .abs()
                            * job.portion
                    });
                if hunger <= f32::EPSILON {
                    460
                } else {
                    232 * (1 + i64::from(hunger >= 30.0) + i64::from(hunger >= 80.0))
                }
            }
            _ => {
                if let Some(duration) = script
                    .filter(|data| data.food.consumes_nicotine)
                    .and_then(|data| data.eat_time)
                    .filter(|&time| time > 0)
                {
                    return duration;
                }
                let hunger = item.and_then(|record| record.food()).map_or(0.0, |food| {
                    food.base_hunger.or(food.hunger_change).unwrap_or(0.0).abs()
                        * job.portion
                        * 100.0
                });
                232 * (1 + i64::from(hunger >= 30.0) + i64::from(hunger >= 80.0))
            }
        }
    }

    pub(super) fn check_consumption(&mut self, job: &Job) -> Result<(), &'static str> {
        if !(job.portion.is_finite() && 0.0 < job.portion && job.portion <= 1.0) {
            return Err("invalid consumption portion");
        }
        let item = job.item.as_ref().ok_or("consumption requires an item")?;
        let record = self
            .lookup_medical_item(item)
            .ok_or("the item is no longer owned")?;
        let info = self
            .inventory
            .catalog()
            .info(record.registry_id())
            .ok_or("unknown consumable")?;
        let valid = match job.action {
            HealthAction::Eat => info.script.kind == "food" && record.food().is_some(),
            HealthAction::Drink => item_fluid(&record, &info.script)
                .is_some_and(|fluid| drinkable(self.inventory.catalog(), &fluid)),
            HealthAction::Pills => pill(&info.full_type).is_some()
                || (info.script.kind == "drainable"
                    && info.script.food.consumes_nicotine
                    && record.base_fields().and_then(|fields| fields.uses).unwrap_or(1) > 0),
            _ => false,
        };
        if !valid {
            return Err("the item cannot perform this action");
        }
        Ok(())
    }

    pub(super) fn finish_consumption(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        if job.action == HealthAction::Drink {
            let progress = job.drink.map_or(1.0, |drink| {
                drink.completion_progress(self.now_ms(), job.duration)
            });
            self.advance_drink(actor, &job, progress)?;
            self.send_condition(actor);
            return Ok(());
        }
        let (reference, info) = self.treatment_item(&job)?;
        let mut record = self
            .lookup_medical_item(&reference)
            .ok_or_else(|| refused("consumption item disappeared"))?;
        if job.action == HealthAction::Eat {
            self.sample_carried_food_clock();
            self.inventory
                .preview_carried_food(&reference.container, &mut record)?;
        }
        let mut body = self.bodies[&actor].clone();
        let mut food_packet = None;
        let mut food_weight_sync = None;
        let mut rng = self.bite_rng.clone();
        let mut cough = false;
        let edit = match job.action {
            HealthAction::Eat => {
                let mut food = record
                    .food()
                    .ok_or_else(|| refused("unknown food record encoding"))?;
                let consumed = food_portion(&food, job.portion);
                apply_food(&mut body.condition, &food, &info, consumed, &mut rng);
                if info.script.food.consumes_nicotine {
                    cough = consume_nicotine(
                        &mut body.condition,
                        &info.script.food,
                        effective_mood(&food, &info).0,
                        effective_sickness(&food),
                        consumed,
                        &mut rng,
                    );
                }
                if let Some(power) = self.inventory.item_infection_power(record.id()) {
                    let power = effective_infection_power(&food, power);
                    if power > 0.0 {
                        body.condition.reduce_infection_power = power;
                    }
                }
                let mut payload = actor.to_be_bytes().to_vec();
                payload.extend(consumed.to_be_bytes());
                body.condition.write_nutrition(&mut payload);
                payload.extend((record.as_bytes().len() as i32).to_be_bytes());
                payload.extend(record.as_bytes());
                food_packet = Some(payload);
                if consumed == 1.0 {
                    self.use_medical_item(reference)?
                } else {
                    scale_food_remainder(&mut food, 1.0 - consumed);
                    if info.script.replace_on_use.is_none() {
                        if let Some(actual) = record.base_fields().and_then(|fields| fields.weight) {
                            // Stock reduces getWeight by the requested fraction, before its
                            // adjustment for the food's remaining hunger.
                            let before = self
                                .inventory
                                .item_runtime_weight(record.id())
                                .unwrap_or(actual);
                            let raw = (before - job.portion * before).max(0.0);
                            food_weight_sync = Some((raw, actual, food.hunger_change.unwrap_or(0.0)));
                        }
                    }
                    edited(
                        reference,
                        record
                            .with_food(&food)
                            .ok_or_else(|| refused("could not update food"))?,
                    )
                }
            }
            HealthAction::Pills => {
                take_pill(&mut body.condition, &info.full_type, &info.script.food);
                if info.script.food.consumes_nicotine {
                    let stress = info.script.food.stress_change / 100.0;
                    add_stat(&mut body.condition, STRESS, stress, 1.0);
                    cough = consume_nicotine(
                        &mut body.condition,
                        &info.script.food,
                        stress,
                        info.script.food.food_sickness_change,
                        1.0,
                        &mut rng,
                    );
                }
                self.use_medical_item(reference)?
            }
            _ => return Err(refused("unsupported consumption action")),
        };
        let hands = self.hands_after_edits(actor, std::slice::from_ref(&edit));
        let mut writes: Vec<_> = self
            .profile_write_with_hands(actor, &body, hands)
            .into_iter()
            .collect();
        if job.action == HealthAction::Eat {
            writes.push(self.world_age_write());
        }
        let edit = self
            .inventory
            .commit_item_edits(&[edit], writes)?
            .pop()
            .expect("one committed consumption edit");
        self.bite_rng = rng;
        self.bodies.insert(actor, body);
        if let Some(payload) = food_packet {
            if edit.insert.as_ref().is_none_or(|item| item.id() != record.id()) {
                self.inventory.set_item_infection_power(record.id(), None);
            }
            self.push(Target::Player(actor), PacketType::EatFood, payload);
        }
        if let Some(item) = &edit.insert {
            if job.action == HealthAction::Pills && edit.remove == Some(item.id()) {
                self.push(
                    Target::Player(actor),
                    PacketType::ItemStats,
                    item_stats(
                        &edit.container,
                        item,
                        &info.script,
                    ),
                );
            } else {
                let fields = food_weight_sync.and_then(|(raw, actual, hunger)| {
                    self.inventory.set_item_runtime_weight(item.id(), raw);
                    item.with_custom_weight(raw)?.food_field_sync(
                        actor,
                        &edit.container,
                        info.script.condition_max,
                        info.script.weight,
                        hunger,
                        actual,
                    )
                });
                self.send_medical_edits(actor, vec![edit]);
                if let Some(fields) = fields {
                    self.push(Target::Player(actor), PacketType::SyncItemFields, fields);
                }
            }
        } else {
            self.send_medical_edits(actor, vec![edit]);
        }
        self.publish_edited_hands(actor, hands);
        self.send_condition(actor);
        if cough {
            let mut payload = vec![1]; // ObjectChange player selector.
            payload.extend(actor.to_be_bytes());
            payload.push(42); // IsoObjectChange.COUGH.
            let observers: Vec<_> = self.remote_players.iter()
                .filter_map(|&(viewer, subject)| (subject == actor).then_some(viewer))
                .collect();
            for player in std::iter::once(actor).chain(observers) {
                self.push(Target::Player(player), PacketType::ObjectChange, payload.clone());
            }
        }
        self.sync_carry_change(actor);
        Ok(())
    }
}

fn find_tobacco_igniter(
    actor: i16,
    registry: i16,
    container: &ContainerId,
    items: &[ItemRecord],
) -> Option<(ItemRef, ItemRecord, i32)> {
    if let Some((item, uses)) = items.iter().find_map(|item| {
        if item.registry_id() != registry {
            return None;
        }
        let uses = item.base_fields()?.uses.unwrap_or(1);
        (uses > 0).then_some((item, uses))
    }) {
        return Some((ItemRef { container: container.clone(), id: item.id() }, item.clone(), uses));
    }
    items.iter().find_map(|item| {
        let bag = item.bag()?;
        let nested = ContainerId::InventoryContainer { player: actor, world_item_id: item.id() };
        find_tobacco_igniter(actor, registry, &nested, &bag.contents.items)
    })
}

fn consume_nicotine(
    condition: &mut Condition,
    script: &FoodScript,
    stress: f32,
    sickness: i32,
    portion: f32,
    rng: &mut Rng,
) -> bool {
    let inverse_cough_probability = if has_trait(condition, "smoker") {
        add_stat(condition, UNHAPPINESS, stress * portion, 100.0);
        add_stat(condition, STRESS, stress * portion, 1.0);
        add_stat(
            condition,
            NICOTINE_WITHDRAWAL,
            -NICOTINE_WITHDRAWAL_MAX * portion,
            NICOTINE_WITHDRAWAL_MAX,
        );
        condition.smoke_timer = condition.stats[NICOTINE_WITHDRAWAL] / NICOTINE_WITHDRAWAL_MAX;
        script.inverse_cough_probability_smoker
    } else {
        add_stat(condition, FOOD_SICKNESS, sickness as f32 * portion, 100.0);
        script.inverse_cough_probability
    };
    add_stat(condition, HUNGER, -0.03, 1.0);
    inverse_cough_probability > 0 && rng.below(inverse_cough_probability) == 0
}

fn food_portion(food: &FoodTail, requested: f32) -> f32 {
    let hunger = food.hunger_change.unwrap_or(0.0);
    let base_hunger = food.base_hunger.unwrap_or(0.0);
    let consumed = if hunger != 0.0 && base_hunger != 0.0 {
        (base_hunger * requested / hunger).clamp(0.0, 1.0)
    } else {
        requested
    };
    let cutoff = if hunger == 0.0 {
        food.effective_thirst()
    } else {
        hunger
    };
    if cutoff < 0.0 && cutoff * (1.0 - consumed) > -0.01 {
        1.0
    } else {
        consumed
    }
}

pub(in crate::game) fn scale_food_remainder(food: &mut FoodTail, remaining: f32) {
    for value in [
        &mut food.hunger_change,
        &mut food.thirst_change,
        &mut food.end_change,
        &mut food.fatigue_change,
        &mut food.stress_change,
        &mut food.unhappy_change,
        &mut food.boredom_change,
        &mut food.pain_reduction,
    ]
    .into_iter()
    .flatten()
    {
        *value *= remaining;
    }
    for amount in food.nutrition.iter_mut().flatten() {
        *amount *= remaining;
    }
    food.flu_reduction = food
        .flu_reduction
        .map(|value| (value as f32 * remaining) as i32);
    food.food_sickness_change = food
        .food_sickness_change
        .map(|_| (effective_sickness(food) as f32 * remaining) as i32);
    food.poison_power = food
        .poison_power
        .map(|value| (f32::from(value) * remaining) as i8);
}

fn apply_food(
    condition: &mut Condition,
    food: &FoodTail,
    info: &ItemInfo,
    consumed: f32,
    rng: &mut Rng,
) {
    let raw_hunger = food.hunger_change.unwrap_or(0.0);
    let hunger = if raw_hunger == 0.0 {
        0.0
    } else if food.cooked {
        raw_hunger * 1.3
    } else if food.burnt {
        (raw_hunger.abs() / 3.0).max(0.01).copysign(raw_hunger)
    } else if stale(food) {
        (raw_hunger.abs() / 1.3).max(0.01).copysign(raw_hunger)
    } else if rotten(food) {
        (raw_hunger.abs() / 2.2).max(0.01).copysign(raw_hunger)
    } else {
        raw_hunger
    };
    let endurance = effective_endurance(food);
    let (stress, boredom, unhappiness) = effective_mood(food, info);
    for (index, delta, limit) in [
        (HUNGER, hunger, 1.0),
        (THIRST, food.effective_thirst(), 1.0),
        (ENDURANCE, endurance, 1.0),
        (FATIGUE, food.fatigue_change.unwrap_or(0.0), 1.0),
        (STRESS, stress, 1.0),
        (UNHAPPINESS, unhappiness, 100.0),
        (BOREDOM, boredom, 100.0),
    ] {
        add_stat(condition, index, delta * consumed, limit);
    }
    let nutritive = consumed * if food.burnt { 0.2 } else { 1.0 };
    nec_game::condition::change_nutrition(
        condition,
        food.nutrition.unwrap_or_default().map(|value| value * nutritive),
    );
    condition.body.pain_reduction += food.pain_reduction.unwrap_or(0.0) * consumed;
    condition.body.cold_reduction += food.flu_reduction.unwrap_or(0) as f32 * consumed;
    let infection_power = effective_infection_power(food, info.script.food.reduce_infection_power);
    if infection_power.is_finite() && infection_power > 0.0 {
        condition.reduce_infection_power = infection_power;
    }
    if condition.stats[HUNGER] <= 0.0 {
        let healing = hunger.abs() * consumed * 13_000.0;
        let timer = (condition.body.food_healing + healing).floor();
        condition.body.food_healing = if food.cooked {
            (timer + healing).floor()
        } else {
            timer
        }
        .min(11_000.0);
    }
    apply_food_illness(condition, food, info, consumed, rng);
}

fn apply_food_illness(
    condition: &mut Condition,
    food: &FoodTail,
    info: &ItemInfo,
    consumed: f32,
    rng: &mut Rng,
) {
    let iron_gut = has_trait(condition, "irongut");
    let weak_stomach = has_trait(condition, "weakstomach");
    let sickness = effective_sickness(food);
    if condition.stats[FOOD_SICKNESS] > 0.0 && sickness < 0 && condition.edible_remedy_timer <= 0.0
    {
        let amount = (sickness as f32).abs() * consumed;
        add_stat(condition, FOOD_SICKNESS, -amount, 100.0);
        add_stat(condition, POISON, -amount, 100.0);
        let (min, max) = if iron_gut {
            (80.0, 150.0)
        } else if weak_stomach {
            (200.0, 280.0)
        } else {
            (120.0, 230.0)
        };
        condition.edible_remedy_timer = min + random_unit(rng) * (max - min);
    }
    let poison = f32::from(food.poison_power.unwrap_or(0).max(0)) * consumed;
    let iron_multiplier = if iron_gut && info.full_type != "Base.Bleach" {
        0.5
    } else {
        1.0
    };
    let weak_multiplier = if weak_stomach { 2.0 } else { 1.0 };
    add_stat(
        condition,
        POISON,
        poison * iron_multiplier * weak_multiplier,
        100.0,
    );
    add_stat(condition, PAIN, poison / 6.0, 100.0);
    let infected = condition.body.parts.iter().any(|part| part.infected);
    if !food.cooked && food.dangerous_uncooked {
        condition.body.food_healing = 0.0;
        let egg = info.script.tags.iter().any(|tag| tag == "base:egg");
        // Both stock trait modifiers preserve a positive gate except for an Iron Gut egg.
        if !(infected || food.burnt || iron_gut && egg) {
            add_stat(condition, POISON, 15.0 * consumed, 100.0);
        }
    }
    if !infected && rotten(food) {
        let off_max = food.off_age_max.unwrap_or(1_000_000_000) as f32;
        let off_age = food.off_age.unwrap_or(1_000_000_000) as f32;
        let offness = if food.age == off_max {
            1.0
        } else {
            (food.age - off_max).min(5.0)
        };
        let mut chance = if off_max > off_age {
            (offness / (off_max - off_age) * 100.0) as i32
        } else {
            100
        };
        if iron_gut {
            chance /= 2;
        }
        if weak_stomach {
            chance *= 2;
        }
        let multiplier = if (rng.below(100) as i32) < chance {
            5.0
        } else {
            2.0
        };
        let amount = multiplier * (food.hunger_change.unwrap_or(0.0) * 10.0).abs() * consumed;
        add_stat(condition, POISON, amount, 100.0);
    }
}

pub(in crate::game) fn item_fluid(
    record: &ItemRecord,
    script: &nec_game::scripts::ItemScript,
) -> Option<FluidContainer> {
    nec_game::inventory::item_fluid(record, Some(script))
}

pub(in crate::game) fn fluid_item_update(
    actor: i16,
    container: &ContainerId,
    item: &ItemRecord,
    script: &nec_game::scripts::ItemScript,
    fluid: &FluidContainer,
) -> (PacketType, Vec<u8>) {
    if script.kind == "normal" && item.plain_fluid_sync_fields() {
        (
            PacketType::SyncItemFields,
            sync_drink_fields(actor, container, item, script, fluid),
        )
    } else {
        (
            PacketType::ItemStats,
            item_stats(container, item, script),
        )
    }
}

pub(super) fn edited(item: nec_proto::timed_action::ItemRef, record: ItemRecord) -> ItemEdit {
    ItemEdit {
        container: item.container,
        remove: Some(item.id),
        insert: Some(record),
    }
}

fn sync_drink_fields(
    actor: i16,
    container: &ContainerId,
    item: &ItemRecord,
    script: &nec_game::scripts::ItemScript,
    fluid: &FluidContainer,
) -> Vec<u8> {
    let mut out = actor.to_be_bytes().to_vec();
    out.extend(container.encode());
    out.extend(item.id().to_be_bytes());
    let base = item.base_fields().unwrap_or_default();
    for field in [
        i32::from(item.condition().unwrap_or(script.condition_max)),
        0,  // head condition
        -1, // remote control ID
        base.uses.unwrap_or(1),
        0, // ammo count
        0, // repairs
    ] {
        out.extend(field.to_be_bytes());
    }
    out.push(0); // tainted item flag; the fluid itself has its own type
    out.extend([0; 12]); // wetness, dirt and blood
    out.push(0); // custom color
    out.extend(0xff00_0000u32.to_be_bytes()); // ABGR
    out.extend([0; 8]); // hunger and actual weight of Food items
    out.extend(base.weight.unwrap_or(script.weight).to_be_bytes());
    out.extend([0; 6]); // pages, custom name and custom page count
    out.extend((-1i32).to_be_bytes()); // attached slot
    out.extend([0; 4]); // attached slot type and model
    out.push(1);
    out.extend(fluid.encode());
    out.extend([0, 0, 0, 0, 0]); // mod data, favorite, visual, patch count and map
    out
}

pub(in crate::game) fn item_stats(
    container: &ContainerId,
    item: &ItemRecord,
    script: &nec_game::scripts::ItemScript,
) -> Vec<u8> {
    item_stats_with_heat(container, item, script, 1.0)
}

/// `ItemStatsPacket` for a non-food item carrying its `getItemHeat`.
pub(in crate::game) fn item_stats_with_heat(
    container: &ContainerId,
    item: &ItemRecord,
    script: &nec_game::scripts::ItemScript,
    heat: f32,
) -> Vec<u8> {
    let mut out = container.encode();
    out.extend(item.id().to_be_bytes());
    out.extend(i32::from(item.condition().unwrap_or(script.condition_max)).to_be_bytes());
    let uses = item
        .base_fields()
        .and_then(|fields| fields.uses)
        .unwrap_or(1);
    out.extend(uses.to_be_bytes());
    // ItemStatsPacket.set writes a fraction only for DrainableComboItem.
    // WeaponPart also implements Drainable but carries only the integer uses here.
    let fraction = if script.kind == "drainable" {
        uses as f32 * script.use_delta.unwrap_or(nec_game::item_build::DEFAULT_USE_DELTA)
    } else {
        0.0
    };
    out.extend(fraction.to_be_bytes());
    if let Some(fluid) = FluidContainer::from_item(item) {
        out.push(1);
        out.extend(fluid.encode());
    } else {
        out.push(0);
    }
    out.extend(heat.to_be_bytes()); // InventoryItem.itemHeat
    out.extend([0, u8::from(script.wet)]); // non-food, followed by isWet
    if script.wet {
        let timer = item.item_stats_fields().and_then(|f| f.wet_cooldown)
            .or(script.wet_cooldown).unwrap_or(-1.0);
        out.extend(timer.to_be_bytes());
    }
    out
}

fn pill(full_type: &str) -> Option<usize> {
    Some(match full_type {
        "Base.PillsSleepingTablets" => 0,
        "Base.PillsBeta" => 1,
        "Base.PillsAntiDep" => 2,
        "Base.Pills" => 3,
        "Base.PillsVitamins" => 4,
        _ => return None,
    })
}

fn take_pill(condition: &mut Condition, ty: &str, script: &FoodScript) {
    let Some(kind) = pill(ty) else {
        return;
    };
    let intoxicated = condition.stats[INTOXICATION] > 10.0;
    if kind == 4 {
        add_stat(
            condition,
            FATIGUE,
            script.fatigue_change / if intoxicated { 200.0 } else { 100.0 },
            1.0,
        );
    } else {
        if kind == 0 {
            condition.sleeping_pills = condition
                .sleeping_pills
                .saturating_add(1 + i32::from(intoxicated));
            condition.sleeping_pill_hours = 0.0;
        }
        if kind == 2 && condition.medication[2][0] == 0.0 {
            condition.antidepressant_delay = 10_000.0;
        }
        let delta = match kind {
            0 => 0.1,
            _ if intoxicated => 0.15,
            3 => 0.45,
            _ => 0.3,
        };
        let effect = &mut condition.medication[kind];
        effect[0] = if kind == 3 { 5_400.0 } else { 6_600.0 };
        effect[1] += delta;
    }
    add_stat(condition, STRESS, script.stress_change / 100.0, 1.0);
}

fn drink_ingredient(name: &str, properties: &nec_game::scripts::FluidProperties) -> bool {
    properties.beverage && (!properties.hazardous || name == "TaintedWater")
}

fn drinkable(catalog: &ItemCatalog, fluid: &FluidContainer) -> bool {
    fluid.amount() > 0.0
        && fluid.ingredients().all(|(name, _)| {
            name.is_some_and(|name| {
                catalog.fluid_properties(name).map_or_else(
                    || matches!(name, "Water" | "CarbonatedWater"),
                    |properties| drink_ingredient(name, properties),
                )
            })
        })
}

pub(super) fn tainted_water_poison(condition: &Condition, volume: f32) -> f32 {
    // Stock TaintedWater is Medium (14 per litre), scaled to 75% when tainted.
    if has_trait(condition, "IronGut") {
        0.0
    } else if has_trait(condition, "WeakStomach") {
        volume * 12.6
    } else {
        volume * 10.5
    }
}

fn add_stat(condition: &mut Condition, index: usize, delta: f32, limit: f32) {
    let stat = &mut condition.stats[index];
    *stat = (*stat + delta).clamp(0.0, limit);
}

/// Stock removes all ingredients proportionally and applies one FluidConsume per sip.
#[derive(Default)]
struct DrinkDose {
    hunger: f32,
    thirst: f32,
    stats: [f32; 5],
    nutrition: [f32; 4],
    pain_reduction: f32,
    flu_reduction: f32,
    sickness_reduction: f32,
    alcohol: f32,
}

impl DrinkDose {
    fn add(&mut self, food: &FoodScript, alcohol: f32, amount: f32) {
        self.hunger += food.hunger_change * amount / 100.0;
        self.thirst += food.thirst_change * amount / 100.0;
        let stats = [
            food.endurance_change / 100.0,
            food.fatigue_change / 100.0,
            food.stress_change / 100.0,
            food.unhappy_change,
            food.unhappy_change,
        ];
        for (total, change) in self.stats.iter_mut().zip(stats) {
            *total += change * amount;
        }
        let nutrition = [food.calories, food.proteins, food.lipids, food.carbohydrates];
        for (total, change) in self.nutrition.iter_mut().zip(nutrition) {
            *total += change * amount;
        }
        self.pain_reduction += food.pain_reduction * amount;
        self.flu_reduction += food.flu_reduction as f32 * amount;
        self.sickness_reduction += food.food_sickness_change as f32 * amount;
        self.alcohol += alcohol * amount;
    }

    fn apply(self, condition: &mut Condition) {
        add_stat(condition, HUNGER, self.hunger, 1.0);
        add_stat(condition, THIRST, self.thirst, 1.0);
        for ((index, limit), change) in [
            (ENDURANCE, 1.0),
            (FATIGUE, 1.0),
            (STRESS, 1.0),
            (BOREDOM, 100.0),
            (UNHAPPINESS, 100.0),
        ]
        .into_iter()
        .zip(self.stats)
        {
            add_stat(condition, index, change, limit);
        }
        nec_game::condition::change_nutrition(condition, self.nutrition);
        condition.body.food_healing =
            (condition.body.food_healing + self.hunger.abs() * 13_000.0).trunc();
        condition.body.pain_reduction += self.pain_reduction;
        condition.body.cold_reduction += self.flu_reduction;
        add_stat(condition, FOOD_SICKNESS, -self.sickness_reduction, 100.0);
        add_stat(condition, POISON, -self.sickness_reduction, 100.0);
        if self.alcohol <= 0.0 {
            return;
        }
        let hunger = condition.stats[HUNGER];
        let factor = if hunger > 0.8 {
            1.1
        } else if hunger > 0.6 {
            1.25
        } else {
            1.0
        };
        let dose = self.alcohol;
        add_stat(condition, INTOXICATION, 400.0 * dose * factor, 100.0);
        if condition.medication[2][0] == 0.0 {
            condition.antidepressant_delay = 10_000.0;
        }
        for (index, delta) in [0.02, 0.2, 0.4, 0.2].into_iter().enumerate() {
            condition.medication[index][0] = if index == 3 { 5_400.0 } else { 6_600.0 };
            condition.medication[index][1] += delta * dose;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{body_damage::BodyHealth, fixtures};
    use nec_proto::timed_action::ItemRef;

    #[test]
    fn mixed_drink_final_sip_only_overshoots_if_an_animation_event_is_due() {
        let mut drink = DrinkProgress {
            started_ms: 1000,
            next_ms: 5711,
            initial: 0.30,
            consumed: 0.149,
        };
        let remaining = |d: DrinkProgress, now| {
            d.initial - d.initial * 0.5 * d.completion_progress(now, 4640)
        };
        assert_eq!(remaining(drink, 5640), 0.15);
        assert_eq!(remaining(drink, 5710), 0.15);
        // Stock 232-unit half drink, final pulse 71 ms after the deadline.
        assert!((remaining(drink, 5711) - 0.14770475).abs() < 1e-6);
        drink.next_ms = 5750;
        assert_eq!(remaining(drink, 5711), 0.15);
        assert_eq!(drink.completion_progress(5800, 0), 1.0);
    }

    #[test]
    fn late_mixed_drink_pulse_preserves_both_ingredients_without_refunding_at_completion() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        let descriptor = nec_proto::default_survivor_desc("drink", "");
        game.prepare_character(1, "drink", 0, &[], &descriptor, &[]).unwrap();
        game.player_ready(1, (10755.5, 9413.5, 0.0));
        let container = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.Bucket").unwrap();
        let record = game.inventory.build_item(registry, 21).unwrap();
        let mut fluid = FluidContainer::filled(10.0, "Bucket", "Beer", 0.15).unwrap();
        FluidContainer::filled(1.0, "Bottle", "Whiskey", 0.15)
            .unwrap()
            .transfer_mixture(&mut fluid, 0.15)
            .unwrap();
        game.inventory.insert_item(&container, fluid.write_item(&record).unwrap()).unwrap();
        let reference = ItemRef { container, id: 21 };
        let mut job = Job {
            patient: 1, part: None, action: HealthAction::Drink,
            item: Some(reference.clone()), sheet: None, water: None, recipe: None,
            apply: true, hand_pain: false, portion: 0.5, duration: 4640, drink: None,
        };
        game.check_consumption(&job).unwrap();
        let mut drink = game.begin_drink(1, &job).unwrap();
        job.drink = Some(drink);
        drink.consumed = game.advance_drink(1, &job, 4611.0 / 4640.0).unwrap();
        drink.next_ms = drink.started_ms + DRINK_STEP_MS + 4611;
        job.drink = Some(drink);
        let progress = drink.completion_progress(drink.next_ms, job.duration);
        drink.consumed = game.advance_drink(1, &job, progress).unwrap();
        job.drink = Some(drink);
        game.finish_consumption(1, job).unwrap();
        let record = game.lookup_medical_item(&reference).unwrap();
        let remaining = game.inventory_fluid(&record).unwrap();
        assert_eq!(remaining.ingredients().count(), 2);
        for (_, amount) in remaining.ingredients() {
            assert!((amount - 0.073852375).abs() < 1e-6);
        }
    }

    #[test]
    fn item_stats_distinguish_inherited_drainable_fractions_from_ordinary_uses() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        let container = ContainerId::PlayerInventory { player: 1 };
        // Stock 42.23 bbqstock 2571/2684 and barrstock 1439.
        for (name, uses, fraction) in [
            ("Base.TissueBox", 19, 0.95_f32),
            ("Base.ToiletPaper", 31, 31.0 / 32.0),
            ("Base.Tissue", 15, 15.0 / 32.0),
            ("Base.Staples", 8, 0.25),
            ("Base.Bullhorn", 16, 0.5),
            ("Base.Plank", 1, 0.0),
        ] {
            let registry = inventory.catalog().lookup(name).unwrap();
            let script = &inventory.catalog().info(registry).unwrap().script;
            let item = inventory.build_item(registry, 42).unwrap().with_uses(uses).unwrap();
            let bytes = item_stats(&container, &item, script);
            assert_eq!(&bytes[11..15], &uses.to_be_bytes(), "{name}");
            assert_eq!(&bytes[15..19], &fraction.to_be_bytes(), "{name}");
        }
    }

    #[test]
    fn auto_drink_obeys_control_and_sandbox_and_retries_both_changes() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = fixtures::store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 19));
        let container = ContainerId::PlayerInventory { player: 1 };
        let desc = nec_proto::default_survivor_desc("water", "");
        game.prepare_character(1, "water", 0, &[], &desc, &[]).unwrap();
        game.player_ready(1, (10746.5, 9408.5, 0.0));
        let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        for (id, name, volume) in [
            (21, "Water", 0.11), (22, "TaintedWater", 0.8), (23, "Water", 0.12),
            (24, "Water", 0.9),
        ] {
            let item = game.inventory.build_item(registry, id).unwrap();
            let fluid = FluidContainer::filled(1.0, "BottlePlastic", name, volume).unwrap();
            game.inventory.insert_item(&container, fluid.write_item(&item).unwrap()).unwrap();
        }
        let amount = |g: &Game, id| {
            let item = g.inventory.loaded_player_items(1).iter().find(|i| i.id() == id).unwrap();
            g.inventory_fluid(item).unwrap().amount()
        };
        let enabled = 1 << 14;
        game.outbox.clear();
        game.bodies.get_mut(&1).unwrap().condition.stats[THIRST] = 0.1;
        game.auto_drink(1, enabled).unwrap();
        game.bodies.get_mut(&1).unwrap().condition.stats[THIRST] = 0.48;
        for flags in [0, enabled | 4, enabled | 32, enabled | 512, enabled | 4096] {
            game.auto_drink(1, flags).unwrap();
        }
        assert!(game.sandbox.enable_tainted_water_text);
        fail();
        assert!(game.auto_drink(1, enabled).is_err());
        assert_eq!(amount(&game, 23), 0.12);
        assert_eq!(game.bodies[&1].condition.stats[THIRST], 0.48);
        assert!(game.outbox.is_empty());
        game.auto_drink(1, enabled).unwrap();
        assert_eq!(amount(&game, 23), 0.);
        assert_eq!(amount(&game, 24), 0.9);
        assert_eq!(game.outbox[0].kind, PacketType::SyncPlayerStats);
        assert_eq!(&game.outbox[0].payload[..6], &[0, 1, 0, 10, 2, 154]);
        assert_eq!(game.outbox[1].kind, PacketType::SyncItemFields);
        assert!(game.outbox.iter().all(|m| m.target == Target::Player(1)));
        game.auto_drink(1, enabled).unwrap();
        assert_eq!(amount(&game, 21), 0.11);
        assert_eq!(amount(&game, 22), 0.8);
        assert!((amount(&game, 24) - 0.06).abs() < 1e-5);
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let profile = nec_proto::health::SavedProfile::decode(&game.inventory.store().get(&key).unwrap()).unwrap();
        assert!(profile.condition.stats[THIRST] < 1e-5);
        assert_eq!(profile.condition.stats[POISON], 0.0);
        game.sandbox = game.sandbox.clone().with_options(
            &[("EnableTaintedWaterText".into(), "false".into())].into_iter().collect(),
        );
        assert!(!game.sandbox.enable_tainted_water_text);
        game.bodies.get_mut(&1).unwrap().condition.stats[THIRST] = 0.25;
        game.auto_drink(1, enabled).unwrap();
        assert!((amount(&game, 22) - 0.3).abs() < 1e-5);
        assert!((game.bodies[&1].condition.stats[POISON] - 5.25).abs() < 1e-5);
    }

    #[test]
    fn carried_tainted_water_consumes_a_proportional_dose_and_applies_stock_traits() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        let container = ContainerId::PlayerInventory { player: 1 };
        let descriptor = nec_proto::default_survivor_desc("drink", "");
        game.prepare_character(1, "drink", 0, &[], &descriptor, &[]).unwrap();
        game.player_ready(1, (10746.5, 9408.5, 0.0));
        let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        let cases = [(None, 2.625), (Some("WeakStomach"), 3.15), (Some("IronGut"), 0.0)];
        for (i, (trait_name, expected_poison)) in cases.into_iter().enumerate() {
            let id = 21 + i as i32;
            let record = game.inventory.build_item(registry, id).unwrap();
            let mut fluid = FluidContainer::filled(1.0, "BottlePlastic", "Water", 0.5).unwrap();
            FluidContainer::filled(0.5, "Dish", "TaintedWater", 0.5)
                .unwrap()
                .transfer_mixture(&mut fluid, 0.5)
                .unwrap();
            game.inventory.insert_item(&container, fluid.write_item(&record).unwrap()).unwrap();
            let condition = &mut game.bodies.get_mut(&1).unwrap().condition;
            condition.stats[THIRST] = 0.6;
            condition.stats[POISON] = 0.0;
            condition.traits = trait_name.into_iter().map(str::to_owned).collect();
            let mut job = Job {
                patient: 1, part: None, action: HealthAction::Drink,
                item: Some(ItemRef { container: container.clone(), id }),
                sheet: None, water: None, recipe: None, apply: true, hand_pain: false,
                portion: 0.5, duration: 1, drink: None,
            };
            game.check_consumption(&job).unwrap();
            job.drink = Some(game.begin_drink(1, &job).unwrap());
            assert_eq!(game.advance_drink(1, &job, 1.0).unwrap(), 0.5);
            let condition = &game.bodies[&1].condition;
            assert!((condition.stats[THIRST] - 0.35).abs() < 1e-6);
            assert!((condition.stats[POISON] - expected_poison).abs() < 1e-6);
            let record = game.lookup_medical_item(job.item.as_ref().unwrap()).unwrap();
            let remainder = game.inventory_fluid(&record).unwrap();
            assert_eq!(remainder.amount(), 0.5);
            assert!(remainder.ingredients().all(|(_, amount)| amount == 0.25));
        }
    }

    #[test]
    fn mixed_drink_sip_combines_hunger_before_intoxication_and_rounds_healing_once() {
        let beer = FoodScript { hunger_change: -10.0, calories: 500.0, ..FoodScript::default() };
        let whiskey = FoodScript { hunger_change: -20.0, calories: 2500.0, ..FoodScript::default() };
        let mut condition = Condition::default();
        condition.stats[HUNGER] = 0.6005;
        let mut dose = DrinkDose::default();
        dose.add(&beer, 0.05, 0.003);
        dose.add(&whiskey, 0.4, 0.003);
        let before = condition.nutrition[0];
        dose.apply(&mut condition);
        assert!(condition.stats[HUNGER] < 0.6);
        assert!((condition.stats[INTOXICATION] - 0.54).abs() < 1e-6);
        assert_eq!(condition.body.food_healing, 11.0);
        assert_eq!(condition.nutrition[0] - before, 9.0);
    }

    fn smoking_request(game: &mut Game, id: u8, item: i32) -> nec_proto::inventory::TransactionState {
        use nec_proto::services::{put_i32, put_utf};

        let mut packet = vec![id, 1, 0, 0];
        put_utf(&mut packet, "ISEatFoodAction");
        put_utf(&mut packet, "");
        put_i32(&mut packet, 2);
        packet.push(1);
        put_utf(&mut packet, "character");
        packet.extend([8, 0, 1, 0]);
        packet.push(1);
        put_utf(&mut packet, "item");
        packet.push(6);
        packet.extend(ContainerId::PlayerInventory { player: 0 }.encode());
        put_i32(&mut packet, item);
        game.outbox.clear();
        game.on_net_timed_action("127.0.0.1:1".parse().unwrap(), 1, &packet);
        let response = game.outbox.iter().find(|out| out.kind == PacketType::NetTimedAction).unwrap();
        NetTimedAction::decode(&response.payload).unwrap().state
    }

    #[test]
    fn smoking_spends_one_ignition_charge_at_admission_and_reuses_flames() {
        use nec_proto::inventory::TransactionState;

        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let world = data.world.clone();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(world);
        let root = ContainerId::PlayerInventory { player: 1 };
        let descriptor = nec_proto::default_survivor_desc("smoker", "");
        game.prepare_character(1, "smoker", 0, &[], &descriptor, &[]).unwrap();
        game.player_ready(1, (10746.5, 9408.5, 0.0));
        let cigarette = game.inventory.catalog().lookup("Base.CigaretteSingle").unwrap();
        let lighter = game.inventory.catalog().lookup("Base.LighterDisposable").unwrap();
        let item = game.inventory.build_item(cigarette, 21).unwrap();
        game.inventory.insert_item(&root, item).unwrap();
        let peer = "127.0.0.1:1".parse().unwrap();
        let request = |game: &mut Game, id| smoking_request(game, id, 21);
        let charges = |game: &mut Game| {
            game.inventory.items_in(&root).unwrap().into_iter()
                .find(|item| item.id() == 22).unwrap().base_fields().unwrap().uses
        };
        assert_eq!(request(&mut game, 1), TransactionState::Reject);
        let item = game.inventory.build_item(lighter, 22).unwrap();
        let item = game.inventory.catalog().with_item_uses(&item, 1).unwrap();
        game.inventory.insert_item(&root, item).unwrap();
        assert_eq!(request(&mut game, 1), TransactionState::Accept);
        assert_eq!(charges(&mut game), Some(0));
        let deadline = game.timed[0].due_ms;
        assert_eq!(request(&mut game, 1), TransactionState::Accept);
        assert_eq!(game.timed[0].due_ms, deadline);
        assert_eq!(request(&mut game, 2), TransactionState::Reject);
        assert_eq!(charges(&mut game), Some(0));

        let cancel = [1, TransactionState::Reject as u8, 0, 0];
        game.on_net_timed_action(peer, 1, &cancel);
        assert!(game.timed.is_empty());
        assert_eq!(request(&mut game, 2), TransactionState::Reject);
        game.test_set_campfire((10747, 9408, 0), Some(true));
        assert_eq!(request(&mut game, 2), TransactionState::Accept);
        assert_eq!(charges(&mut game), Some(0));
    }

    #[test]
    fn smoking_after_a_completed_door_toggle_reuses_the_last_lighter_charge() {
        use nec_proto::inventory::TransactionState::{Accept, Reject};
        use nec_proto::services::{put_i16, put_i32, put_utf};

        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let root = ContainerId::PlayerInventory { player: 1 };
        let descriptor = nec_proto::default_survivor_desc("smoker", "");
        game.prepare_character(1, "smoker", 0, &[], &descriptor, &[]).unwrap();
        game.player_ready(1, (10744.5, 9413.5, 0.0));

        for id in [21, 23] {
            let registry = game.inventory.catalog().lookup("Base.CigaretteSingle").unwrap();
            let cigarette = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&root, cigarette).unwrap();
        }
        let registry = game.inventory.catalog().lookup("Base.LighterDisposable").unwrap();
        let lighter = game.inventory.build_item(registry, 22).unwrap();
        let lighter = game.inventory.catalog().with_item_uses(&lighter, 1).unwrap();
        game.inventory.insert_item(&root, lighter).unwrap();

        assert_eq!(smoking_request(&mut game, 1, 21), Accept);
        game.on_general_action(1, &[1, 0, 0, 0]);
        assert!(game.timed.is_empty());

        // Stock sends the ordinary door request between GeneralAction and the new eat request.
        let mut door = vec![2, 1, 0, 0];
        put_utf(&mut door, "ISOpenCloseDoor");
        put_utf(&mut door, "");
        put_i32(&mut door, 2);
        door.push(1);
        put_utf(&mut door, "character");
        door.extend([8, 0, 1, 0]);
        door.push(1);
        put_utf(&mut door, "item");
        door.extend([7, 1]);
        put_i16(&mut door, 3);
        put_i32(&mut door, 10744);
        put_i32(&mut door, 9413);
        door.push(0);
        game.on_net_timed_action("127.0.0.1:1".parse().unwrap(), 1, &door);
        game.tick();

        assert_eq!(smoking_request(&mut game, 3, 21), Accept);
        assert_eq!(smoking_request(&mut game, 3, 21), Accept);
        assert_eq!(smoking_request(&mut game, 4, 23), Reject);
        assert_eq!(
            game.inventory.items_in(&root).unwrap().into_iter()
                .find(|item| item.id() == 22).unwrap().base_fields().unwrap().uses,
            Some(0)
        );
        game.skew_ms += 10_000;
        game.tick();
        let items = game.inventory.items_in(&root).unwrap();
        assert!(!items.iter().any(|item| item.id() == 21));
        assert!(items.iter().any(|item| item.id() == 23));
    }

    #[test]
    fn nicotine_consumption_relief_and_sickness_use_authored_items() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        let root = ContainerId::PlayerInventory { player: 1 };
        let descriptor = nec_proto::default_survivor_desc("patient", "");
        game.prepare_character(1, "patient", 0, &[], &descriptor, &[]).unwrap();
        game.player_ready(1, (10746.5, 9408.5, 0.0));
        for (index, (name, action, smoker)) in [
            ("Base.CigaretteSingle", HealthAction::Eat, true),
            ("Base.CigarettePack", HealthAction::Pills, true),
            ("Base.TobaccoChewing", HealthAction::Pills, false),
        ].into_iter().enumerate() {
            let id = 21 + index as i32;
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            let uses = item.base_fields().and_then(|fields| fields.uses).unwrap_or(1);
            game.inventory.insert_item(&root, item).unwrap();
            let condition = &mut game.bodies.get_mut(&1).unwrap().condition;
            condition.traits = if smoker { vec!["base:smoker".into()] } else { Vec::new() };
            condition.stats[STRESS] = 0.3;
            condition.stats[HUNGER] = 0.4;
            condition.stats[FOOD_SICKNESS] = 0.0;
            condition.stats[NICOTINE_WITHDRAWAL] = if smoker { 0.4 } else { 0.0 };
            condition.smoke_timer = if smoker { 3.0 } else { 0.0 };
            game.bite_rng = Rng::new((0..).find(|&seed| Rng::new(seed).below(2) == 0).unwrap());
            game.outbox.clear();
            let job = Job {
                patient: 1,
                part: None,
                action,
                item: Some(ItemRef { container: root.clone(), id }),
                sheet: None,
                water: None,
                recipe: None,
                apply: true,
                hand_pain: false,
                portion: 1.0,
                duration: 1,
                drink: None,
            };
            game.check_consumption(&job).unwrap();
            assert_eq!(game.consumption_duration(&job), if smoker { 460 } else { 165 });
            game.finish_consumption(1, job).unwrap();
            let condition = &game.bodies[&1].condition;
            assert_eq!(condition.smoke_timer, 0.0, "{name}");
            assert_eq!(condition.stats[NICOTINE_WITHDRAWAL], 0.0, "{name}");
            assert!((condition.stats[STRESS] - 0.2).abs() < 1e-6, "{name}");
            assert!((condition.stats[HUNGER] - 0.37).abs() < 1e-6, "{name}");
            assert_eq!(condition.stats[FOOD_SICKNESS], if smoker { 0.0 } else { 14.0 }, "{name}");
            let key = game.inventory.loaded_player_profile_key(1).unwrap();
            let saved = nec_proto::health::SavedProfile::decode(&game.inventory.store().get(&key).unwrap()).unwrap();
            assert_eq!(saved.condition, *condition);
            let remaining = game.inventory.items_in(&root).unwrap().into_iter()
                .find(|item| item.id() == id);
            if uses > 1 {
                assert_eq!(remaining.unwrap().base_fields().unwrap().uses, Some(uses - 1));
            } else {
                assert!(remaining.is_none());
            }
            if name == "Base.CigarettePack" {
                assert!(game.outbox.iter().any(|out| out.kind == PacketType::ObjectChange
                    && out.target == Target::Player(1) && out.payload == [1, 0, 1, 42]));
            }
        }
    }

    #[test]
    fn sleeping_tablet_consumption_restarts_saved_interval_and_syncs_doses() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.prepare_character(1, "patient", 0, &[], &[], &[]).unwrap();
        let registry = game.inventory.catalog().lookup("Base.PillsSleepingTablets").unwrap();
        let tablets = game.inventory.build_item(registry, 21).unwrap();
        game.inventory.insert_item(&root, tablets).unwrap();

        for (intoxication, expected_doses, wire_doses) in [(10.0, 1, 1), (10.01, 3, 2)] {
            let condition = &mut game.bodies.get_mut(&1).unwrap().condition;
            condition.stats[INTOXICATION] = intoxication;
            condition.sleeping_pill_hours = 1.5;
            game.outbox.clear();
            game.finish_consumption(1, Job {
                patient: 1,
                part: None,
                action: HealthAction::Pills,
                item: Some(ItemRef { container: root.clone(), id: 21 }),
                sheet: None,
                water: None,
                recipe: None,
                apply: true,
                hand_pain: false,
                portion: 1.0,
                duration: 1,
                drink: None,
            }).unwrap();
            let condition = &game.bodies[&1].condition;
            assert_eq!(condition.sleeping_pills, expected_doses);
            assert_eq!(condition.sleeping_pill_hours, 0.0);
            assert_eq!(condition.medication[0][0], 6600.0);
            let effects = game.outbox.iter().find(|packet| packet.kind == PacketType::PlayerEffects).unwrap();
            assert_eq!(i32::from_be_bytes(effects.payload[10..14].try_into().unwrap()), wire_doses);
        }
    }

    #[test]
    fn eating_custom_food_reduces_runtime_weight_without_changing_the_save() {
        use nec_persist::MemoryStore;
        use std::path::Path;

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.prepare_character(1, "eater", 0, &[], &[], &[]).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let reference = ItemRef {
            container: root.clone(),
            id: 21,
        };
        let registry = game.inventory.catalog().lookup("Base.Banana").unwrap();
        let banana = game
            .inventory
            .build_item(registry, 21)
            .unwrap()
            .with_custom_weight(1.1)
            .unwrap();
        game.inventory.insert_item(&root, banana).unwrap();
        for (expected, uses) in [(0.825, 12), (0.61875, 7)] {
            game.finish_consumption(
                1,
                Job {
                    patient: 1,
                    part: None,
                    action: HealthAction::Eat,
                    item: Some(reference.clone()),
                    sheet: None,
                    water: None,
                    recipe: None,
                    apply: true,
                    hand_pain: false,
                    portion: 0.25,
                    duration: 232,
                    drink: None,
                },
            )
            .unwrap();
            let raw = game.inventory.item_runtime_weight(21).unwrap();
            assert!((raw - expected).abs() < 1e-6);
            let sync = game
                .outbox
                .iter()
                .rev()
                .find(|event| event.kind == PacketType::SyncItemFields)
                .unwrap();
            let uses_at = 2 + root.encode().len() + 4 * 4;
            assert_eq!(
                i32::from_be_bytes(sync.payload[uses_at..uses_at + 4].try_into().unwrap()),
                uses
            );
        }
        game.inventory.player_left(1);
        assert!(game.inventory.item_runtime_weight(21).is_none());
        game.inventory.player_joined(1, "eater", 0);
        let saved = game.lookup_medical_item(&reference).unwrap();
        assert_eq!(saved.base_fields().unwrap().weight, Some(1.1));
        assert!((saved.food().unwrap().hunger_change.unwrap() + 0.08).abs() < 1e-6);
    }

    #[test]
    fn eating_a_packaged_food_changes_carry_and_transfer_capacity() {
        use nec_game::transaction::Transactions;
        use nec_persist::{Key, MemoryStore};
        use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};
        use nec_proto::item::ItemContainerData;
        use std::path::Path;

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.prepare_character(1, "eater", 0, &[], &[], &[]).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let bag = ContainerId::InventoryContainer { player: 1, world_item_id: 18 };
        let build = |game: &Game, name, id| {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            game.inventory.build_item(registry, id).unwrap()
        };
        let carrier = build(&game, "Base.Bag_DuffelBag", 18);
        let mut tail = carrier.bag().unwrap();
        tail.contents.capacity = 1;
        tail.contents.items = vec![build(&game, "Base.Cabbage", 19), build(&game, "Base.Cabbage", 20)];
        game.inventory.insert_item(&root, carrier.with_bag(&tail).unwrap()).unwrap();
        let carrots = build(&game, "Base.CannedCarrotsOpen", 21);
        game.inventory.insert_item(&root, carrots).unwrap();
        let request = |id| ItemTransaction {
            id,
            state: TransactionState::Request,
            player: 1,
            entries: vec![TransactionEntry {
                item_id: 21,
                source: root.clone(),
                destination: bag.clone(),
            }],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        let carry = |game: &Game| game.inventory.player_carry_weight(1, |_| false, 0.3);
        let mut transactions = Transactions::new();
        assert_eq!(transactions.request(&mut game.inventory, 1, 0, request(1)).state, TransactionState::Reject);
        let before = carry(&game);
        game.finish_consumption(1, Job {
            patient: 1,
            part: None,
            action: HealthAction::Eat,
            item: Some(ItemRef { container: root.clone(), id: 21 }),
            sheet: None,
            water: None,
            recipe: None,
            apply: true,
            hand_pain: false,
            portion: 0.5,
            duration: 232,
            drink: None,
        }).unwrap();
        assert!((before - carry(&game) - 0.3).abs() < 1e-5);
        assert!(game.outbox.iter().any(|packet| packet.kind == PacketType::EatFood));
        assert_eq!(transactions.request(&mut game.inventory, 1, 0, request(2)).state, TransactionState::Accept);
        let done = transactions.due(&mut game.inventory, u64::MAX / 2);
        assert_eq!(done[0].reply.state, TransactionState::Done);

        let saved = game.inventory.store().get(&Key::PlayerInventory {
            username: "eater".into(), slot: 0,
        }).unwrap();
        let player = ItemContainerData::decode(&saved).unwrap();
        let carrier = player.items.iter().find(|item| item.id() == 18).unwrap().bag().unwrap();
        let remainder = carrier.contents.items.iter().find(|item| item.id() == 21).unwrap();
        assert_eq!(remainder.food().unwrap().hunger_change, Some(-0.06));
        assert_eq!(remainder.base_fields().unwrap().weight, None);
        let catalog = game.inventory.catalog();
        let script = &catalog.info(remainder.registry_id()).unwrap().script;
        assert!((catalog.food_actual_weight(remainder, script).unwrap() - 0.5).abs() < 1e-5);
    }

    #[test]
    fn carried_food_eat_uses_aged_pre_edit_bytes_and_commits_the_same_id_remainder() {
        let mut fixture = fixtures::World::new();
        fixture.inventory.set_food_clock(2.0, 3);
        let food = FoodTail {
            age: 1.75,
            off_age: Some(2),
            off_age_max: Some(5),
            hunger_change: Some(-0.20),
            base_hunger: Some(-0.20),
            ..FoodTail::default()
        };
        let id = fixture.give_player(ItemRecord::fresh_food(9, 0, &food));
        let marker = nec_persist::Key::Meta(format!("m6:carried_food:{id}"));
        fixture.fail_next_store_commit();
        let mut game = Game::new(fixture.inventory);
        game.world_age = 14.0;
        let mut body = BodyHealth::default();
        body.condition.stats[HUNGER] = 0.5;
        game.bodies.insert(1, body);
        game.descriptors
            .insert(1, nec_proto::default_survivor_desc("bob", ""));
        let container = ContainerId::PlayerInventory { player: 1 };
        let job = Job {
            patient: 1,
            part: None,
            action: HealthAction::Eat,
            item: Some(ItemRef {
                container: container.clone(),
                id,
            }),
            sheet: None,
            water: None,
            recipe: None,
            apply: true,
            hand_pain: false,
            portion: 0.5,
            duration: 232,
            drink: None,
        };
        let stored = |game: &mut Game| game.inventory.items_in(&container).unwrap().pop().unwrap();
        let record = stored(&mut game);
        let watermark = |game: &Game| crate::game::health::load_world_age(&game.inventory);
        assert!(game.finish_consumption(1, job.clone()).is_err());
        assert_eq!(stored(&mut game), record);
        assert!(game.outbox.is_empty());
        assert_eq!(game.bodies[&1].condition.stats[HUNGER], 0.5);
        assert!(game.inventory.store().get(&marker).is_some());
        assert_eq!(watermark(&game), 2.0);

        game.finish_consumption(1, job.clone()).unwrap();
        let pre_edit = record
            .with_food(&FoodTail {
                age: 2.25,
                last_aged: 14.0,
                last_frozen_update: Some(14.0),
                ..food
            })
            .unwrap();
        let remainder = stored(&mut game);
        assert_eq!(remainder.id(), id);
        let kept = remainder.food().unwrap();
        assert_eq!(
            (
                kept.age,
                kept.last_aged,
                kept.last_frozen_update,
                kept.hunger_change
            ),
            (2.25, 14.0, Some(14.0), Some(-0.1))
        );
        let expected_hunger = 0.5 - 0.20 / 1.3 * 0.5;
        assert_eq!(game.bodies[&1].condition.stats[HUNGER], expected_hunger);
        let event = |kind| game.outbox.iter().find(|event| event.kind == kind).unwrap();
        assert!(event(PacketType::EatFood)
            .payload
            .ends_with(pre_edit.as_bytes()));
        assert_eq!(
            event(PacketType::AddInventoryItemToContainer).payload,
            nec_proto::inventory::encode_add_items(&container, &[remainder])
        );
        assert!(game.inventory.store().get(&marker).is_some());
        assert_eq!(watermark(&game), 14.0);

        game.finish_consumption(
            1,
            Job {
                portion: 1.0,
                ..job
            },
        )
        .unwrap();
        assert!(game.inventory.items_in(&container).unwrap().is_empty());
        assert!(game.inventory.store().get(&marker).is_none());
    }

    #[test]
    fn food_halves_commit_remaining_potency_and_one_serving_only() {
        let mut fixture = fixtures::World::new();
        let food = FoodTail {
            nutrition: Some([60.0, 6.0, 8.0, 10.0]),
            hunger_change: Some(-0.20),
            base_hunger: Some(-0.20),
            poison_power: Some(20),
            flu_reduction: Some(5),
            food_sickness_change: Some(-7),
            ..FoodTail::default()
        };
        let id = fixture.give_player(ItemRecord::fresh_food(9, 0, &food));
        fixture.fail_next_store_commit();
        let mut game = Game::new(fixture.inventory);
        let mut body = BodyHealth::default();
        body.condition.stats[FOOD_SICKNESS] = 9.0;
        body.condition.stats[POISON] = 15.0;
        game.bodies.insert(1, body);
        game.positions.insert(1, (1.5, 0.5, 0.0));
        game.descriptors
            .insert(1, nec_proto::default_survivor_desc("bob", ""));
        let container = ContainerId::PlayerInventory { player: 1 };
        let job = Job {
            patient: 1,
            part: None,
            action: HealthAction::Eat,
            item: Some(ItemRef {
                container: container.clone(),
                id,
            }),
            sheet: None,
            water: None,
            recipe: None,
            apply: true,
            hand_pain: false,
            portion: 0.5,
            duration: 232,
            drink: None,
        };
        let record = |game: &mut Game| game.inventory.items_in(&container).unwrap().pop();
        assert!(game.finish_consumption(1, job.clone()).is_err());
        assert!(game.outbox.is_empty());
        assert_eq!(record(&mut game).unwrap().food().unwrap(), food);
        assert_eq!(game.bodies[&1].condition.stats[POISON], 15.0);

        game.finish_consumption(1, job.clone()).unwrap();
        let leftover = record(&mut game).unwrap();
        let remaining = leftover.food().unwrap();
        assert_eq!(leftover.id(), id);
        assert_eq!(remaining.base_hunger, Some(-0.20));
        assert_eq!(remaining.hunger_change, Some(-0.10));
        assert_eq!(remaining.poison_power, Some(10));
        assert_eq!(remaining.flu_reduction, Some(2));
        assert_eq!(remaining.food_sickness_change, Some(-3));
        assert_eq!(remaining.nutrition, Some([30.0, 3.0, 4.0, 5.0]));
        let profile = game.resume_profile(1, "bob", 0).unwrap();
        assert_eq!(profile.condition.stats[FOOD_SICKNESS], 5.5);
        assert_eq!(profile.condition.stats[POISON], 21.5);
        assert!((120.0..230.0).contains(&profile.condition.edible_remedy_timer));

        game.outbox.clear();
        game.finish_consumption(1, job.clone()).unwrap();
        assert!(record(&mut game).is_none());
        let packet = game
            .outbox
            .iter()
            .find(|event| event.kind == PacketType::EatFood)
            .unwrap();
        assert_eq!(&packet.payload[2..6], &1.0f32.to_be_bytes());
        assert!(packet.payload.ends_with(leftover.as_bytes()));
        let applied = &game.bodies[&1].condition;
        assert_eq!(applied.stats[FOOD_SICKNESS], 5.5);
        assert_eq!(applied.stats[POISON], 31.5);
        assert_eq!(applied.body.cold_reduction, 4.5);
        assert_eq!(applied.nutrition[0], 860.0);
        assert!(game.finish_consumption(1, job).is_err());
    }

    #[test]
    fn food_effects_use_burnt_nutrition_and_the_raw_egg_exception() {
        let mut condition = Condition::default();
        condition.traits.push("base:irongut".into());
        let mut info = ItemInfo {
            full_type: "Base.Egg".into(),
            script: Default::default(),
        };
        info.script.tags.push("base:egg".into());
        let mut rng = Rng::new(5);
        let mut item = FoodTail {
            dangerous_uncooked: true,
            nutrition: Some([100.0, 10.0, 20.0, 30.0]),
            ..FoodTail::default()
        };
        apply_food(&mut condition, &item, &info, 0.5, &mut rng);
        assert_eq!(condition.stats[POISON], 0.0);
        info.script.tags.clear();
        apply_food(&mut condition, &item, &info, 0.5, &mut rng);
        assert_eq!(condition.stats[POISON], 7.5);
        item.burnt = true;
        apply_food(&mut condition, &item, &info, 0.5, &mut rng);
        assert_eq!(&condition.nutrition[..4], &[910.0, 11.0, 22.0, 33.0]);
        assert_eq!(condition.stats[POISON], 7.5);
    }

    #[test]
    fn food_and_drinks_clamp_nutrition_before_publishing() {
        let mut condition = Condition::default();
        condition.nutrition = [800.0, 950.0, 0.0, -450.0, 80.0];
        let mut rng = Rng::new(1);
        let food = FoodTail {
            nutrition: Some([3200.0, 100.0, 352.0, -100.0]),
            ..FoodTail::default()
        };
        let info = ItemInfo { full_type: "Base.Butter".into(), script: Default::default() };
        apply_food(&mut condition, &food, &info, 1.0, &mut rng);
        assert_eq!(condition.nutrition, [3700.0, 1000.0, 352.0, -500.0, 80.0]);
        let dose = DrinkDose { nutrition: [100.0, 100.0, 800.0, 0.0], ..DrinkDose::default() };
        dose.apply(&mut condition);
        assert_eq!(condition.nutrition, [3700.0, 1000.0, 1000.0, -500.0, 80.0]);
    }

    #[test]
    fn infection_reducing_food_replaces_the_power_without_portion_scaling() {
        let mut condition = Condition::default();
        let mut info = ItemInfo {
            full_type: "Base.Antibiotics".into(),
            script: Default::default(),
        };
        let food = FoodTail::default();
        let mut rng = Rng::new(5);

        info.script.food.reduce_infection_power = 50.0;
        apply_food(&mut condition, &food, &info, 0.25, &mut rng);
        assert_eq!(condition.reduce_infection_power, 50.0);

        info.full_type = "Base.Marigold".into();
        info.script.food.reduce_infection_power = 1.0;
        apply_food(&mut condition, &food, &info, 0.5, &mut rng);
        assert_eq!(condition.reduce_infection_power, 1.0);
        assert_eq!(
            Condition::decode_saved(&condition.encode_saved())
                .unwrap()
                .reduce_infection_power,
            1.0
        );

        info.full_type = "Base.Apple".into();
        info.script.food.reduce_infection_power = 0.0;
        apply_food(&mut condition, &food, &info, 1.0, &mut rng);
        assert_eq!(condition.reduce_infection_power, 1.0);
    }
}
