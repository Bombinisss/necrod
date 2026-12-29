use super::{refused, Game, ItemEdit, ItemRecord, Reject};
use crate::game::{item_stats, Target};
use nec_game::craft_content::EvolvedRecipe;
use nec_game::inventory::{item_fluid, ItemCatalog, ItemInfo};
use nec_game::scripts::EvolvedIngredient;
use nec_proto::{
    classes::FoodTail,
    inventory::{replace_item, ContainerId},
    services::put_i32,
    timed_action::{arguments, Argument, ItemRef, TimedRequest, DURATION_UNIT_MS},
    PacketType,
};

#[derive(Debug, Clone, PartialEq)]
pub(in crate::game) struct Job {
    recipe: String,
    base: ItemRef,
    ingredient: ItemRef,
    pub duration: i64,
}

fn input_rule<'a>(info: &'a ItemInfo, id: &str, template: &str) -> Option<&'a EvolvedIngredient> {
    let short = id.split_once('.').map_or(id, |(_, name)| name);
    info.script
        .food
        .evolved_ingredients
        .iter()
        .rev()
        .find(|rule| {
            rule.recipe == id || rule.recipe == short || rule.recipe.eq_ignore_ascii_case(template)
        })
}

fn nonzero(value: f32) -> Option<f32> {
    (value.is_finite() && value != 0.0).then_some(value)
}

fn validate(
    catalog: &ItemCatalog,
    recipe_id: &str,
    recipe: &EvolvedRecipe,
    base: &ItemRecord,
    ingredient: &ItemRecord,
    skill: u8,
    known_poison: bool,
) -> Result<EvolvedIngredient, &'static str> {
    let base_info = catalog
        .info(base.registry_id())
        .ok_or("unknown evolved base")?;
    let input_info = catalog
        .info(ingredient.registry_id())
        .ok_or("unknown ingredient")?;
    let result = base_info.full_type == recipe.result;
    if !result && base_info.full_type != recipe.base {
        return Err("wrong base for evolved recipe");
    }
    let base_food = (base_info.script.kind == "food")
        .then(|| base.food())
        .flatten();
    if base_food.as_ref().is_some_and(|food| {
        food.cooked && !recipe.allow_cooked_base
            || food.is_frozen && !recipe.allow_frozen
            || item_stats::rotten(food) && skill < 7
    }) {
        return Err("evolved base is unavailable in its current state");
    }
    let extras = base
        .item_stats_fields()
        .ok_or("unreadable evolved base")?
        .extra_items;
    if extras.is_empty() {
        let fluid = item_fluid(base, Some(&base_info.script));
        if recipe.minimum_water > 0.0 {
            let enough = fluid.is_some_and(|fluid| {
                fluid.capacity() > 0.0
                    && fluid.reported_amount() / fluid.capacity() >= recipe.minimum_water
                    && fluid.ingredients().all(|(name, _)| {
                        name.and_then(|name| catalog.fluid_properties(name))
                            .is_some_and(|props| {
                                props
                                    .categories
                                    .iter()
                                    .any(|category| category.eq_ignore_ascii_case("Water"))
                            })
                    })
            });
            if !enough {
                return Err("evolved base needs water");
            }
        } else if fluid.is_some_and(|fluid| fluid.amount() > 0.0) {
            return Err("evolved base must be empty");
        }
    }
    let ingredient_food = (input_info.script.kind == "food")
        .then(|| ingredient.food())
        .flatten();
    if ingredient_food
        .as_ref()
        .is_some_and(|food| food.is_frozen && !recipe.allow_frozen)
    {
        return Err("ingredient is frozen");
    }
    let poison_option = known_poison && extras.len() >= 3;
    let rule = match input_rule(input_info, recipe_id, &recipe.template) {
        Some(rule) => rule,
        None if poison_option => {
            // Stock offers known poisons separately after three ordinary ingredients.
            return Ok(EvolvedIngredient {
                recipe: recipe_id.to_owned(),
                uses: -1,
                cooked: false,
            });
        }
        None => return Err("ingredient is not in this recipe"),
    };
    if input_info.script.food.spice {
        if !result && !recipe.allow_spice_first {
            return Err("this dish needs an ingredient before seasoning");
        }
        if base_food
            .as_ref()
            .and_then(|food| food.spices.as_ref())
            .is_some_and(|spices| spices.contains(&input_info.full_type))
        {
            return Err("this spice was already added");
        }
    } else if !extras.is_empty() && extras.len() >= recipe.max_ingredients && !poison_option {
        return Err("dish has reached its ingredient limit");
    }
    if let Some(food) = ingredient_food {
        if rule.uses >= 0
            && (!poison_option && (food.burnt || item_stats::rotten(&food) && skill < 7)
                || rule.cooked && !(food.cooked || poison_option && food.burnt))
        {
            return Err("ingredient is unavailable in its current state");
        }
    }
    Ok(rule.clone())
}

impl Game {
    pub(in crate::game) fn prepare_evolved(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid evolved recipe arguments")?;
        let root = ContainerId::PlayerInventory { player: actor };
        let reference = |name| {
            let Some(Argument::Item(container, id)) = Argument::named(&args, name) else {
                return Err("evolved recipe needs a carried item");
            };
            let mut container = container.clone();
            self.resolve_container_player(actor, &mut container);
            if container != root || *id <= 0 {
                return Err("evolved recipe needs a carried item");
            }
            Ok(ItemRef { container, id: *id })
        };
        let Some(Argument::Text(recipe)) = Argument::named(&args, "recipe") else {
            return Err("missing evolved recipe");
        };
        let base = reference("baseItem")?;
        let ingredient = reference("usedItem")?;
        if base.id == ingredient.id {
            return Err("ingredient and base must be different");
        }
        let skill = self.evolved_skill(actor)?;
        let job = Job {
            recipe: recipe.clone(),
            base,
            ingredient,
            duration: ((100.0 - f32::from(skill) * 2.5) * DURATION_UNIT_MS as f32) as i64,
        };
        self.evolved_inputs(actor, &job, skill)?;
        Ok(job)
    }

