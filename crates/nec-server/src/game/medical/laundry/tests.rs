use super::*;
use nec_game::fixtures::store_with_failure_injection;
use nec_persist::MemoryStore;
use nec_proto::{inventory::TransactionState, timed_action::NetTimedAction, PacketType};

const ACTOR: i16 = 1;
const SINK: ObjectRef = ObjectRef {
    index: 2,
    x: 10753,
    y: 9410,
    z: 0,
};
const ROOT: ContainerId = ContainerId::PlayerInventory { player: ACTOR };

fn game() -> (Game, impl Fn()) {
    let assets = nec_game::find_media_dir().expect("installed stock assets");
    let data = nec_game::GameData::load(&assets, "Muldraugh, KY").expect("installed stock map");
    let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 42));
    game.set_world(data.world.clone());
    game.set_sandbox(nec_game::population::Sandbox::parse(
        "WaterShutModifier = 1,",
    ));
    game.world_age = 24.0;
    let descriptor = nec_proto::default_survivor_desc("Laundry", "Fixture");
    game.prepare_character(ACTOR, "laundry", 0, &[], &descriptor, &[])
        .unwrap();
    game.player_ready(ACTOR, (10752.5, 9410.5, 0.0));
    (game, fail_next)
}

#[test]
fn clean_blood_rechecks_supplies_and_commits_marks_with_the_selected_fluid() {
    let (mut game, fail) = game();
    let at = (10741, 9405, 0);
    game.positions.insert(ACTOR, (10741.5, 9405.5, 0.0));
    game.sandbox.blood_level = 3;
    game.save_vehicle_wall_marks([10741.5, 9405.5, 0.0], 149);
    let chunk = (at.0 / 8, at.1 / 8);
    let walls = game.wall_marks(chunk.0, chunk.1);
    assert!(!walls.is_empty());
    let cleaner = ItemRef { container: ROOT, id: 501 };
    let job = Job { kind: Kind::CleanSurface(at, cleaner, SurfaceMark::Grime), duration: 3000 };
    let bottle = stock_item(&game, "Base.Bleach", 501);
    game.inventory.insert_item(&ROOT, bottle.clone()).unwrap();
    assert!(matches!(game.finish_laundry_action(ACTOR, &job), Err(Reject::NotInSource)));
    let cloth = stock_item(&game, "Base.DishCloth", 502);
    game.inventory.insert_item(&ROOT, cloth).unwrap();
    game.outbox.clear();
    fail();
    assert!(matches!(game.finish_laundry_action(ACTOR, &job), Err(Reject::Storage(_))));
    assert_eq!(record(&mut game, 501), bottle);
    assert_eq!(game.wall_marks(chunk.0, chunk.1), walls);
    assert!(game.outbox.is_empty());
    game.finish_laundry_action(ACTOR, &job).unwrap();
    let changed = record(&mut game, 501);
    assert!((game.inventory_fluid(&changed).unwrap().amount() - 0.75001).abs() < 0.00001);
    let mut expected = walls;
    expected.retain(|&(x,y,z,_,_),_| (x,y,z) != (5,5,0));
    assert_eq!(game.wall_marks(chunk.0, chunk.1), expected);
    assert_eq!(game.outbox.iter().filter(|m| m.kind == PacketType::RemoveBlood).count(), 1);
}

