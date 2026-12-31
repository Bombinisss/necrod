//! Container loot, persistence and the packet-facing helpers of `Inventory`.

use nec_proto::inventory::{encode_object_change_containers, ContainerId, ObjectChangeTarget};
use nec_proto::{
    classes::{Fertilized, FoodTail},
    item::{ItemContainerData, ItemRecord},
};

use crate::fixtures::*;
use crate::loot::LootTables;
use crate::transaction::Transactions;
use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};

fn carried_food_record(age: f32, last_aged: f32) -> ItemRecord {
    ItemRecord::fresh_food(
        9,
        0,
        &FoodTail {
            age,
            last_aged,
            ..Default::default()
        },
    )
}

fn food_storage_tag(marker: &[u8]) -> u8 {
    if marker[0] == 128 {
        marker[2]
    } else {
        marker[0]
    }
}

#[test]
fn carried_food_rot_factors_match_stock_float_rounding() {
    for (selector, hours, expected_bits) in [
        (1, 5.0, 0x3eb5_5556),
        (2, 25.0, 0x3fba_aaaa),
        (3, 12.0, 0x3f00_0000),
    ] {
        let mut world = World::new();
        world.inventory.set_food_clock(0.0, selector);
        let id = world.give_player(carried_food_record(0.0, 0.0));
        world.inventory.set_food_clock(hours, selector);

        let carried = world.inventory.refresh_carried_food(1).unwrap();
        let food = carried
            .items
            .iter()
            .find(|item| item.id() == id)
            .unwrap()
            .food()
            .unwrap();
        assert_eq!(food.age.to_bits(), expected_bits, "rot speed {selector}");
        assert_eq!(food.last_aged, hours as f32);
    }
}

#[test]
fn carried_food_anchors_legacy_records_and_keeps_real_zero_across_restart() {
    use nec_persist::{Key, StoreWrite};

    let mut world = World::persistent("carried-food-clock");
    let legacy = world.give_player(carried_food_record(3.0, 0.0));
    let frozen = FoodTail {
        age: 1.0,
        is_frozen: true,
        freezing_time: Some(100.0),
        ..Default::default()
    };
    let frozen_id = world.give_player(ItemRecord::fresh_food(9, 0, &frozen));
    let fertile = FoodTail {
        age: 2.0,
        fertilized: Some(Fertilized {
            time_to_hatch: 24,
            fertilized_time: 2,
            animal_hatch: "chicken".into(),
            animal_hatch_breed: "rhodeisland".into(),
            genome: Vec::new(),
            mother_id: 1,
        }),
        ..Default::default()
    };
    let fertile_id = world.give_player(ItemRecord::fresh_food(9, 0, &fertile));
    let future = world.give_player(carried_food_record(4.0, 80.0));
    world.inventory.set_food_clock(0.0, 3);
    let known = world.give_player(carried_food_record(1.0, 0.0));
    let old_marker = Key::Meta(format!("m6:carried_food:{known}"));
    assert!(world.inventory.store().get(&old_marker).is_some());
    world
        .inventory
        .store_mut()
        .commit(&[StoreWrite::put(old_marker, vec![1])])
        .unwrap();

    world.inventory.set_food_clock(12.0, 3);
    let start = world.inventory.start_character(1, &[]).unwrap();
    let food = |id| {
        start
            .inventory
            .items
            .iter()
            .find(|item| item.id() == id)
            .unwrap()
            .food()
            .unwrap()
    };
    assert_eq!((food(known).age, food(known).last_aged), (1.5, 12.0));
    assert_eq!((food(legacy).age, food(legacy).last_aged), (3.0, 12.0));
    assert_eq!((food(future).age, food(future).last_aged), (4.0, 12.0));
    assert_eq!(
        food(frozen_id),
        FoodTail {
            last_aged: 12.0,
            last_frozen_update: Some(12.0),
            ..frozen
        }
    );
    assert_eq!(food(fertile_id), fertile);
    let writes = world.store_writes();
    assert_eq!(
        world.inventory.refresh_carried_food(1).unwrap(),
        start.inventory
    );
    assert_eq!(world.store_writes(), writes);

    let mut world = world.restart();
    assert_eq!(
        world
            .inventory
            .store()
            .meta(crate::inventory::WORLD_AGE_KEY),
        Some(12.0_f64.to_be_bytes().to_vec())
    );
    world.inventory.set_food_clock(12.0, 1);
    assert_eq!(
        world.inventory.refresh_carried_food(1).unwrap(),
        start.inventory
    );
    world.inventory.set_food_clock(36.0, 1);
    let elapsed = world.inventory.refresh_carried_food(1).unwrap();
    let elapsed = elapsed
        .items
        .iter()
        .find(|item| item.id() == known)
        .unwrap()
        .food()
        .unwrap();
    assert_eq!((elapsed.age, elapsed.last_aged), (3.2, 36.0));
}

#[test]
fn carried_food_moves_with_nested_bags_and_only_charges_committed_carry_intervals() {
    use crate::inventory::{Change, ItemEdit, Move};
    use nec_persist::Key;

    let mut world = World::persistent("carried-food-transfer");
    let player = ContainerId::PlayerInventory { player: 1 };
    let floor = ContainerId::Floor {
        x: 12,
        y: 10,
        z: 0,
        squares: Vec::new(),
    };
    let bag = |world_item_id| ContainerId::InventoryContainer {
        player: 1,
        world_item_id,
    };
    let outer = world.give_player(bag_item(1, 25));
    let inner = world.put_in_player_bag(outer, bag_item(1, 10));
    let item_id = world.put_in_crate(1, carried_food_record(1.25, 1.0));
    let moving = |item_id, source, destination| {
        [Move {
            item_id,
            source,
            destination,
            offset: None,
        }]
    };
    let marker = Key::Meta(format!("m6:carried_food:{item_id}"));
    world.inventory.set_food_clock(8.0, 3);
    let pickup = moving(item_id, crate_id(1), player.clone());
    world.inventory.apply(&pickup, &[], true).unwrap();
    assert!(world.inventory.store().get(&marker).is_some());

    world.inventory.set_food_clock(14.0, 3);
    let original = world
        .inventory
        .items_in(&player)
        .unwrap()
        .into_iter()
        .find(|item| item.id() == item_id)
        .unwrap();
    let moved = world
        .inventory
        .commit_item_edits(
            &[
                ItemEdit {
                    container: player.clone(),
                    remove: Some(item_id),
                    insert: None,
                },
                ItemEdit {
                    container: bag(inner),
                    remove: None,
                    insert: Some(original),
                },
            ],
            Vec::new(),
        )
        .unwrap();
    let saved = world
        .inventory
        .items_in(&bag(inner))
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(moved[1].insert.as_ref(), Some(&saved));
    let food = saved.food().unwrap();
    assert_eq!((food.age, food.last_aged), (1.5, 14.0));

    world.inventory.set_food_clock(20.0, 3);
    let drop = moving(outer, player.clone(), floor.clone());
    let writes = world.store_writes();
    world.inventory.apply(&drop, &[], false).unwrap();
    assert_eq!(world.store_writes(), writes);
    world.fail_next_store_commit();
    assert!(world.inventory.apply(&drop, &[], true).is_err());
    assert_eq!(world.store_writes(), writes);
    assert_eq!(world.inventory.items_in(&bag(inner)).unwrap(), [saved]);
    assert!(world.inventory.store().get(&marker).is_some());
    assert_eq!(
        world
            .inventory
            .store()
            .meta(crate::inventory::WORLD_AGE_KEY),
        Some(14.0_f64.to_be_bytes().to_vec())
    );

    let notices = world.inventory.apply(&drop, &[], true).unwrap();
    let dropped = world.inventory.items_in(&floor).unwrap().pop().unwrap();
    assert!(notices.iter().any(
        |notice| matches!(&notice.change, Change::GroundAdd { item, .. } if item == &dropped)
    ));
    assert_eq!(
        world.inventory.store().get(&marker),
        Some(vec![128, 9, 2, 0, 0, 0, 0, 0, 0, 0, 0, 1])
    );
    assert_eq!(dropped.id(), outer);
    let outer_tail = dropped.bag().unwrap();
    assert_eq!(outer_tail.contents.items[0].id(), inner);
    let inner_tail = outer_tail.contents.items[0].bag().unwrap();
    assert_eq!(inner_tail.contents.items[0].id(), item_id);
    let food = inner_tail.contents.items[0].food().unwrap();
    assert_eq!((food.age, food.last_aged), (1.75, 20.0));

    let mut world = world.restart();
    world.inventory.set_food_clock(68.0, 3);
    let pickup = moving(outer, floor, player);
    let notices = world.inventory.apply(&pickup, &[], true).unwrap();
    let item = world
        .inventory
        .items_in(&bag(inner))
        .unwrap()
        .pop()
        .unwrap();
    let food = item.food().unwrap();
    assert_eq!((food.age, food.last_aged), (3.75, 68.0));
    let bag_item = &world.inventory.player_inventory(1).unwrap().items[0];
    assert!(notices.iter().any(|notice| matches!(&notice.change, Change::Add { items, .. } if items == std::slice::from_ref(bag_item))));
    world.inventory.set_food_clock(80.0, 3);
    let item = world
        .inventory
        .open_container(&bag(inner))
        .unwrap()
        .pop()
        .unwrap();
    let food = item.food().unwrap();
    assert_eq!((food.age, food.last_aged), (4.25, 80.0));
    assert!(world.inventory.store().get(&marker).is_some());
}

#[test]
fn floor_food_ages_from_actual_grounded_bags_and_distrusts_unknown_anchors() {
    use crate::inventory::{Change, Move};
    use nec_persist::{Key, StoreWrite};

    let mut world = World::persistent("floor-food-history");
    let player = ContainerId::PlayerInventory { player: 1 };
    let floor = ContainerId::Floor {
        x: 12,
        y: 10,
        z: 0,
        squares: Vec::new(),
    };
    let bag = |world_item_id| ContainerId::WorldObject {
        x: 12,
        y: 10,
        z: 0,
        world_item_id,
    };
    let marker = |id| Key::Meta(format!("m6:carried_food:{id}"));
    let floor_epoch = vec![2, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut legacy = Vec::new();
    for (id, anchor, evidence) in [
        (9001, 2.0, vec![42]),
        (9002, f32::NAN, floor_epoch.clone()),
        (9003, -1.0, floor_epoch.clone()),
        (9004, 99.0, floor_epoch.clone()),
        (9005, 0.0, vec![1]),
    ] {
        let mut record = carried_food_record(2.0, anchor);
        record.set_id(id);
        world.inventory.insert_item(&floor, record).unwrap();
        world
            .inventory
            .store_mut()
            .commit(&[StoreWrite::put(marker(id), evidence)])
            .unwrap();
        legacy.push(id);
    }
    let outer = world.give_player(bag_item(1, 25));
    world.inventory.set_food_clock(0.0, 3);
    let food = world.put_in_player_bag(outer, carried_food_record(0.0, 0.0));
    let moving = |item_id, source, destination| {
        [Move {
            item_id,
            source,
            destination,
            offset: None,
        }]
    };
    world
        .inventory
        .apply(&moving(outer, player.clone(), floor.clone()), &[], true)
        .unwrap();
    assert_eq!(
        world.inventory.store().get(&marker(food)),
        Some(vec![128, 9, 2, 0, 0, 0, 0, 0, 0, 0, 0, 1])
    );
    let mut world = world.restart();
    world.inventory.set_food_clock(12.0, 3);
    let notices = world
        .inventory
        .apply(&moving(food, bag(outer), player.clone()), &[], true)
        .unwrap();
    let accepted = |id: i32| {
        notices
            .iter()
            .find_map(|notice| match &notice.change {
                Change::Add { items, .. } if items[0].id() == id => Some(items[0].clone()),
                _ => None,
            })
            .unwrap()
    };
    let item = accepted(food);
    let eaten = item.food().unwrap();
    assert_eq!((eaten.age, eaten.last_aged), (0.5, 12.0));
    assert_eq!(world.inventory.items_in(&player).unwrap(), [item]);
    assert!(world.inventory.items_in(&bag(outer)).unwrap().is_empty());

    for id in legacy {
        world
            .inventory
            .apply(&moving(-1, bag(id), player.clone()), &[], true)
            .unwrap();
        let item = world
            .inventory
            .items_in(&player)
            .unwrap()
            .into_iter()
            .find(|item| item.id() == id)
            .unwrap()
            .food()
            .unwrap();
        assert_eq!((item.age, item.last_aged), (2.0, 12.0));
        assert_eq!(
            world.inventory.store().get(&marker(id)),
            Some(vec![128, 1, 1, 1])
        );
    }
}

#[test]
fn floor_food_gate_invalidates_an_interval_even_if_support_returns_before_pickup() {
    use crate::inventory::Move;
    use crate::population::Sandbox;

    let mut world = World::persistent("floor-food-rot-mode");
    let floor = ContainerId::Floor {
        x: 12,
        y: 10,
        z: 0,
        squares: Vec::new(),
    };
    let player = ContainerId::PlayerInventory { player: 1 };
    let mut apple = carried_food_record(3.0, 8.0);
    apple.set_id(9000);
    world.inventory.set_food_clock(12.0, 3);
    world.inventory.insert_item(&floor, apple).unwrap();
    let running = Sandbox {
        rotten_food_removal_days: 7,
        ..Sandbox::default()
    };
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .save_food_storage_settings(&running, Vec::new())
        .is_err());
    world
        .inventory
        .save_food_storage_settings(&running, Vec::new())
        .unwrap();
    let mut world = world.restart();
    world
        .inventory
        .save_food_storage_settings(&Sandbox::default(), Vec::new())
        .unwrap();
    world.inventory.set_food_clock(24.0, 3);
    world
        .inventory
        .apply(
            &[Move {
                item_id: 9000,
                source: floor,
                destination: player.clone(),
                offset: None,
            }],
            &[],
            true,
        )
        .unwrap();
    let apple = world
        .inventory
        .items_in(&player)
        .unwrap()
        .pop()
        .unwrap()
        .food()
        .unwrap();
    assert_eq!((apple.age, apple.last_aged), (3.0, 24.0));
}

#[test]
fn fridge_food_all_stock_setting_pairs_age_the_transferred_item() {
    use crate::{inventory::Move, population::Sandbox};
    let fridge = crate_id(0);
    let player = ContainerId::PlayerInventory { player: 1 };
    for (f, factor) in [0.4_f32, 0.3, 0.2, 0.1, 0.03, 0.0].into_iter().enumerate() {
        for (r, speed) in [1.7_f32, 1.4, 1.0, 0.7, 0.4].into_iter().enumerate() {
            let mut world = World::new();
            world.inventory.admit_food_appliance([10, 10, 0], 1, FRIDGE);
            let settings = Sandbox::parse(&format!(
                "ElecShutModifier = 14,\nFridgeFactor = {},\nFoodRotSpeed = {},", f + 1, r + 1
            ));
            world.inventory.save_food_storage_settings(&settings, vec![]).unwrap();
            world.inventory.set_food_clock(1., settings.food_rot_speed);
            let id = world.put_in_crate(0, carried_food_record(0., 1.));
            world.inventory.set_food_clock(14., settings.food_rot_speed);
            world.inventory.apply(&[Move {
                item_id: id,
                source: fridge.clone(),
                destination: player.clone(),
                offset: None,
            }], &[], true).unwrap();
            let food = world.inventory.items_in(&player).unwrap()[0].food().unwrap();
            // Food.updateAge uses a float for grid-powered hours, then double.
            let expected = (f64::from(13.0 * factor) * f64::from(speed) / 24.) as f32;
            assert_eq!(food.age.to_bits(), expected.to_bits(), "factor {factor} speed {speed}");
            assert_eq!(food.last_aged, 14.);
        }
    }
}

#[test]
fn fridge_food_splits_the_stock_raw_cutoff_with_exact_float_rounding() {
    use crate::{inventory::Move, population::Sandbox};

    let player = ContainerId::PlayerInventory { player: 1 };
    let fridge = crate_id(0);
    for (start, end, shut, fridge_factor, rot, apo, expected_bits) in [
        (23.0, 25.0, 1, 3, 3, 1, 0x3d4c_cccd),
        (23.0, 25.0, 1, 5, 1, 1, 0x3d95_6b2e),
        (0.0, 25.0, 1, 5, 1, 1, 0x3df9_83c1),
        (23.0, 25.0, 1, 3, 3, 13, 0x3d4c_cccd),
        (24.0, 36.0, 1, 6, 3, 13, 0x3f00_0000),
        (0.0, 12.0, 0, 6, 3, 1, 0x3f00_0000),
        (0.0, 12.0, -1, 6, 3, 1, 0x3f00_0000),
        (0.0, 12.0, 1, 6, 3, 1, 0),
        (0.0, 12.0, 1, 1, 3, 1, 0x3e4c_cccd),
        (0.0, 12.0, i32::MAX, 6, 3, 1, 0x3f00_0000),
    ] {
        let mut world = World::new();
        world.inventory.admit_food_appliance([10, 10, 0], 1, FRIDGE);
        let mut sandbox = Sandbox::parse(&format!("ElecShutModifier = {shut},\nFridgeFactor = {fridge_factor},\nFoodRotSpeed = {rot},\nTimeSinceApo = {apo},"));
        assert_eq!(sandbox.fridge_factor, fridge_factor);
        assert_eq!(sandbox.food_rot_speed, rot);
        assert_eq!(sandbox.pump.electricity_shut, shut);
        assert_eq!(sandbox.time_since_apocalypse, apo);
        world
            .inventory
            .save_food_storage_settings(&sandbox, Vec::new())
            .unwrap();
        world.inventory.set_food_clock(start, rot);
        let id = world.put_in_crate(0, carried_food_record(0.0, 0.0));
        let marker = nec_persist::Key::Meta(format!("m6:carried_food:{id}"));
        assert_eq!(
            food_storage_tag(&world.inventory.store().get(&marker).unwrap()),
            3
        );

        // Invalid selector overlays leave the current stock selector intact.
        sandbox = sandbox.overridden_by("FridgeFactor = 7,\nFoodRotSpeed = 6,");
        assert_eq!(
            (sandbox.fridge_factor, sandbox.food_rot_speed),
            (fridge_factor, rot)
        );
        world.inventory.set_food_clock(end, rot);
        world
            .inventory
            .apply(
                &[Move {
                    item_id: id,
                    source: fridge.clone(),
                    destination: player.clone(),
                    offset: None,
                }],
                &[],
                true,
            )
            .unwrap();
        let food = world
            .inventory
            .items_in(&player)
            .unwrap()
            .pop()
            .unwrap()
            .food()
            .unwrap();
        assert_eq!(
            food.age.to_bits(),
            expected_bits,
            "hours {start}–{end}, modifier={shut}, fridge={fridge_factor}, rot={rot}, apo={apo}"
        );
        assert_eq!(food.last_aged, end as f32);
        assert_eq!(
            world.inventory.store().get(&marker),
            Some(vec![128, 1, 1, 1])
        );
    }
}

