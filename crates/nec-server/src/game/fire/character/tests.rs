use super::*;
use crate::game::fire::{storage, Campfire, FIRE};
use nec_game::fixtures::store_with_failure_injection;
use nec_game::inventory::Inventory;
use nec_persist::MemoryStore;
use nec_proto::fluid::FluidContainer;
use nec_proto::health::SavedProfile;
use nec_proto::inventory::ContainerId;
use nec_proto::item::ItemRecord;
use nec_proto::services::{put_f32, put_i16, put_i32, put_utf};
use nec_proto::timed_action::NetTimedAction;

const HOT: At = (10_755, 9_411, 0);
const COLD: At = (10_755, 9_412, 0);
const SIDE: At = (10_756, 9_411, 0);
const UPSTAIRS: At = (10_755, 9_411, 1);

fn setup() -> (Game, impl Fn()) {
    let assets = nec_game::find_media_dir().expect("stock media fixtures");
    let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
    let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 17));
    game.set_world(data.world.clone());
    game.load_topology(Some(&assets)).unwrap();
    game.load_fires("FireSpread=false").unwrap();
    (game, fail)
}

fn center(at: At) -> (f32, f32, f32) {
    (at.0 as f32 + 0.5, at.1 as f32 + 0.5, at.2 as f32)
}

fn join(game: &mut Game, player: i16, name: &str, at: At) {
    let descriptor = nec_proto::default_survivor_desc(name, "Burn");
    game.prepare_character(player, name, 0, &[], &descriptor, &[])
        .unwrap();
    game.player_ready(player, center(at));
}

fn advance(game: &mut Game, ticks: f64) {
    game.world_age += ticks / game.brush_ticks_per_hour();
    game.tick_character_fires();
}

fn seed_where(mut condition: impl FnMut(Rng) -> bool) -> Rng {
    (0..10_000)
        .map(Rng::new)
        .find(|rng| condition(rng.clone()))
        .expect("a deterministic fire sequence")
}

fn motion(at: At, prediction: u8, flags: i16) -> Vec<u8> {
    let mut bytes = vec![0, 0, prediction];
    let (x, y, z) = center(at);
    for value in [x, y, z, 0.4, 0.5, 1.0] {
        put_f32(&mut bytes, value);
    }
    bytes.push(0); // distance
    if prediction == 2 {
        put_f32(&mut bytes, x + 1.0);
        put_f32(&mut bytes, y + 1.0);
    }
    put_i16(&mut bytes, flags);
    bytes.extend([1, 0]); // one animation variable
    put_f32(&mut bytes, 0.7);
    bytes.extend([0, 0xff, 0xff]);
    bytes
}

fn saved(game: &Game, name: &str) -> SavedProfile {
    let key = Inventory::player_profile_key(name, 0);
    SavedProfile::decode(&game.inventory.store().get(&key).unwrap()).unwrap()
}

fn assert_damage(game: &Game, player: i16, expected: f32) {
    assert!(
        (100.0 - game.bodies[&player].overall() - expected).abs() < 0.0002,
        "actual damage {}, expected {expected}",
        100.0 - game.bodies[&player].overall()
    );
}

#[test]
fn brush_contact_only_charges_the_occupied_interval_and_retries() {
    let (mut game, fail) = setup();
    join(&mut game, 1, "contact", COLD);
    join(&mut game, 2, "control", UPSTAIRS);
    game.fires.characters.get_mut(&1).unwrap().rng =
        seed_where(|mut rng| (0..5).all(|_| rng.below(23) != 0));
    assert!(game.ignite(HOT, false, 100, true));
    advance(&mut game, 40.0);
    game.on_player_motion(PacketType::PlayerUpdateReliable, 1, &motion(HOT, 0, 0));
    assert_damage(&game, 1, 0.0);
    let baseline = saved(&game, "contact").condition.body.parts;
    game.outbox.clear();
    fail();
    advance(&mut game, 5.0);
    assert_damage(&game, 1, 0.0);
    assert_eq!(saved(&game, "contact").condition.body.parts, baseline);
    assert!(game.outbox.is_empty());
    game.tick_character_fires();
    assert_damage(&game, 1, 5.0 * 0.114);
    advance(&mut game, 1.4);
    game.on_player_motion(PacketType::PlayerUpdateReliable, 1, &motion(COLD, 0, 0));
    assert_damage(&game, 1, 6.4 * 0.114);
    advance(&mut game, 120.0);
    assert_damage(&game, 1, 6.4 * 0.114);
    assert_damage(&game, 2, 0.0);
    assert!(game.bodies[&1]
        .condition
        .body
        .parts
        .iter()
        .all(|part| part.health < 100.0 && part.burn_time == 0.0));
}

