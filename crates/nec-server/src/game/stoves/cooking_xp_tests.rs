use super::*;
use nec_game::fixtures::store_with_failure_injection;
use nec_game::GameData;
use nec_proto::{
    health::SavedProfile,
    inventory::{ItemTransaction, TransactionEntry, TransactionState},
};
use std::path::Path;

#[test]
fn map_food_is_private_until_the_writer_finishes_while_motion_relays() {
    use nec_persist::SqliteStore;
    use nec_proto::zombie::{ZombiePacket, ZombieSimulation};
    let path = std::env::temp_dir().join(format!("necrod-chill-{}.db", std::process::id()));
    assert!(!path.exists());
    let data = GameData::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets"), "Muldraugh, KY").unwrap();
    let open = || Game::new(data.inventory(Box::new(SqliteStore::open_writer_fixture(&path).unwrap()), 105));
    let mut game = open();
    for (id, name, x) in [(1, "Alice", 10.5), (2, "Bob", 30.5)] {
        let desc = nec_proto::default_survivor_desc(name, "");
        game.prepare_character(id, name, 0, &[], &desc, &[]).unwrap();
        game.player_ready(id, (x, 10.5, 0.0));
    }
    let mut zombie = ZombiePacket::new(7, 11.0, 10.5);
    zombie.health = 1500;
    game.zombies.insert(zombie.clone());
    game.tick();
    assert_eq!(game.zombies.owner_of(7), Some(1));
    let (x, y) = (10748_i32, 9410_i32);
    let sprite = data.world.square(x, y, 0).unwrap().sprites[2];
    assert!(data.world.tiles().containers_of(sprite).unwrap().freezer);
    let fridge = ContainerId::ObjectContainer { x, y, z: 0, index: 2, container_index: 1 };
    game.inventory.set_food_clock(2.0, 3);
    let registry = game.inventory.catalog().lookup("Base.Apple").unwrap();
    let id = game.inventory.allocate_container_id();
    let apple = game.inventory.build_item(registry, id).unwrap();
    let mut food = apple.food().unwrap();
    food.heat = Some(1.0);
    game.inventory.insert_item(&fridge, apple.with_food(&food).unwrap()).unwrap();
    let read = |g: &mut Game| g.inventory.items_in(&fridge).unwrap().into_iter()
        .find(|item| item.id() == id).unwrap().food().unwrap();
    let before = read(&mut game);
    let pass = |g: &mut Game, now| {
        g.inventory.set_food_clock(2.1, 3);
        assert!(g.process_cooking_pass(now, [(x / 8, y / 8)].into(), 6, &HashMap::new()).unwrap().is_empty());
        assert!(g.pending_appliances.is_some());
    };
    let mut db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER reject_refresh BEFORE UPDATE ON containers
        BEGIN SELECT RAISE(ABORT, 'test rollback'); END;").unwrap();
    pass(&mut game, 5001);
    game.resolve_appliances(true);
    assert_eq!(read(&mut game), before);
    db.execute_batch("DROP TRIGGER reject_refresh").unwrap();
    // The fixture writer reports the rollback before it signals queue completion.
    // Start the next admission check with the previous pass fully drained.
    game.inventory.store_mut().flush().unwrap();
    // Hold the writer after the periodic scheduling check. A busy probe
    // alone cannot protect the network loop from this race.
    assert!(game.inventory.appliance_pass_due(10002));
    let lock = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    pass(&mut game, 10002);
    game.outbox.clear();
    game.advance_received_clock();
    assert_eq!(read(&mut game), before);
    // Stock sends these in front of movement while a zombie is thumping.
    // Keep the real noise handler and the following relays on the same path.
    for (radius, stress) in [(40_i32, 7.0_f32), (20, 15.0)] {
        let mut noise: Vec<_> = [11, 10, 0, radius, radius].into_iter()
            .flat_map(i32::to_be_bytes).collect();
        noise.push(1);
        noise.extend(4.0_f32.to_be_bytes());
        noise.extend(stress.to_be_bytes());
        noise.extend([1, 0, 0, 1, 0, 7, 2]);
        game.before_game_packet(1, PacketType::WorldSoundPacket, &noise);
        game.on_sound_packet(1, PacketType::WorldSoundPacket, &noise);
    }
    let mut route = [0; 21];
    route[4] = 4;
    game.before_game_packet(1, PacketType::SyncRadioData, &route);
    assert!(game.write_pending());
    let mut motion = [0; 34];
    motion[3..7].copy_from_slice(&10.7f32.to_be_bytes());
    motion[7..11].copy_from_slice(&10.5f32.to_be_bytes());
    let kind = PacketType::PlayerUpdateReliable;
    game.before_game_packet(1, kind, &motion);
    game.on_player_motion(kind, 1, &motion);
    assert!(game.outbox.iter().any(|p| p.kind == kind && p.target == Target::Player(2)));
    zombie.x = 11.5;
    let update = ZombieSimulation(vec![zombie]).encode();
    let kind = PacketType::ZombieSimulationUnreliable;
    game.before_game_packet(1, kind, &update);
    game.on_zombie_packet(kind, 1, &update);
    assert!(game.outbox.iter().any(|p| p.kind == PacketType::ZombieSynchronizationUnreliable
        && p.target == Target::Player(2)));
    assert!(game.write_pending());
    lock.rollback().unwrap();
    drop(db);
    game.before_game_packet(1, PacketType::ItemStats, &[]);
    assert!(!game.write_pending());
    let after = read(&mut game);
    assert_ne!(after, before);
    drop(game);
    let mut restored = open();
    assert_eq!(read(&mut restored), after);
    drop(restored);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn periodic_cooking_yields_to_a_snapshot_then_reopens_with_one_award() {
    use nec_persist::{Key, SqliteStore, StoreWrite};
    let path = std::env::temp_dir().join(format!("necrod-cooking-{}.db", std::process::id()));
    assert!(!path.exists());
    let data = GameData::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets"), "Muldraugh, KY").unwrap();
    let open = || {
        let store = SqliteStore::open_writer_fixture(&path).unwrap();
        let mut game = Game::new(data.inventory(Box::new(store), 105));
        game.set_world(data.world.clone());
        game.world_age = 24.0;
        game.inventory.set_food_clock(24.0, 3);
        game
    };
    let mut game = open();
    let key @ (x, y, z, index) = (10_639_i32, 10_266_i32, 0, 1);
    game.prepare_character(1, "Alice", 0, &[], &[], &[]).unwrap();
    game.positions.insert(1, (x as f32 + 0.5, y as f32 + 0.5, 0.0));
    game.finish_stove_toggle(1, key).unwrap();
    game.stoves.stoves.get_mut(&key).unwrap().current = 200.0;
    let oven = ContainerId::ObjectContainer { x, y, z: z as i8, index, container_index: 0 };
    let registry = game.inventory.catalog().lookup("Base.Egg").unwrap();
    let id = game.inventory.allocate_container_id();
    let item = game.inventory.build_item(registry, id).unwrap();
    let mut food = item.food().unwrap();
    food.chef = Some("Alice".to_owned());
    food.heat = Some(3.0);
    food.cooking_time = game.inventory.catalog().info(registry).unwrap().script.food.minutes_to_cook;
    game.inventory.insert_item(&oven, item.with_food(&food).unwrap()).unwrap();
    let profile = game.profile_write(1, &game.bodies[&1]).unwrap();
    let saved = profile.key.clone();
    game.inventory.store_mut().commit(&[profile]).unwrap();
    game.outbox.clear();

    let mut other = rusqlite::Connection::open(&path).unwrap();
    let lock = other.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    assert!(!game.inventory.appliance_pass_due(5001));
    let age = Key::Meta("m6:world_age_hours".into());
    let snapshot = StoreWrite::put(age.clone(), 24f64.to_be_bytes().to_vec());
    game.inventory.store_mut().schedule_snapshot(vec![snapshot]).unwrap();
    assert!(game.inventory.store().snapshots_pending());
    assert!(!game.inventory.appliance_pass_due(5100));
    assert!(!game.inventory.appliance_pass_due(5501));
    assert!(!game.inventory.items_in(&oven).unwrap()[0].food().unwrap().cooked);
    assert!(game.outbox.is_empty());
    lock.rollback().unwrap();
    assert!(game.inventory.store().get(&age).is_some());
    assert!(game.inventory.appliance_pass_due(5502));
    let heaters = game.raw_food_heaters();
    game.process_cooking_pass(5502, [(x.div_euclid(8), y.div_euclid(8))].into(), 1, &heaters).unwrap();
    assert!(!game.inventory.appliance_pass_due(10502));
    assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::PlayerXp).count(), 1);
    let lock = other.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let snapshot = StoreWrite::put(Key::Meta("zombie:ordinary:1".into()), vec![1]);
    game.inventory.store_mut().schedule_snapshot(vec![snapshot]).unwrap();
    assert!(game.inventory.store().snapshots_pending());
    assert!(!game.inventory.appliance_pass_due(11002));
    assert!(game.inventory.appliance_pass_due(11003));
    lock.rollback().unwrap();
    drop(other);
    drop(game);

    let mut game = open();
    let items = game.inventory.items_in(&oven).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id(), id);
    assert!(items[0].food().unwrap().cooked);
    let profile = SavedProfile::decode(&game.inventory.store().get(&saved).unwrap()).unwrap();
    assert_eq!(profile.condition.other_skill_xp["Cooking"], 2.5);
    drop(game);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn attributed_cooking_awards_and_saves_live_profile_with_the_food() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
    let (store, fail_next) =
        store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 105));
    game.set_world(data.world.clone());
    game.world_age = 24.0;
    game.prepare_character(1, "Alice", 0, &[], &[], &[])
        .unwrap();
    game.prepare_character(2, "Bob", 0, &[], &[], &[]).unwrap();
    let key @ (x, y, z, index) = (10_639_i32, 10_266_i32, 0, 1);
    game.positions
        .insert(1, (x as f32 + 0.5, y as f32 + 0.5, 0.0));
    game.positions
        .insert(2, (x as f32 + 1.5, y as f32 + 0.5, 0.0));
    game.dead.insert(2);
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
    let seed = |game: &mut Game, container: &ContainerId, name, chef: Option<&str>, age| {
        let registry = game.inventory.catalog().lookup(name).unwrap();
        let id = game.inventory.allocate_container_id();
        let item = game.inventory.build_item(registry, id).unwrap();
        let mut food = item.food().unwrap();
        assert!(food.is_cookable && !food.cooked, "{name}");
        let script = &game.inventory.catalog().info(registry).unwrap().script;
        food.chef = chef.map(str::to_owned);
        food.age = age;
        food.heat = Some(3.0);
        food.cooking_time = Some(script.food.minutes_to_cook.unwrap_or(60.0));
        game.inventory
            .insert_item(container, item.with_food(&food).unwrap())
            .unwrap();
        id
    };

    let egg = seed(&mut game, &player, "Base.Egg", Some("Bob"), 0.5);
    let peer = "127.0.0.1:16261".parse().unwrap();
    let request = ItemTransaction {
        id: 1,
        state: TransactionState::Request,
        player: 0,
        entries: vec![TransactionEntry {
            item_id: egg,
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
    let now = game.now_ms() + accept.duration.unwrap() as u64 + 20;
    game.tick_inventory_transfers(now);
    let done = ItemTransaction::decode(&game.outbox.last().unwrap().payload).unwrap();
    assert_eq!(done.state, TransactionState::Done);
    let egg_record = game.inventory.items_in(&oven).unwrap().pop().unwrap();
    assert_eq!(egg_record.id(), egg);
    assert_eq!(egg_record.food().unwrap().chef.as_deref(), Some("Alice"));

    let rice = seed(&mut game, &oven, "Base.WaterPotRice", Some("aLiCe"), 8.0);
    let cricket = seed(&mut game, &oven, "Base.Cricket", Some("Alice"), 0.1);
    let bread = seed(&mut game, &oven, "Base.BreadSlices", Some("Alice"), 0.1);
    let rotten_egg = seed(&mut game, &oven, "Base.Egg", Some("Alice"), 21.0);
    let dead_chef = seed(&mut game, &oven, "Base.Egg", Some("Bob"), 0.5);
    let offline_chef = seed(&mut game, &oven, "Base.Egg", Some("Carol"), 0.5);
    let anonymous = seed(&mut game, &oven, "Base.Egg", None, 0.5);
    let settings = game
        .sandbox
        .clone()
        .overridden_by("DaysForRottenFoodRemoval = 1,");
    game.inventory
        .save_food_storage_settings(&settings, Vec::new())
        .unwrap();
    let apple = game.inventory.allocate_container_id();
    let registry = game.inventory.catalog().lookup("Base.Apple").unwrap();
    let item = game.inventory.build_item(registry, apple).unwrap();
    let mut food = item.food().unwrap();
    food.age = 100.0;
    game.inventory
        .insert_item(&player, item.with_food(&food).unwrap())
        .unwrap();
    game.hands.insert(1, (apple, -1));

    let before = game.inventory.items_in(&oven).unwrap();
    let save = game.profile_write(1, &game.bodies[&1]).unwrap();
    let profile = save.key.clone();
    let saved_before = save.value.clone();
    game.inventory.store_mut().commit(&[save]).unwrap();
    let sample = |game: &mut Game, minute: i32| {
        let heaters = game.raw_food_heaters();
        assert_eq!(heaters[&key].temperature, 3.0);
        game.process_cooking_pass(
            now + minute as u64 * 6_000,
            [(x.div_euclid(8), y.div_euclid(8))].into(),
            minute,
            &heaters,
        )
    };
    let cooking = |game: &Game, actor| {
        game.bodies[&actor]
            .condition
            .other_skill_xp
            .get("Cooking")
            .copied()
            .unwrap_or_default()
    };

    game.outbox.clear();
    fail_next();
    assert!(sample(&mut game, 1).is_err());
    assert_eq!(game.inventory.items_in(&oven).unwrap(), before);
    assert!(game
        .inventory
        .items_in(&player)
        .unwrap()
        .iter()
        .any(|item| item.id() == apple));
    assert_eq!(game.inventory.store().get(&profile), saved_before);
    assert_eq!(cooking(&game, 1), 0.0);
    assert!(game.outbox.is_empty());

    sample(&mut game, 1).unwrap();
    let items = game.inventory.items_in(&oven).unwrap();
    let food = |id| {
        items
            .iter()
            .find(|item| item.id() == id)
            .unwrap()
            .food()
            .unwrap()
    };
    for id in [
        egg,
        rice,
        cricket,
        rotten_egg,
        dead_chef,
        offline_chef,
        anonymous,
    ] {
        assert!(food(id).cooked, "{id}");
    }
    assert_eq!(food(rice).age, 0.0);
    assert!(!items.iter().any(|item| item.id() == bread));
    let toast = game.inventory.catalog().lookup("Base.Toast").unwrap();
    assert!(items.iter().any(|item| item.registry_id() == toast));
    // The attributed egg and the rice that becomes fresh each award 10 base XP at the 25% rate.
    assert_eq!(cooking(&game, 1), 5.0);
    assert_eq!(cooking(&game, 2), 0.0);
    let committed = game.inventory.store().get(&profile).unwrap();
    let saved = SavedProfile::decode(&committed).unwrap();
    assert_eq!(saved.condition.other_skill_xp["Cooking"], 5.0);
    assert_eq!(saved.hands, (-1, -1));
    assert!(game.inventory.items_in(&player).unwrap().is_empty());
    let mut xp_packets = game.outbox.iter()
        .filter(|packet| packet.kind == PacketType::PlayerXp);
    let xp = xp_packets.next().unwrap();
    assert_eq!(xp.target, Target::Player(1));
    assert_eq!(xp.payload, saved.condition.player_xp(1));
    assert!(xp_packets.next().is_none());

    game.outbox.clear();
    sample(&mut game, 2).unwrap();
    assert_eq!(cooking(&game, 1), 5.0);
    assert_eq!(game.inventory.store().get(&profile), Some(committed));
    assert!(game.outbox.iter()
        .all(|packet| packet.kind != PacketType::PlayerXp));
}
