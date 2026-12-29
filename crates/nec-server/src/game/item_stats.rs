use nec_game::inventory::{ItemCatalog, ItemInfo};
use nec_proto::classes::FoodTail;
use nec_proto::fluid::FluidContainer;
use nec_proto::inventory::ContainerId;
use nec_proto::item::ItemRecord;
use nec_proto::services::{put_f32, put_i32, put_utf};

pub(super) fn food_item_stats(
    container: &ContainerId,
    item: &ItemRecord,
    food: &FoodTail,
    catalog: &ItemCatalog,
    fallback_name: Option<&str>,
) -> Option<Vec<u8>> {
    let info = catalog.info(item.registry_id())?;
    let ItemInfo { full_type, script } = info;
    let base = item.base_fields()?;
    let saved = item.item_stats_fields()?;
    let fertility = food.fertilized.as_ref();
    let extra_items: Vec<_> = saved
        .extra_items
        .iter()
        .map(|id| catalog.info(*id).map(|info| info.full_type.as_str()))
        .collect::<Option<_>>()?;
    let spices = food.spices.as_deref().unwrap_or_default();
    if extra_items.len() > i8::MAX as usize || spices.len() > i8::MAX as usize {
        return None;
    }
    let base_hunger = food.base_hunger.unwrap_or_default();
    let hunger = food.hunger_change.unwrap_or_default();
    let uses = if base_hunger == 0.0 {
        base.uses.unwrap_or(1)
    } else {
        (hunger * 100.0).abs() as i32
    };
    let mut out = container.encode();
    put_i32(&mut out, item.id());
    put_i32(
        &mut out,
        i32::from(item.condition().unwrap_or(script.condition_max)),
    );
    put_i32(&mut out, uses);
    put_f32(&mut out, 0.0); // drainable usedDelta
    let fluid = FluidContainer::from_item(item);
    out.push(u8::from(fluid.is_some()));
    if let Some(fluid) = fluid {
        out.extend(fluid.encode());
    }
    put_f32(&mut out, food.heat.unwrap_or(1.0));
    out.push(1); // Food
    let flags_at = out.len();
    put_i32(&mut out, 0);
    let mut flags = i32::from(food.is_frozen)
        | i32::from(food.cooked) << 2
        | i32::from(food.burnt) << 3
        | i32::from(script.alcoholic) << 20
        | i32::from(saved.custom_name) << 24
        | i32::from(fertility.is_some()) << 25;
    // 42.23 ItemStatsPacket.parse resets absent numeric fields on reuse.
    let f32_field = |out: &mut Vec<u8>, flags: &mut i32, bit: u32, value: f32| {
        if value != 0.0 {
            *flags |= 1 << bit;
            put_f32(out, value);
        }
    };
    f32_field(
        &mut out,
        &mut flags,
        4,
        food.cooking_time.unwrap_or_default(),
    );
    f32_field(
        &mut out,
        &mut flags,
        5,
        script.food.minutes_to_cook.unwrap_or(60.0),
    );
    f32_field(
        &mut out,
        &mut flags,
        6,
        script.food.minutes_to_burn.unwrap_or(120.0),
    );
    f32_field(&mut out, &mut flags, 7, hunger);
    if let Some(nutrition) = food
        .nutrition
        .filter(|values| values.iter().any(|&value| value != 0.0))
    {
        flags |= 1 << 8;
        for value in nutrition {
            put_f32(&mut out, value);
        }
    }
    let i32_field = |out: &mut Vec<u8>, flags: &mut i32, bit: u32, value: i32| {
        if value != 0 {
            *flags |= 1 << bit;
            put_i32(out, value);
        }
    };
    let (stress, boredom, unhappiness) = effective_mood(food, info);
    f32_field(&mut out, &mut flags, 9, food.effective_thirst());
    i32_field(
        &mut out,
        &mut flags,
        10,
        food.flu_reduction.unwrap_or_default(),
    );
    f32_field(
        &mut out,
        &mut flags,
        11,
        food.pain_reduction.unwrap_or_default(),
    );
    f32_field(
        &mut out,
        &mut flags,
        12,
        food.end_change.unwrap_or_default(),
    );
    i32_field(&mut out, &mut flags, 13, effective_sickness(food));
    f32_field(&mut out, &mut flags, 14, stress);
    f32_field(
        &mut out,
        &mut flags,
        15,
        food.fatigue_change.unwrap_or_default(),
    );
    f32_field(&mut out, &mut flags, 16, unhappiness);
    f32_field(&mut out, &mut flags, 17, boredom);
    flags |= 1 << 18;
    out.push(food.poison_power.unwrap_or_default() as u8);
    if let Some(level) = food.poison_detection_level.filter(|&level| level != -1) {
        flags |= 1 << 19;
        out.push(level as u8);
    }
    f32_field(&mut out, &mut flags, 21, base_hunger);
    if !extra_items.is_empty() {
        flags |= 1 << 22;
        out.push(extra_items.len() as u8);
        for extra in extra_items {
            put_utf(&mut out, extra);
        }
    }
    if !spices.is_empty() {
        flags |= 1 << 23;
        out.push(spices.len() as u8);
        for spice in spices {
            put_utf(&mut out, spice);
        }
    }
    if let Some(fertility) = fertility {
        put_i32(&mut out, fertility.fertilized_time);
    }
    let name = saved
        .name
        .as_deref()
        .or_else(|| catalog.display_name(full_type))
        .or(fallback_name)?;
    put_utf(&mut out, name);
    let shell = if name == full_type {
        0.0
    } else {
        base.weight
            .filter(|&weight| weight.is_finite() && weight >= 0.0)
            .unwrap_or(script.weight.max(0.0))
    };
    put_f32(&mut out, shell);
    // ItemStatsPacket checks isWet separately. A saved zero timer is normal on dry food.
    if script.wet {
        out.push(1);
        put_f32(&mut out, saved.wet_cooldown.or(script.wet_cooldown).unwrap_or_default());
    } else {
        out.push(0);
    }
    out[flags_at..flags_at + 4].copy_from_slice(&flags.to_be_bytes());
    Some(out)
}

