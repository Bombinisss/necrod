//! The item classes of `M4-PERSISTENCE.md` 6d and 6e, built from fixture scripts
//! (`fixtures::catalog`, ids 12 and 15 to 30) and checked by arithmetic.

use nec_proto::item::{ItemContainerData, ItemRecord};
use nec_proto::tails::weapon_flag;

use crate::fixtures::*;
use crate::loot::LootTables;

#[test]
fn installed_moveable_records_match_native_sprite_names_light_and_flatpacks() {
    use crate::inventory::ItemCatalog;
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let scripts = crate::scripts::scan(&media.join("scripts")).unwrap();
    let tiles = nec_world::TileTable::load_dir(&media.join("tile_definitions")).unwrap();
    let catalog = ItemCatalog::from_scripts(&scripts)
        .with_content(crate::load_item_content(&media, &scripts, &tiles));
    let mut records = std::collections::BTreeMap::new();
    for (name, script) in scripts.items.iter().zip(&scripts.item_scripts) {
        if script.kind != "moveable" { continue }
        let full = format!("{}.{}", name.module, name.name);
        let id = catalog.lookup(&full).unwrap();
        let item = catalog.build(id, 17, 1).unwrap();
        let body = item.moveable().unwrap();
        let display = item.saved_display_name().unwrap_or("Moveable Object");
        let data = item.mod_data();
        let flat = data.as_ref().and_then(|d| d.get_str("Flatpack")).unwrap_or("nil");
        let row = format!("{full}|{}|{display}|{flat}|{}", body.world_sprite, body.light.is_some());
        records.insert(full, row);
    }
    assert!(records.len() > 350);
    assert!(records["Base.Mov_CoffeeMaker"].ends_with("|Coffee X-press|nil|false"));
    assert!(records["Base.Mov_Lamp3"].ends_with("|Red Lamp|nil|true"));
    crate::oracles::moveable(&records);
}

fn build(registry: i16, id: i32) -> ItemRecord {
    World::new()
        .inventory
        .build_item(registry, id)
        .unwrap_or_else(|| panic!("Item{registry} was not built"))
}

#[test]
fn a_drainable_starts_full_at_one_over_use_delta_uses() {
    // `UseDelta = 0.25`: the item holds 1 / 0.25 = 4 uses, not the default of 1.
    let drainable = build(16, 5);
    assert_eq!(
        drainable.base_fields().unwrap().uses,
        Some((1.0f32 / 0.25).floor() as i32)
    );
    assert_eq!(drainable.base_fields().unwrap().uses, Some(4));
    // The flag is set because 4 != 1, and nothing follows the base fields.
    assert_eq!(drainable.as_bytes()[7] & 1, 1);
    assert_eq!(drainable.tail_offset(), Some(drainable.as_bytes().len()));
    // A weapon part with no `UseDelta` is a drainable at the class default 1/32.
    let part = build(17, 6);
    assert_eq!(part.base_fields().unwrap().uses, Some(32));
    assert_eq!(
        part.tail_offset(),
        Some(part.as_bytes().len()),
        "no rows of its own"
    );
}

#[test]
fn a_padlock_key_has_a_random_id_in_range_a_count_of_two_and_both_copies_agree() {
    let key = build(18, 7);
    let tail = key.key().unwrap();
    assert!((0..10_000_000).contains(&tail.key_id));
    assert_eq!(tail.number_of_key, 2);
    assert_eq!(key.base_fields().unwrap().key_id, Some(tail.key_id));
    // A plain key: -1, 0, and the base flag stays clear.
    let plain = build(19, 8);
    assert_eq!(plain.key().unwrap().key_id, -1);
    assert_eq!(plain.key().unwrap().number_of_key, 0);
    assert_eq!(plain.base_fields().unwrap().key_id, None);
}

#[test]
fn the_same_world_and_id_build_the_same_item_again() {
    let a = World::new().inventory;
    let b = World::new().inventory;
    for registry in [18, 20, 21, 23, 29] {
        assert_eq!(
            a.build_item(registry, 4_242_424),
            b.build_item(registry, 4_242_424),
            "Item{registry}"
        );
    }
    // A different id is a different roll.
    assert_ne!(a.build_item(18, 1), a.build_item(18, 2));
}

