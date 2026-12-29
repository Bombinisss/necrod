use super::*;
use nec_persist::SqliteStore;
use nec_proto::{
    inventory::{self, ItemTransaction, TransactionEntry, TransactionState},
    item::ItemContainerData,
    map_object::ObjectBody,
};
use std::net::SocketAddr;
use std::path::Path;

const CAMP_SITE: At = (10_760, 9_423, 0);
const CAMP_ID: i32 = 201;
const PLAYER: ContainerId = ContainerId::PlayerInventory { player: 1 };

fn transfer(
    game: &mut Game,
    peer: SocketAddr,
    id: i8,
    source: &ContainerId,
    destination: &ContainerId,
    items: &[i32],
) -> u64 {
    let request = ItemTransaction {
        id,
        state: TransactionState::Request,
        player: 0,
        entries: items
            .iter()
            .map(|&item_id| TransactionEntry {
                item_id,
                source: source.clone(),
                destination: destination.clone(),
            })
            .collect(),
        extra: None,
        direction: None,
        duration: None,
        offset: None,
    };
    game.on_item_transaction(peer, 1, &request.encode());
    let reply = ItemTransaction::decode(&game.outbox.last().unwrap().payload).unwrap();
    assert_eq!(reply.state, TransactionState::Accept);
    game.now_ms() + reply.duration.unwrap() as u64 + 20
}

fn seed(game: &mut Game, name: &str, water: bool) -> i32 {
    let registry = game.inventory.catalog().lookup(name).unwrap();
    let id = game.inventory.allocate_container_id();
    let mut item = game.inventory.build_item(registry, id).unwrap();
    if water {
        item = FluidContainer::filled(1.5, "Pot", "Water", 1.0)
            .unwrap()
            .write_item(&item)
            .unwrap();
    }
    game.inventory.insert_item(&PLAYER, item).unwrap();
    id
}

fn action(game: &mut Game, operation: Operation) {
    game.finish_fire_action(
        1,
        Job {
            operation,
            duration: 0,
        },
    )
    .unwrap();
}

fn item(game: &mut Game, from: &ContainerId, id: i32) -> nec_proto::item::ItemRecord {
    game.inventory
        .items_in(from)
        .unwrap()
        .into_iter()
        .find(|item| item.id() == id)
        .unwrap()
}

fn assert_temperature(game: &Game, index: i16, temperature: f32, targets: &[Target]) {
    let observed: Vec<_> = game
        .outbox
        .iter()
        .filter(|packet| {
            packet.kind == PacketType::ObjectChange && packet.payload.get(17) == Some(&4)
        })
        .collect();
    assert_eq!(observed.len(), targets.len());
    for target in targets {
        let packet = observed
            .iter()
            .find(|packet| packet.target == *target)
            .unwrap();
        let mut reader = Reader::new(&packet.payload);
        assert_eq!(reader.u8().unwrap(), 0);
        for coordinate in [CAMP_SITE.0, CAMP_SITE.1, CAMP_SITE.2] {
            assert_eq!(reader.f32().unwrap(), coordinate as f32);
        }
        assert_eq!(reader.i32().unwrap(), i32::from(index));
        assert_eq!(reader.u8().unwrap(), 4);
        assert_eq!(reader.f32().unwrap(), temperature);
        reader.finish().unwrap();
    }
}

fn open_fixture(data: &nec_game::GameData, media: &Path, path: &Path) -> Game {
    let store = Box::new(SqliteStore::open(path).unwrap());
    let mut game = Game::new(data.inventory(store, 29));
    game.set_world(data.world.clone());
    game.load_topology(Some(media)).unwrap();
    game.load_fires("").unwrap();
    game.prepare_character(1, "campfire-tester", 0, &[], &[], &[])
        .unwrap();
    game.slots.insert(1, 0);
    game.positions.insert(1, (10_760.5, 9423.5, 0.0));
    game.positions.insert(2, (10_840.5, 9503.5, 0.0));
    game.positions.insert(3, (11_000.5, 9423.5, 0.0));
    game.sample_carried_food_clock();
    game
}