#[test]
fn entry_is_durable_and_movement_only_relays_authoritative_fire() {
    let (mut game, fail) = setup();
    join(&mut game, 1, "burning", HOT);
    join(&mut game, 2, "observer", COLD);
    let forged = motion(HOT, 2, PlayerPosition::ON_FIRE | 0x0200);
    game.on_player_motion(PacketType::PlayerUpdateUnreliable, 1, &forged);
    assert!(!game.player_on_fire(1));
    assert!(!saved(&game, "burning").on_fire);
    let mut scrubbed = forged.clone();
    scrubbed[1] = 1;
    scrubbed[37] ^= 2;
    assert_eq!(game.latest_player_motion[&1], scrubbed);
    game.fires.characters.get_mut(&1).unwrap().rng = seed_where(|mut rng| {
        rng.below(23) == 0
            && {
                rng.below(17);
                rng.below(1 << 20);
                true
            }
            && (0..4).all(|_| rng.below(133) != 0)
    });
    assert!(game.ignite(HOT, false, 100, true));
    game.outbox.clear();
    fail();
    advance(&mut game, 3.0);
    assert!(!game.player_on_fire(1));
    assert!(game.outbox.is_empty());
    game.tick_character_fires();
    assert!(saved(&game, "burning").on_fire);
    assert_damage(&game, 1, 3.0 * 0.228);
    let wound = saved(&game, "burning").condition.body.parts;
    assert_eq!(wound.iter().filter(|part| part.need_burn_wash).count(), 1);
    let part = wound.iter().find(|part| part.need_burn_wash).unwrap();
    assert!((50.0..100.0).contains(&part.burn_time));
    assert_eq!(part.last_burn_wash, 0.0);
    assert!(game.outbox.iter().any(|event| {
        event.target == Target::Player(2)
            && event.kind == PacketType::PlayerUpdateReliable
            && PlayerPosition::movement_flags(&event.payload).unwrap() & PlayerPosition::ON_FIRE
                != 0
    }));
    assert!(!game.outbox.iter().any(|event| {
        event.target == Target::Player(1) && event.kind == PacketType::PlayerUpdateReliable
    }));

    game.on_player_motion(
        PacketType::PlayerUpdateReliable,
        1,
        &motion(COLD, 0, 0x0100),
    );
    game.on_stop_fire(1, &[1, 0, 1]);
    game.on_stop_fire(1, &[1, 0, 0]);
    assert!(game.player_on_fire(1));
    assert_eq!(
        PlayerPosition::movement_flags(&game.latest_player_motion[&1]).unwrap(),
        0x0102
    );
    advance(&mut game, 6.0);
    assert_damage(&game, 1, 9.0 * 0.228);
    let before = saved(&game, "burning");
    game.session_gone(1);
    advance(&mut game, 900.0);
    let loaded = game.resume_profile(3, "burning", 0).unwrap();
    assert!(loaded.on_fire);
    assert_eq!(loaded.condition.body.parts, before.condition.body.parts);
    let hot = loaded.encode();
    let mut cleared = loaded.clone();
    cleared.on_fire = false;
    assert_eq!(
        hot.iter()
            .zip(cleared.encode())
            .filter(|(a, b)| **a != *b)
            .count(),
        1
    );
    game.player_ready(3, loaded.position);
    game.on_player_motion(PacketType::PlayerUpdateUnreliable, 3, &motion(COLD, 1, 0));
    let discovered: Vec<_> = game
        .outbox
        .iter()
        .filter(|packet| packet.target == Target::Player(2))
        .map(|packet| packet.kind)
        .collect();
    let profile = discovered
        .iter()
        .rposition(|&kind| kind == PacketType::ConnectedPlayer)
        .unwrap();
    let snapshot = discovered
        .iter()
        .rposition(|&kind| kind == PacketType::PlayerUpdateReliable)
        .unwrap();
    assert!(profile < snapshot);
    assert_damage(&game, 3, 9.0 * 0.228);
}