#[test]
fn industrial_dye_bottles_save_a_full_authored_color() {
    use nec_proto::fluid::{FluidContainer, pack_color_channel};
    use std::{collections::BTreeSet, path::Path};

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
    let mut inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
    let catalog = inventory.catalog();
    let registry = catalog.lookup("Base.IndustrialDye").unwrap();
    let spec = catalog.info(registry).unwrap().script.fluid.as_ref().unwrap();
    assert_eq!(spec.random_colors.len(), 32);
    let authored: BTreeSet<_> = spec.random_colors.iter()
        .map(|rgb| rgb.map(pack_color_channel))
        .collect();
    let colors: BTreeSet<_> = (1..=16).map(|id| {
        let item = inventory.build_item(registry, id).unwrap();
        assert_eq!(Some(&item), inventory.build_item(registry, id).as_ref());
        let fluid = FluidContainer::from_item(&item).unwrap();
        assert_eq!(fluid.amount(), 2.0);
        assert_eq!(fluid.ingredients().collect::<Vec<_>>(), [(Some("Dye"), 2.0)]);
        fluid.color().unwrap()
    }).collect();
    assert!(colors.len() > 1);
    assert!(colors.is_subset(&authored));
    let default_color = spec.color.unwrap().map(pack_color_channel);
    let mut legacy = ItemContainerData::new("inventory", 50);
    legacy.items.push(ItemRecord::fresh(registry, 100));
    let key = nec_persist::Key::PlayerInventory { username: "tailor".into(), slot: 0 };
    inventory.store_mut().commit(&[nec_persist::StoreWrite::put(key, legacy.encode())]).unwrap();
    inventory.player_joined(0, "tailor", 0);
    let items = inventory.player_inventory(0).unwrap().items;
    let fluid = FluidContainer::from_item(&items[0]).unwrap();
    assert_eq!(fluid.amount(), 2.0);
    assert_eq!(fluid.color(), Some(default_color));
}

#[test]
fn installed_fluid_initializers_save_stock_ranges_and_choices() {
    use nec_proto::fluid::{FluidContainer, pack_color_channel};
    use std::{collections::BTreeSet, path::Path};

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
    let inventory = data.inventory(Box::new(nec_persist::MemoryStore::new()), 19);
    let catalog = inventory.catalog();
    let water = &["Water"][..];
    let wine = &["Wine"][..];
    let cases: &[(&str, f32, f32, f32, &[&str])] = &[
        ("Bag_HydrationBackpack", 2.0, 0.0, 1.0, water),
        ("Bag_HydrationBackpack_Camo", 3.0, 0.0, 1.0, water),
        ("Bag_LeatherWaterBag", 1.0, 0.0, 1.0, water),
        ("CanteenCowboy", 1.8, 0.0, 1.0, water),
        ("Canteen", 0.9, 0.0, 1.0, water),
        ("Sportsbottle", 1.0, 0.0, 1.0, water),
        ("Cologne", 0.1, 0.1, 1.0, &["Cologne"]),
        ("Perfume", 0.1, 0.1, 1.0, &["Perfume"]),
        ("WineOpen", 1.0, 0.05, 0.85, wine),
        ("Wine2Open", 1.0, 0.05, 0.85, wine),
        ("WaterDish", 0.3, 0.05, 0.95, &["TaintedWater"]),
        ("Flask", 0.5, 0.0, 1.0, &["Gin", "Rum", "Scotch", "Vodka", "Whiskey"]),
        ("PopBottle", 2.0, 1.0, 1.0, &["Cola", "ColaDiet", "GingerAle", "SodaPop", "SodaLime", "SodaGrape"]),
        ("PopBottleRare", 2.0, 1.0, 1.0, &["SodaBlueberry", "SodaBubblegum", "SodaPineapple", "SodaStrewberry"]),
        ("WaterBottle", 1.0, 1.0, 1.0, &["Water", "CarbonatedWater"]),
        ("SodaCan", 0.3, 1.0, 1.0, &["SodaBlueberry", "SodaBubblegum", "SodaPop", "SodaLime", "SodaGrape", "SodaPineapple", "SodaStrewberry"]),
    ];
    for &(name, capacity, min, max, expected_types) in cases {
        let registry = catalog.lookup(&format!("Base.{name}")).unwrap();
        let script = &catalog.info(registry).unwrap().script;
        let mut observed = BTreeSet::new();
        let mut amounts = BTreeSet::new();
        for id in 1..=64 {
            let item = inventory.build_item(registry, id).unwrap();
            assert_eq!(item, inventory.build_item(registry, id).unwrap(), "{name}");
            assert_eq!(item.id(), id);
            assert_eq!(item.registry_id(), registry);
            let fluid = FluidContainer::from_item(&item).unwrap();
            assert_eq!(fluid.capacity(), capacity, "{name}");
            let amount = fluid.amount();
            assert!((min * capacity..=max * capacity).contains(&amount), "{name}: {amount}");
            amounts.insert(amount.to_bits());
            let (kind, component_amount) = fluid.ingredients().next().unwrap();
            let kind = kind.unwrap();
            assert_eq!(fluid.ingredients().count(), 1);
            assert_eq!(amount, component_amount);
            observed.insert(kind.to_owned());
            if script.pop_bottle_create {
                assert_eq!(item.model_index(), Some(i32::from(kind == "SodaPop")));
                let expected_rgb = match kind {
                    "Cola" => [1.0, 0.0, 0.0],
                    "ColaDiet" => [0.235, 0.184, 0.137],
                    "GingerAle" => [0.0, 0.0, 1.0],
                    "SodaPop" => [1.0, 0.8, 0.0],
                    "SodaLime" => [0.0, 1.0, 0.0],
                    "SodaGrape" => [0.502, 0.0, 0.502],
                    "SodaBlueberry" => [0.0, 0.749, 1.0],
                    "SodaBubblegum" => [1.0, 0.714, 0.757],
                    "SodaPineapple" => [1.0, 1.0, 0.0],
                    "SodaStrewberry" => [0.941, 0.502, 0.502],
                    _ => panic!("unexpected soda {kind}"),
                };
                assert_eq!(item.packed_rgb(), Some(expected_rgb.map(pack_color_channel)));
            }
        }
        assert_eq!(observed, expected_types.iter().map(|kind| (*kind).to_owned()).collect(), "{name}");
        assert_eq!(amounts.len() > 1, min != max, "{name}");
    }

    for (name, amount) in [("GlassTumbler", 0.0), ("Whiskey", 1.0), ("KnapsackSprayer", 0.0)] {
        let registry = catalog.lookup(&format!("Base.{name}")).unwrap();
        let script = &catalog.info(registry).unwrap().script;
        let item = inventory.build_item(registry, 65).unwrap();
        let fluid = crate::inventory::item_fluid(&item, Some(script)).unwrap();
        assert_eq!(fluid.amount(), amount, "{name}");
    }
}

