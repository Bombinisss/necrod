use super::*;
use nec_game::{fixtures::store_with_failure_injection, GameData};
use nec_persist::{Key as StoreKey, SqliteStore};
use nec_proto::{
    animal::{AnimalAllele, AnimalGene},
    classes::Fertilized,
    inventory::{ItemTransaction, TransactionEntry, TransactionState},
    Reader,
};
use std::path::Path;

const FERTILIZED_FLAG: i32 = 1 << 25;
const COOKED_FLAG: i32 = 1 << 2;

fn food_stats(game: &Game, oven: &ContainerId, id: i32) -> (f32, i32) {
    let packet = game
        .outbox
        .iter()
        .find(|packet| packet.kind == PacketType::ItemStats)
        .unwrap();
    assert_eq!(packet.target, Target::Player(1));
    let prefix = oven.encode();
    assert!(packet.payload.starts_with(&prefix));
    let mut read = Reader::new(&packet.payload[prefix.len()..]);
    assert_eq!(read.i32().unwrap(), id);
    read.i32().unwrap(); // condition
    read.i32().unwrap(); // uses
    read.f32().unwrap(); // drainable usedDelta
    assert!(!read.bool().unwrap()); // fluid
    let heat = read.f32().unwrap();
    assert!(read.bool().unwrap()); // Food
    (heat, read.i32().unwrap())
}