#[test]
fn graffiti_cleans_three_layers_once_without_touching_grime_or_blood() {
    let (mut game, fail) = game();
    let at = (10604, 9414, 0);
    game.positions.insert(ACTOR, (10604.5, 9415.5, 0.0));
    let before = game.site(at).unwrap();
    let mut expected = before.clone();
    let tiles = game.map.as_ref().unwrap().tiles();
    let mut n = 0;
    for (_, ids) in &mut expected.object_attachments {
        n += ids.len();
        ids.retain(|&id| !tiles.is_graffiti(id));
        n -= ids.len();
    }
    assert_eq!(n, 3);
    assert!(expected.object_attachments.iter().any(|(_, ids)| ids.iter().any(|&id| tiles.is_grime(id))));
    let job = |id| Job {
        kind: Kind::CleanSurface(at, ItemRef { container: ROOT, id }, SurfaceMark::Graffiti),
        duration: 3000,
    };
    let can = stock_item(&game, "Base.PetrolCan", 501);
    let small = stock_item(&game, "Base.PetrolCan", 502);
    let mut petrol = game.inventory_fluid(&small).unwrap();
    petrol.adjust_amount(1.0).unwrap();
    let small = petrol.write_item(&small).unwrap();
    let mop = stock_item(&game, "Base.Mop", 503);
    let bleach = stock_item(&game, "Base.Bleach", 504);
    game.inventory.insert_item(&ROOT, small.clone()).unwrap();
    game.inventory.insert_item(&ROOT, mop).unwrap();
    game.inventory.insert_item(&ROOT, bleach).unwrap();
    assert!(game.finish_laundry_action(ACTOR, &job(502)).is_err());
    game.inventory.insert_item(&ROOT, can.clone()).unwrap();
    assert!(game.finish_laundry_action(ACTOR, &job(504)).is_err());
    game.outbox.clear();
    fail();
    assert!(matches!(game.finish_laundry_action(ACTOR, &job(502)), Err(Reject::Storage(_))));
    assert_eq!(record(&mut game, 502), small);
    assert_eq!(game.site(at).unwrap(), before);
    assert!(game.outbox.is_empty());
    game.finish_laundry_action(ACTOR, &job(502)).unwrap();
    let empty = record(&mut game, 502);
    assert_eq!(game.inventory_fluid(&empty).unwrap().amount(), 0.0);
    assert_eq!(record(&mut game, 501), can);
    assert_eq!(game.site(at).unwrap(), expected);
    assert!(game.finish_laundry_action(ACTOR, &job(501)).is_err());
    assert_eq!(record(&mut game, 501), can);
    let events: Vec<_> = game.outbox.iter().map(|m| m.kind).collect();
    assert_eq!(events, [PacketType::ItemStats, PacketType::UpdateItemSprite]);
    let body = &game.outbox[1].payload;
    assert_eq!(body.as_slice(), [
        0,1,0x34,0x11, 0,0, 0,0,0x29,0x6c, 0,0,0x24,0xc6, 0,0,0,0, 0,0,0,1, 1, 0,0,0xec,1,
    ]);
    let assets = nec_game::find_media_dir().unwrap();
    game.set_world(std::sync::Arc::new(nec_world::WorldMap::open(&assets, "Muldraugh, KY").unwrap()));
    assert_eq!(game.site(at).unwrap(), before);
    game.load_topology(Some(&assets)).unwrap();
    assert_eq!(game.site(at).unwrap(), expected);
    let other = Job {
        kind: Kind::CleanSurface((10603, 9414, 0), ItemRef { container: ROOT, id: 501 }, SurfaceMark::Graffiti),
        duration: 3000,
    };
    game.finish_laundry_action(ACTOR, &other).unwrap();
    let spent = record(&mut game, 501);
    assert!((game.inventory_fluid(&spent).unwrap().amount() - 8.75001).abs() < 0.00001);
}