#[test]
fn initialized_fluids_survive_nested_inventory_loads_without_rerolls() {
    use nec_persist::{Key, MemoryStore, StoreWrite};
    use nec_proto::fluid::FluidContainer;
    use nec_proto::item::Component;
    use std::path::Path;

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
    let mut inventory = data.inventory(Box::new(MemoryStore::new()), 19);
    let catalog = inventory.catalog();
    let hydration = catalog.lookup("Base.Bag_HydrationBackpack").unwrap();
    let flask = catalog.lookup("Base.Flask").unwrap();
    let pop = catalog.lookup("Base.PopBottle").unwrap();
    let actual = inventory.build_item(flask, 301).unwrap();
    let empty = FluidContainer::filled(2.0, "BottlePlastic", "Cola", 0.0).unwrap()
        .write_item(&inventory.build_item(pop, 302).unwrap()).unwrap();
    let unrelated = Component { type_id: 23, body: vec![1, 2, 3] };
    let old_flask = ItemRecord::fresh(flask, 303).with_components(&[unrelated.clone()]).unwrap();
    let legacy_bag = inventory.build_item(hydration, 304).unwrap()
        .with_components(&[]).unwrap();
    let mut bag = legacy_bag.bag().unwrap();
    bag.contents.items = vec![actual.clone(), empty.clone(), old_flask];
    let mut saved = ItemContainerData::new("inventory", 50);
    saved.items = vec![legacy_bag.with_bag(&bag).unwrap()];
    let first = Key::PlayerInventory { username: "fluid_owner".into(), slot: 0 };
    inventory.store_mut().commit(&[StoreWrite::put(first, saved.encode())]).unwrap();
    inventory.player_joined(1, "fluid_owner", 0);

    let loaded = inventory.player_inventory(1).unwrap();
    assert_eq!(loaded.items[0].id(), 304);
    assert_eq!(FluidContainer::from_item(&loaded.items[0]).unwrap().amount(), 1.0);
    let contents = loaded.items[0].bag().unwrap().contents.items;
    let restored = |id| contents.iter().find(|item| item.id() == id).unwrap();
    assert_eq!(restored(301), &actual);
    assert!(FluidContainer::from_item(restored(301)).unwrap().amount() > 0.0);
    assert_eq!(restored(302), &empty);
    assert_eq!(FluidContainer::from_item(restored(302)).unwrap().amount(), 0.0);
    assert!(restored(303).components().unwrap().contains(&unrelated));
    let legacy_fluid = FluidContainer::from_item(restored(303)).unwrap();
    assert_eq!(legacy_fluid.ingredients().collect::<Vec<_>>(), [(Some("Gin"), 0.5)]);

    let mut reopened = data.inventory(Box::new(MemoryStore::new()), 910);
    let second = Key::PlayerInventory { username: "fluid_owner".into(), slot: 0 };
    reopened.store_mut().commit(&[StoreWrite::put(second, loaded.encode())]).unwrap();
    reopened.player_joined(1, "fluid_owner", 0);
    assert_eq!(reopened.player_inventory(1).unwrap(), loaded);
}