pub(super) fn rotten(food: &FoodTail) -> bool {
    food.off_age_max.is_some_and(|age| food.age >= age as f32)
}

pub(super) fn stale(food: &FoodTail) -> bool {
    !rotten(food) && food.off_age.is_some_and(|age| food.age >= age as f32)
}

pub(super) fn effective_sickness(food: &FoodTail) -> i32 {
    let change = food.food_sickness_change.unwrap_or(0) as f32;
    if food.burnt {
        (change / 3.0) as i32
    } else if stale(food) {
        (change / 1.3) as i32
    } else if rotten(food) {
        (change / 2.2) as i32
    } else if food.cooked {
        (change * 1.3) as i32
    } else {
        food.food_sickness_change.unwrap_or(0)
    }
}

pub(super) fn effective_endurance(food: &FoodTail) -> f32 {
    let change = food.end_change.unwrap_or_default();
    if food.burnt {
        change / 3.0
    } else if stale(food) {
        change / 2.0
    } else if food.cooked {
        change * 2.0
    } else {
        change
    }
}

pub(super) fn effective_infection_power(food: &FoodTail, power: f32) -> f32 {
    if food.burnt {
        (power / 3.0).trunc()
    } else if stale(food) {
        (power / 1.3).trunc()
    } else if rotten(food) {
        (power / 2.2).trunc()
    } else if food.cooked {
        power * 1.3
    } else {
        power
    }
}