#[test]
fn first_loot_fill_seeds_stock_food_age_and_preserves_it_after_restart() {
    use crate::population::Sandbox;

    let loot = LootTables::parse(
        r#"local distributionTable = { kitchen = {
            fridge = { rolls = 1, items = { "Item9", 100 }, junk = { noAutoAge = true, items = { "Item9", 100 } } },
            freezer = { rolls = 1, items = { "Item9", 100, "Item11", 100 } }
        } }"#,
        "",
    );
    let mut world = World::persistent_with("loot-food-auto-age", Some(loot));
    let sandbox = Sandbox::parse(
        "ElecShutModifier = 31,\nTimeSinceApo = 2,\nDayLength = 1,\nFridgeFactor = 5,\nFoodRotSpeed = 1,",
    );
    world
        .inventory
        .save_food_storage_settings(&sandbox, vec![])
        .unwrap();
    world.inventory.set_food_clock(12.0, 1);

    let fridge = crate_id(0);
    world.fail_next_store_commit();
    assert!(world.inventory.open_container(&fridge).is_err());
    assert!(!world.inventory.is_explored(&fridge).unwrap());
    let chilled = world.inventory.open_container(&fridge).unwrap();
    assert_eq!(chilled.len(), 2);
    assert_eq!(chilled[0].food().unwrap().age, 0.0);
    let seeded = chilled[1].food().unwrap();
    assert_eq!(
        (seeded.age.to_bits(), seeded.last_aged, seeded.heat),
        ((30.5_f32 * 0.03 * 1.7).to_bits(), 12.0, Some(0.2))
    );

    let freezer = freezer_id();
    let stocked = world.inventory.open_container(&freezer).unwrap();
    let apple = stocked
        .iter()
        .find(|item| item.registry_id() == 9)
        .unwrap()
        .food()
        .unwrap();
    assert_eq!(
        (apple.age, apple.is_frozen, apple.freezing_time, apple.heat),
        (0.0, true, Some(100.0), Some(0.2))
    );
    let milk = stocked
        .iter()
        .find(|item| item.registry_id() == 11)
        .unwrap()
        .food()
        .unwrap();
    assert_eq!(milk.age.to_bits(), seeded.age.to_bits());
    assert_eq!(milk.freezing_time, None);

    let mut world = world.restart();
    world
        .inventory
        .save_food_storage_settings(&sandbox, vec![])
        .unwrap();
    world.inventory.set_food_clock(12.0, 1);
    assert_eq!(world.inventory.open_container(&fridge).unwrap(), chilled);
    assert_eq!(world.inventory.open_container(&freezer).unwrap(), stocked);
}

#[test]
fn first_loot_fill_matches_native_ambient_and_post_cutoff_ages() {
    use crate::population::Sandbox;
    let mut world = World::with_loot(LootTables::parse(
        r#"local distributionTable = { kitchen = {
            crate = { items = { "Item9", 100 } },
            freezer = { items = { "Item9", 100 } }
        } }"#,
        "",
    ));
    let sandbox = Sandbox::parse(
        "ElecShutModifier = 30,\nTimeSinceApo = 2,\nDayLength = 1,\nFridgeFactor = 5,\nFoodRotSpeed = 1,",
    );
    world
        .inventory
        .save_food_storage_settings(&sandbox, vec![])
        .unwrap();
    world.inventory.set_food_clock(2.145315170, 1);
    let ambient = world.inventory.open_container(&crate_id(1)).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!(ambient.age.to_bits(), 51.151962280_f32.to_bits());
    assert_eq!(ambient.heat, None);
    let thawed = world.inventory.open_container(&freezer_id()).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!(thawed.age.to_bits(), 0.126340494_f32.to_bits());
    assert_eq!((thawed.freezing_time, thawed.is_frozen), (None, false));
    assert!((thawed.heat.unwrap() - 0.486042).abs() < 0.000001);
}

#[test]
fn ordinary_map_container_ages_food_once_across_restart_and_pickup() {
    use crate::{inventory::Move, population::Sandbox};

    let mut world = World::persistent("ordinary-map-food");
    let pantry = crate_id(1);
    let player = ContainerId::PlayerInventory { player: 1 };
    let sandbox = Sandbox::parse("FoodRotSpeed = 3,\nDaysForRottenFoodRemoval = -1,");
    world
        .inventory
        .save_food_storage_settings(&sandbox, vec![])
        .unwrap();
    world.inventory.set_food_clock(2.0, 3);
    let mut apple = carried_food_record(0.5, 0.0);
    apple.set_id(9000);
    world.inventory.insert_item(&pantry, apple).unwrap();
    world.inventory.set_food_clock(2.3, 3);
    world
        .inventory
        .process_appliance_food(5001, [(1, 1)].into())
        .unwrap();
    let initial = world.inventory.items_in(&pantry).unwrap()[0]
        .food()
        .unwrap();
    assert!((initial.age - 0.5125).abs() < 0.000001);
    world.inventory.set_food_clock(3.0, 3);
    world
        .inventory
        .process_appliance_food(10_002, [(1, 1)].into())
        .unwrap();
    assert_eq!(
        world.inventory.items_in(&pantry).unwrap()[0]
            .food()
            .unwrap(),
        initial
    );

    let mut world = world.restart();
    world
        .inventory
        .save_food_storage_settings(&sandbox, vec![])
        .unwrap();
    world.inventory.set_food_clock(8.0, 3);
    let take = [Move {
        item_id: 9000,
        source: pantry.clone(),
        destination: player.clone(),
        offset: None,
    }];
    world.fail_next_store_commit();
    assert!(world.inventory.apply(&take, &[], true).is_err());
    assert!(world.inventory.items_in(&player).unwrap().is_empty());
    world.inventory.apply(&take, &[], true).unwrap();
    let recovered = world.inventory.items_in(&player).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!((recovered.age, recovered.last_aged), (0.75, 8.0));
    assert!(world.inventory.items_in(&pantry).unwrap().is_empty());
}

#[test]
fn mapped_spoilage_includes_unroofed_storage_and_skips_compost() {
    use crate::inventory::{Inventory, SquareView, WorldView};
    use crate::population::Sandbox;
    use nec_world::TileContainers;

    struct StorageMap;
    const KINDS: [&str; 8] = [
        "locker", "metal_shelves", "desk", "crate", "composter", "fridge", "freezer", "displaycasebutcher",
    ];
    impl WorldView for StorageMap {
        fn square(&self, x: i32, _: i32, _: i32) -> Option<SquareView> {
            Some(SquareView {
                sprites: vec![FLOOR, x],
                room: (x < 13 || x == 17).then(|| "office".into()),
            })
        }

        fn tile_containers(&self, sprite: i32) -> Option<TileContainers> {
            Some(TileContainers {
                is_fridge: sprite == 17,
                primary: Some(KINDS.get((sprite - 10) as usize)?.to_string()),
                primary_capacity: Some(50),
                ..Default::default()
            })
        }
    }

    let mut inv = Inventory::new(Box::new(StorageMap), Box::new(nec_persist::MemoryStore::new()),
        catalog(), LootTables::default(), 7);
    inv.save_food_storage_settings(&Sandbox::parse("DaysForRottenFoodRemoval = 0,"), vec![]).unwrap();
    inv.set_food_clock(2., 3);
    for n in 0..KINDS.len() as i32 {
        let item = ItemRecord::fresh_food(9, 9000 + n, &FoodTail {
            age: 11., off_age_max: Some(10), ..Default::default()
        });
        inv.insert_item(&crate_id(n), item).unwrap();
    }
    inv.process_appliance_food(5001, [(1, 1), (2, 1)].into()).unwrap();
    let counts: Vec<_> = (0..KINDS.len() as i32)
        .map(|n| inv.items_in(&crate_id(n)).unwrap().len()).collect();
    // The composter alone owns a separate removal clock. Exterior
    // fridges and freezers now process expired items even without mains.
    assert_eq!(counts, [0, 0, 0, 0, 1, 0, 0, 0]);
    let settings = Sandbox::parse("FridgeFactor = 6,\nElecShutModifier = 14,");
    inv.save_food_storage_settings(&settings, vec![]).unwrap();
    inv.player_joined(1, "shopper", 0);
    let case = crate_id(7);
    inv.insert_item(&case, ItemRecord::fresh_food(9, 9010, &FoodTail {
        age: 1., last_aged: 2., off_age_max: Some(10), ..Default::default()
    })).unwrap();
    inv.set_food_clock(26., 3);
    let player = ContainerId::PlayerInventory { player: 1 };
    inv.apply(&[crate::inventory::Move {
        item_id: 9010, source: case, destination: player.clone(), offset: None,
    }], &[], true).unwrap();
    let food = inv.items_in(&player).unwrap()[0].food().unwrap();
    assert_eq!((food.age, food.last_aged), (1., 26.));

    // No fridge distribution is present. The original shop name must still
    // fill loot, while the parent sprite determines its historical cooling.
    let loot = LootTables::parse(
        r#"local distributionTable = { office = {
            displaycasebutcher = { items = { "Item9", 100 } },
            locker = { items = { "Item9", 100 } }
        } }"#, "",
    );
    let mut shop = Inventory::new(Box::new(StorageMap), Box::new(nec_persist::MemoryStore::new()),
        catalog(), loot, 7);
    shop.save_food_storage_settings(&settings, vec![]).unwrap();
    shop.set_food_clock(24., 3);
    let chilled = shop.open_container(&crate_id(7)).unwrap()[0].food().unwrap();
    let ambient = shop.open_container(&crate_id(0)).unwrap()[0].food().unwrap();
    assert_eq!((chilled.age, ambient.age), (0., 1.));
}

#[test]
fn mapped_spoilage_checks_rottenness_before_wrapped_delay() {
    use crate::population::Sandbox;
    let mut world = World::new();
    let settings = Sandbox::parse("DaysForRottenFoodRemoval = 2147483647,");
    assert_eq!(settings.rotten_food_removal_days, i32::MAX);
    world.inventory.save_food_storage_settings(&settings, vec![]).unwrap();
    let pantry = crate_id(1);
    world.inventory.set_food_clock(2.0, 3);
    for (id, age) in [(9000, 1.), (9001, 10.), (9002, 11.)] {
        let item = ItemRecord::fresh_food(9, id, &FoodTail {
            age, off_age_max: Some(10), ..Default::default()
        });
        world.inventory.insert_item(&pantry, item).unwrap();
    }
    world.inventory.process_appliance_food(5001, [(1, 1)].into()).unwrap();
    let retained = world.inventory.items_in(&pantry).unwrap();
    assert_eq!(retained.iter().map(ItemRecord::id).collect::<Vec<_>>(), [9000]);
}

#[test]
fn mapped_spoilage_removes_after_the_stock_threshold_and_survives_restart() {
    use crate::{inventory::Change, population::Sandbox};
    use nec_persist::Key;

    let mut world = World::persistent("mapped-spoilage");
    let settings = Sandbox::parse("DaysForRottenFoodRemoval = 1,");
    world
        .inventory
        .save_food_storage_settings(&settings, vec![])
        .unwrap();
    let pantry = crate_id(1);
    world.inventory.set_food_clock(2.0, 3);
    for (id, age) in [(9000, 11.001), (9001, 11.0), (9002, 10.5)] {
        let item = ItemRecord::fresh_food(
            9,
            id,
            &FoodTail {
                age,
                off_age_max: Some(10),
                ..Default::default()
            },
        );
        world.inventory.insert_item(&pantry, item).unwrap();
    }
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .process_appliance_food(5001, [(1, 1)].into())
        .is_err());
    assert_eq!(world.inventory.items_in(&pantry).unwrap().len(), 3);
    let notices = world
        .inventory
        .process_appliance_food(5001, [(1, 1)].into())
        .unwrap();
    assert_eq!(notices.len(), 1);
    assert!(
        matches!(&notices[0].change, Change::Remove { container, ids }
        if container == &pantry && ids == &[9000])
    );
    assert!(world
        .inventory
        .store()
        .get(&Key::Meta("m6:carried_food:9000".into()))
        .is_none());

    let mut world = world.restart();
    world
        .inventory
        .save_food_storage_settings(&settings, vec![])
        .unwrap();
    world.inventory.set_food_clock(2.3, 3);
    let notices = world
        .inventory
        .process_appliance_food(5001, [(1, 1)].into())
        .unwrap();
    assert!(
        matches!(&notices[0].change, Change::Remove { container, ids }
        if container == &pantry && ids == &[9001])
    );
    let retained = world.inventory.items_in(&pantry).unwrap();
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].id(), 9002);
}

#[test]
fn loose_spoilage_uses_current_world_indices_and_clears_history_atomically() {
    use crate::{inventory::Change, population::Sandbox};
    use nec_persist::Key;

    let mut world = World::persistent("loose-spoilage");
    let (x, y, z) = (12, 10, 0);
    let floor = ContainerId::Floor {
        x,
        y,
        z: 0,
        squares: vec![],
    };
    let base = world.inventory.ground_objects(x, y, z).unwrap() as i16;
    let settings = Sandbox::parse("DaysForRottenFoodRemoval = 1,");
    world
        .inventory
        .save_food_storage_settings(&settings, vec![])
        .unwrap();
    world.inventory.set_food_clock(2.0, 3);
    for (id, age) in [(9000, 12.0), (9001, 10.5), (9002, 12.0)] {
        let food = FoodTail {
            age,
            off_age_max: Some(10),
            ..Default::default()
        };
        world
            .inventory
            .insert_item(&floor, ItemRecord::fresh_food(9, id, &food))
            .unwrap();
    }
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .process_appliance_food(5001, [(1, 1)].into())
        .is_err());
    assert_eq!(world.inventory.items_in(&floor).unwrap().len(), 3);
    let notices = world
        .inventory
        .process_appliance_food(5001, [(1, 1)].into())
        .unwrap();
    let indices: Vec<_> = notices
        .into_iter()
        .map(|notice| match notice.change {
            Change::GroundRemove { index, .. } => index,
            _ => panic!("expected world-item removal"),
        })
        .collect();
    assert_eq!(indices, [base, base + 1]);
    let mut world = world.restart();
    assert_eq!(world.inventory.items_in(&floor).unwrap()[0].id(), 9001);
    for id in [9000, 9002] {
        assert!(world
            .inventory
            .store()
            .get(&Key::Meta(format!("m6:carried_food:{id}")))
            .is_none());
    }
}

#[test]
fn grounded_bag_food_keeps_aging_and_spoils_inside_the_same_world_item() {
    use crate::{inventory::Change, population::Sandbox};

    let mut world = World::persistent("grounded-bag-spoilage");
    let floor = ContainerId::Floor {
        x: 12,
        y: 10,
        z: 0,
        squares: vec![],
    };
    let container = ContainerId::WorldObject {
        x: 12,
        y: 10,
        z: 0,
        world_item_id: 9000,
    };
    let settings = Sandbox::parse("DaysForRottenFoodRemoval = 1,");
    world
        .inventory
        .save_food_storage_settings(&settings, vec![])
        .unwrap();
    world.inventory.set_food_clock(2.0, 3);
    world
        .inventory
        .process_appliance_food(5000, [(1, 1)].into())
        .unwrap();

    let mut bag = bag_item(1, 25);
    bag.set_id(9000);
    world.inventory.insert_item(&floor, bag).unwrap();
    for (id, age) in [(9001, 10.9), (9002, 10.2)] {
        let food = FoodTail {
            age,
            off_age_max: Some(10),
            ..Default::default()
        };
        world
            .inventory
            .insert_item(&container, ItemRecord::fresh_food(9, id, &food))
            .unwrap();
    }
    assert!(world
        .inventory
        .process_appliance_food(10000, [(1, 1)].into())
        .unwrap()
        .is_empty());
    world.inventory.set_food_clock(6.0, 3);
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .process_appliance_food(15000, [(1, 1)].into())
        .is_err());
    assert_eq!(world.inventory.items_in(&container).unwrap().len(), 2);
    let notices = world
        .inventory
        .process_appliance_food(15000, [(1, 1)].into())
        .unwrap();
    assert!(matches!(&notices[..], [notice] if matches!(&notice.change,
        Change::Remove { container: target, ids } if *target == container && ids == &[9001]
    )));

    let mut world = world.restart();
    assert_eq!(world.inventory.items_in(&floor).unwrap()[0].id(), 9000);
    let contents = world.inventory.items_in(&container).unwrap();
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0].id(), 9002);
    assert!(contents[0].food().unwrap().age > 10.2);
}

#[test]
fn carried_spoilage_clears_saved_hands_and_targets_nested_bag_ids_atomically() {
    use crate::{
        inventory::{Audience, Change, Inventory},
        population::Sandbox,
    };
    use nec_persist::StoreWrite;
    use nec_proto::health::{Condition, SavedProfile};

    let mut world = World::persistent("carried-nested-spoilage");
    let root = ContainerId::PlayerInventory { player: 1 };
    let outer = ContainerId::InventoryContainer {
        player: 1,
        world_item_id: 9000,
    };
    let inner = ContainerId::InventoryContainer {
        player: 1,
        world_item_id: 9001,
    };
    let key = world.inventory.loaded_player_profile_key(1).unwrap();
    let profile = SavedProfile {
        self_cheats: Default::default(),
        admin_overrides: [false; 3],
        position: (12.5, 10.5, 0.0),
        hands: (9002, 9003),
        descriptor: vec![],
        visual: vec![],
        condition: Condition::default(),
        on_fire: false,
    };
    world
        .inventory
        .store_mut()
        .commit(&[StoreWrite::put(key.clone(), profile.encode())])
        .unwrap();
    world.inventory.set_food_clock(2.0, 3);
    for (id, target) in [(9000, &root), (9001, &outer)] {
        let mut bag = bag_item(1, 25);
        bag.set_id(id);
        world.inventory.insert_item(target, bag).unwrap();
    }
    for (id, age, target) in [
        (9002, 12.0, &root),
        (9003, 10.0, &root),
        (9004, 12.0, &inner),
    ] {
        let food = FoodTail {
            age,
            off_age_max: Some(10),
            ..Default::default()
        };
        world
            .inventory
            .insert_item(target, ItemRecord::fresh_food(9, id, &food))
            .unwrap();
    }
    let settings = Sandbox::parse("DaysForRottenFoodRemoval = 1,");
    world
        .inventory
        .save_food_storage_settings(&settings, vec![])
        .unwrap();
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .process_appliance_food(5000, [].into())
        .is_err());
    assert_eq!(world.inventory.items_in(&inner).unwrap()[0].id(), 9004);
    let hands = |inventory: &Inventory| {
        SavedProfile::decode(&inventory.store().get(&key).unwrap())
            .unwrap()
            .hands
    };
    assert_eq!(hands(&world.inventory), (9002, 9003));
    let notices = world
        .inventory
        .process_appliance_food(5000, [].into())
        .unwrap();
    assert_eq!(notices.len(), 2);
    assert!(notices
        .iter()
        .all(|notice| matches!(notice.audience, Audience::Player(1))));
    for (target, id) in [(&root, 9002), (&inner, 9004)] {
        assert!(notices.iter().any(|notice| matches!(&notice.change,
            Change::Remove { container, ids } if container == target && ids == &[id]
        )));
    }
    let mut world = world.restart();
    assert_eq!(hands(&world.inventory), (-1, 9003));
    assert!(world.inventory.items_in(&inner).unwrap().is_empty());
    let items = world.inventory.items_in(&root).unwrap();
    assert!(items.iter().any(|item| item.id() == 9003));
    assert!(items.iter().all(|item| item.id() != 9002));
}