#[test]
fn an_alarm_clock_is_rolled_and_never_left_at_minus_one() {
    let world = World::new();
    let mut set = 0;
    let rolls = 3_000;
    for id in 0..rolls {
        let alarm = world
            .inventory
            .build_item(20, 1_000_000 + id)
            .unwrap()
            .alarm_clock()
            .unwrap();
        assert!((0..24).contains(&alarm.hour), "hour {}", alarm.hour);
        assert!((0..60).contains(&alarm.minutes) && alarm.minutes % 10 == 0);
        set += i32::from(alarm.set);
    }
    let share = f64::from(set) / f64::from(rolls);
    assert!((0.12..0.22).contains(&share), "one in six, got {share}");
}

#[test]
fn only_a_digital_alarm_garment_rolls_and_a_classic_one_keeps_the_unset_values() {
    let world = World::new();
    let mut set = 0;
    let rolls = 6_000;
    for id in 0..rolls {
        let digital = world
            .inventory
            .build_item(DIGITAL_GARMENT, 2_000_000 + id)
            .unwrap()
            .alarm_clothing()
            .unwrap();
        assert!((0..24).contains(&digital.alarm.hour));
        set += i32::from(digital.alarm.set);
        let classic = world
            .inventory
            .build_item(CLASSIC_GARMENT, 2_000_000 + id)
            .unwrap()
            .alarm_clothing()
            .unwrap();
        assert_eq!(
            (classic.alarm.hour, classic.alarm.minutes, classic.alarm.set),
            (-1, -1, false)
        );
    }
    // One in fifteen, not the alarm clock's one in six.
    let share = f64::from(set) / f64::from(rolls);
    assert!(
        (0.045..0.09).contains(&share),
        "one in fifteen, got {share}"
    );
    assert!(share < 1.0 / 6.0 - 0.04);
}

#[test]
fn a_map_takes_its_scripts_id_or_one_of_the_installs_and_carries_seven_bytes_of_symbols() {
    let named = build(22, 1);
    assert_eq!(named.map().unwrap().map_id, "Rosewood");
    let ids = content().map_ids;
    let mut seen = std::collections::HashSet::new();
    let world = World::new();
    for id in 0..80 {
        let map = world.inventory.build_item(23, id + 1).unwrap();
        let id = map.map().unwrap().map_id;
        assert!(ids.contains(&id), "{id}");
        seen.insert(id);
    }
    assert_eq!(seen.len(), ids.len(), "every id can come up");
    let tail = &named.as_bytes()[named.tail_offset().unwrap()..];
    assert_eq!(tail.len(), 2 + "Rosewood".len() + (2 + 1 + 4));
}