#[test]
fn grime_cleanup_only_changes_attached_layers_after_commit_and_survives_reload() {
    use std::sync::Arc;
    let (mut game, fail) = game();
    let assets = nec_game::find_media_dir().unwrap();
    let at = (10750, 9407, 0);
    game.positions.insert(ACTOR, (10750.5, 9407.5, 0.0));
    let before = game.site(at).unwrap();
    let mut expected = before.clone();
    let tiles = game.map.as_ref().unwrap().tiles();
    let mut removed = 0;
    for (_, ids) in expected.floor_overlays.iter_mut().chain(&mut expected.object_attachments) {
        let n = ids.len();
        ids.retain(|&id| !tiles.is_grime(id));
        removed += n - ids.len();
    }
    assert!(removed > 0, "missing grime on {before:?}");
    expected.object_attachments.retain(|(_, ids)| !ids.is_empty());
    expected.floor_overlays.take_if(|(_, ids)| ids.is_empty());
    let bottle = stock_item(&game, "Base.Bleach", 501);
    let cloth = stock_item(&game, "Base.DishCloth", 502);
    game.inventory.insert_item(&ROOT, bottle).unwrap();
    game.inventory.insert_item(&ROOT, cloth).unwrap();
    let job = Job {
        kind: Kind::CleanSurface(at, ItemRef { container: ROOT, id: 501 }, SurfaceMark::Grime),
        duration: 3000,
    };
    game.outbox.clear();
    fail();
    assert!(matches!(game.finish_laundry_action(ACTOR, &job), Err(Reject::Storage(_))));
    assert_eq!(game.site(at).unwrap(), before);
    assert!(game.outbox.is_empty());
    game.finish_laundry_action(ACTOR, &job).unwrap();
    assert_eq!(game.site(at).unwrap(), expected);
    // Final stock updates in frame 6469, after both grime layers are removed.
    let packets: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::UpdateItemSprite)
        .map(|m| m.payload.clone()).collect();
    let expected_packet = |sprite: i32, slot: i32| {
        let mut bytes = sprite.to_be_bytes().to_vec();
        bytes.extend([0, 0]);
        for v in [10750i32, 9407, 0, slot] {
            bytes.extend(v.to_be_bytes());
        }
        bytes.push(0);
        bytes
    };
    assert_eq!(packets, [expected_packet(0x600a, 0), expected_packet(0x1e802, 1)]);
    game.set_world(Arc::new(nec_world::WorldMap::open(&assets, "Muldraugh, KY").unwrap()));
    assert_eq!(game.site(at).unwrap(), before);
    game.load_topology(Some(&assets)).unwrap();
    assert_eq!(game.site(at).unwrap(), expected);
}

fn stock_item(game: &Game, name: &str, id: i32) -> ItemRecord {
    let item = game.inventory.catalog().lookup(name).unwrap();
    game.inventory.build_item(item, id).unwrap()
}

fn record(game: &mut Game, id: i32) -> ItemRecord {
    game.inventory
        .items_in(&ROOT)
        .unwrap()
        .into_iter()
        .find(|item| item.id() == id)
        .unwrap()
}

fn request(kind: &str, item: Option<i32>, sink: Option<ObjectRef>, id: i8) -> Vec<u8> {
    let mut message = vec![id as u8, TransactionState::Request as u8];
    message.extend(ACTOR.to_be_bytes());
    let key = |output: &mut Vec<u8>, name: &str| {
        output.push(1);
        nec_proto::services::put_utf(output, name);
    };
    nec_proto::services::put_utf(&mut message, kind);
    nec_proto::services::put_utf(&mut message, "");
    message.extend(
        (1 + i32::from(item.is_some())
            + 2 * i32::from(sink.is_some() && item.is_some())
            + i32::from(sink.is_some() && item.is_none()))
        .to_be_bytes(),
    );
    key(&mut message, "character");
    message.extend([8, 0, 0, 0]); // local connection slot
    if let Some(item) = item {
        key(&mut message, "item");
        message.push(6);
        message.extend((ContainerId::PlayerInventory { player: 0 }).encode());
        message.extend(item.to_be_bytes());
    }
    if let Some(sink) = sink {
        key(&mut message, "sink");
        message.extend([7, 1]);
        message.extend(sink.index.to_be_bytes());
        message.extend(sink.x.to_be_bytes());
        message.extend(sink.y.to_be_bytes());
        message.push(sink.z as u8);
        if item.is_some() {
            key(&mut message, "noSoap");
            message.extend([5, 0]);
        }
    }
    message
}