    fn evolved_skill(&self, actor: i16) -> Result<u8, &'static str> {
        self.bodies
            .get(&actor)
            .map(|body| super::crafting::craft_skill_level(&body.condition, "Cooking"))
            .ok_or("missing cook")
    }

    fn evolved_inputs(
        &mut self,
        actor: i16,
        job: &Job,
        skill: u8,
    ) -> Result<(ItemRecord, ItemRecord, EvolvedIngredient), &'static str> {
        let base = self
            .lookup_medical_item(&job.base)
            .ok_or("evolved base disappeared")?;
        let ingredient = self
            .lookup_medical_item(&job.ingredient)
            .ok_or("ingredient disappeared")?;
        if self.item_excluded_from_recipes(actor, &base)
            || self.item_excluded_from_recipes(actor, &ingredient)
        {
            return Err("item is marked unusable in recipes");
        }
        let recipe = self
            .craft_catalog
            .evolved
            .get(&job.recipe)
            .ok_or("unknown evolved recipe")?;
        let rule = validate(
            self.inventory.catalog(),
            &job.recipe,
            recipe,
            &base,
            &ingredient,
            skill,
            self.evolved_known_poison(actor, skill, &ingredient),
        )?;
        Ok((base, ingredient, rule))
    }

    fn evolved_known_poison(&self, actor: i16, skill: u8, item: &ItemRecord) -> bool {
        let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
            return false;
        };
        if info.script.kind != "food"
            || info.script.food.poison_level_for_recipe < 0
            || has_tag(info, "base:nodetect")
        {
            return false;
        }
        if has_tag(info, "base:showpoison") {
            return true;
        }
        let Some(food) = item
            .food()
            .filter(|food| food.poison_power.unwrap_or_default() > 0)
        else {
            return false;
        };
        if info.script.food.herbalist_type.is_some() {
            return self.knows_literal_recipe(actor, "Herbalist");
        }
        food.poison_detection_level
            .is_some_and(|level| level >= 0 && i16::from(skill) >= 10 - i16::from(level))
            || item
                .mod_data()
                .and_then(|data| data.get_str("addedPoisonBy").map(str::to_owned))
                .is_some_and(|name| name == self.character_full_name(actor))
    }

    pub(in crate::game) fn finish_evolved(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        let skill = self.evolved_skill(actor).map_err(refused)?;
        let (base, ingredient, rule) = self.evolved_inputs(actor, &job, skill).map_err(refused)?;
        let recipe = self.craft_catalog.evolved[&job.recipe].clone();
        let catalog = self.inventory.catalog();
        let base_info = catalog
            .info(base.registry_id())
            .ok_or_else(|| refused("unknown evolved base"))?
            .clone();
        let input_info = catalog
            .info(ingredient.registry_id())
            .ok_or_else(|| refused("unknown ingredient"))?
            .clone();
        let mut output = if base_info.full_type == recipe.result {
            base.clone()
        } else {
            let mut item = self
                .give_medical_item(actor, &recipe.result)?
                .insert
                .ok_or_else(|| refused("missing evolved output"))?;
            let max = self
                .inventory
                .catalog()
                .info(item.registry_id())
                .unwrap()
                .script
                .condition_max;
            item.set_condition(
                base.condition()
                    .unwrap_or(base_info.script.condition_max)
                    .min(max),
            )
            .ok_or_else(|| refused("invalid evolved condition"))?;
            if let Some(model) = base.model_index() {
                item.set_model_index(Some(model))
                    .ok_or_else(|| refused("invalid evolved model"))?;
            }
            if let Some(rgb) = base.packed_rgb() {
                item = item
                    .with_packed_rgb(rgb)
                    .ok_or_else(|| refused("invalid evolved color"))?;
            }
            item.with_favorite_state(base.favorite())
                .ok_or_else(|| refused("invalid evolved favorite"))?
        };
        let old_food = (base_info.script.kind == "food")
            .then(|| base.food())
            .flatten();
        let mut dish = output
            .food()
            .ok_or_else(|| refused("evolved output is not food"))?;
        let dish_info = self
            .inventory
            .catalog()
            .info(output.registry_id())
            .ok_or_else(|| refused("unknown evolved output"))?;
        if output.id() != base.id() {
            dish.nutrition = old_food.as_ref().and_then(|food| food.nutrition);
            dish.hunger_change = old_food.as_ref().and_then(|food| food.hunger_change);
            dish.base_hunger = old_food.as_ref().and_then(|food| food.base_hunger);
            dish.unhappy_change = None;
            dish.boredom_change = None;
            dish.is_cookable = recipe.cookable;
            if let Some(old) = &old_food {
                dish.thirst_change = nonzero(old.effective_thirst());
                if let (Some(age), Some(new_age)) = (old.off_age_max, dish.off_age_max) {
                    if age > 0 && age < 1_000_000_000 && new_age < 1_000_000_000 {
                        dish.age = (old.age / age as f32) * new_age as f32;
                    }
                }
            }
        }
        // Stock's food update sets this flag even while the finished dish is carried.
        dish.cooked |= has_tag(dish_info, "base:alreadycooked");
        let mut edits = Vec::new();
        let mut infection_power = None;
        let mut poison_mod_data = None;
        let mut remaining = (input_info.script.kind == "food")
            .then(|| ingredient.food())
            .flatten();
        let spice = rule.uses >= 0 && input_info.script.food.spice;
        if rule.uses >= 0 {
            if spice {
                dish.spices
                    .get_or_insert_with(Vec::new)
                    .push(input_info.full_type.clone());
            } else {
                output = output
                    .with_appended_extra_items(&[ingredient.registry_id()])
                    .ok_or_else(|| refused("invalid evolved ingredient list"))?;
            }
            let count = output
                .item_stats_fields()
                .ok_or_else(|| refused("unreadable evolved output"))?
                .extra_items;
            let occurrences = count
                .iter()
                .filter(|&&id| id == ingredient.registry_id())
                .count()
                - usize::from(!spice);
            if let Some(food) = remaining.as_mut() {
                if has_tag(dish_info, "base:herbaltea") && has_tag(&input_info, "base:herbaltea") {
                    add_herbal_effects(&mut dish, dish_info, food, &input_info, spice);
                    let raw = self
                        .inventory
                        .item_infection_power(output.id())
                        .unwrap_or(dish_info.script.food.reduce_infection_power);
                    let input_raw = self
                        .inventory
                        .item_infection_power(ingredient.id())
                        .unwrap_or(input_info.script.food.reduce_infection_power);
                    let power = item_stats::effective_infection_power(&dish, raw)
                        + item_stats::effective_infection_power(food, input_raw);
                    if power.is_finite() && power > 0.0 {
                        infection_power = Some((output.id(), power));
                    }
                }
                let raw_amount = rule.uses as f32 / 100.0;
                let spend_use = add_food(
                    &mut dish,
                    food,
                    &input_info,
                    raw_amount,
                    skill,
                    spice,
                    occurrences,
                    count.len().saturating_sub(1),
                );
                if spend_use {
                    self.spend_evolved_food_use(
                        actor,
                        job.ingredient.clone(),
                        &ingredient,
                        &input_info,
                        food,
                        &mut edits,
                    )?;
                } else {
                    let item = ingredient
                        .with_food(food)
                        .ok_or_else(|| refused("could not update ingredient"))?;
                    edits.push(super::consumption::edited(job.ingredient.clone(), item));
                }
            } else {
                edits.push(self.use_medical_item(job.ingredient.clone())?);
            }
        }
        if let Some(food) = remaining.as_mut() {
            dish.heat = nonzero((dish.heat.unwrap_or(1.0) + food.heat.unwrap_or(1.0)) / 2.0);
            let power = food.poison_power.unwrap_or_default();
            if !spice && power > 0 {
                let detection = i16::from(dish.poison_detection_level.unwrap_or(-1).max(0))
                    + i16::from(food.poison_detection_level.unwrap_or(-1));
                dish.poison_detection_level = (detection >= 0).then_some(detection.min(10) as i8);
                let total = dish.poison_power.unwrap_or_default().wrapping_add(power);
                dish.poison_power = (total != 0).then_some(total);
                food.poison_power = None;
                if let Some(edit) = edits
                    .iter_mut()
                    .find(|edit| edit.remove == Some(ingredient.id()))
                {
                    if let Some(record) = edit
                        .insert
                        .as_ref()
                        .filter(|item| item.id() == ingredient.id())
                    {
                        edit.insert = Some(
                            record
                                .with_food(food)
                                .ok_or_else(|| refused("could not clear ingredient poison"))?,
                        );
                    }
                } else {
                    let record = ingredient
                        .with_food(food)
                        .ok_or_else(|| refused("could not clear ingredient poison"))?;
                    edits.push(super::consumption::edited(job.ingredient, record));
                }
                let mut data = output.mod_data().unwrap_or_default();
                data.insert_str("addedPoisonBy", &self.character_full_name(actor));
                output = output
                    .with_mod_data(&data)
                    .ok_or_else(|| refused("could not record poison attribution"))?;
                if output.id() == base.id() {
                    let mut packet = job.base.container.encode();
                    put_i32(&mut packet, output.id());
                    data.write(&mut packet);
                    poison_mod_data = Some(packet);
                }
            }
        }
        if !output
            .item_stats_fields()
            .is_some_and(|fields| fields.custom_name)
        {
            if let Some(name) = dish_name(self.inventory.catalog(), &job.recipe, &output, &dish) {
                output = output
                    .with_display_name(&name)
                    .ok_or_else(|| refused("invalid evolved name"))?;
            }
        }
        output = output
            .with_food(&dish)
            .ok_or_else(|| refused("could not update evolved dish"))?;
        edits.insert(0, super::consumption::edited(job.base.clone(), output));

        let mut body = self.bodies[&actor].clone();
        if !spice {
            self.award_xp(actor, &mut body.condition, "Cooking", 3.0);
        }
        let mut hands = self.hands_after_edits(actor, &edits);
        let original = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        if original.0 == job.base.id {
            hands.0 = -1;
        }
        if original.1 == job.base.id {
            hands.1 = -1;
        }
        let writes = self
            .profile_write_with_hands(actor, &body, hands)
            .into_iter()
            .chain(std::iter::once(self.world_age_write()))
            .collect();
        let edits = self.inventory.commit_item_edits(&edits, writes)?;
        if let Some((id, power)) = infection_power {
            self.inventory.set_item_infection_power(id, Some(power));
        }
        let xp = (!spice).then(|| body.condition.player_xp(actor));
        self.bodies.insert(actor, body);
        for edit in edits {
            self.publish_evolved_edit(actor, edit);
        }
        if let Some(packet) = poison_mod_data {
            self.push(Target::Player(actor), PacketType::SyncItemModData, packet);
        }
        self.publish_edited_hands(actor, hands);
        if let Some(xp) = xp {
            self.push(Target::Player(actor), PacketType::PlayerXp, xp);
        }
        self.sync_carry_change(actor);
        Ok(())
    }

    fn publish_evolved_edit(&mut self, actor: i16, edit: ItemEdit) {
        if let (Some(old), Some(item)) = (edit.remove, edit.insert.as_ref()) {
            if old != item.id() {
                self.push(
                    Target::Player(actor),
                    PacketType::ReplaceInventoryItemInContainer,
                    replace_item(&edit.container, old, item),
                );
                return;
            }
            if let Some(stats) = item.food().and_then(|food| {
                item_stats::food_item_stats(
                    &edit.container,
                    item,
                    &food,
                    self.inventory.catalog(),
                    None,
                )
            }) {
                self.push(Target::Player(actor), PacketType::ItemStats, stats);
                return;
            }
        }
        self.send_medical_edits(actor, vec![edit]);
    }

    fn spend_evolved_food_use(
        &mut self,
        actor: i16,
        reference: ItemRef,
        item: &ItemRecord,
        info: &ItemInfo,
        food: &mut FoodTail,
        edits: &mut Vec<ItemEdit>,
    ) -> Result<(), Reject> {
        let script = &info.script;
        if !script.disappear_on_use {
            let record = item
                .with_food(food)
                .ok_or_else(|| refused("could not update ingredient"))?;
            edits.push(super::consumption::edited(reference, record));
            return Ok(());
        }
        let count = |food: &FoodTail| (food.hunger_change.unwrap_or_default() * 100.0).abs() as i32;
        let (remaining, record) = if food.base_hunger.unwrap_or_default() != 0.0 {
            // Food.UseAndSync spends one hundredth of raw hunger and scales the remaining food.
            let hunger = food.hunger_change.unwrap_or_default().abs();
            if count(food) > 0 {
                super::consumption::scale_food_remainder(food, 1.0 - 0.01 / hunger);
            }
            (count(food), item.with_food(food))
        } else {
            let remaining = item
                .base_fields()
                .and_then(|fields| fields.uses)
                .unwrap_or(1)
                .saturating_sub(1)
                .max(0);
            (
                remaining,
                item.with_food(food)
                    .and_then(|item| self.inventory.catalog().with_item_uses(&item, remaining)),
            )
        };
        let record = record.ok_or_else(|| refused("could not spend ingredient use"))?;

        let mut replacement = if let Some(name) = &script.replace_on_use {
            let full = if name.contains('.') {
                name.clone()
            } else {
                let (module, _) = info
                    .full_type
                    .rsplit_once('.')
                    .ok_or_else(|| refused("invalid ingredient type"))?;
                format!("{module}.{name}")
            };
            let mut edit = self.give_medical_item(actor, &full)?;
            let mut result = edit
                .insert
                .take()
                .ok_or_else(|| refused("missing used ingredient replacement"))?;
            let result_info = self
                .inventory
                .catalog()
                .info(result.registry_id())
                .ok_or_else(|| refused("unknown used ingredient replacement"))?;
            result =
                super::crafting::set_condition_from(result, &result_info.script, item, script)?;
            result = super::crafting::copy_condition_mod_data(result, item)?;
            if let Some(repairs) = item.repairs() {
                result = result
                    .with_repairs(repairs)
                    .ok_or_else(|| refused("invalid ingredient repairs"))?;
            }
            if let Some(model) = item.model_index() {
                result
                    .set_model_index(Some(model))
                    .ok_or_else(|| refused("invalid ingredient model"))?;
            }
            if let Some(rgb) = item.packed_rgb() {
                result = result
                    .with_packed_rgb(rgb)
                    .ok_or_else(|| refused("invalid ingredient color"))?;
            }
            edit.insert = Some(
                result
                    .with_favorite_state(item.favorite())
                    .ok_or_else(|| refused("invalid ingredient favorite state"))?,
            );
            edit.container = reference.container.clone();
            Some(edit)
        } else {
            None
        };
        let insert = if remaining > 0 || script.keep_on_deplete {
            Some(record)
        } else {
            replacement.take().and_then(|edit| edit.insert)
        };
        edits.push(ItemEdit {
            container: reference.container,
            remove: Some(reference.id),
            insert,
        });
        edits.extend(replacement);
        Ok(())
    }
}