#[test]
fn fertile_egg_loses_fertility_at_cooking_heat_even_in_the_same_minute() {
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = GameData::load(&media, "Muldraugh, KY").unwrap();
    let save = std::env::temp_dir().join(format!("necrod-cooking-egg-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&save);
    let (store, fail_next) =
        store_with_failure_injection(Box::new(SqliteStore::open(&save).unwrap()));
    let mut game = Game::new(data.inventory(store, 105));
    game.set_world(data.world.clone());
    game.world_age = 24.0;
    game.sample_carried_food_clock();
    game.prepare_character(1, "Cook", 0, &[], &[], &[]).unwrap();
    let key @ (x, y, z, index) = (10_639_i32, 10_266_i32, 0, 1);
    game.positions
        .insert(1, (x as f32 - 0.5, y as f32 + 0.5, 0.0));
    game.finish_stove_toggle(1, key).unwrap();
    game.stoves.stoves.get_mut(&key).unwrap().current = 200.0;
    let player = ContainerId::PlayerInventory { player: 1 };
    let oven = ContainerId::ObjectContainer {
        x,
        y,
        z: z as i8,
        index,
        container_index: 0,
    };

    let id = game.inventory.allocate_container_id();
    let registry = game.inventory.catalog().lookup("Base.Egg").unwrap();
    let egg = game
        .inventory
        .build_item(registry, id)
        .unwrap()
        .with_custom_name(Some("Rhode Island egg"))
        .unwrap();
    let mut fields = egg.mod_data().unwrap_or_default();
    fields.insert_str("Batch", "nursery");
    let egg = egg.with_mod_data(&fields).unwrap();
    let mut food = egg.food().unwrap();
    assert!(food.is_cookable);
    let egg_script = &game.inventory.catalog().info(registry).unwrap().script;
    assert_eq!(
        (
            egg_script.food.minutes_to_cook,
            egg_script.food.minutes_to_burn
        ),
        (Some(4.0), Some(20.0))
    );
    let allele = |value, dominant| AnimalAllele {
        used: false,
        name: "fertility".into(),
        value,
        ratio: 0.0,
        dominant,
        disorder: String::new(),
    };
    let fertility = Fertilized {
        time_to_hatch: 504,
        fertilized_time: 12,
        animal_hatch: "chick".into(),
        animal_hatch_breed: "rhodeisland".into(),
        genome: vec![AnimalGene {
            id: 675,
            name: "fertility".into(),
            alleles: [allele(0.8, true), allele(0.93, false)],
        }],
        mother_id: 991,
    };
    food.fertilized = Some(fertility.clone());
    food.age = 1.0;
    food.last_aged = 17.0; // A saved timestamp without any proof of where the egg was held.
    food.last_cook_minute = Some(17);
    food.cooking_time = Some(1.0);
    game.inventory
        .insert_item(&player, egg.with_food(&food).unwrap())
        .unwrap();
    let peer = "127.0.0.1:16261".parse().unwrap();
    let request = ItemTransaction {
        id: 1,
        state: TransactionState::Request,
        player: 0,
        entries: vec![TransactionEntry {
            item_id: id,
            source: player.clone(),
            destination: oven.clone(),
        }],
        extra: None,
        direction: None,
        duration: None,
        offset: None,
    };
    game.on_item_transaction(peer, 1, &request.encode());
    let accept = ItemTransaction::decode(&game.outbox.last().unwrap().payload).unwrap();
    assert_eq!(accept.state, TransactionState::Accept);
    let now = game.now_ms() + u64::try_from(accept.duration.unwrap()).unwrap() + 20;
    game.tick_inventory_transfers(now);
    let done = ItemTransaction::decode(&game.outbox.last().unwrap().payload).unwrap();
    assert_eq!(done.state, TransactionState::Done);
    let read = |game: &mut Game| {
        let item = game.inventory.items_in(&oven).unwrap().pop().unwrap();
        assert_eq!(item.id(), id);
        assert_eq!(item.mod_data(), Some(fields.clone()));
        assert_eq!(
            item.item_stats_fields().unwrap().name.as_deref(),
            Some("Rhode Island egg")
        );
        let food = item.food().unwrap();
        assert_eq!(food.chef.as_deref(), Some("Cook"));
        food
    };
    let sample = |game: &mut Game, step, minute| {
        game.outbox.clear();
        let heaters = game.raw_food_heaters();
        assert_eq!(heaters[&key].temperature, 3.0);
        game.process_cooking_pass(
            now + step,
            [(x.div_euclid(8), y.div_euclid(8))].into(),
            minute,
            &heaters,
        )
    };
    let xp = |game: &Game| {
        game.bodies[&1]
            .condition
            .other_skill_xp
            .get("Cooking")
            .copied()
            .unwrap_or_default()
    };
    let clock = |game: &mut Game, hour| {
        game.world_age = hour;
        game.sample_carried_food_clock();
    };
    assert_eq!(game.sandbox.food_rot_speed, 3);
    let aged = |age: f32, from: f32, to: f32| (f64::from(age) + f64::from(to - from) / 24.0) as f32;
    let marker = StoreKey::Meta(format!("m6:carried_food:{id}"));
    let proof = game.inventory.store().get(&marker).unwrap();
    let placed = read(&mut game);
    assert_eq!((placed.age, placed.last_aged), (1.0, 24.0));

    sample(&mut game, 0, 17).unwrap();
    assert_eq!(read(&mut game).fertilized.as_ref(), Some(&fertility));
    clock(&mut game, 24.125);
    sample(&mut game, 6_000, 17).unwrap();
    let warm = read(&mut game);
    assert!((1.0..1.6).contains(&warm.heat.unwrap()));
    assert_eq!(warm.fertilized.as_ref(), Some(&fertility));
    assert_eq!(
        (warm.age, warm.last_aged),
        (aged(1.0, 24.0, 24.125), 24.125)
    );
    let (heat, flags) = food_stats(&game, &oven, id);
    assert_eq!(Some(heat), warm.heat);
    assert_ne!(flags & FERTILIZED_FLAG, 0);
    assert_eq!(flags & COOKED_FLAG, 0);
    clock(&mut game, 24.1875);
    game.advance_stoves(0.25);
    game.inventory.open_container(&oven).unwrap();
    let before_crossing = read(&mut game);
    assert_eq!(before_crossing.fertilized.as_ref(), Some(&fertility));
    assert_eq!(game.inventory.store().get(&marker), Some(proof.clone()));

    clock(&mut game, 24.25);
    fail_next();
    assert!(sample(&mut game, 12_000, 17).is_err());
    assert_eq!(read(&mut game), before_crossing);
    assert!(game.outbox.is_empty());
    assert_eq!(game.inventory.store().get(&marker), Some(proof.clone()));
    sample(&mut game, 12_000, 17).unwrap();
    let hot = read(&mut game);
    assert!(hot.heat.unwrap() > 1.6);
    assert!(hot.fertilized.is_none());
    assert_eq!(hot.cooking_time, Some(1.0));
    assert_eq!(hot.last_cook_minute, Some(17));
    assert_eq!(
        hot.age,
        aged(before_crossing.age, before_crossing.last_aged, 24.25)
    );
    assert!(hot.age > warm.age);
    assert_eq!(hot.last_aged, 24.25);
    assert_eq!(game.inventory.store().get(&marker), Some(proof));
    assert_eq!(
        food_stats(&game, &oven, id).1 & (FERTILIZED_FLAG | COOKED_FLAG),
        0
    );
    assert_eq!(xp(&game), 0.0);

    sample(&mut game, 18_000, 18).unwrap();
    assert!(!read(&mut game).cooked);
    assert_eq!(xp(&game), 0.0);
    sample(&mut game, 24_000, 19).unwrap();
    let cooked = read(&mut game);
    assert!(cooked.cooked && !cooked.burnt);
    assert!(cooked.fertilized.is_none());
    assert_eq!(cooked.last_cook_minute, Some(19));
    assert_eq!(
        food_stats(&game, &oven, id).1 & (FERTILIZED_FLAG | COOKED_FLAG),
        COOKED_FLAG
    );
    assert_eq!(xp(&game), 2.5);
    sample(&mut game, 30_000, 19).unwrap();
    assert_eq!(read(&mut game), cooked);
    assert_eq!(xp(&game), 2.5);
    drop(game);

    let mut reopened = Game::new(data.inventory(Box::new(SqliteStore::open(&save).unwrap()), 106));
    assert_eq!(read(&mut reopened), cooked);
    drop(reopened);
    std::fs::remove_file(&save).unwrap();
}