pub(super) fn effective_mood(food: &FoodTail, info: &ItemInfo) -> (f32, f32, f32) {
    let mut stress = food.stress_change.unwrap_or(0.0);
    let mut boredom = food.boredom_change.unwrap_or(0.0);
    let mut unhappiness = food.unhappy_change.unwrap_or(0.0);
    if food.fertilized.is_none() {
        stress = if food.burnt {
            stress / 4.0
        } else if stale(food) {
            stress / 1.3
        } else if rotten(food) {
            stress / 2.0
        } else if food.cooked {
            stress * 1.3
        } else {
            stress
        };
        let good_frozen = info.full_type == "Base.Icecream"
            || info.script.tags.iter().any(|tag| tag == "base:goodfrozen");
        let anger = if food.is_frozen && !good_frozen {
            30.0
        } else {
            0.0
        } + if food.burnt { 20.0 } else { 0.0 }
            + if stale(food) {
                10.0
            } else if rotten(food) {
                20.0
            } else {
                0.0
            };
        boredom += anger;
        unhappiness += anger;
        if food.is_cookable && food.cooked {
            let heat = food.heat.unwrap_or(1.0);
            if info.script.food.bad_cold && heat < 1.3 {
                unhappiness += 2.0;
            }
            if info.script.food.good_hot && heat > 1.3 {
                unhappiness -= 2.0;
            }
        }
    }
    (stress, boredom, unhappiness)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_4223_food_stats_match_object_and_player_captures() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let catalog = &data.items;
        let container = ContainerId::ObjectContainer {
            x: 10677,
            y: 10299,
            z: 0,
            index: 2,
            container_index: 0,
        };
        // Preserve the label from the captured server independently of local translations.
        let item = ItemRecord::plain(catalog.lookup("Base.Peach").unwrap(), 0x125f4642)
            .with_wet_cooldown(0.0)
            .unwrap()
            .with_display_name("Brzoskwinia")
            .unwrap();
        let food = FoodTail {
            heat: Some(0.2),
            base_hunger: Some(-0.12),
            hunger_change: Some(-0.12),
            nutrition: Some([58.0, 1.36, 0.38, 14.31]),
            thirst_change: Some(-0.05),
            poison_detection_level: Some(-1),
            ..FoodTail::default()
        };
        // Dedicated ItemStats, frames 2125 and 2127. Includes the terminal wet flag.
        let expected = concat!(
            "04000029b50000283b0000020000125f46420000000a0000000c00000000003e4ccccd01",
            "002403e04270000042f00000bdf5c28f426800003fae147b3ec28f5c4164f5c3bd4ccccd",
            "00bdf5c28f000b42727a6f736b77696e69613e4ccccd00"
        );
        let wire = food_item_stats(&container, &item, &food, catalog, None).unwrap();
        let hex: String = wire.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, expected);

        // Stock player inventory, frame 10925. No thirst effect.
        let roses = ItemRecord::plain(catalog.lookup("Base.Roses").unwrap(), 0x6bb4f68f)
            .with_display_name("Róże")
            .unwrap();
        let petals = FoodTail {
            base_hunger: Some(-0.01),
            hunger_change: Some(-0.01),
            nutrition: Some([0.1, 0.0, 0.0, 0.0]),
            ..FoodTail::default()
        };
        let player = ContainerId::PlayerInventory { player: 0 };
        let wire = food_item_stats(&player, &roses, &petals, catalog, None).unwrap();
        let hex: String = wire.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            concat!(
                "0700006bb4f68f0000000a0000000100000000003f80000001002401e04270000042f00000",
                "bc23d70a3dcccccd00000000000000000000000000bc23d70a000652c3b3c5bc653dcccccd00"
            )
        );

        // Synthetic companion to the capture. Exercise every conditional
        // effect, including the two integer fields between float fields.
        let dense = FoodTail {
            thirst_change: Some(-0.2),
            flu_reduction: Some(3),
            pain_reduction: Some(0.5),
            end_change: Some(0.25),
            food_sickness_change: Some(4),
            stress_change: Some(-0.1),
            fatigue_change: Some(0.125),
            unhappy_change: Some(2.0),
            boredom_change: Some(8.0),
            poison_power: Some(7),
            poison_detection_level: Some(0),
            ..FoodTail::default()
        };
        let wire = food_item_stats(&container, &item, &dense, catalog, None).unwrap();
        let mut reader = nec_proto::Reader::new(&wire[36..]);
        assert_eq!(reader.i32().unwrap(), 0x000f_fe60);
        assert_eq!(reader.f32().unwrap(), 60.0);
        assert_eq!(reader.f32().unwrap(), 120.0);
        assert_eq!(reader.f32().unwrap(), -0.2);
        assert_eq!(reader.i32().unwrap(), 3);
        assert_eq!(reader.f32().unwrap(), 0.5);
        assert_eq!(reader.f32().unwrap(), 0.25);
        assert_eq!(reader.i32().unwrap(), 4);
        assert_eq!(reader.f32().unwrap(), -0.1);
        assert_eq!(reader.f32().unwrap(), 0.125);
        assert_eq!(reader.f32().unwrap(), 2.0);
        assert_eq!(reader.f32().unwrap(), 8.0);
        assert_eq!(reader.take(2).unwrap(), [7, 0]);
        assert_eq!(reader.utf().unwrap(), "Brzoskwinia");
        assert_eq!(reader.f32().unwrap(), 0.2);
        assert!(!reader.bool().unwrap());
        reader.finish().unwrap();
    }
}