#[test]
fn stock_running_flag_changes_stop_odds_and_stop_is_ordered_for_both_roles() {
    let (mut game, _) = setup();
    join(&mut game, 1, "runner", COLD);
    join(&mut game, 2, "sprinter", SIDE);
    let rng = seed_where(|rng| rng.clone().below(50) == 0 && rng.clone().below(133) != 0);
    for (player, at, flag) in [(1, COLD, PlayerPosition::RUNNING), (2, SIDE, 1 << 4)] {
        game.bodies.get_mut(&player).unwrap().on_fire = true;
        game.fires.characters.get_mut(&player).unwrap().rng = rng.clone();
        game.on_player_motion(
            PacketType::PlayerUpdateUnreliable,
            player,
            &motion(at, 0, flag),
        );
    }
    game.outbox.clear();
    advance(&mut game, 3.0);
    assert!(!game.player_on_fire(1));
    assert!(game.player_on_fire(2));
    let recipients: Vec<_> = game
        .outbox
        .iter()
        .filter(|packet| packet.kind == PacketType::ObjectChange)
        .map(|packet| {
            assert_eq!(packet.payload, [1, 0, 1, 34]);
            assert!(packet.ordered_with_profile);
            packet.target
        })
        .collect();
    assert_eq!(recipients, [Target::Player(2), Target::Player(1)]);
    game.on_player_motion(
        PacketType::PlayerUpdateUnreliable,
        1,
        &motion(COLD, 0, PlayerPosition::ON_FIRE),
    );
    assert_eq!(
        PlayerPosition::movement_flags(&game.latest_player_motion[&1]).unwrap(),
        0
    );
    assert_damage(&game, 1, 3.0 * 0.228);
}

#[test]
fn campfire_contact_requires_lit_permanent_flame_on_exact_floor() {
    let (mut game, _) = setup();
    join(&mut game, 1, "camper", HOT);
    join(&mut game, 2, "neighbor", SIDE);
    join(&mut game, 3, "upstairs", UPSTAIRS);
    let mut camp = Campfire {
        id: game.next_object_id().unwrap(),
        fuel: 50.0,
        lit: false,
        update: game.world_age,
        flame: None,
        flame_started: None,
    };
    game.commit_camp(HOT, Some(camp.clone()), &[]).unwrap();
    advance(&mut game, 9.0);
    assert_damage(&game, 1, 0.0);
    camp.lit = true;
    game.commit_camp(HOT, Some(camp), &[]).unwrap();
    let mut rows = game.objects_on_site(HOT);
    let flame = rows.pop().unwrap();
    game.commit_topology(HOT, rows.clone(), &[], vec![])
        .unwrap();
    advance(&mut game, 9.0);
    assert_damage(&game, 1, 0.0);
    rows.push(flame);
    game.commit_topology(HOT, rows, &[], vec![]).unwrap();
    game.fires.characters.get_mut(&1).unwrap().rng = seed_where(|mut rng| rng.below(23) != 0);
    advance(&mut game, 3.0);
    assert_damage(&game, 1, 3.0 * 0.114);
    assert_damage(&game, 2, 0.0);
    assert_damage(&game, 3, 0.0);
}

fn give(game: &mut Game, player: i16, name: &str) -> (ContainerId, ItemRecord) {
    let registry = game.inventory.catalog().lookup(name).unwrap();
    let id = game.inventory.allocate_container_id();
    let item = game.inventory.build_item(registry, id).unwrap();
    (ContainerId::PlayerInventory { player }, item)
}