#[test]
fn fridge_food_snapshots_commit_bounds_for_nested_bags_and_roll_back_on_failure() {
    use crate::population::Sandbox;
    use nec_persist::Key;

    let mut world = World::persistent("fridge-food-snapshot");
    let fridge = crate_id(0);
    let marker = |id| Key::Meta(format!("m6:carried_food:{id}"));
    let make_bag = |food_id, depth| {
        let mut record = carried_food_record(1.0, 15.0);
        record.set_id(food_id);
        for i in 0..depth {
            let mut bag = bag_item(1, 50);
            bag.set_id(food_id + i + 1);
            let mut tail = bag.bag().unwrap();
            tail.contents.items.push(record);
            record = bag.with_bag(&tail).unwrap();
        }
        record
    };
    let leaf = |mut item: ItemRecord, depth| {
        for _ in 0..depth {
            item = item.bag().unwrap().contents.items.pop().unwrap();
        }
        item.food().unwrap()
    };
    let legacy = world.put_in_crate(0, carried_food_record(2.0, 18.0));
    world
        .inventory
        .insert_item(&fridge, make_bag(9100, 16))
        .unwrap();
    world
        .inventory
        .insert_item(&fridge, make_bag(9200, 17))
        .unwrap();
    world.inventory.admit_food_appliance([10, 10, 0], 1, FRIDGE);
    let sandbox = Sandbox::parse("ElecShutModifier = 1,");
    world
        .inventory
        .save_food_storage_settings(&sandbox, Vec::new())
        .unwrap();
    world.inventory.set_food_clock(23.0, 3);
    let first = world.inventory.object_containers(10, 10, 0, 1).unwrap();
    let items = &first[0].items;
    let old = items[0].food().unwrap();
    assert_eq!((old.age, old.last_aged), (2.0, 23.0));
    let supported = leaf(items[1].clone(), 16);
    let unsupported = leaf(items[2].clone(), 17);
    assert_eq!((supported.age, supported.last_aged), (1.0, 23.0));
    assert_eq!((unsupported.age, unsupported.last_aged), (1.0, 15.0));
    assert!(world.inventory.store().get(&marker(9200)).is_none());

    world.inventory.set_food_clock(25.0, 3);
    let saved = world.inventory.store().get(&marker(legacy));
    world.fail_next_store_commit();
    assert!(world.inventory.object_containers(10, 10, 0, 1).is_err());
    assert_eq!(world.inventory.items_in(&fridge).unwrap(), *items);
    assert_eq!(world.inventory.store().get(&marker(legacy)), saved);
    assert_eq!(
        world
            .inventory
            .store()
            .meta(crate::inventory::WORLD_AGE_KEY),
        Some(23.0_f64.to_be_bytes().to_vec())
    );

    let retried = world.inventory.object_containers(10, 10, 0, 1).unwrap();
    let advanced = &retried[0].items;
    assert_eq!(advanced[0].food().unwrap().age, 2.05);
    let supported = leaf(advanced[1].clone(), 16);
    assert_eq!((supported.age, supported.last_aged), (1.05, 25.0));
    assert_eq!(leaf(advanced[2].clone(), 17), unsupported);
    let mut world = world.restart();
    world.inventory.admit_food_appliance([10, 10, 0], 1, FRIDGE);
    world
        .inventory
        .save_food_storage_settings(&sandbox, Vec::new())
        .unwrap();
    world.inventory.set_food_clock(25.0, 3);
    assert_eq!(
        world.inventory.object_containers(10, 10, 0, 1).unwrap(),
        retried
    );
    let writes = world.inventory.map_object_burn_writes((10, 10, 0), 1);
    world.inventory.store_mut().commit(&writes).unwrap();
    world.inventory.mark_burnt_map_object((10, 10, 0), 1);
    assert!(world.inventory.store().get(&marker(legacy)).is_none());
    assert!(world.inventory.store().get(&marker(9100)).is_none());
    assert!(world.inventory.object_containers(10, 10, 0, 1).is_err());
}

fn freezer_id() -> ContainerId {
    ContainerId::ObjectContainer {
        x: 10,
        y: 10,
        z: 0,
        index: 1,
        container_index: 1,
    }
}

fn configure_cold_appliance(world: &mut World, sandbox: &crate::population::Sandbox) {
    world.inventory.admit_food_appliance([10, 10, 0], 1, FRIDGE);
    world
        .inventory
        .save_food_storage_settings(sandbox, Vec::new())
        .unwrap();
}

#[test]
fn built_food_uses_durable_storage_and_current_removal_index_after_restart() {
    use crate::{inventory::{BuiltContainer, Change}, population::Sandbox};
    let loot = LootTables::parse(
        r#"local distributionTable = { kitchen = {
            crate = { items = { "Item9", 100 } },
            shelves = { items = { "Item9", 100 } }
        } }"#, "",
    );
    let mut world = World::persistent_with("built-storage-food", Some(loot));
    let settings = Sandbox::parse("DaysForRottenFoodRemoval = 0,");
    let at = (11, 10, 0);
    let slot = |index| ContainerId::ObjectContainer {
        x: 11, y: 10, z: 0, index, container_index: 0,
    };
    let row = |durable, kind: &str| BuiltContainer {
        scene_loot: false, durable, sprite: CRATE, container: Some((kind.into(), 40)),
    };
    let crate_row = || row(201, "crate");
    let compost = || row(202, "composter");
    let shelf = || row(203, "shelves");
    world.inventory.save_food_storage_settings(&settings, vec![]).unwrap();
    world.inventory.update_built_square(at, vec![crate_row(), compost()]);
    world.inventory.set_food_clock(2., 3);
    for (index, id, age) in [(2, 9001, 0.), (2, 9002, 9.75), (3, 9003, 11.)] {
        world.inventory.insert_item(&slot(index), ItemRecord::fresh_food(9, id, &FoodTail {
            age, last_aged: 2., off_age_max: Some(10), ..Default::default()
        })).unwrap();
    }
    let mut world = world.restart();
    world.inventory.update_built_square(at, vec![shelf(), crate_row(), compost()]);
    world.inventory.save_food_storage_settings(&settings, vec![]).unwrap();
    world.inventory.set_food_clock(14., 3);
    world.fail_next_store_commit();
    assert!(world.inventory.process_appliance_food(5001, [(1, 1)].into()).is_err());
    assert_eq!(world.inventory.items_in(&slot(3)).unwrap().len(), 2);
    let notices = world.inventory.process_appliance_food(5002, [(1, 1)].into()).unwrap();
    assert_eq!(notices.len(), 1);
    assert!(matches!(&notices[0].change, Change::Remove { container, ids }
        if *container == slot(3) && ids == &[9002]));
    assert!(world.inventory.open_container(&slot(2)).unwrap().is_empty());
    assert_eq!(world.inventory.items_in(&slot(4)).unwrap()[0].id(), 9003);
    let mut world = world.restart();
    world.inventory.update_built_square(at, vec![crate_row(), compost()]);
    world.inventory.save_food_storage_settings(&settings, vec![]).unwrap();
    world.inventory.set_food_clock(26., 3);
    let items = world.inventory.open_container(&slot(2)).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id(), 9001);
    assert_eq!(items[0].food().unwrap().age, 1.);
    assert_eq!(world.inventory.items_in(&slot(3)).unwrap()[0].id(), 9003);
}

