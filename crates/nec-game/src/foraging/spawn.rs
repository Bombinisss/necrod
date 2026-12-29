use super::definitions::{ItemDefinition, Spawn};
use crate::body_damage::{coverage, Part};
use crate::inventory::{Inventory, Reject};
use crate::loot::Rng;
use nec_proto::classes::FoodTail;
use nec_proto::item::ItemRecord;

pub fn collect(
    inventory: &mut Inventory,
    definition: &ItemDefinition,
    full_type: &str,
    count: u32,
    world_age: f64,
    level: u32,
    trap_sizes: &[(u32, u32)],
    rng: &mut Rng,
) -> Result<Vec<ItemRecord>, Reject> {
    let mut items = Vec::new();
    for _ in 0..count {
        items.push(create(inventory, definition.registry_id)?);
    }
    for rule in &definition.spawn {
        if let Spawn::WildCrop {
            registry,
            chance,
            amount,
        } = *rule
        {
            if rng.below(100) < chance {
                for _ in 0..=rng.below(amount) {
                    items.push(create(inventory, registry)?);
                }
            }
            continue;
        }
        let catalog = inventory.catalog();
        let info = catalog
            .info(definition.registry_id)
            .ok_or(Reject::NotInSource)?;
        let script = &info.script;
        if let Spawn::Poison {
            chance,
            power,
            detection,
        } = *rule
        {
            if chance > 0
                && power.1 > 0
                && rng.below(100) < chance + (10_u32.saturating_sub(level) * 3)
            {
                for item in &mut items {
                    alter_food(item, |food| {
                        food.poison_power =
                            Some((power.0 + rng.below(power.1 - power.0) + 1) as i8);
                        food.poison_detection_level = Some(detection);
                    })?;
                }
            }
            continue;
        }
        for item in &mut items {
            match *rule {
                Spawn::RandomAge => alter_food(item, |food| {
                    let (fresh, rotten) = age_limits(food);
                    food.age = if rng.below(10) < level {
                        between(rng, 0.0, fresh / 2.0)
                    } else if rng.below(3) <= level {
                        between(rng, 0.0, fresh)
                    } else {
                        between(rng, fresh, rotten)
                    };
                })?,
                Spawn::WorldAge => alter_food(item, |food| food.age = world_age as f32)?,
                Spawn::WildFood => {
                    if let Some(name) = catalog.display_name(full_type) {
                        if let Some(renamed) = item.with_display_name(&format!("{name} (Wild)")) {
                            *item = renamed;
                        }
                    }
                    let size =
                        (rng.below(45) + 5) as f32 / 100.0 + (rng.below(level) + 1) as f32 * 0.05;
                    alter_food(item, |food| {
                        if food
                            .base_hunger
                            .is_some_and(|hunger| hunger <= -0.02 && hunger * size <= -0.01)
                        {
                            scale_hunger(food, size);
                        }
                        scale_nutrition(food, size);
                    })?;
                }
                Spawn::DeadAnimal => {
                    for &(min, max) in trap_sizes {
                        let Some(food) = item.food() else { break };
                        let typical = food.base_hunger.unwrap_or_default() * -100.0;
                        if typical <= 0.0 {
                            break;
                        }
                        let size = (min + rng.below(max - min)) as f32 / typical;
                        let weight = catalog
                            .food_actual_weight(item, script)
                            .unwrap_or(script.weight)
                            * size;
                        if let Some(weighed) = item.with_custom_weight(weight) {
                            *item = weighed;
                        }
                        alter_food(item, |food| {
                            scale_hunger(food, size);
                            scale_nutrition(food, size);
                        })?;
                    }
                    alter_food(item, |food| {
                        let (fresh, rotten) = age_limits(food);
                        let lower = if rng.below(10) < 3 {
                            fresh * 0.75
                        } else {
                            fresh
                        };
                        food.age = between(rng, lower, rotten);
                    })?;
                }
                Spawn::Generic | Spawn::JunkWeapon => {
                    if *rule == Spawn::Generic && script.kind == "drainable" {
                        let fraction = between(rng, 0.0, 1.0);
                        let uses =
                            (fraction / script.use_delta.unwrap_or(1.0 / 32.0)).round() as i32;
                        if let Some(charged) = catalog.with_item_uses(item, uses) {
                            *item = charged;
                        }
                    }
                    if script.condition_max > 0 {
                        item.set_condition(1 + rng.below(u32::from(script.condition_max)) as u8);
                    }
                }
                Spawn::Clothing if !script.cosmetic => {
                    randomize_clothing(
                        item,
                        &script.blood_location,
                        script.condition_max,
                        script.can_have_holes,
                        rng,
                    );
                }
                Spawn::Clothing | Spawn::Poison { .. } | Spawn::WildCrop { .. } => {}
            }
        }
    }
    Ok(items)
}

fn create(inventory: &mut Inventory, registry: i16) -> Result<ItemRecord, Reject> {
    let id = inventory.allocate_container_id();
    inventory
        .build_item(registry, id)
        .ok_or(Reject::Unsupported("cannot create forage item"))
}