fn request(sites: &[At], container: &ContainerId, item: i32) -> Vec<u8> {
    let mut bytes = vec![6, 1, 0, 0]; // Action ID, Request, local slot.
    put_utf(&mut bytes, "ISPutOutFire");
    put_utf(&mut bytes, "");
    put_i32(&mut bytes, 2);
    bytes.push(1);
    put_utf(&mut bytes, "squares");
    bytes.push(4);
    put_i32(&mut bytes, sites.len() as i32);
    for (index, &(x, y, z)) in sites.iter().enumerate() {
        bytes.push(2); // Lua numeric array key
        bytes.extend(((index + 1) as f64).to_be_bytes());
        bytes.push(13); // IsoGridSquare
        put_i32(&mut bytes, x);
        put_i32(&mut bytes, y);
        bytes.push(z as u8);
    }
    bytes.push(1);
    put_utf(&mut bytes, "item");
    bytes.push(6);
    bytes.extend(container.encode());
    put_i32(&mut bytes, item);
    bytes
}

fn stock_job(
    game: &Game,
    player: i16,
    sites: &[At],
    container: &ContainerId,
    id: i32,
) -> crate::game::fire::Job {
    let needs_slot = ContainerId::PlayerInventory { player: 0 };
    assert!(matches!(container, ContainerId::PlayerInventory { .. }));
    let raw = request(sites, &needs_slot, id);
    let packet = NetTimedAction::decode(&raw).unwrap();
    let job = game
        .prepare_fire_action(player, &packet.request.unwrap())
        .unwrap();
    assert_eq!(job.duration, 1_000);
    job
}

#[test]
fn native_square_selection_commits_grouped_stops_and_equipment_once() {
    let (mut game, fail) = setup();
    join(&mut game, 1, "firefighter", SIDE);
    for (player, name, at) in [
        (2, "first", HOT),
        (3, "second", HOT),
        (4, "later", COLD),
        (5, "up", UPSTAIRS),
    ] {
        join(&mut game, player, name, at);
        ignite_player(game.bodies.get_mut(&player).unwrap(), &mut Rng::new(7), 2);
        game.save_profile(player);
    }
    assert!(game.ignite(HOT, false, 100, true));
    let (container, item) = give(&mut game, 1, "Base.Sandbag");
    let id = item.id();
    let sand = item.with_uses(1).unwrap();
    game.inventory
        .insert_item(&container, sand.clone())
        .unwrap();
    game.hands.insert(1, (id, -1));
    game.save_profile(1);
    let job = stock_job(&game, 1, &[UPSTAIRS, HOT, HOT, COLD], &container, id);
    game.outbox.clear();
    fail();
    assert!(game.finish_fire_action(1, job.clone()).is_err());
    assert_eq!(game.hands[&1], (id, -1));
    assert!(game.player_on_fire(2));
    assert!(saved(&game, "second").on_fire);
    assert!(game.inventory.store().get(&storage(FIRE, HOT)).is_some());
    assert_eq!(game.inventory.items_in(&container).unwrap(), [sand]);
    assert!(game.outbox.is_empty());
    game.finish_fire_action(1, job.clone()).unwrap();
    assert!(game.finish_fire_action(1, job).is_err());
    assert!(!game.player_on_fire(2) && !game.player_on_fire(3));
    assert!(game.player_on_fire(4) && game.player_on_fire(5));
    assert!(game.inventory.store().get(&storage(FIRE, HOT)).is_none());
    let first = saved(&game, "first");
    assert!(!first.on_fire);
    assert!(first
        .condition
        .body
        .parts
        .iter()
        .any(|part| part.need_burn_wash));
    assert_eq!(saved(&game, "firefighter").hands, (-1, -1));
    let items = game.inventory.items_in(&container).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].registry_id(),
        game.inventory
            .catalog()
            .lookup("Base.EmptySandbag")
            .unwrap()
    );
    let square = game
        .outbox
        .iter()
        .find(|event| event.kind == PacketType::StopFire)
        .unwrap();
    assert_eq!(
        square.payload,
        [
            vec![0],
            (HOT.0 as f32).to_be_bytes().to_vec(),
            (HOT.1 as f32).to_be_bytes().to_vec(),
            (HOT.2 as f32).to_be_bytes().to_vec()
        ]
        .concat()
    );
    assert!(game
        .outbox
        .iter()
        .any(|event| event.target == Target::Player(2)
            && event.kind == PacketType::ObjectChange
            && event.payload == [1, 0, 2, 34]));
}