#[test]
fn paired_freezer_boundary_separates_object_cooling_from_source_square_age() {
    use crate::{electricity::{Coverage, Rules}, population::Sandbox};
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
    let path = std::env::temp_dir().join(format!("necrod-split-{}-{}.db",
        std::process::id(), std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    let reopen = || {
        let (store, fail) = store_with_failure_injection(
            Box::new(nec_persist::SqliteStore::open(&path).unwrap()));
        (data.inventory(store, 417), fail)
    };
    let (mut inv, fail) = reopen();
    let sandbox = Sandbox::parse("ElecShutModifier = -1,\nFridgeFactor = 3,");
    inv.save_food_storage_settings(&sandbox, vec![]).unwrap();
    inv.set_food_clock(2., 3);
    let coverage = |x| Coverage::new(Rules { radius: 1, ..Default::default() }, [[x, 9620, 0]]);
    inv.commit_item_edits_with_generator_power(&[], vec![], &coverage(10606)).unwrap();
    let halves = [10607, 10608].map(|x| ContainerId::ObjectContainer {
        x, y: 9620, z: 0, index: 1, container_index: 0,
    });
    let apple = inv.catalog().lookup("Base.Apple").unwrap();
    for (n, half) in halves.iter().enumerate() {
        let item = ItemRecord::fresh_food(apple, 76100 + n as i32, &FoodTail {
            last_aged: 2., ..Default::default()
        });
        inv.insert_item(half, item).unwrap();
    }
    for (hour, cold) in [(3., 1), (4., 0)] {
        inv.set_food_clock(hour, 3);
        inv.process_appliance_food((hour * 5001.) as u64, [(10607 / 8, 9620 / 8), (10608 / 8, 9620 / 8)].into()).unwrap();
        for (n, half) in halves.iter().enumerate() {
            let items = inv.open_container(half).unwrap();
            let food = items.iter().find(|it| it.id() == 76100 + n as i32).unwrap().food().unwrap();
            assert_eq!(food.freezing_time.unwrap_or(0.), if n == cold { 25. } else { 0. });
            assert_eq!(food.heat.unwrap_or(1.), if n == cold { 0.2 } else { 1. });
            let expected = if hour == 4. { 1.2 } else if n == cold { 1. } else { 0.2 };
            assert!((food.age * 24. - expected).abs() < 0.001, "{food:?}");
        }
        if hour == 3. {
            fail();
            assert!(inv.commit_item_edits_with_generator_power(&[], vec![], &coverage(10609)).is_err());
            drop(inv);
            (inv, _) = reopen();
            inv.save_food_storage_settings(&sandbox, vec![]).unwrap();
            inv.set_food_clock(hour, 3);
            inv.rebuild_generator_food_power(&coverage(10606)).unwrap();
            inv.commit_item_edits_with_generator_power(&[], vec![], &coverage(10609)).unwrap();
            drop(inv);
            (inv, _) = reopen();
            inv.save_food_storage_settings(&sandbox, vec![]).unwrap();
            inv.set_food_clock(hour, 3);
            inv.rebuild_generator_food_power(&coverage(10609)).unwrap();
            for half in &halves {
                inv.open_container(half).unwrap();
            }
        }
    }
    drop(inv);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn outdoor_cold_storage_separates_grid_adjacency_roof_and_generator_policy() {
    use crate::electricity::{Coverage, Rules};
    use crate::inventory::{BuiltContainer, Inventory, SquareView, WorldView};
    use crate::population::Sandbox;
    struct Yard;
    impl WorldView for Yard {
        fn square(&self, x: i32, y: i32, _: i32) -> Option<SquareView> {
            Some(SquareView {
                sprites: vec![FLOOR, FRIDGE],
                room: ((x, y) == (10, 9)).then(|| "kitchen".into()),
            })
        }
        fn authored_roof_above(&self, [x, _, _]: [i32; 3]) -> bool {
            x == 13
        }
        fn tile_containers(&self, sprite: i32) -> Option<nec_world::TileContainers> {
            FakeMap.tile_containers(sprite)
        }
    }

    let path = std::env::temp_dir().join(format!("necrod-cold-{}-{}.db",
        std::process::id(), std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    let reopen = || {
        let (store, fail) = store_with_failure_injection(
            Box::new(nec_persist::SqliteStore::open(&path).unwrap()));
        let mut inv = Inventory::new(Box::new(Yard), store, catalog(), LootTables::default(), 7);
        inv.update_built_square((12, 10, 0), vec![BuiltContainer {
            durable: 47, scene_loot: false, sprite: FRIDGE, container: Some(("freezer".into(), 30)),
        }]);
        (inv, fail)
    };
    let (mut inv, fail) = reopen();
    let mut sandbox = Sandbox::parse("ElecShutModifier = 14,\nFridgeFactor = 6,");
    inv.save_food_storage_settings(&sandbox, vec![]).unwrap();
    inv.set_food_clock(2., 3);
    let slots = [10, 11, 12, 13].map(|x| ContainerId::ObjectContainer {
        x, y: 10, z: 0, index: if x == 12 { 2 } else { 1 },
        container_index: if x == 12 { 0 } else { 1 },
    });
    for (n, slot) in slots.iter().enumerate() {
        let mut apple = carried_food_record(0., 2.);
        apple.set_id(9010 + n as i32);
        inv.insert_item(slot, apple).unwrap();
    }
    let sample = |inv: &mut Inventory, hour: f64| {
        inv.set_food_clock(hour, 3);
        inv.process_appliance_food((hour * 5001.) as u64, [(1, 1)].into()).unwrap();
        slots.each_ref().map(|slot| {
            let item = inv.open_container(slot).unwrap()[0].food().unwrap();
            assert_eq!(item.last_aged, hour as f32);
            (item.freezing_time.unwrap_or(0.), item.heat.unwrap_or(1.))
        })
    };
    // Only x=10 is a cardinal neighbor. The diagonal must stay warm.
    let warm = (0., 1.);
    assert_eq!(sample(&mut inv, 3.), [(25., 0.2), warm, warm, warm]);
    sandbox = sandbox.overridden_by("ElecShutModifier = -1,");
    let supply = |allow_exterior| Coverage::new(
        Rules { allow_exterior, ..Default::default() }, [[11, 10, 0]]);
    inv.save_food_storage_settings_with_generator_power(&sandbox, vec![], &supply(false)).unwrap();
    assert_eq!(sample(&mut inv, 4.), [warm, warm, warm, (25., 0.2)]);
    fail();
    assert!(inv.commit_item_edits_with_generator_power(&[], vec![], &supply(true)).is_err());
    assert_eq!(sample(&mut inv, 4.5), [warm, warm, warm, (37.5, 0.2)]);
    inv.commit_item_edits_with_generator_power(&[], vec![], &supply(true)).unwrap();
    assert_eq!(sample(&mut inv, 5.5), [(25., 0.2), (25., 0.2), (25., 0.2), (62.5, 0.2)]);
    inv.commit_item_edits_with_generator_power(&[], vec![], &supply(false)).unwrap();
    assert_eq!(sample(&mut inv, 6.5), [warm, warm, warm, (87.5, 0.2)]);
    drop(inv);
    let (mut inv, _) = reopen();
    inv.save_food_storage_settings(&sandbox, vec![]).unwrap();
    inv.rebuild_generator_food_power(&supply(false)).unwrap();
    assert_eq!(sample(&mut inv, 7.5), [warm, warm, warm, (100., 0.2)]);
    drop(inv);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn garage_freezer_uses_grid_and_generator_power_after_reindexing() {
    use crate::{electricity::{Coverage, Rules}, inventory::BuiltContainer, population::Sandbox};
    let mut world = World::persistent("garage-freezer");
    let sandbox = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,");
    configure_cold_appliance(&mut world, &sandbox);
    let at = (10, 10, 0);
    let fixture = || BuiltContainer {
        scene_loot: false,
        durable: 0x1234_abcd,
        sprite: FRIDGE,
        container: Some(("freezer".into(), 30)),
    };
    let slot = |index| ContainerId::ObjectContainer { x: 10, y: 10, z: 0, index, container_index: 0 };
    world.inventory.update_built_square(at, vec![fixture()]);
    world.inventory.set_food_clock(2.0, 3);
    for (id, location) in [(9001, freezer_id()), (9002, slot(2))] {
        let mut apple = carried_food_record(0.0, 0.0);
        apple.set_id(id);
        world.inventory.insert_item(&location, apple).unwrap();
    }
    world.inventory.update_built_square(at, vec![
        BuiltContainer {scene_loot: false, durable: 42, sprite: FLOOR, container: None}, fixture()
    ]);
    for hour in [3., 25., 26., 27., 28., 29.] {
        world.inventory.set_food_clock(hour, 3);
        if hour == 26. || hour == 28. {
            let sites = if hour == 26. { vec![[12,10,0]] } else { vec![] };
            let grid = Coverage::new(Rules::default(), sites);
            world.inventory.commit_item_edits_with_generator_power(&[], vec![], &grid).unwrap();
        }
        let read = |inv: &mut crate::inventory::Inventory, loc| {
            let items = inv.open_container(&loc).unwrap();
            let food = items[0].food().unwrap();
            (food.age, food.freezing_time, food.is_frozen, food.last_frozen_update)
        };
        let observed = read(&mut world.inventory,slot(3));
        assert_eq!(observed, read(&mut world.inventory,freezer_id()), "hour {hour}");
        if hour == 3. { assert_eq!(observed.1, Some(25.)); }
    }
}

#[test]
fn freezer_food_uses_sample_endpoints_for_progress_age_and_cant_be_frozen() {
    use crate::population::Sandbox;

    let mut world = World::persistent("freezer-food-progress");
    let sandbox = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,");
    configure_cold_appliance(&mut world, &sandbox);
    let freezer = freezer_id();
    world.inventory.set_food_clock(2.0, 3);
    let mut apple = carried_food_record(0.0, 0.0);
    apple.set_id(9001);
    world.inventory.insert_item(&freezer, apple).unwrap();
    let unfrozen = ItemRecord::fresh_food(
        11,
        9002,
        &FoodTail {
            off_age: Some(5),
            off_age_max: Some(10),
            heat: Some(0.7),
            ..Default::default()
        },
    );
    world.inventory.insert_item(&freezer, unfrozen).unwrap();

    world.inventory.set_food_clock(3.0, 3);
    let at_three = world.inventory.open_container(&freezer).unwrap();
    let food = at_three[0].food().unwrap();
    assert_eq!(food.age.to_bits(), 0x3c08_8889);
    assert_eq!(
        (
            food.freezing_time,
            food.is_frozen,
            food.last_aged,
            food.last_frozen_update
        ),
        (Some(25.0), false, 3.0, Some(3.0))
    );
    let control = at_three[1].food().unwrap();
    assert!(!control.is_frozen && control.freezing_time.is_none());
    assert_eq!(
        (control.heat, control.last_frozen_update),
        (Some(0.7), Some(3.0))
    );

    let mut world = world.restart();
    configure_cold_appliance(&mut world, &sandbox);
    world.inventory.set_food_clock(3.0, 3);
    let writes = world.store_writes();
    assert_eq!(world.inventory.open_container(&freezer).unwrap(), at_three);
    assert_eq!(world.store_writes(), writes);
    world.inventory.set_food_clock(6.0, 3);
    let at_six = world.inventory.open_container(&freezer).unwrap();
    let frozen = at_six[0].food().unwrap();
    assert_eq!(frozen.age.to_bits(), 0x3c08_8889);
    assert_eq!(
        (
            frozen.freezing_time,
            frozen.is_frozen,
            frozen.last_aged,
            frozen.last_frozen_update
        ),
        (Some(100.0), true, 6.0, Some(6.0))
    );
    let control = at_six[1].food().unwrap();
    assert!(!control.is_frozen && control.freezing_time.is_none());
    assert_eq!(
        (control.heat, control.last_frozen_update),
        (Some(0.7), Some(6.0))
    );

    let mut single = carried_food_record(0.0, 0.0);
    single.set_id(9003);
    world.inventory.insert_item(&freezer, single).unwrap();
    world.inventory.set_food_clock(10.0, 3);
    let frozen = world
        .inventory
        .open_container(&freezer)
        .unwrap()
        .pop()
        .unwrap()
        .food()
        .unwrap();
    assert_eq!(
        (
            frozen.age,
            frozen.freezing_time,
            frozen.is_frozen,
            frozen.last_frozen_update
        ),
        (0.0, Some(100.0), true, Some(10.0))
    );
}

#[test]
fn freezer_food_thaws_at_the_powered_fridge_and_ambient_rates() {
    use crate::{inventory::Move, population::Sandbox};

    let mut world = World::new();
    configure_cold_appliance(
        &mut world,
        &Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,"),
    );
    let fridge = crate_id(0);
    let player = ContainerId::PlayerInventory { player: 1 };
    let floor = ContainerId::Floor {
        x: 12,
        y: 10,
        z: 0,
        squares: Vec::new(),
    };
    let frozen = FoodTail {
        age: 1.0,
        last_aged: 0.5,
        last_frozen_update: Some(0.5),
        freezing_time: Some(100.0),
        is_frozen: true,
        heat: Some(0.2),
        ..Default::default()
    };
    let id = world.put_in_crate(0, ItemRecord::fresh_food(9, 0, &frozen));
    world.inventory.set_food_clock(2.0, 3);
    let record = world
        .inventory
        .open_container(&fridge)
        .unwrap()
        .pop()
        .unwrap()
        .food()
        .unwrap();
    assert_eq!(
        record,
        FoodTail {
            last_aged: 2.0,
            last_frozen_update: Some(2.0),
            ..frozen.clone()
        }
    );
    let ambient = world.give_player(ItemRecord::fresh_food(9, 0, &frozen));

    world.inventory.set_food_clock(2.75, 3);
    let record = world
        .inventory
        .refresh_carried_food(1)
        .unwrap()
        .items
        .pop()
        .unwrap()
        .food()
        .unwrap();
    assert_eq!(
        (record.age, record.freezing_time, record.is_frozen),
        (1.0, Some(50.0), true)
    );
    world.inventory.set_food_clock(3.0, 3);
    let record = world
        .inventory
        .open_container(&fridge)
        .unwrap()
        .pop()
        .unwrap()
        .food()
        .unwrap();
    assert_eq!(record.freezing_time.unwrap().to_bits(), 0x4285_5555);
    assert_eq!(
        (record.age, record.is_frozen, record.last_frozen_update),
        (1.0, true, Some(3.0))
    );

    let moving = |item_id, source, destination| {
        [Move {
            item_id,
            source,
            destination,
            offset: None,
        }]
    };
    world
        .inventory
        .apply(&moving(id, fridge.clone(), floor.clone()), &[], true)
        .unwrap();
    world.inventory.set_food_clock(3.75, 3);
    world
        .inventory
        .apply(&moving(id, floor, player.clone()), &[], true)
        .unwrap();
    let now = world.inventory.items_in(&player).unwrap();
    let record = now
        .iter()
        .find(|record| record.id() == id)
        .unwrap()
        .food()
        .unwrap();
    assert!(record.is_frozen && record.freezing_time.unwrap() < 17.0);
    assert_eq!((record.age, record.last_frozen_update), (1.0, Some(3.75)));

    world.inventory.set_food_clock(4.5, 3);
    let now = world.inventory.refresh_carried_food(1).unwrap().items;
    let record = now
        .iter()
        .find(|record| record.id() == id)
        .unwrap()
        .food()
        .unwrap();
    assert_eq!(
        (
            record.age,
            record.freezing_time,
            record.is_frozen,
            record.heat
        ),
        (1.03125, None, false, Some(0.2))
    );
    let record = now
        .iter()
        .find(|record| record.id() == ambient)
        .unwrap()
        .food()
        .unwrap();
    assert_eq!((record.freezing_time, record.is_frozen), (None, false));
}

#[test]
fn freezer_food_distrusts_unobserved_grid_loss_and_durable_setting_changes() {
    use crate::{inventory::Move, population::Sandbox};
    use nec_persist::Key;

    let mut world = World::persistent("freezer-food-grid");
    let live = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,");
    let interrupted = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 2,");
    configure_cold_appliance(&mut world, &live);
    let freezer = freezer_id();
    let player = ContainerId::PlayerInventory { player: 1 };
    let mut apple = carried_food_record(1.0, 0.0);
    apple.set_id(9000);
    let marker = Key::Meta("m6:carried_food:9000".to_owned());
    world.inventory.set_food_clock(21.0, 3);
    world.inventory.insert_item(&freezer, apple).unwrap();
    world
        .inventory
        .save_food_storage_settings(&interrupted, Vec::new())
        .unwrap();
    let mut world = world.restart();
    configure_cold_appliance(&mut world, &live);
    world.inventory.set_food_clock(23.0, 3);
    let sampled = world
        .inventory
        .open_container(&freezer)
        .unwrap()
        .pop()
        .unwrap()
        .food()
        .unwrap();
    assert_eq!(
        (
            sampled.age,
            sampled.freezing_time,
            sampled.last_frozen_update
        ),
        (1.0, None, Some(23.0))
    );
    world.inventory.set_food_clock(24.0, 3);
    let before = world.inventory.open_container(&freezer).unwrap();
    let partially_frozen = before[0].food().unwrap();
    assert_eq!(
        (partially_frozen.freezing_time, partially_frozen.is_frozen),
        (Some(25.0), false)
    );
    assert_eq!(
        food_storage_tag(&world.inventory.store().get(&marker).unwrap()),
        4
    );

    world.inventory.set_food_clock(25.0, 3);
    world.fail_next_store_commit();
    assert!(world.inventory.open_container(&freezer).is_err());
    assert_eq!(world.inventory.items_in(&freezer).unwrap(), before);
    assert!(world.inventory.store().get(&marker).is_some());
    let anchor = FoodTail {
        last_aged: 25.0,
        last_frozen_update: Some(25.0),
        ..partially_frozen
    };
    assert_eq!(
        world.inventory.open_container(&freezer).unwrap(),
        [before[0].with_food(&anchor).unwrap()]
    );
    assert_eq!(
        food_storage_tag(&world.inventory.store().get(&marker).unwrap()),
        4
    );
    world
        .inventory
        .apply(
            &[Move {
                item_id: 9000,
                source: freezer,
                destination: player.clone(),
                offset: None,
            }],
            &[],
            true,
        )
        .unwrap();
    let carried = world
        .inventory
        .items_in(&player)
        .unwrap()
        .pop()
        .unwrap()
        .food()
        .unwrap();
    assert_eq!(carried, anchor);
    world.inventory.set_food_clock(25.75, 3);
    let thawed = world
        .inventory
        .refresh_carried_food(1)
        .unwrap()
        .items
        .pop()
        .unwrap()
        .food()
        .unwrap();
    assert_eq!((thawed.freezing_time, thawed.is_frozen), (None, false));
    assert_eq!(thawed.age, carried.age + 0.03125);
}

#[test]
fn freezer_food_thaws_only_across_durably_observed_off_samples() {
    use crate::population::Sandbox;

    let mut world = World::persistent("freezer-food-proven-off");
    let sandbox = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,");
    configure_cold_appliance(&mut world, &sandbox);
    let freezer = freezer_id();
    let seed = FoodTail {
        age: 1.0,
        is_frozen: true,
        freezing_time: Some(100.0),
        heat: Some(0.2),
        ..Default::default()
    };
    world.inventory.set_food_clock(23.0, 3);
    world
        .inventory
        .insert_item(&freezer, ItemRecord::fresh_food(9, 9000, &seed))
        .unwrap();

    world.inventory.set_food_clock(25.0, 3);
    let first_off = world.inventory.open_container(&freezer).unwrap();
    assert_eq!(
        first_off[0].food().unwrap(),
        FoodTail {
            last_aged: 25.0,
            last_frozen_update: Some(25.0),
            ..seed.clone()
        }
    );
    let mut world = world.restart();
    configure_cold_appliance(&mut world, &sandbox);
    world.inventory.set_food_clock(25.0, 3);
    let writes = world.store_writes();
    assert_eq!(world.inventory.open_container(&freezer).unwrap(), first_off);
    assert_eq!(world.store_writes(), writes);

    world.inventory.set_food_clock(25.75, 3);
    let partial = world.inventory.object_containers(10, 10, 0, 1).unwrap()[1]
        .items
        .clone();
    assert_eq!(
        partial[0].food().unwrap(),
        FoodTail {
            last_aged: 25.75,
            last_frozen_update: Some(25.75),
            freezing_time: Some(50.0),
            ..seed.clone()
        }
    );
    world.inventory.set_food_clock(26.5, 3);
    world.fail_next_store_commit();
    assert!(world.inventory.open_container(&freezer).is_err());
    assert_eq!(world.inventory.items_in(&freezer).unwrap(), partial);
    let thawed = world
        .inventory
        .open_container(&freezer)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(thawed.id(), 9000);
    assert_eq!(
        thawed.food().unwrap(),
        FoodTail {
            age: 1.03125,
            last_aged: 26.5,
            last_frozen_update: Some(26.5),
            is_frozen: false,
            freezing_time: None,
            ..seed
        }
    );
}

#[test]
fn unplugged_freezer_ignores_grid_and_generator_across_restart() {
    use crate::{electricity::{Coverage, Rules}, population::Sandbox};
    let mut world = World::persistent("freezer-switch");
    let sandbox = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,");
    configure_cold_appliance(&mut world, &sandbox);
    let at = [10, 10, 0];
    let parts = [(at, 1)];
    let freezer = freezer_id();
    world.inventory.set_food_clock(2.0, 3);
    let mut apple = carried_food_record(0.0, 0.0);
    apple.set_id(9011);
    world.inventory.insert_item(&freezer, apple).unwrap();
    world.inventory.set_food_clock(4.0, 3);
    world.fail_next_store_commit();
    assert!(world.inventory.set_appliance_unplugged(&parts, true).is_err());
    assert!(!world.inventory.appliance_unplugged(at, 1, FRIDGE));
    world.inventory.set_appliance_unplugged(&parts, true).unwrap();
    assert!(world.inventory.appliance_unplugged(at, 1, FRIDGE));
    let before = world.inventory.items_in(&freezer).unwrap()[0].food().unwrap();
    assert_eq!(before.freezing_time, Some(50.0));
    let source = Coverage::new(Rules::default(), [[11,10,0]]);
    world.inventory.commit_item_edits_with_generator_power(&[], vec![], &source).unwrap();
    let mut world = world.restart();
    configure_cold_appliance(&mut world, &sandbox);
    world.inventory.set_food_clock(5.0, 3);
    world.inventory.rebuild_generator_food_power(&source).unwrap();
    assert!(world.inventory.appliance_unplugged(at, 1, FRIDGE));
    let thaw = world.inventory.open_container(&freezer).unwrap()[0].food().unwrap();
    assert_eq!(thaw.freezing_time.unwrap_or_default(), 0.0);
    assert!((thaw.age - before.age - 1.0/24.0).abs() < 0.00001);
    world.inventory.set_food_clock(26.0, 3);
    world.inventory.set_appliance_unplugged(&parts, false).unwrap();
    let warm = world.inventory.items_in(&freezer).unwrap()[0].food().unwrap();
    assert!((warm.age - thaw.age - 21.0/24.0).abs() < 0.00001);
    world.inventory.set_food_clock(27.0, 3);
    let cool = world.inventory.open_container(&freezer).unwrap()[0].food().unwrap();
    assert_eq!(cool.freezing_time, Some(25.0));
    world.inventory.commit_item_edits_with_generator_power(&[], vec![], &Coverage::default()).unwrap();
    world.inventory.set_food_clock(28.0, 3);
    let warm = world.inventory.open_container(&freezer).unwrap()[0].food().unwrap();
    assert_eq!(warm.freezing_time.unwrap_or_default(), 0.0);

    // Restoring mains must not reconnect an appliance switched off by the player.
    world.inventory.set_appliance_unplugged(&parts, true).unwrap();
    let on = sandbox.clone().overridden_by("ElecShutModifier = 14,");
    world.inventory.save_food_storage_settings_with_generator_power(
        &on, vec![], &Coverage::default()
    ).unwrap();
    world.inventory.set_food_clock(29.0, 3);
    let still_warm = world.inventory.open_container(&freezer).unwrap()[0].food().unwrap();
    assert_eq!(still_warm.freezing_time.unwrap_or_default(), 0.0);
    world.inventory.set_appliance_unplugged(&parts, false).unwrap();
    world.inventory.set_food_clock(30.0, 3);
    let restored = world.inventory.open_container(&freezer).unwrap()[0].food().unwrap();
    assert_eq!(restored.freezing_time, Some(25.0));
}

#[test]
fn generator_food_power_commits_with_items_and_keeps_continuous_overlap_after_restart() {
    use crate::{
        electricity::{Coverage, Rules},
        inventory::ItemEdit,
        population::Sandbox,
    };
    use nec_persist::{Key, StoreWrite};

    let mut world = World::persistent("cold-food-generator-atomic");
    let sandbox = Sandbox::parse("ElecShutModifier = -1,\nTimeSinceApo = 1,");
    configure_cold_appliance(&mut world, &sandbox);
    let freezer = freezer_id();
    let carried = ContainerId::PlayerInventory { player: 1 };
    let source = Coverage::new(Rules::default(), [[11, 10, 0]]);
    let overlap = Coverage::new(Rules::default(), [[14, 10, 0]]);
    let signal = Key::Meta("m8:test:generator".to_owned());
    world.inventory.set_food_clock(25.0, 3);
    let fuel = world.give_player(plain(7, 0));
    let mut apple = carried_food_record(0.0, 0.0);
    apple.set_id(9000);
    world.inventory.insert_item(&freezer, apple).unwrap();
    let unpowered = world.inventory.items_in(&freezer).unwrap();

    world.inventory.set_food_clock(26.0, 3);
    let edits = [ItemEdit {
        container: carried.clone(),
        remove: Some(fuel),
        insert: None,
    }];
    let start = || vec![StoreWrite::put(signal.clone(), vec![1])];
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .commit_item_edits_with_generator_power(&edits, start(), &source)
        .is_err());
    assert!(world.inventory.store().get(&signal).is_none());
    assert_eq!(world.inventory.items_in(&freezer).unwrap(), unpowered);
    assert_eq!(world.player_ids(), [fuel]);

    world
        .inventory
        .commit_item_edits_with_generator_power(&edits, start(), &source)
        .unwrap();
    assert_eq!(world.inventory.store().get(&signal), Some(vec![1]));
    assert!(world.player_ids().is_empty());
    let armed = world.inventory.items_in(&freezer).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!(
        (armed.age, armed.freezing_time, armed.last_frozen_update),
        (1.0_f32 / 24.0, None, Some(26.0))
    );

    world.inventory.set_food_clock(27.0, 3);
    let partial = world.inventory.open_container(&freezer).unwrap();
    let partly = partial[0].food().unwrap();
    assert_eq!(
        (partly.is_frozen, partly.freezing_time, partly.last_aged),
        (false, Some(25.0), 27.0)
    );

    let mut world = world.restart();
    configure_cold_appliance(&mut world, &sandbox);
    world.inventory.set_food_clock(27.0, 3);
    world
        .inventory
        .rebuild_generator_food_power(&source)
        .unwrap();
    world.inventory.set_food_clock(28.0, 3);
    world
        .inventory
        .commit_item_edits_with_generator_power(&[], Vec::new(), &overlap)
        .unwrap();
    assert_eq!(world.inventory.items_in(&freezer).unwrap(), partial);
    world.inventory.set_food_clock(30.0, 3);
    let fully = world.inventory.open_container(&freezer).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!(
        (fully.age, fully.is_frozen, fully.freezing_time),
        (partly.age, true, Some(100.0))
    );

    world
        .inventory
        .commit_item_edits_with_generator_power(
            &[],
            vec![StoreWrite::delete(signal)],
            &Coverage::default(),
        )
        .unwrap();
    world.inventory.set_food_clock(30.75, 3);
    let thawing = world.inventory.open_container(&freezer).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!(
        (thawing.age, thawing.is_frozen, thawing.freezing_time),
        (fully.age, true, Some(50.0))
    );
}

#[test]
fn generator_food_rot_uses_double_multiplication_in_a_lazily_observed_map_fridge() {
    use crate::{
        electricity::{Coverage, Rules},
        population::Sandbox,
    };

    let mut world = World::persistent("cold-food-generator-dynamic");
    let sandbox = Sandbox::parse(
        "ElecShutModifier = 1,\nTimeSinceApo = 1,\nFoodRotSpeed = 1,\nFridgeFactor = 5,",
    );
    world
        .inventory
        .save_food_storage_settings(&sandbox, Vec::new())
        .unwrap();
    let fridge = crate_id(0);
    world.put_in_crate(0, carried_food_record(0.0, 5.0));
    world.inventory.set_food_clock(25.0, 1);
    let source = Coverage::new(Rules::default(), [[12, 10, 0]]);
    world
        .inventory
        .commit_item_edits_with_generator_power(&[], Vec::new(), &source)
        .unwrap();
    let first = world.inventory.open_container(&fridge).unwrap();
    let food = first[0].food().unwrap();
    assert_eq!((food.age, food.last_aged), (0.0, 25.0));

    world.inventory.set_food_clock(36.0, 1);
    let aged = world.inventory.open_container(&fridge).unwrap();
    let food = aged[0].food().unwrap();
    assert_eq!(food.age.to_bits(), 0x3cbf_7cee);
    assert_eq!(food.last_aged, 36.0);

    let mut world = world.restart();
    world
        .inventory
        .save_food_storage_settings(&sandbox, Vec::new())
        .unwrap();
    world.inventory.set_food_clock(40.0, 1);
    world
        .inventory
        .rebuild_generator_food_power(&Coverage::default())
        .unwrap();
    let off = world.inventory.open_container(&fridge).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!((off.age, off.last_aged), (food.age, 40.0));

    world
        .inventory
        .commit_item_edits_with_generator_power(&[], Vec::new(), &source)
        .unwrap();
    let reanchored = world.inventory.open_container(&fridge).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!(
        (reanchored.age.to_bits(), reanchored.last_aged),
        (0x3cbf_7cee, 40.0)
    );
}

#[test]
fn generator_food_sandbox_change_opens_under_the_new_grid_epoch() {
    use crate::{
        electricity::{Coverage, Rules},
        population::Sandbox,
    };
    use nec_persist::{Key, StoreWrite};

    let mut world = World::new();
    let off = Sandbox::parse("ElecShutModifier = -1,\nTimeSinceApo = 1,");
    let on = off.clone().overridden_by("ElecShutModifier = 14,");
    configure_cold_appliance(&mut world, &off);
    let generator = Coverage::new(Rules::default(), [[11, 10, 0]]);
    let freezer = freezer_id();
    world.inventory.set_food_clock(25.0, 3);
    world
        .inventory
        .rebuild_generator_food_power(&generator)
        .unwrap();
    world
        .inventory
        .insert_item(
            &freezer,
            ItemRecord::fresh_food(9, 9000, &FoodTail::default()),
        )
        .unwrap();

    world.inventory.set_food_clock(26.0, 3);
    let config = Key::Meta("m8:test:sandbox".to_owned());
    let writes = || {
        vec![
            StoreWrite::put(config.clone(), vec![14]),
            StoreWrite::put(
                Key::Meta(crate::inventory::WORLD_AGE_KEY.into()),
                27.0_f64.to_be_bytes().to_vec(),
            ),
        ]
    };
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .save_food_storage_settings_with_generator_power(&on, writes(), &Coverage::default())
        .is_err());
    assert!(world.inventory.store().get(&config).is_none());
    let unchanged = world.inventory.items_in(&freezer).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!(
        (unchanged.freezing_time, unchanged.last_frozen_update),
        (None, Some(25.0))
    );

    world
        .inventory
        .save_food_storage_settings_with_generator_power(&on, writes(), &Coverage::default())
        .unwrap();
    let settled = world.inventory.items_in(&freezer).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!(
        world
            .inventory
            .store()
            .meta(crate::inventory::WORLD_AGE_KEY),
        Some(27.0_f64.to_be_bytes().to_vec())
    );
    assert_eq!(
        (settled.freezing_time, settled.last_frozen_update),
        (Some(25.0), Some(26.0))
    );
    world.inventory.set_food_clock(27.0, 3);
    let next = world.inventory.open_container(&freezer).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!(
        (next.freezing_time, next.last_frozen_update),
        (Some(50.0), Some(27.0))
    );
}

#[test]
fn generator_off_history_requires_matching_site_and_grid_epoch() {
    use crate::{
        electricity::{Coverage, Rules},
        population::Sandbox,
    };
    use nec_persist::{Key, StoreWrite};

    // This stock-shaped fixture is deliberately outside the grid-only allowlist.
    let mut world = World::persistent("cold-food-unproved-outage");
    let sandbox = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,");
    let grid_on = sandbox.clone().overridden_by("ElecShutModifier = 14,");
    world
        .inventory
        .save_food_storage_settings(&sandbox, Vec::new())
        .unwrap();
    let on = Coverage::new(Rules::default(), [[11, 10, 0]]);
    let off = Coverage::default();
    let freezer = freezer_id();
    let site = Key::Meta(format!("m6:food_appliance_power:10:10:0:1:1:{FRIDGE}"));
    let raw = |world: &mut World| world.inventory.items_in(&freezer).unwrap()[0].clone();
    let sample = |world: &mut World, hour| {
        world.inventory.set_food_clock(hour, 3);
        world.inventory.object_containers(10, 10, 0, 1).unwrap()[1].items[0].clone()
    };
    let power = |world: &mut World, coverage| {
        world
            .inventory
            .commit_item_edits_with_generator_power(&[], Vec::new(), coverage)
            .unwrap()
    };

    world.inventory.set_food_clock(29.5, 3);
    power(&mut world, &on);
    world
        .inventory
        .insert_item(
            &freezer,
            ItemRecord::fresh_food(
                9,
                9000,
                &FoodTail {
                    age: 1.0,
                    is_frozen: true,
                    freezing_time: Some(100.0),
                    ..Default::default()
                },
            ),
        )
        .unwrap();
    world.inventory.set_food_clock(29.75, 3);
    power(&mut world, &off);
    let legacy_off = world.inventory.store().get(&site).unwrap();
    assert_eq!(legacy_off.len(), 9);
    let early = sample(&mut world, 30.5).food().unwrap();
    assert_eq!(early.freezing_time, Some(50.0));
    world
        .inventory
        .store_mut()
        .commit(&[StoreWrite::delete(site.clone())])
        .unwrap();
    let repaired = sample(&mut world, 31.5).food().unwrap();
    assert_eq!(
        (repaired.freezing_time, repaired.last_aged),
        (Some(50.0), 31.5)
    );

    power(&mut world, &on);
    let powered = sample(&mut world, 32.0).food().unwrap();
    let mut world = world.restart();
    world
        .inventory
        .save_food_storage_settings(&sandbox, Vec::new())
        .unwrap();
    world.inventory.set_food_clock(33.0, 3);
    world.inventory.rebuild_generator_food_power(&off).unwrap();
    assert_eq!(world.inventory.store().get(&site).unwrap().len(), 9);
    let after = raw(&mut world).food().unwrap();
    assert_eq!(
        (after.freezing_time, after.last_aged),
        (powered.freezing_time, 33.0)
    );

    power(&mut world, &on);
    let anchored = raw(&mut world).food().unwrap();
    world
        .inventory
        .store_mut()
        .commit(&[StoreWrite::put(site.clone(), vec![0, 1])])
        .unwrap();
    let repaired = sample(&mut world, 35.0).food().unwrap();
    assert_eq!(
        repaired,
        FoodTail {
            last_aged: 35.0,
            last_frozen_update: Some(35.0),
            ..anchored
        }
    );
    assert_eq!(world.inventory.store().get(&site).unwrap().len(), 9);
    power(&mut world, &off);
    let stable = raw(&mut world).food().unwrap();
    assert_eq!(world.inventory.store().get(&site).unwrap().len(), 17);

    world
        .inventory
        .save_food_storage_settings(&grid_on, Vec::new())
        .unwrap();
    world
        .inventory
        .save_food_storage_settings(&sandbox, Vec::new())
        .unwrap();
    let after = sample(&mut world, 36.0).food().unwrap();
    assert_eq!(
        (after.freezing_time, after.last_aged),
        (stable.freezing_time, 36.0)
    );

    power(&mut world, &on);
    power(&mut world, &off);
    let qualified = raw(&mut world).food().unwrap();
    let saved = world.inventory.store().get(&site).unwrap();
    let wrong = Key::Meta(format!(
        "m6:food_appliance_power:10:10:0:1:1:{}",
        FRIDGE + 1
    ));
    world
        .inventory
        .store_mut()
        .commit(&[StoreWrite::delete(site), StoreWrite::put(wrong, saved)])
        .unwrap();
    let after = sample(&mut world, 37.0).food().unwrap();
    assert_eq!(
        (after.freezing_time, after.last_aged),
        (qualified.freezing_time, 37.0)
    );
}

#[test]
fn ordinary_appliance_grid_history_survives_restart_and_live_recovery() {
    use crate::{electricity::Coverage, population::Sandbox};

    let mut world = World::persistent("ordinary-appliance-grid-recovery");
    let cutoff = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,");
    let restored = cutoff.clone().overridden_by("ElecShutModifier = 14,");
    let fridge = crate_id(0);
    let freezer = freezer_id();
    world
        .inventory
        .save_food_storage_settings(&cutoff, vec![])
        .unwrap();
    world.inventory.set_food_clock(23.0, 3);
    world
        .inventory
        .insert_item(&fridge, carried_food_record(0.0, 0.0))
        .unwrap();
    let frozen = FoodTail {
        is_frozen: true,
        freezing_time: Some(100.0),
        ..Default::default()
    };
    world
        .inventory
        .insert_item(&freezer, ItemRecord::fresh_food(9, 9001, &frozen))
        .unwrap();
    world.inventory.set_food_clock(25.0, 3);
    let first_off = world.inventory.open_container(&freezer).unwrap()[0]
        .food()
        .unwrap();
    assert_eq!(first_off.freezing_time, Some(100.0));

    let mut world = world.restart();
    world
        .inventory
        .save_food_storage_settings(&cutoff, vec![])
        .unwrap();
    world.inventory.set_food_clock(26.0, 3);
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .save_food_storage_settings_with_generator_power(&restored, vec![], &Coverage::default(),)
        .is_err());
    assert_eq!(
        world.inventory.items_in(&freezer).unwrap()[0]
            .food()
            .unwrap(),
        first_off
    );
    world
        .inventory
        .save_food_storage_settings_with_generator_power(&restored, vec![], &Coverage::default())
        .unwrap();
    let freezer_food = world.inventory.items_in(&freezer).unwrap()[0]
        .food()
        .unwrap();
    assert!((freezer_food.freezing_time.unwrap() - 33.33333).abs() < 0.00001);
    assert!(freezer_food.is_frozen);
    let fridge_food = world.inventory.items_in(&fridge).unwrap()[0]
        .food()
        .unwrap();
    assert!((fridge_food.age - 2.2 / 24.0).abs() < 0.00001);

    world.inventory.set_food_clock(27.0, 3);
    let freezer_food = world.inventory.open_container(&freezer).unwrap()[0]
        .food()
        .unwrap();
    assert!((freezer_food.freezing_time.unwrap() - 58.33333).abs() < 0.00001);
    let fridge_food = world.inventory.open_container(&fridge).unwrap()[0]
        .food()
        .unwrap();
    assert!((fridge_food.age - 2.4 / 24.0).abs() < 0.00001);
}

#[test]
fn grounded_bag_to_fridge_samples_each_interval_once_under_competing_claims() {
    use crate::{inventory::Move, population::Sandbox};

    let mut world = World::persistent("grounded-food-to-fridge");
    let sandbox = Sandbox::parse("ElecShutModifier = 14,\nTimeSinceApo = 1,\nFridgeFactor = 5,");
    world
        .inventory
        .save_food_storage_settings(&sandbox, vec![])
        .unwrap();
    let player = |player| ContainerId::PlayerInventory { player };
    let floor = ContainerId::Floor {
        x: 12,
        y: 10,
        z: 0,
        squares: Vec::new(),
    };
    let fridge = crate_id(0);
    let moving = |item_id, source, destination| {
        [Move {
            item_id,
            source,
            destination,
            offset: None,
        }]
    };

    world.inventory.set_food_clock(2.0, 3);
    let bag = world.give_player(bag_item(1, 25));
    let apple = world.put_in_player_bag(bag, carried_food_record(0.0, 0.0));
    world
        .inventory
        .apply(&moving(bag, player(1), floor), &[], true)
        .unwrap();
    let grounded = ContainerId::WorldObject {
        x: 12,
        y: 10,
        z: 0,
        world_item_id: bag,
    };
    world.inventory.set_food_clock(4.0, 3);
    world
        .inventory
        .apply(&moving(apple, grounded.clone(), fridge.clone()), &[], true)
        .unwrap();
    assert!(world.inventory.items_in(&grounded).unwrap().is_empty());

    let mut world = world.restart();
    world.inventory.player_joined(2, "alice", 0);
    world
        .inventory
        .save_food_storage_settings(&sandbox, vec![])
        .unwrap();
    world.inventory.set_food_clock(10.0, 3);
    let winner = moving(apple, fridge.clone(), player(1));
    let other = moving(apple, fridge.clone(), player(2));
    assert!(world.inventory.apply(&other, &winner, false).is_err());
    world.inventory.apply(&winner, &[], true).unwrap();
    assert!(world.inventory.apply(&other, &[], true).is_err());

    let saved = world.inventory.items_in(&player(1)).unwrap()[0]
        .food()
        .unwrap();
    let ambient_age = (2.0_f64 / 24.0) as f32;
    let chilled_hours = 6.0_f32 * 0.03_f32;
    let expected = (f64::from(ambient_age) + f64::from(chilled_hours) / 24.0) as f32;
    assert_eq!((saved.age, saved.last_aged), (expected, 10.0));
    assert!(world.inventory.items_in(&player(2)).unwrap().is_empty());
    assert!(world.inventory.items_in(&fridge).unwrap().is_empty());
}

#[test]
fn dedicated_appliance_pass_keeps_only_food_still_processing() {
    use crate::population::Sandbox;

    let mut world = World::persistent("dedicated-appliance-pass");
    let sandbox = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,\nFridgeFactor = 5,");
    world
        .inventory
        .save_food_storage_settings(&sandbox, vec![])
        .unwrap();
    world.inventory.set_food_clock(23.7, 3);
    let freezer = freezer_id();
    for (id, heat) in [(9000, 1.0), (9001, 0.2)] {
        let apple = ItemRecord::fresh_food(
            9,
            id,
            &FoodTail {
                heat: Some(heat),
                ..Default::default()
            },
        );
        world.inventory.insert_item(&freezer, apple).unwrap();
    }

    // A cold load finds live slots in the active chunk without an open request.
    let mut world = world.restart();
    world
        .inventory
        .save_food_storage_settings(&sandbox, vec![])
        .unwrap();
    assert!(!world.inventory.appliance_pass_due(5000));
    assert!(world.inventory.appliance_pass_due(5001));
    assert!(world.inventory.appliance_pass_due(5500));
    assert!(world.inventory.appliance_pass_due(5501));
    let read = |world: &mut World| {
        world
            .inventory
            .items_in(&freezer)
            .unwrap()
            .into_iter()
            .map(|item| item.food().unwrap())
            .collect::<Vec<_>>()
    };
    world.inventory.set_food_clock(23.8, 3);
    world
        .inventory
        .process_appliance_food(5001, [(1, 1)].into())
        .unwrap();
    let first = read(&mut world);
    assert_eq!(first[0].heat, Some(1.0));
    assert!((first[0].freezing_time.unwrap() - 2.5).abs() < 0.0001);
    assert_eq!(first[0].freezing_time, first[1].freezing_time);

    world.inventory.set_food_clock(23.9, 3);
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .process_appliance_food(10_002, [(1, 1)].into())
        .is_err());
    assert_eq!(read(&mut world), first);
    world
        .inventory
        .process_appliance_food(10_002, [(1, 1)].into())
        .unwrap();
    let second = read(&mut world);
    assert!((second[0].heat.unwrap() - 0.84997).abs() < 0.0001);
    assert!((second[0].freezing_time.unwrap() - 5.0).abs() < 0.0001);
    assert_eq!(second[1], first[1]);

    world.inventory.set_food_clock(24.1, 3);
    world
        .inventory
        .process_appliance_food(15_003, [(1, 1)].into())
        .unwrap();
    let warming = read(&mut world);
    let target = 0.2 + 0.8 * 0.1 / 6.0;
    assert!(warming[0].heat.unwrap() < second[0].heat.unwrap());
    assert!(warming[0].heat.unwrap() > target);
    assert_eq!(warming[0].freezing_time, None);
    assert_eq!(warming[1], first[1]);

    world.inventory.set_food_clock(24.2, 3);
    world
        .inventory
        .process_appliance_food(20_004, [].into())
        .unwrap();
    assert_eq!(read(&mut world), warming);
}

#[test]
fn removing_unqueued_food_applies_the_stock_short_temperature_sample() {
    use crate::{inventory::Move, population::Sandbox};

    let mut world = World::new();
    let settings = Sandbox::parse("ElecShutModifier = 1,\nTimeSinceApo = 1,");
    world
        .inventory
        .save_food_storage_settings(&settings, vec![])
        .unwrap();
    let fridge = crate_id(0);
    let player = ContainerId::PlayerInventory { player: 1 };
    world.inventory.set_food_clock(23.8, 3);
    world
        .inventory
        .insert_item(
            &fridge,
            ItemRecord::fresh_food(
                9,
                9000,
                &FoodTail {
                    heat: Some(0.2),
                    ..Default::default()
                },
            ),
        )
        .unwrap();
    world.inventory.set_food_clock(23.9, 3);
    world
        .inventory
        .process_appliance_food(5001, [(1, 1)].into())
        .unwrap();
    world.inventory.set_food_clock(24.1, 3);
    world
        .inventory
        .apply(
            &[Move {
                item_id: 9000,
                source: fridge,
                destination: player.clone(),
                offset: None,
            }],
            &[],
            true,
        )
        .unwrap();
    let food = world.inventory.items_in(&player).unwrap()[0]
        .food()
        .unwrap();
    assert!((food.heat.unwrap() - 0.208).abs() < 0.00001);
}

#[test]
fn appliance_transfer_runs_food_temperature_step_before_sending_the_item() {
    use crate::{inventory::Move, population::Sandbox};

    let mut world = World::new();
    let settings = Sandbox::parse("ElecShutModifier = 14,\nTimeSinceApo = 1,");
    world
        .inventory
        .save_food_storage_settings(&settings, vec![])
        .unwrap();
    let fridge = crate_id(0);
    let player = ContainerId::PlayerInventory { player: 1 };
    world.inventory.set_food_clock(2.0, 3);
    let apple = world.give_player(carried_food_record(0.0, 0.0));
    let transfer = |source, destination| {
        [Move {
            item_id: apple,
            source,
            destination,
            offset: None,
        }]
    };

    world.inventory.set_appliance_transfer_time(1000);
    world
        .inventory
        .apply(&transfer(player.clone(), fridge.clone()), &[], true)
        .unwrap();
    world.inventory.set_food_clock(2.1, 3);
    world
        .inventory
        .process_appliance_food(5001, [(1, 1)].into())
        .unwrap();
    let heat_after_pass = world.inventory.items_in(&fridge).unwrap()[0]
        .food()
        .unwrap()
        .heat
        .unwrap();
    assert!((heat_after_pass - 0.87997).abs() < 0.00001);

    world.inventory.set_food_clock(2.15, 3);
    world.inventory.set_appliance_transfer_time(7001);
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .apply(&transfer(fridge.clone(), player.clone()), &[], true)
        .is_err());
    world
        .inventory
        .apply(&transfer(fridge, player.clone()), &[], true)
        .unwrap();
    let saved = world.inventory.items_in(&player).unwrap()[0]
        .food()
        .unwrap();
    assert!((saved.heat.unwrap() - (heat_after_pass - 0.06)).abs() < 0.00001);
}

#[test]
fn a_saved_bag_enqueues_no_children_but_removal_samples_the_nested_food() {
    use crate::{inventory::Move, population::Sandbox};
    let mut world = World::new();
    let settings = Sandbox::parse("ElecShutModifier = 14,\nTimeSinceApo = 1,");
    world
        .inventory
        .save_food_storage_settings(&settings, vec![])
        .unwrap();
    let fridge = crate_id(0);
    let player = ContainerId::PlayerInventory { player: 1 };
    let mut bag = bag_item(1, 25);
    bag.set_id(9000);
    let mut contents = bag.bag().unwrap();
    contents
        .contents
        .items
        .push(ItemRecord::fresh_food(9, 9001, &FoodTail::default()));
    world.inventory.set_food_clock(2.0, 3);
    world
        .inventory
        .insert_item(&fridge, bag.with_bag(&contents).unwrap())
        .unwrap();

    world.inventory.set_food_clock(3.0, 3);
    world
        .inventory
        .process_appliance_food(5001, [(1, 1)].into())
        .unwrap();
    let leaf = |world: &mut World, location: &ContainerId| {
        world.inventory.items_in(location).unwrap()[0]
            .bag()
            .unwrap()
            .contents
            .items[0]
            .food()
            .unwrap()
    };
    assert_eq!(leaf(&mut world, &fridge).last_aged, 2.0);
    world.inventory.set_appliance_transfer_time(6000);
    world
        .inventory
        .apply(
            &[Move {
                item_id: 9000,
                source: fridge,
                destination: player.clone(),
                offset: None,
            }],
            &[],
            true,
        )
        .unwrap();
    let stored = leaf(&mut world, &player);
    assert_eq!((stored.last_aged, stored.heat), (3.0, Some(0.2)));
    assert!((stored.age - 0.2 / 24.0).abs() < 0.00001);
}

#[test]
fn active_food_follows_carried_bags_and_dequeues_when_a_grounded_bag_is_picked_up() {
    use crate::{inventory::Move, population::Sandbox};
    for grounded in [false, true] {
        let mut world = World::new();
        let settings = Sandbox::parse("ElecShutModifier = 14,\nTimeSinceApo = 1,");
        world
            .inventory
            .save_food_storage_settings(&settings, vec![])
            .unwrap();
        let freezer = freezer_id();
        let player = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor {
            x: 12,
            y: 10,
            z: 0,
            squares: vec![],
        };
        let mut bag = bag_item(1, 25);
        bag.set_id(9000);
        let bag_inventory = if grounded {
            ContainerId::WorldObject {
                x: 12,
                y: 10,
                z: 0,
                world_item_id: bag.id(),
            }
        } else {
            ContainerId::InventoryContainer {
                player: 1,
                world_item_id: bag.id(),
            }
        };
        world.inventory.set_food_clock(2.0, 3);
        world
            .inventory
            .insert_item(if grounded { &floor } else { &player }, bag)
            .unwrap();
        let apple = world.give_player(ItemRecord::fresh_food(
            9,
            0,
            &FoodTail {
                heat: Some(0.6),
                ..Default::default()
            },
        ));
        let moving = |item_id, source, destination| {
            [Move {
                item_id,
                source,
                destination,
                offset: None,
            }]
        };
        world.inventory.set_appliance_transfer_time(1000);
        world
            .inventory
            .apply(
                &moving(apple, player.clone(), bag_inventory.clone()),
                &[],
                true,
            )
            .unwrap();
        world.inventory.set_appliance_transfer_time(2000);
        world
            .inventory
            .apply(
                &moving(
                    if grounded { -1 } else { 9000 },
                    if grounded {
                        bag_inventory
                    } else {
                        player.clone()
                    },
                    freezer.clone(),
                ),
                &[],
                true,
            )
            .unwrap();

        let leaf = |world: &mut World, container: &ContainerId| {
            world.inventory.items_in(container).unwrap()[0]
                .bag()
                .unwrap()
                .contents
                .items[0]
                .food()
                .unwrap()
        };
        world.inventory.set_food_clock(2.1, 3);
        world
            .inventory
            .process_appliance_food(5001, [(1, 1)].into())
            .unwrap();
        let cooled = leaf(&mut world, &freezer);
        if grounded {
            assert_eq!((cooled.heat, cooled.freezing_time), (Some(0.6), None));
            continue;
        }
        assert!((cooled.heat.unwrap() - 0.47997).abs() < 0.00001);
        assert!((cooled.freezing_time.unwrap() - 2.5).abs() < 0.00001);

        world.inventory.set_appliance_transfer_time(5001);
        world
            .inventory
            .apply(&moving(9000, freezer, player.clone()), &[], true)
            .unwrap();
        world.inventory.set_food_clock(2.2, 3);
        world
            .inventory
            .process_appliance_food(10_002, [(1, 1)].into())
            .unwrap();
        let warmed = leaf(&mut world, &player);
        assert!((warmed.heat.unwrap() - 0.63).abs() < 0.00001);
        assert_eq!(warmed.freezing_time, None);
    }
}

/// A crate always holds three Item7 (weight 1) and one Item15 (an animal: not built, there is no animal subsystem).
fn loot() -> LootTables {
    LootTables::parse(
        "local distributionTable = { kitchen = { crate = { rolls = 3, items = { 'Item7', 100, 'Item15', 100 } } } }",
        "",
    )
}

#[test]
fn ordinary_loot_publishes_the_authoritative_denim_texture_choice() {
    const SEED: u64 = 105;
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
    let loot = LootTables::parse(
        "local distributionTable = { kitchen = { crate = { rolls = 3, items = { 'Trousers_Denim', 100 } } } }",
        "",
    );
    let mut inventory = crate::inventory::Inventory::new(
        Box::new(FakeMap),
        Box::new(nec_persist::MemoryStore::new()),
        data.items,
        loot,
        SEED,
    );
    let source = crate_id(1);
    let items = inventory.open_container(&source).unwrap();
    assert_eq!(items.len(), 3);
    for item in &items {
        let visual = item.visual().unwrap();
        assert_eq!(visual.full_type, "Base.Trousers_Denim");
        assert_eq!(visual.clothing_item_name, "Trousers_Denim");
        assert!(matches!(visual.texture_choice, Some(0..=2)));
        assert_eq!(inventory.item_visual(item), Some(visual));
        assert_eq!(inventory.build_item(item.registry_id(), item.id()).as_ref(), Some(item));
    }
    assert_eq!(inventory.open_container(&source).unwrap(), items);
}

#[test]
fn generated_scba_garments_roll_a_stock_tank_and_other_gas_masks_do_not() {
    use crate::item_build::{TANK_TYPE_KEY, USED_DELTA_KEY};
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
    let catalog = &data.items;
    for name in ["Base.SCBA", "Base.HazmatSuit"] {
        let registry = catalog.lookup(name).unwrap();
        let mut charges = std::collections::BTreeSet::new();
        for id in 1..40 {
            let item = catalog.build(registry, id, 7).unwrap();
            assert_eq!(catalog.build(registry, id, 7).as_ref(), Some(&item));
            let table = item.mod_data().unwrap();
            assert_eq!(table.get_str(TANK_TYPE_KEY), Some("Oxygen_Tank"), "{name}");
            let charge = table.get_num(USED_DELTA_KEY).unwrap();
            // ZombRand(1000) / 1000.0F: an integer bucket 0..=999 in single precision.
            let bucket = (charge * 1000.0).round();
            assert!((0.0..1000.0).contains(&bucket) && charge == f64::from(bucket as f32 / 1000.0));
            charges.insert(charge.to_bits());
        }
        assert!(charges.len() > 30, "{name} charges should vary");
    }
    // A garment with no gas mask callback stays plain.
    for name in ["Base.SCBA_notank", "Base.Hat_GasMask_nofilter", "Base.Hat_ImprovisedGasMask_nofilter"] {
        let item = catalog.build(catalog.lookup(name).unwrap(), 1, 7).unwrap();
        assert_eq!(item.mod_data(), None, "{name}");
    }
}

#[test]
fn generated_gas_masks_roll_their_matching_short_filter_type_and_charge() {
    use crate::item_build::{FILTER_TYPE_KEY, TANK_TYPE_KEY, USED_DELTA_KEY};
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
    let catalog = &data.items;
    for (name, filter) in [
        ("Base.Hat_GasMask", "GasmaskFilter"),
        ("Base.Hat_NBCmask", "GasmaskFilter"),
        ("Base.Hat_BuildersRespirator", "RespiratorFilters"),
        ("Base.Hat_ImprovisedGasMask", "RagFilter"),
    ] {
        let registry = catalog.lookup(name).unwrap();
        let mut charges = std::collections::BTreeSet::new();
        for id in 1..40 {
            let item = catalog.build(registry, id, 7).unwrap();
            assert_eq!(catalog.build(registry, id, 7).as_ref(), Some(&item));
            let table = item.mod_data().unwrap();
            assert_eq!(table.get_str(FILTER_TYPE_KEY), Some(filter), "{name}");
            assert_eq!(table.get_str(TANK_TYPE_KEY), None, "{name}");
            let charge = table.get_num(USED_DELTA_KEY).unwrap();
            let bucket = (charge * 1000.0).round();
            assert!((0.0..1000.0).contains(&bucket) && charge == f64::from(bucket as f32 / 1000.0));
            charges.insert(charge.to_bits());
        }
        assert!(charges.len() > 30, "{name} charges should vary");
    }
}

#[test]
fn the_first_open_fills_a_container_and_marks_it_explored() {
    let mut world = World::with_loot(loot());
    assert!(!world.inventory.is_explored(&crate_id(1)).unwrap());
    let items = world.inventory.open_container(&crate_id(1)).unwrap();
    assert_eq!(items.len(), 3, "three Item7; the animal is skipped");
    assert!(items.iter().all(|item| item.registry_id() == 7));
    assert!(world.inventory.is_explored(&crate_id(1)).unwrap());
    // What the roll skipped is counted, not hidden.
    assert_eq!(world.inventory.stats.items_spawned, 3);
    assert_eq!(
        world
            .inventory
            .stats
            .unsupported
            .get("animal (animal subsystem)"),
        Some(&3)
    );
    assert_eq!(world.inventory.stats.containers_filled, 1);
}

#[test]
fn loot_respawn_commits_only_looted_columns_and_new_items_once_per_period() {
    let mut world = World::persistent_with("replenish", Some(loot()));
    let mut before = Vec::new();
    for n in 1..=3 {
        let items = world.inventory.open_container(&crate_id(n)).unwrap();
        if n != 3 {
            let pickup = [crate::inventory::Move {
                item_id: items[0].id(),
                source: crate_id(n),
                destination: ContainerId::PlayerInventory { player: 1 },
                offset: None,
            }];
            world.inventory.apply(&pickup, &[], false).unwrap();
            assert!(
                !world.inventory.object_containers(10 + n, 10, 0, 1).unwrap()[0].has_been_looted
            );
            world.inventory.apply(&pickup, &[], true).unwrap();
        }
        before.push(items);
    }
    let mut world = world.restart();
    assert_eq!(world.inventory.loot_respawn_hour(1, 1).unwrap(), -1);
    assert!(world
        .inventory
        .replenish_chunk(1, 1, 31, 2, (48, &[]), |_, _| true)
        .unwrap()
        .is_empty());
    world.fail_next_store_commit();
    assert!(world
        .inventory
        .replenish_chunk(1, 1, 55, 5, (48, &[]), |_, _| true)
        .is_err());
    assert_eq!(world.inventory.loot_respawn_hour(1, 1).unwrap(), 31);
    assert_eq!(
        world.inventory.open_container(&crate_id(1)).unwrap(),
        before[0][1..]
    );
    let delta = world
        .inventory
        .replenish_chunk(1, 1, 55, 5, (48, &[]), |x, _| x != 12)
        .unwrap();
    assert_eq!(delta.len(), 1);
    assert_eq!(delta[0].0, crate_id(1));
    assert_eq!(delta[0].1.len(), 3);
    let after = world.inventory.open_container(&crate_id(1)).unwrap();
    assert_eq!(after[..2], before[0][1..]);
    assert_eq!(after[2..], delta[0].1);
    assert!(delta[0]
        .1
        .iter()
        .all(|i| before.iter().flatten().all(|j| i.id() != j.id())));
    let mut world = world.restart();
    assert_eq!(world.inventory.loot_respawn_hour(1, 1).unwrap(), 55);
    assert!(!world.inventory.object_containers(11, 10, 0, 1).unwrap()[0].has_been_looted);
    assert!(world
        .inventory
        .replenish_chunk(1, 1, 55, 5, (48, &[]), |_, _| true)
        .unwrap()
        .is_empty());
    assert_eq!(
        world.inventory.open_container(&crate_id(2)).unwrap(),
        before[1][1..]
    );
    assert_eq!(
        world.inventory.open_container(&crate_id(3)).unwrap(),
        before[2]
    );
    assert!(world
        .inventory
        .replenish_chunk(1, 1, 31, 5, (48, &[]), |_, _| true)
        .unwrap()
        .is_empty());
    assert_eq!(world.inventory.loot_respawn_hour(1, 1).unwrap(), 31);
    let delta = world
        .inventory
        .replenish_chunk(1, 1, 55, 5, (48, &[]), |_, _| true)
        .unwrap();
    assert_eq!(delta.len(), 1);
    assert_eq!(delta[0].0, crate_id(2));
}

#[test]
fn loot_respawn_refreshes_only_added_food_and_keeps_old_food_aging() {
    let loot = LootTables::parse(
        "local distributionTable = { kitchen = { crate = { rolls = 2, items = { 'Item9', 100 } } } }",
        "",
    );
    let mut world = World::with_loot(loot);
    world.inventory.set_food_clock(24., 3);
    let source = crate_id(1);
    let old = world.inventory.open_container(&source).unwrap();
    assert_eq!(old.len(), 2);
    world
        .inventory
        .apply(
            &[crate::inventory::Move {
                item_id: old[0].id(),
                source: source.clone(),
                destination: ContainerId::PlayerInventory { player: 1 },
                offset: None,
            }],
            &[],
            true,
        )
        .unwrap();
    world.inventory.set_food_clock(48., 3);
    let delta = world
        .inventory
        .replenish_chunk(1, 1, 55, 5, (48, &[]), |_, _| true)
        .unwrap();
    assert_eq!(delta[0].1.len(), 2);
    for new in &delta[0].1 {
        let food = new.food().unwrap();
        assert_eq!(food.age, 0.);
        assert_eq!(food.last_aged, 48.);
    }
    let items = world.inventory.open_container(&source).unwrap();
    assert_eq!(items[0].id(), old[1].id());
    assert!(items[0].food().unwrap().age > old[1].food().unwrap().age);
    world.inventory.set_food_clock(60., 3);
    let later = world.inventory.open_container(&source).unwrap();
    assert!(later[1].food().unwrap().age > 0.);
}

#[test]
fn chunk_exploration_saves_primary_slots_once_and_keeps_freezer_separate() {
    let mut world = World::persistent_with("explore-storage", Some(loot()));
    let sites = [(10, 10, 0, 1), (11, 10, 0, 1), (12, 10, 0, 1)];
    world.fail_next_store_commit();
    assert!(world.inventory.explore_map_storage(&sites).is_err());
    assert!(!world.inventory.is_explored(&crate_id(1)).unwrap());
    assert_eq!(world.inventory.stats.containers_filled, 0);
    let initial = world.inventory.explore_map_storage(&sites).unwrap();
    assert_eq!(initial.len(), 3);
    assert!(initial[0].1[0].explored);
    assert!(!initial[0].1[1].explored);
    assert_eq!(initial[1].1[0].items.len(), 3);
    assert_eq!(world.inventory.stats.containers_filled, 3);
    assert_eq!(world.inventory.open_container(&crate_id(1)).unwrap(), initial[1].1[0].items);
    let mut world = world.restart();
    let writes = world.store_writes();
    assert_eq!(world.inventory.explore_map_storage(&sites).unwrap(), initial);
    assert_eq!(world.store_writes(), writes);
}

#[test]
fn a_second_open_in_the_same_run_does_not_reroll() {
    let mut world = World::with_loot(loot());
    let first = world.inventory.open_container(&crate_id(1)).unwrap();
    let second = world.inventory.open_container(&crate_id(1)).unwrap();
    assert_eq!(first, second);
    assert_eq!(world.inventory.stats.containers_filled, 1);
}

#[test]
fn the_same_container_has_the_same_contents_after_a_restart() {
    let mut world = World::persistent_with("loot-restart", Some(loot()));
    let first = world.inventory.open_container(&crate_id(1)).unwrap();
    let mut world = world.restart();
    let writes = world.store_writes();
    let second = world.inventory.open_container(&crate_id(1)).unwrap();
    assert_eq!(first, second, "same items, same ids, same order");
    assert_eq!(
        world.inventory.stats.containers_filled, 0,
        "not rolled again"
    );
    assert_eq!(world.store_writes(), writes, "and nothing was written");
    let new_items = world.inventory.open_container(&crate_id(2)).unwrap();
    assert!(new_items
        .iter()
        .all(|new| first.iter().all(|saved| new.id() != saved.id())));
}

#[test]
fn a_taken_item_stays_taken_across_a_restart_and_is_not_restocked() {
    let mut world = World::persistent_with("no-restock", Some(loot()));
    let items = world.inventory.open_container(&crate_id(1)).unwrap();
    let taken = items[0].id();
    world.inventory.remove_item(&crate_id(1), taken).unwrap();
    let mut world = world.restart();
    let after = world.inventory.open_container(&crate_id(1)).unwrap();
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|item| item.id() != taken));
}