fn alter_food(item: &mut ItemRecord, change: impl FnOnce(&mut FoodTail)) -> Result<(), Reject> {
    if let Some(mut food) = item.food() {
        change(&mut food);
        *item = item
            .with_food(&food)
            .ok_or(Reject::Unsupported("invalid forage food"))?;
    }
    Ok(())
}

fn between(rng: &mut Rng, min: f32, max: f32) -> f32 {
    min + (max - min) * (((rng.next_u64() >> 40) as f32) / 16_777_216.0)
}

fn age_limits(food: &FoodTail) -> (f32, f32) {
    let fresh = food.off_age.unwrap_or(1_000_000_000) as f32;
    (fresh, food.off_age_max.unwrap_or(1_000_000_000) as f32)
}

fn scale_hunger(food: &mut FoodTail, size: f32) {
    food.base_hunger = food.base_hunger.map(|value| value * size);
    food.hunger_change = food.hunger_change.map(|value| value * size);
}

fn scale_nutrition(food: &mut FoodTail, size: f32) {
    food.nutrition = food
        .nutrition
        .map(|values| values.map(|value| value * size));
}

fn randomize_clothing(
    item: &mut ItemRecord,
    locations: &[String],
    maximum: u8,
    holes: bool,
    rng: &mut Rng,
) {
    let Some(mut clothing) = item.clothing() else {
        return;
    };
    if rng.below(100) < 25 {
        clothing.wetness = Some(rng.below(100) as f32);
    }
    let mut parts = Vec::new();
    for location in locations {
        for part in coverage(location) {
            let index = part as usize;
            if !parts.contains(&index) {
                parts.push(index);
            }
        }
        if matches!(
            location.as_str(),
            "Bag"
                | "ShirtNoSleeves"
                | "JumperNoSleeves"
                | "Shirt"
                | "ShirtLongSleeves"
                | "Jumper"
                | "Jacket"
                | "LongJacket"
        ) && !parts.contains(&Part::ALL.len())
        {
            parts.push(Part::ALL.len());
        }
    }
    if let Some(mut visual) = item.visual().filter(|_| !parts.is_empty()) {
        let count = parts.len() as u32;
        for (index, chance, total) in [
            (1, 75, &mut clothing.dirtyness),
            (0, 25, &mut clothing.blood_level),
        ] {
            if rng.below(100) < chance {
                visual.arrays[index].resize(Part::ALL.len() + 1, 0);
                for _ in 0..count {
                    let part = parts[rng.below(count) as usize];
                    visual.arrays[index][part] = ((1 + rng.below(100)) * 255 / 100) as u8;
                }
                *total = Some(
                    parts
                        .iter()
                        .map(|&part| f32::from(visual.arrays[index][part]) / 255.0 * 100.0)
                        .sum::<f32>()
                        / count as f32,
                );
            }
        }
        if rng.below(100) < 33 {
            let condition = item.condition().unwrap_or(maximum);
            let condition = if holes {
                let mut next = condition;
                let rolls = rng.below(count + 1);
                if rolls > 0 {
                    visual.arrays[2].resize(Part::ALL.len() + 1, 0);
                }
                for _ in 0..rolls {
                    let part = parts[rng.below(count) as usize];
                    if visual.arrays[2][part] == 0 {
                        visual.arrays[2][part] = 255;
                        next = next.saturating_sub((maximum / count as u8).max(1));
                    }
                }
                next
            } else {
                1 + rng.below(u32::from(condition)) as u8
            };
            item.set_condition(condition);
        }
        item.set_visual(&visual);
    }
    item.set_clothing_tail(&clothing);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foraging::definitions::Definitions;
    use std::path::Path;

    #[test]
    fn foraging_spawn_applies_stock_wild_food_and_dead_animal_rules() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
        let definitions = Definitions::load(&assets, inventory.catalog()).unwrap();
        let name = "Base.HollyBerry";
        let definition = &definitions.items[name];
        let mut rng = Rng::new(29);
        let items = collect(&mut inventory, definition, name, 3, 10.0, 0, &[], &mut rng).unwrap();
        assert_eq!(items.len(), 3);
        for item in items {
            assert!(item.saved_display_name().unwrap().ends_with(" (Wild)"));
            let food = item.food().unwrap();
            assert!((6..=10).contains(&food.poison_power.unwrap()));
            assert_eq!(food.poison_detection_level, Some(5));
            assert!(food.age <= food.off_age_max.unwrap() as f32);
        }
        let name = "Base.DeadMouse";
        assert!(!definitions.trap_sizes[name].is_empty());
        let mouse = collect(
            &mut inventory,
            &definitions.items[name],
            name,
            1,
            10.0,
            0,
            &definitions.trap_sizes[name],
            &mut rng,
        )
        .unwrap()
        .pop()
        .unwrap();
        assert!(mouse.food().unwrap().age > 0.0);
    }
}