#[test]
fn washing_a_bag_preserves_contents_and_uses_stock_water_amount() {
    let (mut game, fail_next) = game();
    game.positions.insert(ACTOR, (10752.5, 9410.5, 0.0));
    let mut bag = stock_item(&game, "Base.Bag_Schoolbag", 401);
    let mut visual = nec_proto::classes::ItemVisual {
        full_type: "Base.Bag_Schoolbag".into(),
        clothing_item_name: "Bag_SchoolBag".into(),
        tint: Some([180, 180, 180]),
        ..Default::default()
    };
    visual.arrays[0].resize(18, 0);
    visual.arrays[1].resize(18, 0);
    visual.arrays[0][17] = 255;
    visual.arrays[1][17] = 255;
    bag.set_visual(&visual).unwrap();
    let pencil = stock_item(&game, "Base.Pencil", 402);
    let mut contents = bag.bag().unwrap();
    contents.contents.items.push(pencil.clone());
    bag = bag.with_bag(&contents).unwrap();
    game.inventory.insert_item(&ROOT, bag.clone()).unwrap();
    let soap = stock_item(&game, "Base.Soap2", 403).with_uses(5).unwrap();
    game.inventory.insert_item(&ROOT, soap).unwrap();
    let request = NetTimedAction::decode(&request("ISWashClothing", Some(401), Some(SINK), 12))
        .unwrap().request.unwrap();
    let job = game.prepare_laundry_action(ACTOR, &request).unwrap();
    fail_next();
    assert!(game.finish_laundry_action(ACTOR, &job).is_err());
    assert_eq!(record(&mut game, 401), bag);
    game.finish_laundry_action(ACTOR, &job).unwrap();
    let cleaned = record(&mut game, 401);
    assert_eq!(cleaned.bag().unwrap().contents.items, vec![pencil]);
    assert_eq!(cleaned.visual().unwrap().arrays[0][17], 0);
    assert_eq!(cleaned.visual().unwrap().arrays[1][17], 0);
    assert_eq!(game.available_water(ACTOR, SINK).unwrap().amount(), 13.0);
    assert_eq!(current_uses(&record(&mut game, 403)), 4);
}

#[test]
fn washing_an_equipped_bag_consumes_soap_inside_the_bag() {
    let (mut game, _) = game();
    game.positions.insert(ACTOR, (10752.5, 9410.5, 0.0));
    let mut bag = stock_item(&game, "Base.Bag_Schoolbag", 411);
    let mut visual = nec_proto::classes::ItemVisual {
        full_type: "Base.Bag_Schoolbag".into(),
        clothing_item_name: "Bag_SchoolBag".into(),
        tint: Some([180, 180, 180]),
        ..Default::default()
    };
    visual.arrays[0].resize(18, 0);
    visual.arrays[0][17] = 255;
    bag.set_visual(&visual).unwrap();
    let soap = stock_item(&game, "Base.Soap2", 412).with_uses(5).unwrap();
    let mut contents = bag.bag().unwrap();
    contents.contents.items.push(soap);
    game.inventory.insert_item(&ROOT, bag.with_bag(&contents).unwrap()).unwrap();
    game.hands.insert(ACTOR, (411, -1));
    let request = NetTimedAction::decode(&request("ISWashClothing", Some(411), Some(SINK), 13))
        .unwrap().request.unwrap();
    let job = game.prepare_laundry_action(ACTOR, &request).unwrap();
    game.finish_laundry_action(ACTOR, &job).unwrap();
    let cleaned = record(&mut game, 411);
    assert_eq!(current_uses(&cleaned.bag().unwrap().contents.items[0]), 4);
    assert_eq!(cleaned.visual().unwrap().arrays[0][17], 0);
}