#[test]
fn loot_does_not_depend_on_the_order_players_open_things() {
    let open = |order: &[i32]| {
        let mut world = World::with_loot(loot());
        for n in order {
            world.inventory.open_container(&crate_id(*n)).unwrap();
        }
        world.inventory.open_container(&crate_id(3)).unwrap()
    };
    // Ids come from a stream shared by the whole world, so they may differ with
    // the order; what a container *holds* (its types) does not.
    let a: Vec<i16> = open(&[1, 2]).iter().map(|i| i.registry_id()).collect();
    let b: Vec<i16> = open(&[2]).iter().map(|i| i.registry_id()).collect();
    assert_eq!(a, b);
}

#[test]
fn minted_ids_are_in_the_reference_range_and_unique() {
    let mut world = World::with_loot(loot());
    let mut seen = std::collections::HashSet::new();
    for n in 1..9 {
        for item in world.inventory.open_container(&crate_id(n)).unwrap() {
            assert!(
                (1_233_423..=2_147_483_646).contains(&item.id()),
                "{}",
                item.id()
            );
            assert!(seen.insert(item.id()), "duplicate id {}", item.id());
        }
    }
    assert_eq!(seen.len(), 24);
}

#[test]
fn a_container_that_does_not_exist_is_an_error_not_a_panic() {
    let mut world = World::new();
    // Square off the map, object past the list, container past the object's.
    let bad = [
        ContainerId::ObjectContainer {
            x: 999,
            y: 10,
            z: 0,
            index: 1,
            container_index: 0,
        },
        ContainerId::ObjectContainer {
            x: 11,
            y: 10,
            z: 0,
            index: 9,
            container_index: 0,
        },
        ContainerId::ObjectContainer {
            x: 11,
            y: 10,
            z: 0,
            index: 1,
            container_index: 4,
        },
        ContainerId::ObjectContainer {
            x: 11,
            y: 10,
            z: 0,
            index: 1,
            container_index: -1,
        },
        ContainerId::ObjectContainer {
            x: 11,
            y: 10,
            z: 0,
            index: 0,
            container_index: 0,
        },
        ContainerId::PlayerInventory { player: 77 },
        ContainerId::InventoryContainer {
            player: 1,
            world_item_id: 123,
        },
        ContainerId::Undefined,
    ];
    for id in bad {
        assert!(world.inventory.open_container(&id).is_err(), "{id:?}");
    }
}