#[test]
fn mixed_selection_pays_in_order_without_removing_the_permanent_flame() {
    let (mut game, _) = setup();
    join(&mut game, 1, "keeper", SIDE);
    let camp = Campfire {
        id: game.next_object_id().unwrap(),
        fuel: 60.0,
        lit: true,
        update: game.world_age,
        flame: None,
        flame_started: None,
    };
    game.commit_camp(HOT, Some(camp), &[]).unwrap();
    let (container, item) = give(&mut game, 1, "Base.Extinguisher");
    let id = item.id();
    game.inventory.insert_item(&container, item.with_uses(10).unwrap()).unwrap();
    assert!(game.ignite(COLD, false, 100, true));
    for (sites, charges, brush) in [
        (vec![HOT], 10, true),
        (vec![HOT, COLD], 9, true),
        (vec![COLD, HOT], 8, false),
    ] {
        let job = stock_job(&game, 1, &sites, &container, id);
        game.finish_fire_action(1, job).unwrap();
        let saved = game.own_inventory_item(1, &container, id).unwrap();
        assert_eq!(saved.base_fields().unwrap().uses.unwrap(), charges);
        assert!(game.live_flame_contact(HOT));
        assert_eq!(game.fires.campfires[&HOT].fuel, 60.0);
        assert_eq!(game.fires.flames.contains_key(&COLD), brush);
    }
}

#[test]
fn campfire_victim_is_charged_once_and_competing_jobs_recheck_the_target() {
    let (mut game, _) = setup();
    join(&mut game, 1, "first", SIDE);
    join(&mut game, 2, "second", COLD);
    join(&mut game, 3, "victim", HOT);
    let camp = Campfire {
        id: game.next_object_id().unwrap(),
        fuel: 60.0,
        lit: true,
        update: game.world_age,
        flame: None,
        flame_started: None,
    };
    game.commit_camp(HOT, Some(camp), &[]).unwrap();
    game.bodies.get_mut(&3).unwrap().on_fire = true;
    let (first, tool) = give(&mut game, 1, "Base.Gravelbag");
    let (second, other) = give(&mut game, 2, "Base.Dirtbag");
    game.inventory.insert_item(&first, tool.with_uses(3).unwrap()).unwrap();
    game.inventory.insert_item(&second, other.with_uses(3).unwrap()).unwrap();
    let a = stock_job(&game, 1, &[HOT], &first, tool.id());
    let b = stock_job(&game, 2, &[HOT], &second, other.id());
    game.positions.insert(3, center(COLD));
    game.finish_fire_action(1, a.clone()).unwrap();
    assert!(game.player_on_fire(3));
    game.positions.insert(3, center(HOT));
    game.finish_fire_action(1, a.clone()).unwrap();
    game.finish_fire_action(2, b.clone()).unwrap();
    game.finish_fire_action(1, a).unwrap();
    assert!(!game.player_on_fire(3));
    assert!(game.live_flame_contact(HOT));
    for (actor, bag, id, uses) in [(1, &first, tool.id(), 2), (2, &second, other.id(), 3)] {
        let saved = game.own_inventory_item(actor, bag, id).unwrap();
        assert_eq!(saved.base_fields().unwrap().uses.unwrap(), uses);
    }
    game.bodies.get_mut(&3).unwrap().on_fire = true;
    game.inventory.remove_item(&second, other.id()).unwrap();
    assert!(game.finish_fire_action(2, b).is_err());
    assert!(game.player_on_fire(3));
}