#[test]
fn weapon_wash_preserves_the_item_and_commits_soap_and_water_together() {
    let (mut game, fail_next) = game();
    game.positions.insert(ACTOR, (10752.5, 9410.5, 0.0));
    let knife = stock_item(&game, "Base.KitchenKnife", 301);
    let mut edge = knife.weapon().unwrap();
    edge.blood_level = 0.5;
    let bloody_knife = knife.with_weapon(&edge).unwrap();
    game.inventory
        .insert_item(&ROOT, bloody_knife.clone())
        .unwrap();
    let soap = stock_item(&game, "Base.Soap2", 302).with_uses(5).unwrap();
    game.inventory.insert_item(&ROOT, soap).unwrap();
    game.hands.insert(ACTOR, (301, -1));
    let message = request("ISWashClothing", Some(301), Some(SINK), 11);
    let action = NetTimedAction::decode(&message).unwrap().request.unwrap();
    let job = game.prepare_laundry_action(ACTOR, &action).unwrap();
    assert_eq!(job.duration, 2_000);
    fail_next();
    assert!(game.finish_laundry_action(ACTOR, &job).is_err());
    assert_eq!(record(&mut game, 301), bloody_knife);
    assert_eq!(current_uses(&record(&mut game, 302)), 5);
    assert_eq!(game.available_water(ACTOR, SINK).unwrap().amount(), 20.0);

    game.outbox.clear();
    game.finish_laundry_action(ACTOR, &job).unwrap();
    assert_eq!(record(&mut game, 301), knife);
    assert_eq!(game.hands[&ACTOR], (301, -1));
    assert_eq!(current_uses(&record(&mut game, 302)), 4);
    assert_eq!(game.available_water(ACTOR, SINK).unwrap().amount(), 14.0);
    assert!(game
        .outbox
        .iter()
        .any(|out| out.kind == PacketType::ReplaceInventoryItemInContainer));
    assert!(game.outbox.iter().any(|out| out.kind == PacketType::Equip));
    assert!(game.prepare_laundry_action(ACTOR, &action).is_err());
}

#[test]
fn stock_laundry_washes_with_one_committed_water_and_soap_mutation_then_wrings_shirt_and_shoes() {
    let (mut game, fail_next) = game();
    game.world_age = 23.999;
    let (indoor, amount) = indoor_piped_sink(&game);
    game.positions
        .insert(ACTOR, (indoor.x as f32 + 0.5, indoor.y as f32 + 0.5, 0.0));
    assert!(game
        .available_water(ACTOR, indoor)
        .unwrap()
        .amount()
        .is_infinite());
    game.world_age = 24.0;
    assert_eq!(
        game.available_water(ACTOR, indoor).unwrap().amount(),
        amount
    );
    game.positions.insert(ACTOR, (10752.5, 9410.5, 0.0));
    assert_eq!(game.available_water(ACTOR, SINK).unwrap().amount(), 20.0);
    let mut shirt = stock_item(&game, "Base.Tshirt_DefaultTEXTURE_TINT", 201);
    let mut visual = nec_proto::classes::ItemVisual {
        full_type: "Base.Tshirt_DefaultTEXTURE_TINT".into(),
        clothing_item_name: "Tshirt_DefaultTEXTURE_TINT".into(),
        ..Default::default()
    };
    visual.arrays[0].resize(18, 0);
    visual.arrays[1].resize(18, 0);
    visual.arrays[0][6] = 255;
    visual.arrays[1][6] = 255;
    shirt.set_visual(&visual).unwrap();
    game.inventory.insert_item(&ROOT, shirt).unwrap();
    let soap = stock_item(&game, "Base.Soap2", 202).with_uses(5).unwrap();
    game.inventory.insert_item(&ROOT, soap).unwrap();
    let mut shoes = stock_item(&game, "Base.Shoes_ArmyBoots", 203);
    let mut tail = shoes.clothing().unwrap();
    tail.wetness = Some(84.0);
    shoes.set_clothing_tail(&tail).unwrap();
    game.inventory.insert_item(&ROOT, shoes).unwrap();
    game.complete_wear(ACTOR, 201).unwrap();
    let message = request("ISWashClothing", Some(201), Some(SINK), 7);
    game.outbox.clear();
    let peer = "127.0.0.1:16262".parse().unwrap();
    game.on_net_timed_action(peer, ACTOR, &message);
    let accept = game
        .outbox
        .iter()
        .find(|packet| packet.kind == PacketType::NetTimedAction)
        .unwrap();
    assert_eq!(
        NetTimedAction::decode(&accept.payload).unwrap().state,
        TransactionState::Accept
    );
    assert_eq!(game.timed.len(), 1);
    let action = NetTimedAction::decode(&message).unwrap().request.unwrap();
    let job = game.prepare_laundry_action(ACTOR, &action).unwrap();
    fail_next();
    assert!(matches!(
        game.finish_laundry_action(ACTOR, &job),
        Err(Reject::Storage(_))
    ));
    assert_eq!(game.available_water(ACTOR, SINK).unwrap().amount(), 20.0);
    assert_eq!(current_uses(&record(&mut game, 202)), 5);
    game.timed[0].due_ms = 0;
    game.tick();
    assert!(game.timed.is_empty());
    assert_eq!(game.available_water(ACTOR, SINK).unwrap().amount(), 12.0);
    assert_eq!(current_uses(&record(&mut game, 202)), 4);
    let shirt = record(&mut game, 201);
    assert_eq!(shirt.clothing().unwrap().wetness, Some(100.0));
    assert_eq!(shirt.visual().unwrap().arrays[0][6], 0);
    assert!(game
        .outbox
        .iter()
        .any(|out| out.kind == PacketType::SyncItemFields));
    for (id, job_id) in [(201, 8), (203, 9)] {
        let bytes = request("ISWringClothing", Some(id), None, job_id);
        game.on_net_timed_action(peer, ACTOR, &bytes);
        game.timed[0].due_ms = 0;
        game.tick();
        assert_eq!(
            record(&mut game, id).clothing().unwrap().wetness,
            Some(10.0)
        );
    }
    assert_eq!(game.available_water(ACTOR, SINK).unwrap().amount(), 12.0);
}