#[test]
fn a_fridges_freezer_is_container_one() {
    let mut world = World::new();
    let fridge = |container_index| ContainerId::ObjectContainer {
        x: 10,
        y: 10,
        z: 0,
        index: 1,
        container_index,
    };
    let item = world.put_in_crate(0, plain(7, 0));
    assert!(world.inventory.items_in(&fridge(1)).unwrap().is_empty());
    assert_eq!(world.crate_ids(0), [item], "container 0 is the fridge");
    let containers = world.inventory.object_containers(10, 10, 0, 1).unwrap();
    let kinds: Vec<_> = containers
        .iter()
        .map(|c| (c.kind.as_str(), c.capacity))
        .collect();
    assert_eq!(kinds, [("fridge", 25), ("freezer", 15)]);
    assert!(world.inventory.items_in(&fridge(2)).is_err());
}

#[test]
fn object_change_resends_every_container_of_the_object() {
    let mut world = World::new();
    let item = world.put_in_crate(0, plain(7, 0));
    let containers = world.inventory.object_containers(10, 10, 0, 1).unwrap();
    let bytes = encode_object_change_containers(
        ObjectChangeTarget::SquareObject {
            x: 10.0,
            y: 10.0,
            z: 0.0,
            index: 1,
        },
        &containers,
    );
    // selector, 3 x f32, i32 index, change 2, count 2: both containers, not just
    // the one that changed.
    assert_eq!(bytes[1 + 12 + 4 + 1], 2);
    let first = ItemContainerData::decode(&containers[0].encode()).unwrap();
    assert_eq!(first.items[0].id(), item);
}

#[test]
fn a_player_gets_their_inventory_back_on_reconnect() {
    let mut world = World::persistent("reconnect");
    let a = world.give_player(plain(7, 0));
    let bag = world.give_player(bag_item(1, 10));
    let inside = world.put_in_player_bag(bag, plain(3, 0));
    world.inventory.player_left(1);
    world.inventory.player_joined(1, "bob", 0);
    let mut ids = world.player_ids();
    ids.sort_unstable();
    assert_eq!(ids, [a, bag]);
    assert_eq!(
        world.bag_ids(bag),
        [inside],
        "the bag's contents came back too"
    );
    // And after a server restart.
    let mut world = world.restart();
    let mut ids = world.player_ids();
    ids.sort_unstable();
    assert_eq!(ids, [a, bag]);
    assert_eq!(world.bag_ids(bag), [inside]);
}

#[test]
fn another_account_has_its_own_inventory() {
    let mut world = World::new();
    world.give_player(plain(7, 0));
    world.inventory.player_joined(2, "alice", 0);
    assert!(world
        .inventory
        .items_in(&ContainerId::PlayerInventory { player: 2 })
        .unwrap()
        .is_empty());
}

#[test]
fn the_wire_round_trip_of_a_whole_pickup() {
    // The packets as the client would send them, through decode and back.
    let mut world = World::with_loot(loot());
    let item = world.inventory.open_container(&crate_id(1)).unwrap()[0].id();
    let request = ItemTransaction {
        id: 11,
        state: TransactionState::Request,
        player: 1,
        entries: vec![TransactionEntry {
            item_id: item,
            source: crate_id(1),
            destination: ContainerId::PlayerInventory { player: 1 },
        }],
        extra: None,
        direction: None,
        duration: None,
        offset: None,
    };
    let decoded = ItemTransaction::decode(&request.encode()).unwrap();
    let mut manager = Transactions::new();
    let accept = manager.request(&mut world.inventory, 9, 0, decoded);
    assert_eq!(accept.state, TransactionState::Accept);
    let accept = ItemTransaction::decode(&accept.encode()).unwrap();
    assert!(accept.duration.is_some());
    let done = manager.due(&mut world.inventory, u64::MAX / 2);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].reply.state, TransactionState::Done);
    assert_eq!(world.player_ids(), [item]);
    assert_eq!(world.crate_ids(1).len(), 2);
}

#[test]
fn the_loot_seed_is_written_before_it_is_used_and_the_stored_one_wins() {
    use crate::inventory::persisted_seed;
    use nec_persist::{MemoryStore, Store};
    let mut store = MemoryStore::new();
    assert_eq!(store.meta("loot_seed"), None);
    assert_eq!(persisted_seed(&mut store, 11).unwrap(), 11);
    assert_eq!(
        store.meta("loot_seed"),
        Some(11u64.to_be_bytes().to_vec()),
        "on disk before anything is filled"
    );
    assert_eq!(
        persisted_seed(&mut store, 99).unwrap(),
        11,
        "a later request does not change it"
    );
}

#[test]
fn a_container_whose_sprite_moved_goes_with_it_and_one_whose_sprite_is_gone_is_quarantined() {
    use nec_persist::{Key, SqliteStore, Store, StoreWrite};
    // A store that already holds two containers written for sprites that are no
    // longer where they were: one now at another index on its square, one nowhere.
    let mut store = SqliteStore::open_in_memory().unwrap();
    let key = |x, object| Key::ObjectContainer {
        x,
        y: 10,
        z: 0,
        object,
        container: 0,
    };
    let payload = |item: i32| {
        let mut data = ItemContainerData::new("crate", 50);
        data.items.push(plain(7, item));
        data.explored = true;
        data.encode()
    };
    // Square (11, 10): objects are [floor, crate]. The record says the crate
    // (sprite 2000) was object 0, the floor's index.
    store
        .commit(&[StoreWrite::put_container(key(11, 0), payload(111), CRATE)])
        .unwrap();
    // Square (12, 10): the record says sprite 9999, which is not on the square.
    store
        .commit(&[StoreWrite::put_container(key(12, 1), payload(222), 9999)])
        .unwrap();
    let mut world = World::with_store(Box::new(store));
    // The crate's items follow it to object 1.
    let moved = ContainerId::ObjectContainer {
        x: 11,
        y: 10,
        z: 0,
        index: 1,
        container_index: 0,
    };
    let ids: Vec<i32> = world
        .inventory
        .items_in(&moved)
        .unwrap()
        .iter()
        .map(|i| i.id())
        .collect();
    assert_eq!(ids, [111]);
    // Object 1 of square 12 gets a fresh empty crate; the old items are kept aside.
    let lost = ContainerId::ObjectContainer {
        x: 12,
        y: 10,
        z: 0,
        index: 1,
        container_index: 0,
    };
    assert!(world.inventory.items_in(&lost).unwrap().is_empty());
    let quarantined = world.inventory.store().quarantined();
    assert_eq!(quarantined.len(), 1);
    assert!(quarantined[0].1.contains("9999"), "{quarantined:?}");
    assert_eq!(quarantined[0].0, key(12, 1));
}