#[test]
fn map_campfire_import_is_idempotent_and_preserves_crafting_class_after_reload() {
    let media = nec_game::find_media_dir().unwrap();
    let path = std::env::temp_dir().join(format!("necrod-map-camp-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let load = || {
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        open_fixture(&data, &media, &path)
    };
    let mut game = load();
    let at = (10734, 9475, 0);
    let (wx, wy) = (at.0 / 8, at.1 / 8);
    let original = game.map.as_ref().unwrap().chunk(wx, wy).unwrap();
    let cursor = game.map_object_cursor();
    game.prepare_map_campfires(wx, wy, &original).unwrap();
    game.prepare_map_campfires(wx, wy, &original).unwrap();
    game.outbox.clear();
    game.send_new_campfires(1, cursor);
    let expected = table::object_message(3, CAMP_SYSTEM, at, &game.fires.campfires[&at].fields());
    assert_eq!(game.outbox.iter().filter(|packet| {
        packet.kind == PacketType::GlobalObjects && packet.target == Target::Player(1)
            && packet.payload == expected
    }).count(), 1);
    game.outbox.clear();
    game.send_new_campfires(1, game.map_object_cursor());
    assert!(game.outbox.is_empty());
    let mut camp = game.fires.campfires[&at].clone();
    assert_eq!(camp.fuel, 0.0);
    assert!(!camp.lit);
    assert_eq!(game.object_rows(at).len(), 1);
    camp.lit = true;
    camp.fuel = 30.0;
    game.commit_camp(at, Some(camp), &[]).unwrap();
    drop(game);
    let mut game = load();
    game.positions.insert(1, (10733.5, 9475.5, 0.0));
    game.prepare_map_campfires(wx, wy, &original).unwrap();
    let camp = game.fires.campfires[&at].clone();
    assert_eq!(camp.fuel, 30.0);
    assert!(game.live_flame_contact(at));
    assert_ne!(camp.flame.unwrap(), camp.id);
    assert!(!game.open_fire_near(1));
    assert_eq!(game.object_rows(at).len(), 2);
    assert!(matches!(game.object_rows(at)[0].body(None),
        ObjectBody::Custom { class: 0, special: false, .. }));
    action(&mut game, Operation::Remove(at));
    assert!(!game.live_flame_contact(at));
    assert!(game.object_rows(at).is_empty());
    let stone = game.inventory.catalog().lookup("Base.Stone2").unwrap();
    let items = game.inventory.items_in(&ContainerId::PlayerInventory { player: 1 }).unwrap();
    assert_eq!(items.iter().filter(|item| item.registry_id() == stone).count(), 3);
    drop(game);
    let mut game = load();
    game.prepare_map_campfires(wx, wy, &original).unwrap();
    assert!(game.object_rows(at).is_empty());
    assert!(!game.has_campfire_at(at));
    drop(game);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn constructed_campfire_migrates_cooks_and_drops_original_contents_after_restart() {
    let media = nec_game::find_media_dir().expect("campfire requires installed assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let path = std::env::temp_dir().join(format!("necrod-campfire-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let open = || open_fixture(&data, &media, &path);
    let at @ (x, y, z) = CAMP_SITE;
    let (wx, wy) = (x.div_euclid(8), y.div_euclid(8));
    let peer = "127.0.0.1:16261".parse().unwrap();
    let nearby = [Target::Player(1), Target::Player(2)];
    let mut game = open();
    let camp = Campfire {
        id: CAMP_ID,
        fuel: 0.0,
        lit: false,
        update: game.world_age,
        flame: None,
        flame_started: None,
    };
    let sprite = data.world.tiles().sprite_id("camping_01_6").unwrap();
    let legacy = Object {
        id: CAMP_ID,
        name: "Campfire".to_owned(),
        sprite,
        health: 1,
        max_health: 1,
        form: super::super::farming::object_body("Campfire", &camp.fields()),
    };
    game.commit_topology(
        at,
        vec![legacy],
        &[],
        vec![StoreWrite::put(
            storage(CAMP, at),
            serde_json::to_vec(&camp).unwrap(),
        )],
    )
    .unwrap();
    drop(game);

    let mut game = open();
    let index = game.site(at).unwrap().sprites.len() as i16;
    let cooker = ContainerId::ObjectContainer {
        x,
        y,
        z: z as i8,
        index,
        container_index: 0,
    };
    let invalid_slot = ContainerId::ObjectContainer {
        x,
        y,
        z: z as i8,
        index,
        container_index: 1,
    };
    assert_eq!(game.object_rows(at)[0].id, CAMP_ID);
    assert!(matches!(
        game.object_rows(at)[0].form,
        Form::Campfire { lit: false, .. }
    ));
    assert!(game.inventory.is_explored(&cooker).unwrap());
    assert!(game.inventory.open_container(&cooker).unwrap().is_empty());
    assert!(game.inventory.open_container(&invalid_slot).is_err());

    let egg = seed(&mut game, "Base.Egg", false);
    let bread = seed(&mut game, "Base.BreadSlices", false);
    let wet = seed(&mut game, "Base.Pot", true);
    let now = transfer(&mut game, peer, 1, &PLAYER, &cooker, &[egg, bread, wet]);
    game.tick_inventory_transfers(now);
    assert_eq!(game.inventory.items_in(&cooker).unwrap().len(), 3);
    game.advance_stoves(2.0);
    assert_eq!(game.item_heat(wet), 1.0);

    let mut now = now + 5_001;
    let mut step = |game: &mut Game, minute| {
        let updates = game
            .inventory
            .process_appliance_food_with_cooking(
                now,
                [(wx, wy)].into(),
                minute,
                &game.raw_food_heaters(),
            )
            .unwrap();
        now += 5_001;
        updates
    };
    step(&mut game, 1);
    assert!(item(&mut game, &cooker, egg)
        .food()
        .unwrap()
        .cooking_time
        .is_none());

    // Stock frame 2684. ToiletPaper omits UseDelta but still has 32 uses.
    let paper = seed(&mut game, "Base.ToiletPaper", false);
    let roll = item(&mut game, &PLAYER, paper);
    let edit = game.camping_add_fuel_edit(ItemRef(PLAYER, paper), roll).unwrap();
    game.outbox.clear();
    game.publish_fire_consumption(1, [edit]);
    let update = game.outbox.last().unwrap();
    assert_eq!(update.kind, PacketType::ItemStats);
    assert_eq!(&update.payload[11..15], &31_i32.to_be_bytes());
    assert_eq!(&update.payload[15..19], &(31.0_f32 / 32.0).to_be_bytes());

    let fuel = seed(&mut game, "Base.Twigs", false);
    let tinder = seed(&mut game, "Base.Tissue", false);
    let spare = seed(&mut game, "Base.Lighter", false);
    let lighter = seed(&mut game, "Base.Lighter", false);
    action(&mut game, Operation::Fuel(at, ItemRef(PLAYER, fuel)));
    game.outbox.clear();
    action(
        &mut game,
        Operation::LightLiterature(at, ItemRef(PLAYER, lighter), ItemRef(PLAYER, tinder)),
    );
    // Stock 42.23 frame 2852, normalizing the container and selected ID.
    let mut expected = PLAYER.encode();
    expected.extend(lighter.to_be_bytes());
    expected.extend([0, 0, 0, 10, 0, 0, 0, 31, 0x3f, 0x78, 0, 0, 0, 0x3f, 0x80, 0, 0, 0, 0]);
    let stats: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::ItemStats).collect();
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].target, Target::Player(1));
    assert_eq!(stats[0].payload, expected);
    assert!(!game.outbox.iter().any(|m| m.kind == PacketType::ReplaceInventoryItemInContainer));
    assert_eq!(item(&mut game, &PLAYER, spare).base_fields().unwrap().uses, Some(32));
    assert_eq!(item(&mut game, &PLAYER, lighter).base_fields().unwrap().uses, Some(31));
    assert!((game.fires.campfires[&at].fuel - 9.5).abs() < 1e-6);
    assert!(!game
        .inventory
        .items_in(&PLAYER)
        .unwrap()
        .iter()
        .any(|item| item.id() == tinder));
    assert_temperature(&game, index, 1.7, &nearby);
    game.advance_stoves(2.0);
    assert_eq!(game.item_heat(wet), 1.7);
    for _ in 0..5 {
        step(&mut game, 1);
    }
    assert_eq!(
        item(&mut game, &cooker, egg).food().unwrap().heat,
        Some(1.7)
    );

    let log = seed(&mut game, "Base.Log", false);
    game.set_sandbox(
        game.sandbox
            .clone()
            .overridden_by("MaximumFireFuelHours = 1,"),
    );
    let fuel = game.fires.campfires[&at].fuel;
    assert_eq!(
        game.finish_fire_action(
            1,
            Job {
                operation: Operation::Fuel(at, ItemRef(PLAYER, log)),
                duration: 0,
            }
        ),
        Err("fire fuel capacity exceeded"),
    );
    assert_eq!(game.fires.campfires[&at].fuel, fuel);
    assert_eq!(item(&mut game, &PLAYER, log).id(), log);
    game.set_sandbox(
        game.sandbox
            .clone()
            .overridden_by("MaximumFireFuelHours = 8,"),
    );
    game.outbox.clear();
    action(&mut game, Operation::Fuel(at, ItemRef(PLAYER, log)));
    assert_temperature(&game, index, 1.9, &nearby);
    game.advance_stoves(2.0);
    assert_eq!(game.item_heat(wet), 1.9);
    for minute in 2..=23 {
        step(&mut game, minute);
        if minute == 6 {
            assert!(item(&mut game, &cooker, egg).food().unwrap().cooked);
        }
    }
    let cooked = item(&mut game, &cooker, egg);
    assert!(cooked.food().unwrap().burnt);
    let items = game.inventory.items_in(&cooker).unwrap();
    let toast = game.inventory.catalog().lookup("Base.Toast").unwrap();
    let toast = items
        .iter()
        .find(|item| item.registry_id() == toast)
        .unwrap()
        .id();
    assert!(!items.iter().any(|item| item.id() == bread));
    drop(game);

    let mut game = open();
    let chunk = game.map.as_ref().unwrap().chunk(wx, wy).unwrap();
    let (_, _, body) = game
        .dynamic_chunk_objects(wx, wy, &chunk)
        .into_iter()
        .find(|(pos, _, _)| {
            pos.index == index as usize
                && i32::from(pos.x) == x.rem_euclid(8)
                && i32::from(pos.y) == y.rem_euclid(8)
                && pos.z == z
        })
        .unwrap();
    let ObjectBody::Custom {
        class: 18,
        special: true,
        header: 0x64,
        body,
    } = body
    else {
        panic!("constructed campfire must stream as a stock IsoThumpable");
    };
    let mut reader = Reader::new(&body);
    assert_eq!(reader.u8().unwrap(), 8);
    assert_eq!(reader.utf().unwrap(), "Campfire");
    assert_eq!(reader.i16().unwrap(), 2);
    assert_eq!(reader.u8().unwrap(), 1);
    let data = game.inventory.built_contents(CAMP_ID).unwrap().encode();
    let container = ItemContainerData::decode(reader.take(data.len()).unwrap()).unwrap();
    assert_eq!(container.capacity, 15);
    assert!(container.explored);
    assert_eq!(container.kind, "campfire");
    assert!(container.items.contains(&cooked));
    assert!(container.items.iter().any(|item| item.id() == toast));
    assert!(container.items.iter().any(|item| item.id() == wet));

    game.outbox.clear();
    game.on_chunk_object_state_request(
        peer,
        &inventory::encode_chunk_object_state_request(&[(wx as i16, wy as i16)]),
    );
    assert_temperature(&game, index, 1.9, &[Target::Peer(peer)]);
    step(&mut game, 24);
    assert!(item(&mut game, &cooker, egg).food().unwrap().burnt);
    let mut camp = game.fires.campfires[&at].clone();
    camp.fuel = 180.0;
    game.outbox.clear();
    game.commit_camp(at, Some(camp), &[]).unwrap();
    assert_temperature(&game, index, 1.7, &nearby);
    game.outbox.clear();
    action(&mut game, Operation::Stop(at));
    assert_temperature(&game, index, 0.0, &nearby);

    let now = transfer(&mut game, peer, 2, &cooker, &PLAYER, &[toast]);
    game.tick_inventory_transfers(now);
    assert_eq!(item(&mut game, &PLAYER, toast).id(), toast);
    let pending = transfer(&mut game, peer, 3, &cooker, &PLAYER, &[egg]);
    game.outbox.clear();
    action(&mut game, Operation::Remove(at));
    game.tick_inventory_transfers(pending);
    assert!(game.outbox.iter().any(|message| {
        message.kind == PacketType::ItemTransaction && message.payload == [3, 0]
    }));
    assert!(game.inventory.items_in(&cooker).is_err());
    assert!(game
        .inventory
        .store()
        .get(&Key::Meta(format!("m8:built-container:{CAMP_ID}")))
        .is_none());
    let drops = game.inventory.floor_items_at(at);
    assert_eq!(drops.len(), 2);
    assert!(drops
        .iter()
        .any(|item| item.record.id() == egg && item.record.food().unwrap().burnt));
    assert!(drops.iter().any(|item| item.record.id() == wet));
    drop(game);

    let game = open();
    assert!(!game.has_campfire_at(at));
    assert_eq!(game.inventory.floor_items_at(at), drops);
    drop(game);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn sealed_jars_preserve_shelf_life_and_item_identity_through_transfer_and_restart() {
    let media = nec_game::find_media_dir().expect("sealed jars require installed assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let path = std::env::temp_dir().join(format!("necrod-preserve-jars-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let open = || open_fixture(&data, &media, &path);
    let mut game = open();
    game.world_age = 24.0;
    game.sample_carried_food_clock();
    let at @ (x, y, z) = CAMP_SITE;
    game.build_campfire(1, at, Vec::new()).unwrap();
    let mut camp = game.fires.campfires[&at].clone();
    camp.lit = true;
    camp.fuel = 360.0;
    game.commit_camp(at, Some(camp), &[]).unwrap();
    let index = game.site(at).unwrap().sprites.len() as i16;
    let cooker = ContainerId::ObjectContainer {
        x,
        y,
        z: z as i8,
        index,
        container_index: 0,
    };

    let mut jars = Vec::new();
    for (name, shelf_life) in [
        ("Base.CannedBellPepper", None), // An older Necrod row omitted the script threshold.
        ("Base.CannedBroccoli", Some(90)),
        ("Base.CannedCabbage", Some(60)),
        ("Base.CannedCarrots", Some(60)),
        ("Base.CannedEggplant", Some(60)),
        ("Base.CannedLeek", Some(60)),
        ("Base.CannedPotato", Some(60)),
        ("Base.CannedRedRadish", Some(60)),
        ("Base.CannedTomato", Some(60)),
        ("Base.CannedRoe", Some(60)),
    ] {
        let registry = game.inventory.catalog().lookup(name).unwrap();
        let id = game.inventory.allocate_container_id();
        let raw = game.inventory.build_item(registry, id).unwrap();
        let mut food = raw.food().unwrap();
        assert_eq!(
            (food.off_age, food.off_age_max),
            (Some(30), Some(60)),
            "{name}"
        );
        food.off_age_max = shelf_life;
        if shelf_life.is_none() {
            food.off_age = None;
        }
        food.age = 4.25;
        food.heat = Some(1.9);
        food.cooking_time = Some(59.0);
        food.nutrition = Some([175.0, 10.0, 5.0, 8.0]);
        let mut mod_data = raw.mod_data().unwrap_or_default();
        mod_data.insert_num("LidCondition", 6.0);
        mod_data.insert_str("Batch", "garden");
        let jar = raw
            .with_food(&food)
            .unwrap()
            .with_mod_data(&mod_data)
            .unwrap()
            .with_custom_name(Some("Garden harvest"))
            .unwrap();
        game.inventory.insert_item(&PLAYER, jar.clone()).unwrap();
        jars.push((jar, shelf_life.unwrap_or(60)));
    }

    let ids: Vec<_> = jars.iter().map(|(jar, _)| jar.id()).collect();
    let peer = "127.0.0.1:16261".parse().unwrap();
    let now = transfer(&mut game, peer, 1, &PLAYER, &cooker, &ids);
    game.tick_inventory_transfers(now);
    let step = |game: &mut Game, hour, minute| {
        game.world_age = hour;
        game.sample_carried_food_clock();
        let heaters = game.raw_food_heaters();
        game.inventory
            .process_appliance_food_with_cooking(
                now + minute as u64 * 5_001,
                [(x.div_euclid(8), y.div_euclid(8))].into(),
                minute,
                &heaters,
            )
            .unwrap()
    };
    let cooked = step(&mut game, 30.0, 1);
    assert_eq!(cooked.cooking_stats.len(), jars.len());
    assert!(cooked.notices.is_empty());
    assert!(cooked
        .cooking_stats
        .iter()
        .all(|(container, _)| container == &cooker));
    for (raw, shelf_life) in &jars {
        let jar = item(&mut game, &cooker, raw.id());
        let food = jar.food().unwrap();
        assert!(food.cooked);
        assert_eq!((food.off_age, food.off_age_max), (Some(730), Some(1560)));
        assert_eq!(food.age, 1560.0 * (4.5 / *shelf_life as f32));
        assert_eq!(food.nutrition, raw.food().unwrap().nutrition);
        assert_eq!(jar, raw.with_food(&food).unwrap());
    }
    // The following sampled minute uses ordinary aging and leaves the new shelf life intact.
    step(&mut game, 54.0, 2);
    for (raw, shelf_life) in &jars {
        let food = item(&mut game, &cooker, raw.id()).food().unwrap();
        assert_eq!(food.age, 1560.0 * (4.5 / *shelf_life as f32) + 1.0);
    }

    let now = transfer(&mut game, peer, 2, &cooker, &PLAYER, &ids);
    game.outbox.clear();
    game.tick_inventory_transfers(now);
    let saved: Vec<_> = ids.iter().map(|&id| item(&mut game, &PLAYER, id)).collect();
    let target = PLAYER.encode();
    for jar in &saved {
        assert!(
            game.outbox.iter().any(|message| {
                message.kind == PacketType::AddInventoryItemToContainer
                    && message.payload.starts_with(&target)
                    && message
                        .payload
                        .windows(jar.as_bytes().len())
                        .any(|bytes| bytes == jar.as_bytes())
            }),
            "transfer did not send the full saved record for {}",
            jar.id()
        );
    }
    drop(game);

    let mut reopened = open();
    for jar in saved {
        assert_eq!(item(&mut reopened, &PLAYER, jar.id()), jar);
    }
    assert!(reopened.inventory.items_in(&cooker).unwrap().is_empty());
    drop(reopened);
    std::fs::remove_file(path).unwrap();
}