fn indoor_piped_sink(game: &Game) -> (ObjectRef, f32) {
    let map = game.map.as_ref().unwrap();
    for wy in 1173..1180 {
        for wx in 1341..1349 {
            let Some(chunk) = map.chunk(wx, wy) else {
                continue;
            };
            for square in chunk.squares {
                if square.room.is_none() || square.z != 0 {
                    continue;
                }
                for (index, &sprite) in square.sprites.iter().enumerate() {
                    if let Some(source) = map
                        .tiles()
                        .water_source(sprite)
                        .filter(|source| source.piped && !source.infinite && source.amount > 0.0)
                    {
                        return (
                            ObjectRef {
                                index: index as i16,
                                x: wx * 8 + i32::from(square.x),
                                y: wy * 8 + i32::from(square.y),
                                z: 0,
                            },
                            source.amount,
                        );
                    }
                }
            }
        }
    }
    panic!("installed indoor piped sink");
}

#[test]
fn medical_bandage_cleaning_draws_reserve_at_the_stock_water_cutoff() {
    let (mut game, _) = game();
    let (sink, amount) = indoor_piped_sink(&game);
    game.positions
        .insert(ACTOR, (sink.x as f32 + 0.5, sink.y as f32 + 0.5, 0.0));
    let bandage_job = |id| super::super::Job {
        patient: ACTOR,
        part: None,
        action: nec_proto::timed_action::HealthAction::CleanBandage,
        item: Some(ItemRef {
            container: ROOT,
            id,
        }),
        sheet: None,
        water: Some(sink),
        recipe: Some("Clean Bandage".into()),
        apply: true,
        hand_pain: false,
        portion: 1.0,
        duration: 1,
        drink: None,
    };
    for (hour, id) in [(23.999, 240), (24.0, 241)] {
        game.world_age = hour;
        let dirty = stock_item(&game, "Base.BandageDirty", id);
        game.inventory.insert_item(&ROOT, dirty).unwrap();
        let job = bandage_job(id);
        game.check_cleaning(&job).unwrap();
        game.finish_cleaning(ACTOR, job).unwrap();
    }
    assert_eq!(
        game.available_water(ACTOR, sink).unwrap().amount(),
        amount - 1.0
    );
}