fn has_tag(info: &ItemInfo, tag: &str) -> bool {
    info.script.tags.iter().any(|entry| entry == tag)
}

fn add_herbal_effects(
    dish: &mut FoodTail,
    dish_info: &ItemInfo,
    ingredient: &FoodTail,
    ingredient_info: &ItemInfo,
    spice: bool,
) {
    let sickness =
        (item_stats::effective_sickness(dish) + item_stats::effective_sickness(ingredient)).min(12);
    dish.food_sickness_change = (sickness != 0).then_some(sickness);
    dish.pain_reduction = nonzero(
        dish.pain_reduction.unwrap_or_default() + ingredient.pain_reduction.unwrap_or_default(),
    );
    let flu = dish.flu_reduction.unwrap_or_default()
        + ingredient.flu_reduction.unwrap_or_default()
        + 5 * i32::from(has_tag(ingredient_info, "base:boostsflurecovery"));
    dish.flu_reduction = (flu != 0).then_some(flu);
    dish.stress_change = nonzero(
        item_stats::effective_mood(dish, dish_info).0
            + item_stats::effective_mood(ingredient, ingredient_info).0,
    );
    let endurance = item_stats::effective_endurance(ingredient);
    if spice && endurance > 0.0 {
        dish.end_change = nonzero(item_stats::effective_endurance(dish) + endurance);
    }
}