#[test]
fn a_weapon_with_no_script_stats_still_writes_zero_sight_ranges() {
    let weapon = build(12, 9);
    assert_eq!(
        &weapon.as_bytes()[weapon.tail_offset().unwrap()..],
        [1, 128, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    let tail = weapon.weapon().unwrap();
    assert!(tail.attachments.is_empty());
    assert_eq!(tail.min_damage, 0.4, "the class default, not zero");
}

#[test]
fn a_weapons_script_values_are_written_unscaled_and_only_when_they_differ_from_the_default() {
    let weapon = build(24, 10);
    let tail = weapon.weapon().unwrap();
    assert_eq!((tail.min_damage, tail.max_damage), (0.9, 1.5));
    assert_eq!((tail.clip_size, tail.recoil_delay), (15, 10));
    assert_eq!(tail.fire_mode.as_deref(), Some("Auto"));
    let raw = &weapon.as_bytes()[weapon.tail_offset().unwrap()..];
    let bits = u32::from_be_bytes(raw[..4].try_into().unwrap());
    // `MaxDamage = 1.5` is the default: its flag is clear, so is the attachment flag.
    assert_eq!(
        bits,
        weapon_flag::MIN_DAMAGE
            | weapon_flag::CLIP_SIZE
            | weapon_flag::RECOIL_DELAY
            | weapon_flag::FIRE_MODE
            | weapon_flag::MIN_SIGHT_RANGE
            | weapon_flag::MAX_SIGHT_RANGE
    );
    assert_eq!(bits & weapon_flag::MAX_DAMAGE, 0);
    assert_eq!(bits & weapon_flag::ATTACHMENTS, 0);
    // flag word, three numbers, mode and two sight ranges.
    assert_eq!(raw.len(), 4 + 4 + 4 + 4 + 2 + "Auto".len() + 8);
}

#[test]
fn a_bag_is_its_container_id_a_percent_as_an_i32_and_an_empty_container_of_its_type() {
    let bag = build(25, 11);
    let tail = bag.bag().unwrap();
    assert_eq!(tail.weight_reduction, 40);
    assert_eq!(
        tail.contents.capacity, 20,
        "the script's Capacity, unscaled"
    );
    assert_eq!(tail.contents.kind, "Item25", "stock inner container type");
    assert!(tail.contents.items.is_empty());
    assert!((1_233_423..=2_147_483_646).contains(&tail.container_id));
    // Width: i32 id + i32 reduction + the container (type, explored, no items,
    // looted, capacity).
    let at = bag.tail_offset().unwrap();
    let container = 2 + "Item25".len() + 1 + 2 + 1 + 4;
    assert_eq!(bag.as_bytes().len() - at, 4 + 4 + container);
    // It survives the container codec, and weighs the script's weight when empty.
    let mut inside = ItemContainerData::new("crate", 50);
    inside.items = vec![bag.clone()];
    assert_eq!(
        ItemContainerData::decode(&inside.encode()).unwrap().items,
        [bag]
    );
}

#[test]
fn a_bags_weight_reduction_applies_only_when_equipped() {
    let mut world = World::new();
    let catalog = world.inventory.catalog();
    let bag = build(25, 1);
    // Weight 0.7, reduction 40 %: a 40-weight item inside counts for 60 % of 40.
    let mut tail = bag.bag().unwrap();
    assert_eq!(catalog.weight(&bag), 0.7);
    tail.contents.items = vec![build(8, 2)];
    let full = bag.with_bag(&tail).unwrap();
    assert_eq!(catalog.weight(&full), 40.7);
    let id = world.give_player(full);
    assert_eq!(world.inventory.player_carry_weight(1, |_| false, 0.3), 40.7);
    let equipped = world.inventory.player_carry_weight(1, |item| item == id, 0.3);
    assert!((equipped - (0.7 * 0.3 + 40.0 * 0.6)).abs() < 1e-5);
}

#[test]
fn a_moveable_weighs_its_tiles_pick_up_weight_in_tenths_through_the_base_weight_flag() {
    let lamp = build(26, 12);
    // `PickUpWeight = 25` is 2.5, not 25 and not 0.25.
    assert_eq!(lamp.base_fields().unwrap().weight, Some(25.0 / 10.0));
    // The flag is set although the weight differs from nothing the script says:
    // The name precedes the weight when both fields are present.
    let bits = u32::from_be_bytes(lamp.as_bytes()[8..12].try_into().unwrap());
    assert_eq!(bits & 128, 128);
    assert_eq!(bits & 8, 8);
    let at = 14 + lamp.saved_display_name().unwrap().len();
    assert_eq!(lamp.as_bytes()[at..at + 4], 2.5f32.to_be_bytes());
}

#[test]
fn a_lamp_is_a_light_with_the_class_defaults_and_a_custom_item_sprite_is_not() {
    let lamp = build(26, 12).moveable().unwrap();
    assert_eq!(lamp.world_sprite, "furn_lamp_0");
    let light = lamp.light.expect("lightR makes it a light");
    assert_eq!(light.bulb.as_deref(), Some("Base.LightBulb"));
    assert_eq!(
        (light.r, light.g, light.b),
        (1.0, 1.0, 1.0),
        "not the tile's 200"
    );
    assert_eq!(light.delta, 2.5e-4);
    // The sofa has `lightR` too, and `CustomItem`: the same property, two bodies.
    let sofa = build(27, 13);
    assert!(sofa.moveable().unwrap().light.is_none());
    assert_eq!(
        sofa.base_fields().unwrap().weight,
        Some(9.0),
        "weight is still set"
    );
}

#[test]
fn a_moveable_without_a_usable_tile_keeps_its_registry_and_an_empty_body() {
    let catalog = catalog();
    let item = catalog.build(28, 123, 0).unwrap();
    assert_eq!((item.registry_id(), item.id()), (28, 123));
    assert_eq!(item.base_fields().unwrap().weight, None);
    assert_eq!(&item.as_bytes()[item.tail_offset().unwrap()..], &[0, 0, 0]);
    assert_eq!(catalog.weight(&item), 0.0, "untranslated name");
}

#[test]
fn a_radio_is_the_moveable_body_then_device_data_built_from_its_script() {
    let radio = build(29, 14);
    let tail = radio.radio().unwrap();
    assert_eq!(tail.moveable.world_sprite, "furn_radio_0");
    assert_eq!(radio.base_fields().unwrap().weight, None);
    let device = tail.device.unwrap();
    assert_eq!(device.device_name, "Wall Radio");
    assert_eq!(device.use_delta, 0.002 / 60.0, "per-minute UseDelta");
    assert!(device.is_portable && device.is_battery_powered && device.has_battery);
    assert_eq!(
        (device.min_channel_range, device.max_channel_range),
        (88_000, 108_000)
    );
    let presets = device.presets.unwrap();
    assert!(presets.max_presets == 10 && presets.entries.len() <= 10);
    // The channel is a preset's frequency, or a multiple of 200 inside the band.
    assert!(
        presets.entries.iter().any(|(_, f)| *f == device.channel)
            || (device.channel % 200 == 0 && (88_000..=108_000).contains(&device.channel))
    );
}

#[test]
fn a_radio_with_no_valid_sprite_is_built_with_an_empty_one_and_its_scripts_weight() {
    let walkie = build(31, 15);
    let tail = walkie.radio().unwrap();
    assert_eq!(tail.moveable.world_sprite, "");
    assert!(tail.moveable.light.is_none());
    assert!(tail.device.is_some());
    // No tile: no custom weight, so the base weight flag stays clear.
    assert_eq!(walkie.base_fields().unwrap().weight, None);
    assert_eq!(catalog().info(31).unwrap().script.weight, 1.0);
}

#[test]
fn no_class_is_left_as_not_attempted_and_the_only_refusals_have_a_reason() {
    let catalog = catalog();
    let mut refused = Vec::new();
    for registry in 0..NAMED_CLASSES {
        if let Err(label) = catalog.can_build(registry) {
            assert!(!label.contains("not attempted"), "{label}");
            refused.push((registry, label));
        }
    }
    assert_eq!(
        refused,
        [
            (4, "normal (recorded media)".to_owned()),
            (15, "animal (animal subsystem)".to_owned()),
        ]
    );
}

/// A crate that rolls every class once.
fn all_classes() -> LootTables {
    let names: Vec<String> = [12, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30]
        .iter()
        .map(|n| format!("'Item{n}', 100"))
        .collect();
    LootTables::parse(
        &format!(
            "local distributionTable = {{ kitchen = {{ crate = {{ rolls = 1, items = {{ {} }} }} }} }}",
            names.join(", ").replace("'Item30'", "'AlarmClockClothing_Classic'")
        ),
        "",
    )
}

#[test]
fn every_built_class_comes_out_of_a_loot_roll_and_survives_a_restart_byte_for_byte() {
    let mut world = World::persistent_with("every-built-class", Some(all_classes()));
    let before = world.inventory.open_container(&crate_id(1)).unwrap();
    assert_eq!(
        before.len(),
        16,
        "nothing skipped: {:?}",
        world.inventory.stats
    );
    assert!(world.inventory.stats.unsupported.is_empty());
    let mut world = world.restart();
    let after = world.inventory.open_container(&crate_id(1)).unwrap();
    assert_eq!(before, after);
    // Every one decodes as the class it is.
    let by_id = |registry: i16| after.iter().find(|item| item.registry_id() == registry);
    assert!(by_id(24).unwrap().weapon().is_some());
    assert!(by_id(18).unwrap().key().is_some());
    assert!(by_id(20).unwrap().alarm_clock().is_some());
    assert!(by_id(22).unwrap().map().is_some());
    assert!(by_id(26).unwrap().moveable().is_some());
    assert!(by_id(28).unwrap().moveable().unwrap().world_sprite.is_empty());
    assert!(by_id(29).unwrap().radio().is_some());
}