#[test]
fn instant_towel_debits_one_charge_and_finishes_even_after_retry() {
    let (mut game, fail_next) = game();
    let towel = stock_item(&game, "Base.BathTowel", 201)
        .with_uses(10)
        .unwrap();
    game.inventory.insert_item(&ROOT, towel).unwrap();
    let condition = &mut game.bodies.get_mut(&ACTOR).unwrap().condition;
    condition.stats[WETNESS] = 80.0;
    for part in &mut condition.body.parts {
        part.wetness = 80.0;
    }
    let bytes = request("ISDryMyself", Some(201), None, 7);
    let request = NetTimedAction::decode(&bytes).unwrap().request.unwrap();
    let mut job = game.prepare_laundry_action(ACTOR, &request).unwrap();
    assert_eq!(job.start_towel(job.duration), 200);
    assert_eq!(job.start_towel(DURATION_UNIT_MS), 20);
    fail_next();
    assert!(matches!(
        game.advance_laundry_towel(ACTOR, &job),
        Err(Reject::Storage(_))
    ));
    assert_eq!(current_uses(&record(&mut game, 201)), 10);
    assert_eq!(game.bodies[&ACTOR].condition.stats[WETNESS], 80.0);
    assert_eq!(game.advance_laundry_towel(ACTOR, &job).unwrap(), None);
    assert_eq!(current_uses(&record(&mut game, 201)), 9);
    assert_eq!(game.bodies[&ACTOR].condition.stats[WETNESS], 72.0);
    assert_eq!(game.bodies[&ACTOR].condition.body.parts[0].wetness, 72.0);
}

#[test]
fn stock_laundry_towel_commits_each_use_and_replaces_depleted_towel() {
    let (mut game, fail_next) = game();
    let towel = stock_item(&game, "Base.BathTowel", 201)
        .with_uses(2)
        .unwrap();
    game.inventory.insert_item(&ROOT, towel).unwrap();
    game.complete_equip(ACTOR, 201, true, false).unwrap();
    let condition = &mut game.bodies.get_mut(&ACTOR).unwrap().condition;
    condition.stats[WETNESS] = 80.0;
    for part in &mut condition.body.parts {
        part.wetness = 80.0;
    }
    let bytes = request("ISDryMyself", Some(201), None, 7);
    let request = NetTimedAction::decode(&bytes).unwrap().request.unwrap();
    let job = game.prepare_laundry_action(ACTOR, &request).unwrap();
    fail_next();
    assert!(matches!(
        game.advance_laundry_towel(ACTOR, &job),
        Err(Reject::Storage(_))
    ));
    assert_eq!(current_uses(&record(&mut game, 201)), 2);
    assert_eq!(game.bodies[&ACTOR].condition.stats[WETNESS], 80.0);
    assert_eq!(game.advance_laundry_towel(ACTOR, &job).unwrap(), Some(200));
    assert_eq!(current_uses(&record(&mut game, 201)), 1);
    assert_eq!(game.bodies[&ACTOR].condition.body.parts[0].wetness, 72.0);
    assert_eq!(game.advance_laundry_towel(ACTOR, &job).unwrap(), None);
    let held = game.hands[&ACTOR].0;
    let result = record(&mut game, held);
    assert_eq!(
        game.inventory
            .catalog()
            .info(result.registry_id())
            .unwrap()
            .full_type,
        "Base.BathTowelWet"
    );
    assert!((game.bodies[&ACTOR].condition.stats[WETNESS] - 64.8).abs() < 1e-5);
    assert!((game.bodies[&ACTOR].condition.body.parts[0].wetness - 64.8).abs() < 1e-5);
}