#[test]
fn water_rechecks_distance_and_safehouse_permission_before_debit() {
    let (mut game, _) = setup();
    let state = br#"{"factions":{},"houses":{"220":{"roster":{"title":"Home","owner":"Alice","members":{}},"rect":{"x":10755,"y":9411,"w":1,"h":1},"hit_points":0,"created":900,"visited":900,"respawn":{}}},"zones":{}}"#;
    game.inventory.store_mut().set_meta("m7:groups:v1", state).unwrap();
    game.load_services().unwrap();
    game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &nec_proto::Login {
        username: "water".into(),
        password: crate::game::services::FIXTURE_VERIFIER.into(),
        client_version: "42.23.0".into(),
        auth_type: 1,
    }).unwrap();
    join(&mut game, 1, "water", SIDE);
    join(&mut game, 2, "inside", HOT);
    join(&mut game, 3, "outside", COLD);
    assert!(!game.house_interaction_allowed(1, HOT.0, HOT.1));
    for id in [2, 3] {
        game.bodies.get_mut(&id).unwrap().on_fire = true;
    }
    let (container, bucket) = give(&mut game, 1, "Base.Bucket");
    let fluid = FluidContainer::filled(10.0, "", "Water", 2.5).unwrap();
    let item = fluid.write_item(&bucket).unwrap();
    let id = item.id();
    game.inventory.insert_item(&container, item).unwrap();
    let job = stock_job(&game, 1, &[HOT, COLD], &container, id);
    game.positions.insert(1, center((10765, 9411, 0)));
    game.finish_fire_action(1, job.clone()).unwrap();
    assert!(game.player_on_fire(3));
    game.positions.insert(1, center(SIDE));
    game.finish_fire_action(1, job).unwrap();
    assert!(game.player_on_fire(2));
    assert!(!game.player_on_fire(3));
    let item = game.own_inventory_item(1, &container, id).unwrap();
    assert!((game.inventory_fluid(&item).unwrap().amount() - 1.5).abs() < 0.0001);
}

#[test]
fn tainted_water_pays_once_per_character_square_in_admitted_order() {
    let (mut game, _) = setup();
    join(&mut game, 1, "water", SIDE);
    for (player, name, at) in [(2, "first", COLD), (3, "next", HOT), (4, "left", SIDE)] {
        join(&mut game, player, name, at);
        game.bodies.get_mut(&player).unwrap().on_fire = true;
    }
    let (container, bucket) = give(&mut game, 1, "Base.Bucket");
    let fluid = FluidContainer::filled(10.0, "", "TaintedWater", 2.4).unwrap();
    let item = fluid.write_item(&bucket).unwrap();
    let id = item.id();
    game.inventory.insert_item(&container, item).unwrap();
    let job = stock_job(&game, 1, &[COLD, COLD, HOT, SIDE], &container, id);
    game.finish_fire_action(1, job).unwrap();
    assert!(!game.player_on_fire(2) && !game.player_on_fire(3));
    assert!(game.player_on_fire(4));
    let item = game.own_inventory_item(1, &container, id).unwrap();
    assert!((game.inventory_fluid(&item).unwrap().amount() - 0.4).abs() < 0.0001);
}

#[test]
fn entry_and_stop_in_one_update_keep_wound_and_publish_only_cleared_fire() {
    let (mut game, _) = setup();
    join(&mut game, 1, "same-update", HOT);
    join(&mut game, 2, "viewer", SIDE);
    game.on_player_motion(PacketType::PlayerUpdateUnreliable, 1, &motion(HOT, 0, 0));
    game.fires.characters.get_mut(&1).unwrap().rng = seed_where(|mut rng| {
        if rng.below(23) != 0 {
            return false;
        }
        rng.below(17);
        rng.below(1 << 20);
        rng.below(133) == 0
    });
    assert!(game.ignite(HOT, false, 100, true));
    game.outbox.clear();
    advance(&mut game, 3.0);
    assert_damage(&game, 1, 3.0 * 0.228);
    let profile = saved(&game, "same-update");
    assert!(!profile.on_fire);
    assert_eq!(
        profile
            .condition
            .body
            .parts
            .iter()
            .filter(|part| part.need_burn_wash)
            .count(),
        1
    );
    assert!(game
        .outbox
        .iter()
        .any(|packet| packet.kind == PacketType::ObjectChange
            && packet.target == Target::Player(1)
            && packet.payload == [1, 0, 1, 34]));
    assert!(game
        .outbox
        .iter()
        .filter(|packet| packet.kind == PacketType::PlayerUpdateReliable)
        .all(
            |packet| PlayerPosition::movement_flags(&packet.payload).unwrap()
                & PlayerPosition::ON_FIRE
                == 0
        ));
}