/// A crate that always rolls one of each: a book (built), food (a class the server
/// cannot write yet), a complex plain item, and a plain item.
fn mixed_loot() -> LootTables {
    LootTables::parse(
        "local distributionTable = { kitchen = { crate = { rolls = 1, items = { 'Item6', 100, 'Item15', 100, 'Item4', 100, 'Item7', 100 } } } }",
        "",
    )
}

#[test]
fn literature_is_built_from_its_script_and_every_skipped_class_is_counted() {
    let mut world = World::with_loot(mixed_loot());
    let items = world.inventory.open_container(&crate_id(1)).unwrap();
    let kinds: Vec<i16> = items.iter().map(|item| item.registry_id()).collect();
    assert_eq!(kinds, [6, 7], "the book and the plain item; nothing else");
    // The book carries exactly the tail its script describes.
    let book = items.iter().find(|item| item.registry_id() == 6).unwrap();
    let tail = book.literature().unwrap();
    assert_eq!((tail.number_of_pages, tail.can_be_write), (300, true));
    assert_eq!(tail.already_read_pages, 0);
    // The two it could not build were counted by class, not dropped silently.
    let stats = &world.inventory.stats;
    assert_eq!(stats.items_spawned, 2);
    assert_eq!(stats.unsupported.get("animal (animal subsystem)"), Some(&1));
    assert_eq!(stats.unsupported.get("normal (recorded media)"), Some(&1));
    assert_eq!(stats.unsupported.values().sum::<u64>(), 2);
}

#[test]
fn a_book_can_be_taken_moved_and_restored_after_a_restart_unchanged() {
    let mut world = World::persistent_with("book", Some(mixed_loot()));
    let items = world.inventory.open_container(&crate_id(1)).unwrap();
    let book = items.iter().find(|i| i.registry_id() == 6).unwrap().clone();
    let mut manager = Transactions::new();
    let entry = |source, destination| TransactionEntry {
        item_id: book.id(),
        source,
        destination,
    };
    let request = |id, entry| ItemTransaction {
        id,
        state: TransactionState::Request,
        player: 1,
        entries: vec![entry],
        extra: None,
        direction: None,
        duration: None,
        offset: None,
    };
    // Crate -> inventory -> another crate, each a full Request/Accept/Done.
    let steps = [
        entry(crate_id(1), ContainerId::PlayerInventory { player: 1 }),
        entry(ContainerId::PlayerInventory { player: 1 }, crate_id(2)),
    ];
    for (n, step) in steps.into_iter().enumerate() {
        let reply = manager.request(&mut world.inventory, 1, 0, request(n as i8 + 1, step));
        assert_eq!(reply.state, TransactionState::Accept, "step {n}");
        let done = manager.due(&mut world.inventory, u64::MAX / 2);
        assert_eq!(done[0].reply.state, TransactionState::Done);
    }
    let mut world = world.restart();
    assert!(world.crate_ids(1).iter().all(|id| *id != book.id()));
    let arrived = world.inventory.items_in(&crate_id(2)).unwrap();
    assert_eq!(
        arrived,
        std::slice::from_ref(&book),
        "byte for byte the item that left the first crate"
    );
    assert_eq!(arrived[0].literature(), book.literature());
}

#[test]
fn a_book_inside_a_bag_survives_with_its_pages() {
    let mut world = World::new();
    let bag = world.give_player(bag_item(1, 10));
    let tail = nec_proto::item::LiteratureTail::new(40, false);
    let record = nec_proto::item::ItemRecord::fresh_literature(6, 1, &tail);
    let id = world.put_in_player_bag(bag, record);
    let found = world
        .inventory
        .items_in(&ContainerId::InventoryContainer {
            player: 1,
            world_item_id: bag,
        })
        .unwrap();
    assert_eq!(found[0].id(), id);
    assert_eq!(found[0].literature(), Some(tail));
}

#[test]
fn world_item_removal_zero_hours_only_applies_the_stock_prefix_branch() {
    let mut world = World::new();
    world.inventory.set_ground_enabled(true);
    world.inventory.set_food_clock(2., 3);
    let item = world.inventory.build_item(30, 101).unwrap();
    world.inventory.drop_on_ground(12, 10, 0, item, (0., 0., 0.)).unwrap();
    world.inventory.set_food_clock(3., 3);
    let mut rules = crate::population::Sandbox::default();
    rules.hours_for_world_item_removal = 0.;
    rules.world_item_removal_list = "Base.AlarmClockClothing_Classic".into();
    world.inventory.expire_world_items(1, 1, &rules).unwrap();
    assert_eq!(world.inventory.floor_items_at((12, 10, 0)).len(), 1);
    rules.world_item_removal_list = "Base.AlarmClockClothing".into();
    world.inventory.expire_world_items(1, 1, &rules).unwrap();
    assert!(world.inventory.floor_items_at((12, 10, 0)).is_empty());
}

#[test]
fn world_item_removal_survives_restart_and_preserves_protected_items() {
    let mut world = World::persistent("world-item-removal");
    world.inventory.set_ground_enabled(true);
    world.inventory.set_food_clock(11.25, 3);
    let at = (12, 10, 0);
    for (kind, id) in [(7, 101), (30, 102), (8, 103)] {
        let item = world.inventory.build_item(kind, id).unwrap();
        world.inventory.drop_on_ground(12, 10, 0, item, (0.25, 0.75, 0.)).unwrap();
    }
    world.inventory.commit_story_batch(&[crate::inventory::ItemEdit {
        container: ContainerId::Floor { x: 12, y: 10, z: 0, squares: vec![] },
        remove: None,
        insert: Some(plain(7, 104)),
    }], vec![], &[(104, (0.25, 0.75, 0.))].into()).unwrap();
    let mut world = world.restart();
    let mut rules = crate::population::Sandbox::parse(
        r#"WorldItemRemovalList = "Base.Item7, Base.AlarmClockClothing"
HoursForWorldItemRemoval = 2.5"#,
    );
    assert_eq!(rules.hours_for_world_item_removal, 2.5);
    world.inventory.set_food_clock(13.75, 3);
    world.inventory.expire_world_items(1, 1, &rules).unwrap();
    assert_eq!(world.inventory.floor_items_at(at).len(), 4);
    world.inventory.set_food_clock(13.76, 3);
    world.inventory.expire_world_items(1, 1, &rules).unwrap();
    let mut world = world.restart();
    let floor = world.inventory.floor_items_at(at);
    assert_eq!(floor.iter().map(|f| f.record.id()).collect::<Vec<_>>(), [103, 104]);
    assert!(floor[1].ignore_remove_sandbox);
    rules.item_removal_list_blacklist_toggle = true;
    world.inventory.set_food_clock(24., 3);
    world.inventory.expire_world_items(1, 1, &rules).unwrap();
    assert_eq!(world.inventory.floor_items_at(at), floor[1..]);
}

#[test]
fn a_dropped_item_is_in_the_floor_container_by_id_and_survives_a_restart() {
    let mut world = World::persistent("floor");
    world.inventory.set_ground_enabled(true);
    let item = world.give_player(plain(7, 0));
    let original = world
        .inventory
        .items_in(&ContainerId::PlayerInventory { player: 1 })
        .unwrap()[0]
        .clone();
    let floor = ContainerId::Floor {
        x: 12,
        y: 10,
        z: 0,
        squares: Vec::new(),
    };
    let mut manager = Transactions::new();
    let drop = TransactionEntry {
        item_id: item,
        source: ContainerId::PlayerInventory { player: 1 },
        destination: floor.clone(),
    };
    let request = ItemTransaction {
        id: 1,
        state: TransactionState::Request,
        player: 1,
        entries: vec![drop],
        extra: None,
        direction: None,
        duration: None,
        offset: Some((0.25, 0.75, 0.0)),
    };
    assert_eq!(
        manager.request(&mut world.inventory, 1, 0, request).state,
        TransactionState::Accept
    );
    world.inventory.set_food_clock(31.75, 3);
    manager.due(&mut world.inventory, u64::MAX / 2);
    // It is on the floor, found by id, and no longer in the inventory.
    let on_floor: Vec<i32> = world
        .inventory
        .items_in(&floor)
        .unwrap()
        .iter()
        .map(|i| i.id())
        .collect();
    assert_eq!(on_floor, [item]);
    assert!(world.player_ids().is_empty());
    // A restart keeps it there, once.
    let mut world = world.restart();
    world.inventory.set_food_clock(55.0, 3);
    assert_eq!(world.inventory.floor_items_in_chunk(1, 1)[0].1[0].drop_time, Some(31.75));
    world.inventory.set_ground_enabled(true);
    world.inventory.player_joined(1, "bob", 0);
    let on_floor: Vec<i32> = world
        .inventory
        .items_in(&floor)
        .unwrap()
        .iter()
        .map(|i| i.id())
        .collect();
    assert_eq!(on_floor, [item]);
    // Picking it up by id empties the floor and fills the inventory.
    let taken = world.inventory.remove_item(&floor, item).unwrap();
    assert_eq!(taken.id(), item);
    assert_eq!(taken, original, "the same bytes that were dropped");
    assert!(world.inventory.items_in(&floor).unwrap().is_empty());
}

#[test]
fn projectile_launch_is_atomic_and_survives_restart() {
    use crate::thrown::{FlightRecord, Projectile};
    let mut world = World::persistent("projectile-launch");
    let id = world.give_player(ItemRecord::plain(1, 0));
    let container = ContainerId::PlayerInventory { player: 1 };
    let item = world.inventory.items_in(&container).unwrap().into_iter().find(|item| item.id() == id).unwrap();
    let flight = FlightRecord { owner: "bob".into(), slot: 0, item,
        projectile: Projectile::explosive([10.0, 10.0, 0.0], [15, 10], 5.0, id), ticks: 0, impact: None };
    let key = flight.key();
    let mut ledger = crate::thrown::FlightLedger::load(world.inventory.store()).unwrap();
    world.fail_next_store_commit();
    assert!(ledger.launch(&mut world.inventory, 1, flight.clone(), vec![]).is_err());
    assert!(ledger.get(id).is_none());
    assert!(world.player_ids().contains(&id));
    assert!(world.inventory.store().get(&key).is_none());
    ledger.launch(&mut world.inventory, 1, flight.clone(), vec![]).unwrap();
    assert_eq!(ledger.get(id), Some(&flight));
    assert!(world.player_ids().is_empty());
    assert_eq!(FlightRecord::decode(&world.inventory.store().get(&key).unwrap()).unwrap(), flight);
    assert!(world.inventory.begin_player_throw(1, &flight, vec![]).is_err());
    struct Wall;
    impl crate::thrown::CollisionWorld for Wall {
        fn collision(&self, _: [f32; 3], _: [f32; 3]) -> Option<crate::thrown::Collision> {
            Some(crate::thrown::Collision::WallX)
        }
    }
    let mut ledger = crate::thrown::FlightLedger::load(world.inventory.store()).unwrap();
    world.fail_next_store_commit();
    assert!(ledger.advance(world.inventory.store_mut(), &Wall, |_, hit| hit).is_err());
    assert_eq!(ledger.get(id).unwrap(), &flight);
    ledger.advance(world.inventory.store_mut(), &Wall, |_, hit| hit).unwrap();
    let impact = ledger.get(id).unwrap().clone();
    assert_eq!(impact.impact, Some(crate::thrown::Collision::WallX));
    assert_eq!(ledger.pending().count(), 1);
    ledger.advance(world.inventory.store_mut(), &Wall, |_, hit| hit).unwrap();
    assert_eq!(ledger.get(id).unwrap(), &impact);
    let mut world = world.restart();
    world.inventory.player_joined(1, "bob", 0);
    assert!(world.player_ids().is_empty());
    assert_eq!(FlightRecord::decode(&world.inventory.store().get(&key).unwrap()).unwrap(), impact);
    let mut ledger = crate::thrown::FlightLedger::load(world.inventory.store()).unwrap();
    assert_eq!(ledger.get(id), Some(&impact));
    let effect = nec_persist::Key::Meta("test:projectile-impact".into());
    world.fail_next_store_commit();
    assert!(ledger.resolve(world.inventory.store_mut(), id, vec![nec_persist::StoreWrite::put(effect.clone(), vec![1])]).is_err());
    assert_eq!(ledger.get(id), Some(&impact));
    assert!(world.inventory.store().get(&effect).is_none());
    ledger.resolve(world.inventory.store_mut(), id, vec![nec_persist::StoreWrite::put(effect.clone(), vec![1])]).unwrap();
    assert!(ledger.get(id).is_none());
    assert!(ledger.resolve(world.inventory.store_mut(), id, vec![]).is_err());
    let world = world.restart();
    assert!(world.inventory.store().get(&key).is_none());
    assert_eq!(world.inventory.store().get(&effect), Some(vec![1]));
}

#[test]
fn projectile_fuse_triggers_without_collision_and_survives_restart() {
    use crate::thrown::{Collision, CollisionWorld, FlightLedger, FlightRecord, Projectile};
    struct Clear;
    impl CollisionWorld for Clear {
        fn collision(&self, _: [f32; 3], _: [f32; 3]) -> Option<Collision> { None }
    }
    let mut world = World::persistent("projectile-fuse");
    let id = world.give_player(ItemRecord::plain(1, 0));
    let item = world.inventory.items_in(&ContainerId::PlayerInventory { player: 1 }).unwrap()
        .into_iter().find(|item| item.id() == id).unwrap();
    let flight = FlightRecord { owner: "bob".into(), slot: 0, item,
        projectile: Projectile::explosive([10.0, 10.0, 20.0], [15, 10], 5.0, id), ticks: 0, impact: None };
    world.inventory.begin_player_throw(1, &flight, vec![]).unwrap();
    let mut ledger = FlightLedger::load(world.inventory.store()).unwrap();
    for _ in 0..2 {
        ledger.advance(world.inventory.store_mut(), &Clear, |flight, hit| {
            if flight.ticks >= 2 { Some(Collision::Timed) } else { hit }
        }).unwrap();
    }
    let world = world.restart();
    let ledger = FlightLedger::load(world.inventory.store()).unwrap();
    assert_eq!(ledger.get(id).unwrap().impact, Some(Collision::Timed));
    assert_eq!(ledger.get(id).unwrap().ticks, 2);
}

#[test]
fn dropping_multiple_player_items_is_atomic_and_survives_restart() {
    use nec_persist::{Key, StoreWrite};
    let mut world = World::persistent("atomic-player-drop");
    world.inventory.set_ground_enabled(true);
    let first = world.give_player(ItemRecord::plain(1, 0));
    let second = world.give_player(ItemRecord::plain(1, 0));
    let key = Key::Meta("test:atomic-player-drop".into());
    let offset = |id| if id == first { (0.4, 0.3, 0.0) } else { (0.7, 0.8, 0.1) };
    let result = world.inventory.drop_player_items(1, &[first, -999], (10, 10, 0), offset, vec![StoreWrite::put(key.clone(), vec![1])]);
    assert!(result.is_err());
    assert!(world.inventory.store().get(&key).is_none());
    assert!(world.player_ids().contains(&first));
    let result = world.inventory.drop_player_items(1, &[first, second], (10, 10, 0), offset, vec![StoreWrite::put(key.clone(), vec![1])]).unwrap();
    assert_eq!(result.iter().map(|(_, item)| (item.record.id(), item.offset)).collect::<Vec<_>>(), [(first, offset(first)), (second, offset(second))]);
    assert_eq!(result[1].0, result[0].0 + 1);
    assert!(world.player_ids().is_empty());
    let mut world = world.restart();
    world.inventory.set_ground_enabled(true);
    world.inventory.player_joined(1, "bob", 0);
    let floor = ContainerId::Floor { x: 10, y: 10, z: 0, squares: Vec::new() };
    assert_eq!(world.inventory.items_in(&floor).unwrap().iter().map(|item| item.id()).collect::<Vec<_>>(), [first, second]);
    let squares = world.inventory.floor_items_in_chunk(1, 1);
    let (_, items) = squares.iter().find(|(at, _)| *at == (2, 2, 0)).unwrap();
    assert_eq!(items.iter().map(|item| item.offset).collect::<Vec<_>>(), [offset(first), offset(second)]);
    assert_eq!(world.inventory.store().get(&key), Some(vec![1]));
}

/// Drop `item` from player 1 onto the ground of square `(x, 10, 0)`; returns the
/// notices of the finished transaction.
fn drop_on_ground(
    world: &mut World,
    manager: &mut Transactions,
    id: i8,
    item: i32,
    x: i32,
) -> Vec<crate::inventory::Notice> {
    let request = ItemTransaction {
        id,
        state: TransactionState::Request,
        player: 1,
        entries: vec![TransactionEntry {
            item_id: item,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: ContainerId::Floor {
                x,
                y: 10,
                z: 0,
                squares: Vec::new(),
            },
        }],
        extra: None,
        direction: None,
        duration: None,
        offset: Some((0.5, 0.25, 0.0)),
    };
    assert_eq!(
        manager.request(&mut world.inventory, 1, 0, request).state,
        TransactionState::Accept
    );
    let done = manager.due(&mut world.inventory, u64::MAX / 2);
    assert_eq!(done[0].reply.state, TransactionState::Done);
    done.into_iter().next().unwrap().notices
}

fn pick_up(
    world: &mut World,
    manager: &mut Transactions,
    id: i8,
    item: i32,
    x: i32,
) -> Vec<crate::inventory::Notice> {
    let request = ItemTransaction {
        id,
        state: TransactionState::Request,
        player: 1,
        entries: vec![TransactionEntry {
            item_id: item,
            source: ContainerId::Floor {
                x,
                y: 10,
                z: 0,
                squares: Vec::new(),
            },
            destination: ContainerId::PlayerInventory { player: 1 },
        }],
        extra: None,
        direction: None,
        duration: None,
        offset: None,
    };
    assert_eq!(
        manager.request(&mut world.inventory, 1, 0, request).state,
        TransactionState::Accept
    );
    let done = manager.due(&mut world.inventory, u64::MAX / 2);
    assert_eq!(done[0].reply.state, TransactionState::Done);
    done.into_iter().next().unwrap().notices
}

#[test]
fn dropped_items_take_consecutive_object_indices_after_the_map_objects() {
    use crate::inventory::Change;
    let mut world = World::new();
    let first = world.give_player(plain(7, 0));
    let second = world.give_player(plain(3, 0));
    let mut manager = Transactions::new();
    let index_of = |notices: &[crate::inventory::Notice]| {
        notices.iter().find_map(|notice| match &notice.change {
            Change::GroundAdd { index, x, y, z, .. } => Some((*index, *x, *y, *z)),
            _ => None,
        })
    };
    // The square has two map objects (floor, crate): the first drop is object 2.
    let one = drop_on_ground(&mut world, &mut manager, 1, first, 12);
    assert_eq!(index_of(&one), Some((2, 12, 10, 0)));
    let two = drop_on_ground(&mut world, &mut manager, 2, second, 12);
    assert_eq!(index_of(&two), Some((3, 12, 10, 0)));
    // The source side of a drop is the inventory, not the ground.
    assert!(one
        .iter()
        .any(|n| matches!(n.change, Change::Remove { .. })));
}

#[test]
fn picking_up_removes_the_object_by_index_and_later_items_move_down() {
    use crate::inventory::Change;
    let mut world = World::new();
    let first = world.give_player(plain(7, 0));
    let second = world.give_player(plain(3, 0));
    let mut manager = Transactions::new();
    drop_on_ground(&mut world, &mut manager, 1, first, 12);
    drop_on_ground(&mut world, &mut manager, 2, second, 12);
    let removed = |notices: &[crate::inventory::Notice]| {
        notices.iter().find_map(|notice| match &notice.change {
            Change::GroundRemove { index, x, y, z } => Some((*index, *x, *y, *z)),
            _ => None,
        })
    };
    // Taking the first (object 2): the second slides to object 2.
    let one = pick_up(&mut world, &mut manager, 3, first, 12);
    assert_eq!(removed(&one), Some((2, 12, 10, 0)));
    let two = pick_up(&mut world, &mut manager, 4, second, 12);
    assert_eq!(removed(&two), Some((2, 12, 10, 0)), "it is object 2 now");
    // The destination side is the inventory.
    assert!(one.iter().any(|n| matches!(n.change, Change::Add { .. })));
    assert!(world
        .inventory
        .items_in(&ContainerId::Floor {
            x: 12,
            y: 10,
            z: 0,
            squares: Vec::new()
        })
        .unwrap()
        .is_empty());
}