#[test]
fn stock_laundry_self_wash_cleans_the_skin_without_wetting_body_or_clothes() {
    let (mut game, _) = game();
    let mut marks = nec_proto::lifecycle::HumanVisualMarks::default();
    marks.skin[0][2] = 255;
    marks.skin[1][4] = 150;
    marks.skin[2][4] = 255;
    let prior = nec_proto::lifecycle::visual_with_marks(
        0,
        &nec_proto::lifecycle::OutfitHair::default(),
        &marks,
    );
    game.visuals.insert(ACTOR, prior);
    let body = &mut game.bodies.get_mut(&ACTOR).unwrap().condition;
    body.stats[WETNESS] = 11.0;
    body.stats[nec_proto::health::UNHAPPINESS] = 25.0;
    let action = NetTimedAction::decode(&request("ISWashYourself", None, Some(SINK), 9))
        .unwrap()
        .request
        .unwrap();
    let job = game.prepare_laundry_action(ACTOR, &action).unwrap();
    assert_eq!(job.duration, 2 * 126 * DURATION_UNIT_MS);
    game.finish_laundry_action(ACTOR, &job).unwrap();
    assert_eq!(game.available_water(ACTOR, SINK).unwrap().amount(), 18.0);
    assert_eq!(game.bodies[&ACTOR].condition.stats[WETNESS], 11.0);
    assert_eq!(
        game.bodies[&ACTOR].condition.stats[nec_proto::health::UNHAPPINESS],
        21.0
    );
    marks.skin[0][2] = 0;
    marks.skin[1][4] = 0;
    assert_eq!(
        game.visuals[&ACTOR],
        nec_proto::lifecycle::visual_with_marks(
            0,
            &nec_proto::lifecycle::OutfitHair::default(),
            &marks
        )
    );
}

#[test]
fn an_admitted_self_wash_cleans_only_one_more_part_after_another_player_empties_the_sink() {
    let (mut game, _) = game();
    let second = 2;
    let descriptor = nec_proto::default_survivor_desc("Laundry", "Second");
    game.prepare_character(second, "laundry-second", 0, &[], &descriptor, &[])
        .unwrap();
    game.player_ready(second, (10752.5, 9410.5, 0.0));
    let super::super::cleaning::Water::Reserve { key, .. } =
        game.available_water(ACTOR, SINK).unwrap()
    else {
        panic!("expected fixture water reserve");
    };
    let mut reserve = b"WATR".to_vec();
    reserve.extend(1.0_f32.to_be_bytes());
    game.inventory
        .store_mut()
        .commit(&[nec_persist::StoreWrite::put(key, reserve)])
        .unwrap();
    let action = NetTimedAction::decode(&request("ISWashYourself", None, Some(SINK), 9))
        .unwrap()
        .request
        .unwrap();
    let was_stained = |game: &Game, player| {
        nec_proto::lifecycle::wash_human_visual(&game.visuals[&player], usize::MAX)
            .unwrap()
            .1
    };
    let mut marks = nec_proto::lifecycle::HumanVisualMarks::default();
    for actor in [ACTOR, second] {
        marks.skin[1][0] = 255;
        marks.skin[1][1] = if actor == second { 255 } else { 0 };
        game.visuals.insert(
            actor,
            nec_proto::lifecycle::visual_with_marks(
                0,
                &nec_proto::lifecycle::OutfitHair::default(),
                &marks,
            ),
        );
    }
    let first_job = game.prepare_laundry_action(ACTOR, &action).unwrap();
    let second_job = game.prepare_laundry_action(second, &action).unwrap();
    assert_eq!(first_job.duration, second_job.duration);
    game.finish_laundry_action(ACTOR, &first_job).unwrap();
    assert!(game.available_water(ACTOR, SINK).is_none());
    assert_eq!(was_stained(&game, ACTOR), 0);
    assert!(game.prepare_laundry_action(second, &action).is_err());
    game.finish_laundry_action(second, &second_job).unwrap();
    assert!(game.available_water(second, SINK).is_none());
    assert_eq!(was_stained(&game, second), 1);
}