fn dish_name(
    catalog: &ItemCatalog,
    recipe: &str,
    item: &ItemRecord,
    food: &FoodTail,
) -> Option<String> {
    let (_, short) = recipe.split_once('.')?;
    let dish_key = format!("ContextMenu_EvolvedRecipe_{short}");
    // Stock Translator.getText returns the key itself for a missing entry.
    let dish = catalog.context_menu_text(&dish_key).unwrap_or(&dish_key);
    let fields = item.item_stats_fields()?;
    let ingredients = grouped_names(
        catalog,
        fields.extra_items.iter().filter_map(|&id| catalog.info(id)),
        false,
    );
    let spices = grouped_names(
        catalog,
        food.spices
            .iter()
            .flatten()
            .filter_map(|name| catalog.lookup(name).and_then(|id| catalog.info(id))),
        true,
    );
    let format = |key: &str, values: &[&str]| {
        let mut text = catalog.context_menu_text(key)?.to_owned();
        for (index, value) in values.iter().enumerate() {
            text = text.replace(&format!("%{}", index + 1), value);
        }
        Some(text.trim().to_owned())
    };
    if ingredients.len() > 3 {
        return Some(dish.to_owned());
    }
    let join = |names: &[String]| {
        names.split_last().map_or_else(String::new, |(last, rest)| {
            if rest.is_empty() {
                last.clone()
            } else {
                let comma = catalog
                    .context_menu_text("ContextMenu_EvolvedRecipe_comma")
                    .unwrap_or(",");
                let and = catalog
                    .context_menu_text("ContextMenu_EvolvedRecipe_and")
                    .unwrap_or("and");
                format!("{} {and} {last}", rest.join(&format!("{comma} ")))
            }
        })
    };
    let addition = join(&ingredients);
    if !spices.is_empty() && spices.len() + ingredients.len() <= 3 {
        let spices = join(&spices);
        if ingredients.is_empty() {
            return format("ContextMenu_EvolvedRecipe_RecipeName", &[&spices, dish]);
        }
        return format(
            "ContextMenu_EvolvedRecipe_RecipeNameNew",
            &[&addition, dish, &spices],
        );
    }
    format("ContextMenu_EvolvedRecipe_RecipeName", &[&addition, dish])
}

fn grouped_names<'a>(
    catalog: &ItemCatalog,
    entries: impl Iterator<Item = &'a ItemInfo>,
    spices: bool,
) -> Vec<String> {
    let mut groups: Vec<(&str, String)> = Vec::new();
    let mut fallback = None;
    for info in entries.filter(|info| info.script.kind == "food") {
        if spices
            && info
                .script
                .tags
                .iter()
                .any(|tag| tag == "base:minoringredient")
        {
            continue;
        }
        let name = catalog
            .evolved_name(&info.full_type)
            .or(info.script.food.evolved_recipe_name.as_deref())
            .or_else(|| catalog.display_name(&info.full_type))
            .unwrap_or(&info.full_type);
        let Some(group) = info
            .script
            .food
            .food_type
            .as_deref()
            .filter(|&kind| kind != "NoExplicit")
        else {
            if fallback.is_none() {
                fallback = Some(name.to_owned());
            }
            continue;
        };
        let label = catalog
            .context_menu_text(&format!("ContextMenu_FoodType_{group}"))
            .unwrap_or(group);
        if let Some((_, current)) = groups.iter_mut().find(|(kind, _)| *kind == group) {
            if current != name {
                *current = label.to_owned();
            }
        } else {
            groups.push((group, name.to_owned()));
        }
    }
    if groups.is_empty() {
        return fallback.into_iter().collect();
    }
    groups.into_iter().map(|(_, label)| label).collect()
}

pub(in crate::game) fn effective_hunger(food: &FoodTail) -> f32 {
    let hunger = food.hunger_change.unwrap_or_default();
    if hunger == 0.0 {
        return hunger;
    }
    if food.cooked {
        return hunger * 1.3;
    }
    let reduction = if food.burnt {
        3.0
    } else if item_stats::stale(food) {
        1.3
    } else if item_stats::rotten(food) {
        2.2
    } else {
        return hunger;
    };
    (hunger.abs() / reduction).max(0.01).copysign(hunger)
}