#[test]
fn a_square_the_map_does_not_have_cannot_be_dropped_on() {
    let mut world = World::new();
    let item = world.give_player(plain(7, 0));
    let mut manager = Transactions::new();
    let request = ItemTransaction {
        id: 1,
        state: TransactionState::Request,
        player: 1,
        entries: vec![TransactionEntry {
            item_id: item,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: ContainerId::Floor {
                x: 500,
                y: 500,
                z: 0,
                squares: Vec::new(),
            },
        }],
        extra: None,
        direction: None,
        duration: None,
        offset: None,
    };
    assert_eq!(
        manager.request(&mut world.inventory, 1, 0, request).state,
        TransactionState::Reject
    );
    assert_eq!(world.player_ids(), [item], "nothing moved");
}

#[test]
fn the_chunk_a_late_joiner_loads_lists_the_dropped_item_in_its_square() {
    let mut world = World::persistent("late-joiner");
    let item = world.give_player(plain(7, 0));
    let mut manager = Transactions::new();
    drop_on_ground(&mut world, &mut manager, 1, item, 12);
    // After a restart the ground comes from `save.db`, grouped by chunk: square
    // (12, 10) is chunk (1, 1), local (4, 2).
    let mut world = world.restart();
    let found = world.inventory.floor_items_in_chunk(1, 1);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, (4, 2, 0));
    assert_eq!(found[0].1[0].record.id(), item);
    assert_eq!(found[0].1[0].offset, (0.5, 0.25, 0.0));
    assert!(world.inventory.floor_items_in_chunk(2, 1).is_empty());
    let _ = &mut world;
}

/// One roll of every kind in the fixture catalog: a built food, a built garment,
/// a built plain item, raw food, a weapon and a plain item with entity components.
fn every_class() -> LootTables {
    LootTables::parse(
        "local distributionTable = { kitchen = { crate = { rolls = 1, items = { 'Item9', 100, 'Item5', 100, 'Item7', 100, 'Item10', 100, 'Item15', 100, 'Item4', 100 } } } }",
        "",
    )
}

#[test]
fn script_food_values_are_hundredths_and_the_item_holds_them_divided_by_100() {
    let mut world = World::with_loot(every_class());
    let items = world.inventory.open_container(&crate_id(1)).unwrap();
    let food = items.iter().find(|item| item.registry_id() == 9).unwrap();
    let tail = food.food().expect("a built food decodes as food");
    // HungerChange = -10.0 in the script is -0.1 in the item: the unit is asserted.
    assert_eq!(tail.hunger_change, Some(-0.1f32));
    assert_eq!(tail.base_hunger, Some(-0.1f32));
    assert_ne!(
        tail.hunger_change,
        Some(-10.0),
        "not a hundred times too filling"
    );
    assert_eq!(tail.thirst_change, Some(-0.2f32));
    assert_eq!(tail.end_change, Some(0.05f32));
    // The nutrition values map unchanged.
    assert_eq!(tail.nutrition, Some([170.0, 7.0, 1.0, 33.0]));
    // A new item is fresh.
    assert_eq!((tail.age, tail.last_aged), (0.0, 0.0));
    // And it decodes back to the same thing from its own bytes.
    let mut again = Vec::new();
    tail.write(&mut again);
    assert_eq!(again, food.as_bytes()[food.tail_offset().unwrap()..]);
    // The mood fields the spec does not map are counted.
    // The four mood fields are not on one scale: unhappiness and boredom are as
    // written, stress and fatigue are hundredths.
    assert_eq!(tail.unhappy_change, Some(-15.0f32));
    assert_eq!(
        tail.boredom_change,
        Some(-20.0f32),
        "BoredomChange = -20 stays -20"
    );
    assert_eq!(
        tail.stress_change,
        Some(-20.0f32 / 100.0),
        "StressChange = -20 is -0.2"
    );
    assert_eq!(tail.stress_change, Some(-0.2f32));
    assert_ne!(tail.stress_change, Some(-0.05f32));
    assert_eq!(tail.fatigue_change, Some(40.0f32 / 100.0));
}

/// The `u32` flag word of a food tail (after `age`, `lastAged`, the `u8` flag word
/// and the fields it names).
fn food_bits(item: &nec_proto::item::ItemRecord) -> u32 {
    let tail = &item.as_bytes()[item.tail_offset().unwrap()..];
    let header = tail[8];
    if header & 64 == 0 {
        return 0;
    }
    let mut at = 9;
    if header & 1 != 0 {
        at += 16;
    }
    at += 4 * (header & 0x3e).count_ones() as usize;
    u32::from_be_bytes(tail[at..at + 4].try_into().unwrap())
}

#[test]
fn days_fresh_and_days_rotten_set_the_age_bits_and_a_fresh_item_has_them_clear() {
    const OFF_AGE: u32 = 2048;
    const OFF_AGE_MAX: u32 = 4096;
    let world = World::new();
    let rotting = world.inventory.build_item(9, 1).unwrap();
    let tail = rotting.food().unwrap();
    assert_eq!((tail.off_age, tail.off_age_max), (Some(5), Some(10)));
    assert_eq!(
        food_bits(&rotting) & (OFF_AGE | OFF_AGE_MAX),
        OFF_AGE | OFF_AGE_MAX
    );
    // No days in the script: no rot, the bits are clear.
    let keeps = world.inventory.build_item(11, 2).unwrap();
    let tail = keeps.food().unwrap();
    assert_eq!((tail.off_age, tail.off_age_max), (None, None));
    assert_eq!(food_bits(&keeps) & (OFF_AGE | OFF_AGE_MAX), 0);
    assert_eq!(tail.nutrition, None);
    assert_eq!(tail.hunger_change, Some(-0.05f32));
}

#[test]
fn clothing_is_built_with_no_visual_and_the_client_adds_one() {
    let world = World::new();
    let plain = world.inventory.build_item(5, 1).unwrap();
    // Row 7 of `InventoryItem.save` is absent: header bit 8 is clear.
    assert_eq!(plain.as_bytes()[7] & 8, 0);
    assert!(plain.visual().is_none());
    assert_eq!(
        plain.clothing(),
        Some(nec_proto::classes::ClothingTail::default())
    );
    // An item that names a clothing definition is the same bytes: the visual is
    // content the client derives, not something the server sends.
    let named = world.inventory.build_item(13, 1).unwrap();
    assert!(named.visual().is_none());
    assert_eq!(
        &named.as_bytes()[3..],
        &plain.as_bytes()[3..],
        "same bytes but the registry id"
    );
    assert_ne!(named.registry_id(), plain.registry_id());
}

#[test]
fn the_skip_counter_names_each_class_still_refused_and_food_and_clothing_are_built() {
    let mut world = World::with_loot(every_class());
    let items = world.inventory.open_container(&crate_id(1)).unwrap();
    let mut kinds: Vec<i16> = items.iter().map(|item| item.registry_id()).collect();
    kinds.sort_unstable();
    assert_eq!(
        kinds,
        [5, 7, 9, 10],
        "clothing, a plain item and a food are built"
    );
    let stats = &world.inventory.stats;
    // Only what cannot be built is in the skip counter, by class and reason.
    let skipped: Vec<(&str, u64)> = stats
        .unsupported
        .iter()
        .map(|(label, count)| (label.as_str(), *count))
        .collect();
    assert_eq!(
        skipped,
        [
            ("animal (animal subsystem)", 1),
            ("normal (recorded media)", 1),
        ]
    );
    assert!(!stats.unsupported.contains_key("clothing"));
    assert!(!stats.unsupported.contains_key("food"));
    // The built side is reported per class too.
    let built: Vec<(&str, u64)> = stats.built.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    assert_eq!(built, [("clothing", 1), ("food", 2), ("normal", 1)]);
    assert_eq!(stats.items_spawned, 4);
}

#[test]
fn a_built_food_and_garment_survive_a_container_round_trip_and_a_restart() {
    let mut world = World::persistent_with("food-clothing", Some(every_class()));
    let before = world.inventory.open_container(&crate_id(1)).unwrap();
    let mut world = world.restart();
    let after = world.inventory.open_container(&crate_id(1)).unwrap();
    assert_eq!(before, after);
    assert!(after
        .iter()
        .any(|item| item.food().is_some() && item.registry_id() == 9));
    assert!(after
        .iter()
        .any(|item| item.clothing().is_some() && item.registry_id() == 5));
    assert_eq!(
        world.inventory.stats.containers_filled, 0,
        "not rolled again"
    );
}

#[test]
fn raw_food_is_built_with_the_flag_bits_and_nothing_after_them() {
    use nec_proto::classes::food_flag;
    let world = World::new();
    // Item10 is `IsCookable = true`; Item11 is the same food without it.
    let raw = world.inventory.build_item(10, 1).unwrap();
    let plain = world.inventory.build_item(11, 2).unwrap();
    let tail = raw.food().unwrap();
    assert!(tail.is_cookable && !tail.dangerous_uncooked);
    assert_eq!(
        food_bits(&raw) & food_flag::IS_COOKABLE,
        food_flag::IS_COOKABLE
    );
    assert_eq!(food_bits(&plain) & food_flag::IS_COOKABLE, 0);
    // Bit 32 has no payload in addition to the second flag word.
    let script = crate::scripts::FoodScript {
        hunger_change: -10.0,
        ..Default::default()
    };
    let with = crate::inventory::food_tail(&crate::scripts::FoodScript {
        is_cookable: true,
        ..script.clone()
    });
    let without = crate::inventory::food_tail(&script);
    let (mut a, mut b) = (Vec::new(), Vec::new());
    with.write(&mut a);
    without.write(&mut b);
    assert_eq!(a.len(), b.len() + 4);
    assert_eq!(a[8] & 64, 64);
    assert_eq!(b[8] & 64, 0);
    // A decoder restores the flag from the bytes and stays aligned.
    let mut again = Vec::new();
    tail.write(&mut again);
    assert_eq!(again, raw.as_bytes()[raw.tail_offset().unwrap()..]);
}

#[test]
fn items_whose_script_defines_components_are_built_without_them_and_counted() {
    let loot = LootTables::parse(
        "local distributionTable = { kitchen = { crate = { rolls = 1, items = { 'Item13', 100, 'Item14', 100 } } } }",
        "",
    );
    let mut world = World::with_loot(loot);
    let items = world.inventory.open_container(&crate_id(1)).unwrap();
    assert_eq!(items.len(), 2);
    for item in &items {
        // No entity block: the flag is clear, and the client keeps the components
        // its own script copy gives a new item.
        assert_eq!(item.components(), None);
    }
    let stats = &world.inventory.stats;
    assert_eq!(stats.components_not_emitted.get("FluidContainer"), Some(&2));
    assert_eq!(stats.components_not_emitted.get("Durability"), Some(&1));
    assert!(stats.unsupported.is_empty());
}

fn worn_desc(item_type: &str, location: &str, tint: f32) -> nec_proto::lifecycle::WornItemDesc {
    nec_proto::lifecycle::WornItemDesc {
        location: location.to_owned(),
        item_type: item_type.to_owned(),
        texture: "Item_x".to_owned(),
        color: [1.0; 4],
        base_texture: -1,
        texture_choice: 2,
        tint: [tint, tint, tint, 1.0],
    }
}

#[test]
fn character_death_removes_only_that_slots_preferences() {
    let mut world = World::persistent("preferences");
    let inv = &mut world.inventory;
    inv.player_joined(1, "peer", 0);
    inv.player_joined(2, "peer", 1);
    let first = inv.loaded_player_preferences_key(1).unwrap();
    let second = inv.loaded_player_preferences_key(2).unwrap();
    inv.store_mut()
        .commit(&[
            nec_persist::StoreWrite::put(first.clone(), vec![1]),
            nec_persist::StoreWrite::put(second.clone(), vec![2]),
        ])
        .unwrap();
    inv.end_character(1);
    assert_eq!(inv.store().get(&first), None);
    assert_eq!(inv.store().get(&second), Some(vec![2]));
}

#[test]
fn configured_character_items_commit_once_per_life_with_worn_indexes() {
    let mut world = World::persistent("configured-items");
    world.inventory.end_character(1);
    let clothes = [worn_desc("Item13", "base:belt", 0.5)];
    let list = "Item0, Base.Item0,Base.Item13,Missing";
    world.fail_next_store_commit();
    assert!(world.inventory.start_character_with_items(1, &clothes, list).is_err());
    let start = world.inventory.start_character_with_items(1, &clothes, list).unwrap();
    assert!(!start.returning);
    assert_eq!(start.skipped, 1);
    assert_eq!(start.inventory.items.len(), 4);
    let saved = nec_proto::item::saved_order(&start.inventory.items);
    assert_eq!(saved[start.worn[0].1 as usize].id(), start.inventory.items[0].id());
    let ids: std::collections::HashSet<_> = saved.iter().map(|item| item.id()).collect();
    assert_eq!(ids.len(), 4);
    let rejoin = world.inventory.start_character_with_items(1, &[], "Base.Item7").unwrap();
    assert!(rejoin.returning);
    assert_eq!(rejoin.worn, start.worn);
    assert_eq!(rejoin.inventory.items.len(), 4);
    assert!(rejoin.inventory.items.iter().all(|item| ids.contains(&item.id())));
    world.inventory.end_character(1);
    let next = world.inventory.start_character_with_items(1, &[], "Base.Item7").unwrap();
    assert_eq!(next.inventory.items.len(), 1);
    assert!(!ids.contains(&next.inventory.items[0].id()));
}

#[test]
fn a_new_character_wears_real_items_named_by_their_saved_index() {
    let mut world = World::persistent("dress");
    world.inventory.end_character(1);
    let writes = world.store_writes();
    // Item13 is a garment with a clothing definition; Item7 is not clothing; "Nope" is unknown.
    let start = world
        .inventory
        .start_character(
            1,
            &[
                worn_desc("Item13", "base:belt", 0.5),
                worn_desc("Item7", "base:hat", 1.0),
                worn_desc("Nope", "base:shirt", 1.0),
            ],
        )
        .unwrap();
    assert_eq!(
        world.store_writes(),
        writes + 1,
        "initial inventory and worn metadata commit together"
    );
    assert!(!start.returning);
    assert_eq!(start.skipped, 1, "the unknown type is counted, not written");
    assert_eq!(start.inventory.items.len(), 2);
    // Every worn index names an item that is in the inventory as saved.
    let order = nec_proto::item::saved_order(&start.inventory.items);
    assert_eq!(start.worn.len(), 2);
    for (location, index) in &start.worn {
        assert!(
            order.get(*index as usize).is_some(),
            "{location} -> {index}"
        );
    }
    assert_eq!(start.worn[0].0, "base:belt");
    // The garment carries the creation screen's visual.
    let belt = order[start.worn[0].1 as usize];
    let visual = belt.visual().expect("a visual");
    assert_eq!(visual.clothing_item_name, "Belt");
    assert_eq!(visual.tint, Some([128, 128, 128]));
    assert_eq!(visual.texture_choice, Some(2));
    // The inventory was written through.
    assert_eq!(world.inventory.player_inventory(1).unwrap().items.len(), 2);
}

#[test]
fn a_living_character_comes_back_dressed_as_it_was_and_a_dead_one_does_not() {
    let mut world = World::persistent("redress");
    world.inventory.end_character(1);
    let first = world
        .inventory
        .start_character(1, &[worn_desc("Item13", "base:belt", 1.0)])
        .unwrap();
    let mut world = world.restart();
    let again = world
        .inventory
        .start_character(1, &[worn_desc("Item13", "base:belt", 1.0)])
        .unwrap();
    assert!(again.returning, "the worn list was kept with the inventory");
    assert_eq!(again.worn, first.worn);
    assert_eq!(again.inventory.items.len(), 1, "not dressed a second time");
    // Death clears both; the next request makes a new character.
    world.inventory.end_character(1);
    let reborn = world
        .inventory
        .start_character(1, &[worn_desc("Item13", "base:belt", 1.0)])
        .unwrap();
    assert!(!reborn.returning);
    assert_eq!(reborn.inventory.items.len(), 1);
    assert_ne!(
        reborn.inventory.items[0].id(),
        first.inventory.items[0].id(),
        "a new item"
    );
}

#[test]
fn a_character_whose_first_save_fails_can_retry_without_leftover_gear() {
    let mut world = World::new();
    let clothes = [worn_desc("Item13", "base:belt", 1.0)];
    world.fail_next_store_commit();

    assert!(matches!(
        world.inventory.start_character(1, &clothes),
        Err(crate::inventory::Reject::Storage(_))
    ));
    assert!(world
        .inventory
        .player_inventory(1)
        .unwrap()
        .items
        .is_empty());
    assert_eq!(world.store_writes(), 0);

    let character = world.inventory.start_character(1, &clothes).unwrap();
    assert!(!character.returning);
    assert_eq!(character.inventory.items.len(), 1);
    assert_eq!(character.worn, [("base:belt".to_owned(), 0)]);
    assert_eq!(world.store_writes(), 1);
}

#[test]
fn a_saved_inventory_without_worn_metadata_is_preserved() {
    use crate::inventory::{DEFAULT_CAPACITY, PLAYER_INVENTORY_KIND};
    use nec_persist::{Key, StoreWrite};

    let mut world = World::persistent("inventory-without-worn");
    let mut saved = ItemContainerData::new(PLAYER_INVENTORY_KIND, DEFAULT_CAPACITY);
    saved.items.push(plain(7, 5_000_001));
    world
        .inventory
        .store_mut()
        .commit(&[StoreWrite::put(
            Key::PlayerInventory {
                username: "bob".to_owned(),
                slot: 0,
            },
            saved.encode(),
        )])
        .unwrap();

    let mut world = world.restart();
    let start = world
        .inventory
        .start_character(1, &[worn_desc("Item13", "base:belt", 1.0)])
        .unwrap();
    assert_eq!(start.inventory, saved);
    assert!(start.worn.is_empty());
    assert_eq!(world.inventory.player_inventory(1).unwrap(), saved);
}

#[test]
fn a_transfer_remaps_saved_worn_indices_and_removes_the_transferred_garment() {
    let mut world = World::persistent("transfer-worn");
    let start = world
        .inventory
        .start_character(
            1,
            &[
                worn_desc("Item5", "base:hat", 1.0),
                worn_desc("Item13", "base:belt", 1.0),
            ],
        )
        .unwrap();
    assert_eq!(
        start.worn,
        [("base:hat".to_owned(), 0), ("base:belt".to_owned(), 1)]
    );
    let order = nec_proto::item::saved_order(&start.inventory.items);
    let (hat, belt) = (order[0].id(), order[1].id());

    let mut manager = Transactions::new();
    let request = ItemTransaction {
        id: 1,
        state: TransactionState::Request,
        player: 1,
        entries: vec![TransactionEntry {
            item_id: hat,
            source: ContainerId::PlayerInventory { player: 1 },
            destination: crate_id(1),
        }],
        extra: None,
        direction: None,
        duration: None,
        offset: None,
    };
    let reply = manager.request(&mut world.inventory, 1, 0, request);
    assert_eq!(reply.state, TransactionState::Accept);
    let writes = world.store_writes();
    let done = manager.due(&mut world.inventory, reply.duration.unwrap() as u64);
    assert_eq!(done[0].reply.state, TransactionState::Done);
    assert_eq!(
        world.store_writes(),
        writes + 1,
        "the transfer and worn-index update commit together"
    );

    let mut world = world.restart();
    let restored = world.inventory.start_character(1, &[]).unwrap();
    assert!(restored.returning);
    assert_eq!(restored.worn, [("base:belt".to_owned(), 0)]);
    assert_eq!(world.player_ids(), [belt]);
    assert_eq!(world.crate_ids(1), [hat]);
}