#[test]
fn carried_fire_uses_normal_death_and_does_not_survive_replacement() {
    let (mut game, _) = setup();
    join(&mut game, 1, "mortal", COLD);
    let multiplier: f32 = Part::ALL.into_iter().map(Part::damage_modifier).sum();
    let body = game.bodies.get_mut(&1).unwrap();
    body.on_fire = true;
    for part in &mut body.condition.body.parts {
        part.health = 100.0 - 99.7 / multiplier;
    }
    assert!(body.overall() > 0.0);
    advance(&mut game, 3.0);
    assert!(game.dead.contains(&1));
    assert!(!game.fires.characters.contains_key(&1));
    assert!(!game.bodies.contains_key(&1));
    assert!(game
        .outbox
        .iter()
        .any(|packet| packet.kind == PacketType::PlayerDeath));
    assert!(game.resume_profile(1, "mortal", 0).is_none());
    join(&mut game, 1, "mortal", COLD);
    assert!(!game.player_on_fire(1));
}

#[test]
fn burn_severity_and_legacy_profile_defaults_are_stock_compatible() {
    let mut wound_index = None;
    let mut normal = 0.0;
    for (severity, scale) in [(2, 1.0), (1, 0.5), (3, 1.5)] {
        let mut body = BodyHealth::default();
        ignite_player(&mut body, &mut Rng::new(3), severity);
        let (index, wound) = body
            .condition
            .body
            .parts
            .iter()
            .enumerate()
            .find(|(_, part)| part.need_burn_wash)
            .unwrap();
        if severity == 2 {
            wound_index = Some(index);
            normal = wound.burn_time;
        }
        assert_eq!(wound_index, Some(index));
        assert_eq!(wound.burn_time, normal * scale);
        assert!((50.0 * scale..100.0 * scale).contains(&wound.burn_time));
    }
    let profile = SavedProfile {
        self_cheats: Default::default(),
        admin_overrides: [false; 3],
        position: (1.0, 2.0, 0.0),
        hands: (7, 8),
        on_fire: true,
        descriptor: vec![],
        visual: vec![],
        condition: nec_proto::health::Condition::default(),
    };
    let mut legacy = profile.encode();
    // V6 appends a counted self-power list after the three V5 overrides.
    // Reconstruct V5 before exercising the older override layouts.
    assert_eq!(legacy[0], 6);
    assert!(legacy.ends_with(&0_i32.to_be_bytes()));
    legacy.truncate(legacy.len() - 4);
    assert!(SavedProfile::decode(&legacy).is_err());
    legacy[0] = 5;
    let v5 = SavedProfile::decode(&legacy).unwrap();
    assert!(v5.on_fire);
    assert_eq!(v5.self_cheats, Default::default());
    assert_eq!(v5.admin_overrides, [false; 3]);
    *legacy.last_mut().unwrap() = 2;
    assert!(SavedProfile::decode(&legacy).is_err());
    legacy.pop();
    assert!(SavedProfile::decode(&legacy).is_err());
    legacy[0] = 4;
    let last = legacy.len() - 2;
    legacy[last] = 1;
    assert_eq!(SavedProfile::decode(&legacy).unwrap().admin_overrides, [true, false, false]);
    legacy[last] = 0;
    assert_eq!(legacy.pop(), Some(0));
    assert!(SavedProfile::decode(&legacy).is_err());
    assert_eq!(legacy.pop(), Some(0));
    legacy[0] = 3;
    let v3 = SavedProfile::decode(&legacy).unwrap();
    assert!(v3.on_fire);
    assert_eq!(v3.admin_overrides, [false; 3]);
    legacy.pop();
    legacy[0] = 2;
    let old = SavedProfile::decode(&legacy).unwrap();
    assert_eq!(old.hands, (7, 8));
    assert!(!old.on_fire);
    legacy.truncate(legacy.len() - 8);
    legacy[0] = 1;
    let oldest = SavedProfile::decode(&legacy).unwrap();
    assert_eq!(oldest.hands, (-1, -1));
    assert!(!oldest.on_fire);
}