fn add_food(
    dish: &mut FoodTail,
    food: &mut FoodTail,
    info: &ItemInfo,
    raw_amount: f32,
    skill: u8,
    spice: bool,
    occurrences: usize,
    previous_extras: usize,
) -> bool {
    let hunger = food.hunger_change.unwrap_or_default();
    let effective = effective_hunger(food);
    let rotten = item_stats::rotten(food);
    let mut amount = raw_amount;
    if rotten {
        let recovery = if skill >= 9 { 0.10 } else { 0.05 };
        let base = food.base_hunger.unwrap_or_default();
        // Stock passes the result of its float subtraction to DecimalFormat("#.##").
        let recovered = f64::from((base - (base - recovery * base)).abs());
        amount = ((recovered * 100.0).round_ties_even() / 100.0) as f32;
    }
    let use_all = !spice && (rotten || effective.abs() < amount);
    if !spice && effective.abs() < amount {
        amount = ((f64::from(effective.abs()) * 100.0).trunc() / 100.0) as f32;
    }
    let cooking = f32::from(skill);
    let real_used = if spice {
        raw_amount
    } else {
        amount - (3.0 * cooking / 100.0) * amount
    };
    let fraction = |value: f32| {
        if hunger == 0.0 {
            0.0
        } else {
            (value / hunger).abs().min(1.0)
        }
    };
    let effect = fraction(if spice { amount } else { real_used });
    let nutrition_scale = 1.0 + cooking / 15.0;
    let mut dish_nutrition = dish.nutrition.unwrap_or_default();
    let mut input_nutrition = food.nutrition.unwrap_or_default();
    for (dish, input) in dish_nutrition.iter_mut().zip(&mut input_nutrition) {
        *dish += *input * nutrition_scale * effect;
        *input *= 1.0 - if spice { fraction(real_used) } else { effect };
    }
    dish.nutrition = Some(dish_nutrition);
    food.nutrition = Some(input_nutrition);
    if spice {
        dish.unhappy_change = nonzero(dish.unhappy_change.unwrap_or_default() - amount * 200.0);
        dish.boredom_change = nonzero(dish.boredom_change.unwrap_or_default() - amount * 200.0);
        food.hunger_change = nonzero(hunger + real_used);
        return effective_hunger(food) > -0.01;
    }
    let change = if food.cooked {
        real_used / 1.3
    } else {
        real_used
    };
    dish.hunger_change = nonzero(dish.hunger_change.unwrap_or_default() - amount);
    dish.base_hunger = nonzero(dish.base_hunger.unwrap_or_default() - amount);
    dish.dangerous_uncooked |= food.dangerous_uncooked && !food.cooked && !food.burnt;
    let extra_mood = if previous_extras as i32 - 2 > i32::from(skill) {
        previous_extras as i32 - 2 - i32::from(skill) * 3
    } else {
        0
    };
    let mood = (dish.unhappy_change.unwrap_or_default()
        - (5 - (occurrences as i32 + extra_mood) * 5) as f32)
        .min(25.0);
    dish.unhappy_change = nonzero(mood);
    let thirst = food.thirst_change.unwrap_or_default() * nutrition_scale * effect;
    if !info.script.tags.iter().any(|tag| tag == "base:driedfood") {
        dish.thirst_change = nonzero(dish.thirst_change.unwrap_or_default() + thirst);
    }
    food.thirst_change = nonzero(food.effective_thirst() - thirst);
    food.hunger_change = nonzero(hunger + change);
    food.base_hunger = nonzero(food.base_hunger.unwrap_or_default() + change);
    let effective_unhappy = item_stats::effective_mood(food, info).2;
    food.unhappy_change = nonzero(effective_unhappy * (1.0 - effect));
    if let Some(fatigue) = food.fatigue_change.filter(|&value| value < 0.0) {
        dish.fatigue_change = nonzero(fatigue * effect);
        food.fatigue_change = nonzero(fatigue * (1.0 - effect));
    }
    use_all || effective_hunger(food) >= -0.02
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::{craft_content::Catalog, GameData};
    use nec_persist::MemoryStore;
    use nec_proto::services::{put_i32, put_utf};
    use std::path::Path;

    #[test]
    fn stock_evolved_toast_stays_cooked_after_adding_toppings() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.craft_catalog = Catalog::load(&assets);
        game.prepare_character(1, "cook", 0, &[], &[], &[]).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let reference = |id| ItemRef {
            container: root.clone(),
            id,
        };
        for (id, name) in [(10, "Base.Toast"), (11, "Base.Cheese")] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
        }
        game.finish_evolved(
            1,
            Job {
                recipe: "Base.Toast".into(),
                base: reference(10),
                ingredient: reference(11),
                duration: 2000,
            },
        )
        .unwrap();
        let toast = game.lookup_medical_item(&reference(10)).unwrap();
        assert!(toast.food().unwrap().cooked);
    }

    #[test]
    fn stock_evolved_zero_limit_allows_the_first_ingredient() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(MemoryStore::new()), 19);
        let catalog = inventory.catalog();
        let recipes = Catalog::load(&assets);
        let tomato_id = catalog.lookup("Base.Tomato").unwrap();
        let tomato = inventory.build_item(tomato_id, 11).unwrap();
        let spice = inventory
            .build_item(catalog.lookup("Base.CilantroSeed").unwrap(), 12)
            .unwrap();
        for id in ["Base.Burrito2", "Base.Pizza2"] {
            let recipe = &recipes.evolved[id];
            assert_eq!(recipe.max_ingredients, 0);
            let base = inventory
                .build_item(catalog.lookup(&recipe.base).unwrap(), 10)
                .unwrap();
            assert!(validate(catalog, id, recipe, &base, &tomato, 0, false).is_ok());
            let filled = base.with_appended_extra_items(&[tomato_id]).unwrap();
            assert!(validate(catalog, id, recipe, &filled, &tomato, 0, false).is_err());
            assert!(validate(catalog, id, recipe, &filled, &spice, 0, false).is_ok());
        }
    }

    #[test]
    fn stock_evolved_vessel_names_preserve_missing_translation_keys() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(MemoryStore::new()), 19);
        let catalog = inventory.catalog();
        for (case, item, ingredient, expected) in [
            (
                "Base.HotDrinkTeaCeramic",
                "Base.HotDrinkTeaCeramic",
                "Base.Coffee2",
                "Coffee ContextMenu_EvolvedRecipe_HotDrinkTeaCeramic",
            ),
            (
                "Base.Omelette Forged",
                "Base.OmeletteRecipeForged",
                "Base.Tomato",
                "Tomato ContextMenu_EvolvedRecipe_Omelette Forged",
            ),
        ] {
            let item = inventory
                .build_item(catalog.lookup(item).unwrap(), 10)
                .unwrap()
                .with_appended_extra_items(&[catalog.lookup(ingredient).unwrap()])
                .unwrap();
            assert_eq!(
                dish_name(catalog, case, &item, &item.food().unwrap()).as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn stock_evolved_poison_uses_the_cook_knowledge_and_moves_only_existing_power() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.craft_catalog = Catalog::load(&assets);
        game.prepare_character(1, "cook", 0, &[], &[], &[]).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let reference = |id| ItemRef {
            container: root.clone(),
            id,
        };
        let catalog = game.inventory.catalog();
        let make = |name, id| {
            game.inventory
                .build_item(catalog.lookup(name).unwrap(), id)
                .unwrap()
        };
        let tomato = catalog.lookup("Base.Tomato").unwrap();
        let salad = make("Base.Salad", 10)
            .with_appended_extra_items(&[tomato, tomato])
            .unwrap();
        let insect = make("Base.Millipede", 11);
        let mushroom = make("Base.MushroomGeneric1", 12);
        let mut insect_food = insect.food().unwrap();
        assert_eq!(insect_food.poison_power, Some(1));
        insect_food.poison_detection_level = Some(1);
        let insect = insect.with_food(&insect_food).unwrap();
        let mut mushroom_food = mushroom.food().unwrap();
        mushroom_food.poison_detection_level = Some(2);
        mushroom_food.poison_power = Some(10);
        let mushroom = mushroom.with_food(&mushroom_food).unwrap();
        let full = salad.with_appended_extra_items(&[tomato; 4]).unwrap();
        let recipe = &game.craft_catalog.evolved["Base.Salad"];
        assert!(validate(catalog, "Base.Salad", recipe, &full, &mushroom, 10, false).is_err());
        assert!(validate(catalog, "Base.Salad", recipe, &full, &mushroom, 10, true).is_ok());
        game.inventory.insert_item(&root, salad.clone()).unwrap();
        game.inventory.insert_item(&root, insect.clone()).unwrap();
        game.inventory.insert_item(&root, mushroom).unwrap();
        let job = |id| Job {
            recipe: "Base.Salad".into(),
            base: reference(10),
            ingredient: reference(id),
            duration: 2000,
        };
        assert!(!game.evolved_known_poison(1, 8, &insect));
        assert!(game.evolved_known_poison(1, 9, &insect));
        assert!(game.evolved_inputs(1, &job(11), 10).is_err());
        let salad = salad.with_appended_extra_items(&[tomato]).unwrap();
        game.inventory.remove_item(&root, 10).unwrap();
        game.inventory.insert_item(&root, salad).unwrap();
        game.bodies
            .get_mut(&1)
            .unwrap()
            .condition
            .set_skill_level("Cooking", 10);
        game.finish_evolved(1, job(11)).unwrap();
        let prepared = game.lookup_medical_item(&reference(10)).unwrap();
        assert_eq!(
            prepared.item_stats_fields().unwrap().extra_items,
            [tomato; 3]
        );
        assert_eq!(prepared.food().unwrap().poison_power, Some(1));
        assert_eq!(
            prepared.mod_data().unwrap().get_str("addedPoisonBy"),
            Some(game.character_full_name(1).as_str())
        );
        let used = game
            .lookup_medical_item(&reference(11))
            .unwrap()
            .food()
            .unwrap();
        assert_eq!(used.hunger_change, insect_food.hunger_change);
        assert_eq!(used.poison_power, None);
        assert!(game.evolved_inputs(1, &job(11), 10).is_err());

        game.finish_evolved(1, job(12)).unwrap();
        let prepared = game.lookup_medical_item(&reference(10)).unwrap();
        let food = prepared.food().unwrap();
        assert_eq!(prepared.item_stats_fields().unwrap().extra_items.len(), 4);
        assert_eq!(
            (food.poison_power, food.poison_detection_level),
            (Some(11), Some(3))
        );
        let used = game
            .lookup_medical_item(&reference(12))
            .unwrap()
            .food()
            .unwrap();
        assert_eq!(used.poison_power, None);
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::SyncItemModData));
    }

    #[test]
    fn stock_evolved_herbal_tea_applies_the_remedies_when_drunk() {
        use nec_proto::{
            fluid::FluidContainer,
            health::{ENDURANCE, FOOD_SICKNESS, STRESS},
        };

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.craft_catalog = Catalog::load(&assets);
        game.prepare_character(1, "cook", 0, &[], &[], &[]).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let reference = |id| ItemRef {
            container: root.clone(),
            id,
        };
        let catalog = game.inventory.catalog();
        let tea = catalog.lookup("Base.HotDrinkWhite").unwrap();
        let mug = game
            .inventory
            .build_item(catalog.lookup("Base.MugWhite").unwrap(), 10)
            .unwrap();
        let mug = FluidContainer::filled(0.2, "Mug", "Water", 0.2)
            .unwrap()
            .write_item(&mug)
            .unwrap();
        game.inventory.insert_item(&root, mug).unwrap();

        let mut tea_id = 10;
        for (index, herb) in [
            "Teabag2",
            "BlackSage",
            "CommonMallow",
            "ChamomileDried",
            "Ginseng",
            "LemonGrass",
            "Lavender",
            "Marigold",
        ]
        .into_iter()
        .enumerate()
        {
            let registry = game
                .inventory
                .catalog()
                .lookup(&format!("Base.{herb}"))
                .unwrap();
            let ingredient = game
                .inventory
                .build_item(registry, 11 + index as i32)
                .unwrap();
            let ingredient_id = ingredient.id();
            game.inventory.insert_item(&root, ingredient).unwrap();
            game.finish_evolved(
                1,
                Job {
                    recipe: "Base.HotDrinkWhite".into(),
                    base: reference(tea_id),
                    ingredient: reference(ingredient_id),
                    duration: 2000,
                },
            )
            .unwrap();
            if index == 0 {
                tea_id = game
                    .inventory
                    .items_in(&root)
                    .unwrap()
                    .iter()
                    .find(|item| item.registry_id() == tea)
                    .unwrap()
                    .id();
            }
        }
        let food = game
            .lookup_medical_item(&reference(tea_id))
            .unwrap()
            .food()
            .unwrap();
        assert_eq!(food.pain_reduction, Some(7.0));
        assert_eq!(food.flu_reduction, Some(10));
        assert_eq!(food.end_change, Some(0.02));
        assert_eq!(food.food_sickness_change, Some(-12));
        assert_eq!(food.stress_change, Some(-0.01));
        assert_eq!(game.inventory.item_infection_power(tea_id), Some(1.0));

        let condition = &mut game.bodies.get_mut(&1).unwrap().condition;
        condition.stats[FOOD_SICKNESS] = 30.0;
        condition.stats[ENDURANCE] = 0.5;
        condition.stats[STRESS] = 0.4;
        game.finish_consumption(
            1,
            super::super::Job {
                action: super::super::HealthAction::Eat,
                patient: 1,
                part: None,
                item: Some(reference(tea_id)),
                sheet: None,
                water: None,
                recipe: None,
                apply: false,
                hand_pain: false,
                portion: 0.5,
                duration: 232,
                drink: None,
            },
        )
        .unwrap();
        let condition = &game.bodies[&1].condition;
        assert_eq!(condition.body.pain_reduction, 3.5);
        assert_eq!(condition.body.cold_reduction, 5.0);
        assert_eq!(condition.reduce_infection_power, 1.0);
        assert_eq!(condition.stats[FOOD_SICKNESS], 24.0);
        assert!((condition.stats[ENDURANCE] - 0.51).abs() < 1e-6);
        assert!((condition.stats[STRESS] - 0.395).abs() < 1e-6);
        assert_eq!(game.inventory.item_infection_power(tea_id), Some(1.0));
        game.inventory.player_left(1);
        assert_eq!(game.inventory.item_infection_power(tea_id), None);
    }

    #[test]
    fn stock_evolved_spoiled_portions_follow_both_skill_tiers() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(MemoryStore::new()), 19);
        let catalog = inventory.catalog();
        let recipes = Catalog::load(&assets);
        let recipe = &recipes.evolved["Base.Salad"];
        let build = |name, id| {
            inventory
                .build_item(catalog.lookup(name).unwrap(), id)
                .unwrap()
        };
        let bowl = build("Base.Bowl", 40);
        let tomato = build("Base.Tomato", 41);
        let info = catalog.info(tomato.registry_id()).unwrap().clone();
        let mut rotten_tomato = tomato.food().unwrap();
        rotten_tomato.age = 15.0;
        rotten_tomato.base_hunger = Some(-0.15);
        rotten_tomato.hunger_change = Some(-0.15);
        let tomato = tomato.with_food(&rotten_tomato).unwrap();
        assert!(validate(catalog, "Base.Salad", recipe, &bowl, &tomato, 6, false).is_err());
        let mut remainders = Vec::new();
        for (skill, expected) in [(7, 0.01), (8, 0.01), (9, 0.02), (10, 0.02)] {
            assert!(validate(catalog, "Base.Salad", recipe, &bowl, &tomato, skill, false).is_ok());
            let mut dish = FoodTail::default();
            let mut ingredient = rotten_tomato.clone();
            assert!(add_food(
                &mut dish,
                &mut ingredient,
                &info,
                0.06,
                skill,
                false,
                0,
                0
            ));
            assert_eq!(dish.hunger_change, Some(-expected));
            assert_eq!(dish.base_hunger, Some(-expected));
            let portion = expected - (3.0 * f32::from(skill) / 100.0) * expected;
            remainders.push((ingredient, -0.15 + portion));
        }
        let basil = build("Base.Basil", 42);
        let basil_info = catalog.info(basil.registry_id()).unwrap().clone();
        let mut ingredient = basil.food().unwrap();
        ingredient.age = 15.0;
        let mut dish = FoodTail::default();
        assert!(add_food(
            &mut dish,
            &mut ingredient,
            &basil_info,
            0.01,
            9,
            true,
            0,
            1
        ));
        assert!(dish.hunger_change.is_none() && ingredient.hunger_change.is_none());
        assert_eq!(dish.nutrition.unwrap()[0], 0.0);

        let mut game = Game::new(inventory);
        let reference = |id| ItemRef {
            container: ContainerId::PlayerInventory { player: 1 },
            id,
        };
        for (mut food, base_hunger) in remainders {
            let mut edits = Vec::new();
            game.spend_evolved_food_use(1, reference(41), &tomato, &info, &mut food, &mut edits)
                .unwrap();
            let [edit] = edits.as_slice() else {
                panic!("expected one retained ingredient")
            };
            let retained = edit.insert.as_ref().unwrap();
            let food = retained.food().unwrap();
            assert_eq!(retained.id(), 41);
            assert_eq!(food.base_hunger, Some(base_hunger));
            assert!((food.hunger_change.unwrap() - (base_hunger + 0.01)).abs() < 1e-6);
        }
        let mut edits = Vec::new();
        game.spend_evolved_food_use(
            1,
            reference(42),
            &basil,
            &basil_info,
            &mut ingredient,
            &mut edits,
        )
        .unwrap();
        let [edit] = edits.as_slice() else {
            panic!("expected one depleted spice")
        };
        assert_eq!(edit.remove, Some(42));
        assert!(edit.insert.is_none());
    }

    #[test]
    fn stock_evolved_cooking_gates_and_cooked_portions() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.craft_catalog = Catalog::load(&assets);
        assert!(game
            .craft_catalog
            .evolved
            .values()
            .all(|recipe| !recipe.allow_frozen));
        game.prepare_character(1, "cook", 0, &[], &[], &[]).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let catalog = game.inventory.catalog();
        let build = |name, id| {
            game.inventory
                .build_item(catalog.lookup(name).unwrap(), id)
                .unwrap()
        };
        let bowl = build("Base.Bowl", 30);
        let raw = build("Base.Potato", 31);
        let tomato = build("Base.Tomato", 32);
        let mut potato = raw.food().unwrap();
        potato.cooked = true;
        let cooked = raw.with_food(&potato).unwrap();
        potato.is_frozen = true;
        potato.freezing_time = Some(100.0);
        let frozen = raw.with_food(&potato).unwrap();
        potato.cooked = false;
        potato.is_frozen = false;
        potato.freezing_time = None;
        potato.burnt = true;
        let burnt = raw.with_food(&potato).unwrap();
        let salad = &game.craft_catalog.evolved["Base.Salad"];
        assert!(validate(catalog, "Base.Salad", salad, &bowl, &raw, 0, false).is_err());
        assert!(validate(catalog, "Base.Salad", salad, &bowl, &burnt, 0, false).is_err());
        assert!(validate(catalog, "Base.Salad", salad, &bowl, &frozen, 0, false).is_err());
        assert!(validate(catalog, "Base.Salad", salad, &bowl, &cooked, 0, false).is_ok());

        let sandwich = build("Base.Sandwich", 33);
        let mut sandwich_food = sandwich.food().unwrap();
        sandwich_food.cooked = true;
        let sandwich = sandwich.with_food(&sandwich_food).unwrap();
        let cooked_base = &game.craft_catalog.evolved["Base.Sandwich"];
        assert!(validate(
            catalog,
            "Base.Sandwich",
            cooked_base,
            &sandwich,
            &tomato,
            0,
            false
        )
        .is_ok());
        sandwich_food.is_frozen = true;
        let frozen_sandwich = sandwich.with_food(&sandwich_food).unwrap();
        assert!(validate(
            catalog,
            "Base.Sandwich",
            cooked_base,
            &frozen_sandwich,
            &tomato,
            0,
            false
        )
        .is_err());

        let soup = build("Base.PotOfSoupRecipe", 34)
            .with_appended_extra_items(&[catalog.lookup("Base.Carrots").unwrap()])
            .unwrap();
        let mut soup_food = soup.food().unwrap();
        soup_food.cooked = true;
        let soup = soup.with_food(&soup_food).unwrap();
        assert!(validate(
            catalog,
            "Base.Soup",
            &game.craft_catalog.evolved["Base.Soup"],
            &soup,
            &tomato,
            0,
            false
        )
        .is_err());

        let reference = |id| ItemRef {
            container: root.clone(),
            id,
        };
        let job = Job {
            recipe: "Base.Salad".into(),
            base: reference(30),
            ingredient: reference(31),
            duration: 2000,
        };
        game.inventory.insert_item(&root, bowl).unwrap();
        game.inventory.insert_item(&root, cooked.clone()).unwrap();
        assert!(game.evolved_inputs(1, &job, 0).is_ok());
        game.inventory.remove_item(&root, 31).unwrap();
        game.inventory.insert_item(&root, frozen).unwrap();
        assert!(game.finish_evolved(1, job.clone()).is_err());
        assert!(game
            .inventory
            .items_in(&root)
            .unwrap()
            .iter()
            .any(|item| item.id() == 30));
        game.inventory.remove_item(&root, 31).unwrap();
        game.inventory.insert_item(&root, cooked).unwrap();
        game.finish_evolved(1, job).unwrap();
        let items = game.inventory.items_in(&root).unwrap();
        let remaining = items
            .iter()
            .find(|item| item.id() == 31)
            .unwrap()
            .food()
            .unwrap();
        assert!(remaining.cooked);
        assert!((remaining.hunger_change.unwrap() - (-0.18 + 0.09 / 1.3)).abs() < 1e-5);
        assert_eq!(remaining.nutrition.unwrap()[0], 35.0);
    }

    #[test]
    fn stock_evolved_water_gates_and_coffee_effects_follow_the_vessel() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.craft_catalog = Catalog::load(&assets);
        game.prepare_character(1, "cook", 0, &[], &[], &[]).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let catalog = game.inventory.catalog();
        let build = |name, id| {
            game.inventory
                .build_item(catalog.lookup(name).unwrap(), id)
                .unwrap()
        };
        let fill = |item: &ItemRecord, capacity, vessel, fluid, amount| {
            nec_proto::fluid::FluidContainer::filled(capacity, vessel, fluid, amount)
                .unwrap()
                .write_item(item)
                .unwrap()
        };
        let low_pot = fill(&build("Base.Pot", 20), 1.5, "Pot", "Water", 1.3);
        let soup_pot = fill(&build("Base.Pot", 21), 1.5, "Pot", "Water", 1.35);
        let low_mug = fill(&build("Base.MugWhite", 22), 0.2, "Mug", "Water", 0.18);
        let wrong_mug = fill(&build("Base.MugWhite", 23), 0.2, "Mug", "Cola", 0.2);
        let coffee_mug = fill(&build("Base.MugWhite", 24), 0.2, "Mug", "Water", 0.1995);
        let carrots = build("Base.Carrots", 25);
        let coffee = build("Base.Coffee2", 26);
        let soup = &game.craft_catalog.evolved["Base.Soup"];
        assert!(validate(catalog, "Base.Soup", soup, &low_pot, &carrots, 0, false).is_err());
        assert!(validate(catalog, "Base.Soup", soup, &soup_pot, &carrots, 0, false).is_ok());
        let beverage = &game.craft_catalog.evolved["Base.HotDrinkWhite"];
        assert!(validate(
            catalog,
            "Base.HotDrinkWhite",
            beverage,
            &low_mug,
            &coffee,
            0,
            false
        )
        .is_err());
        assert!(validate(
            catalog,
            "Base.HotDrinkWhite",
            beverage,
            &wrong_mug,
            &coffee,
            0,
            false
        )
        .is_err());
        assert_eq!(coffee.food().unwrap().fatigue_change, Some(-0.5));
        game.inventory.insert_item(&root, coffee_mug).unwrap();
        game.inventory.insert_item(&root, coffee).unwrap();
        let reference = |id| ItemRef {
            container: root.clone(),
            id,
        };
        game.finish_evolved(
            1,
            Job {
                recipe: "Base.HotDrinkWhite".into(),
                base: reference(24),
                ingredient: reference(26),
                duration: 2000,
            },
        )
        .unwrap();
        let items = game.inventory.items_in(&root).unwrap();
        assert!(items.iter().all(|item| item.id() != 24));
        let registry = game
            .inventory
            .catalog()
            .lookup("Base.HotDrinkWhite")
            .unwrap();
        let drink = items
            .iter()
            .find(|item| item.registry_id() == registry)
            .unwrap()
            .food()
            .unwrap();
        let coffee = items
            .iter()
            .find(|item| item.id() == 26)
            .unwrap()
            .food()
            .unwrap();
        assert!(drink.is_cookable);
        assert!((drink.thirst_change.unwrap() + 0.1).abs() < 1e-5);
        assert!((drink.fatigue_change.unwrap() + 0.5 / 6.0).abs() < 1e-5);
        assert!((coffee.fatigue_change.unwrap() + 0.5 * (5.0 / 6.0)).abs() < 1e-5);
    }

    #[test]
    fn stock_evolved_recipe_replaces_bowl_and_commits_incremental_ingredients() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 19));
        game.craft_catalog = Catalog::load(&assets);
        assert_eq!(game.craft_catalog.evolved.len(), 63);
        assert_eq!(
            game.craft_catalog.evolved["Base.SaladClay"].template,
            "Salad"
        );
        assert_eq!(
            game.craft_catalog.evolved["Base.AddBaitToChum"].result,
            "Base.Chum"
        );
        game.prepare_character(1, "cook", 0, &[], &[], &[]).unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let wire_root = ContainerId::PlayerInventory { player: 0 };
        let other = ContainerId::PlayerInventory { player: 2 };
        game.slots.insert(1, 0);
        let catalog = game.inventory.catalog();
        let chum = game
            .inventory
            .build_item(catalog.lookup("Base.Chum").unwrap(), 9)
            .unwrap();
        assert_eq!(chum.saved_display_name(), Some("Chum Base"));
        assert!(!chum.item_stats_fields().unwrap().custom_name);
        let records = [
            ("Base.Bowl", 10),
            ("Base.Carrots", 11),
            ("Base.Tomato", 12),
            ("Base.Salt", 13),
            ("Base.Salt", 14),
            ("Base.Nails", 15),
        ]
        .map(|(full_type, id)| {
            game.inventory
                .build_item(catalog.lookup(full_type).unwrap(), id)
                .unwrap()
        });
        for item in records {
            game.inventory.insert_item(&root, item).unwrap();
        }
        let request = |base, ingredient, source: &ContainerId| {
            let mut args = Vec::new();
            put_i32(&mut args, 3);
            args.push(1);
            put_utf(&mut args, "recipe");
            args.push(22);
            put_utf(&mut args, "Base.Salad");
            for (key, container, id) in [
                ("baseItem", &wire_root, base),
                ("usedItem", source, ingredient),
            ] {
                args.push(1);
                put_utf(&mut args, key);
                args.push(6);
                args.extend(container.encode());
                put_i32(&mut args, id);
            }
            TimedRequest {
                kind: "ISAddItemInRecipe".to_owned(),
                name: String::new(),
                object: None,
                equip: None,
                wear_item: None,
                lock: None,
                health: None,
                arguments: args,
            }
        };
        assert!(game.prepare_evolved(1, &request(10, 10, &root)).is_err());
        assert!(game.prepare_evolved(1, &request(10, 13, &root)).is_err());
        assert!(game.prepare_evolved(1, &request(10, 15, &root)).is_err());
        assert!(game.prepare_evolved(1, &request(10, 11, &other)).is_err());
        let first = game
            .prepare_evolved(1, &request(10, 11, &wire_root))
            .unwrap();
        assert_eq!(first.duration, 2000);
        let mut mark = nec_proto::classes::LuaTable::default();
        mark.insert_str(Game::ITEM_NO_RECIPES, &game.character_full_name(1));
        for id in [10, 11] {
            let original = game
                .inventory
                .items_in(&root)
                .unwrap()
                .into_iter()
                .find(|item| item.id() == id)
                .unwrap();
            let edit = |record| ItemEdit {
                container: root.clone(),
                remove: Some(id),
                insert: Some(record),
            };
            game.inventory
                .apply_item_edits(&[edit(original.with_mod_data(&mark).unwrap())], Vec::new())
                .unwrap();
            assert!(game
                .prepare_evolved(1, &request(10, 11, &wire_root))
                .is_err());
            assert!(game.finish_evolved(1, first.clone()).is_err());
            game.inventory
                .apply_item_edits(&[edit(original)], Vec::new())
                .unwrap();
        }
        game.finish_evolved(1, first).unwrap();
        let items = game.inventory.items_in(&root).unwrap();
        let registry = game.inventory.catalog().lookup("Base.Salad").unwrap();
        let salad = items
            .iter()
            .find(|item| item.registry_id() == registry)
            .unwrap();
        let salad_id = salad.id();
        assert_ne!(salad_id, 10);
        assert_eq!(salad.saved_display_name().as_deref(), Some("Carrot Salad"));
        let carrots = items.iter().find(|item| item.id() == 11).unwrap();
        assert_eq!(carrots.food().unwrap().hunger_change, Some(-0.04));
        let tomato = game
            .prepare_evolved(1, &request(salad_id, 12, &root))
            .unwrap();
        game.finish_evolved(1, tomato).unwrap();
        let xp = game.bodies[&1].condition.player_xp(1);
        let salt = game
            .prepare_evolved(1, &request(salad_id, 13, &root))
            .unwrap();
        game.finish_evolved(1, salt).unwrap();
        assert_eq!(game.bodies[&1].condition.player_xp(1), xp);
        assert!(game
            .prepare_evolved(1, &request(salad_id, 14, &root))
            .is_err());
        let items = game.inventory.items_in(&root).unwrap();
        let salad = items.iter().find(|item| item.id() == salad_id).unwrap();
        let food = salad.food().unwrap();
        assert_eq!(
            salad.saved_display_name().as_deref(),
            Some("Vegetable Salad")
        );
        assert_eq!(food.spices.as_deref(), Some(&["Base.Salt".to_owned()][..]));
        assert_eq!(food.nutrition.unwrap()[0], 19.5);
        let catalog = game.inventory.catalog();
        let script = &catalog.info(registry).unwrap().script;
        assert!((catalog.food_actual_weight(salad, script).unwrap() - 0.74).abs() < 1e-5);
    }
}
