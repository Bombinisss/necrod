use super::*;
use nec_game::fixtures::{self, FakeMap};
use nec_game::inventory::Inventory;
use nec_game::loot::LootTables;
use nec_persist::{MemoryStore, SqliteStore, Store};
use nec_proto::inventory::TransactionState;
use nec_proto::timed_action::NetTimedAction;

const ACTOR: i16 = 1;
const AT: (f32, f32, f32) = (60.5, 0.5, 0.0);

fn game(store: Box<dyn Store>) -> Game {
    let media = nec_game::find_media_dir().expect("installed stock content");
    let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
    let catalog = ItemCatalog::from_scripts(&scripts);
    Game::new(Inventory::new(
        Box::new(FakeMap),
        store,
        catalog,
        LootTables::default(),
        91,
    ))
}

fn join(game: &mut Game) {
    let descriptor = nec_proto::default_survivor_desc("shooter", "");
    game.prepare_character(ACTOR, "shooter", 0, &[], &descriptor, &[])
        .unwrap();
    game.player_ready(ACTOR, AT);
}

fn root() -> ContainerId {
    ContainerId::PlayerInventory { player: ACTOR }
}

fn give(game: &mut Game, name: &str, id: i32, count: i32) -> ItemRecord {
    let registry = game.inventory.catalog().lookup(name).unwrap();
    let item = game
        .inventory
        .build_item(registry, id)
        .unwrap()
        .with_current_ammo_count(count)
        .unwrap();
    game.inventory.insert_item(&root(), item.clone()).unwrap();
    item
}

fn owned(game: &mut Game, id: i32) -> Option<ItemRecord> {
    game.own_inventory_item(ACTOR, &root(), id)
}

#[test]
fn recoil_strain_uses_the_saved_fire_mode_and_native_recoil_pad_changes() {
    use nec_game::body_damage::Part;
    use nec_proto::health::ENDURANCE;

    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    game.bodies.get_mut(&ACTOR).unwrap().condition.set_skill_level("Strength", 5);
    let automatic = give(&mut game, "Base.AssaultRifle", 100, 1);
    let single = give(&mut game, "Base.AssaultRifle2", 101, 1);
    give(&mut game, "Base.RecoilPad", 102, 0);
    give(&mut game, "Base.Screwdriver", 103, 0);
    let parts = [Part::HandR, Part::ForeArmR, Part::UpperArmR, Part::HandL, Part::ForeArmL, Part::UpperArmL];
    let check_shot = |game: &mut Game, id: i32, expected: f32| {
        game.hands.insert(ACTOR, (id, id));
        let body = game.bodies.get_mut(&ACTOR).unwrap();
        let endurance = body.condition.stats[ENDURANCE];
        for part in parts {
            body.part_mut(part).stiffness = 0.0;
        }
        let mut packet = vec![0, 0];
        packet.extend(id.to_be_bytes());
        packet.extend([0; 6]);
        game.outbox.clear();
        game.on_attack_collision(ACTOR, &packet);
        assert!(!game.outbox.iter().any(|out| out.kind == PacketType::PlayerDamage));
        let body = game.bodies.get_mut(&ACTOR).unwrap();
        assert_eq!(body.condition.stats[ENDURANCE], endurance);
        for (part, ratio) in parts.into_iter().zip([1.0, 1.0, 1.0, 0.1, 0.1, 0.0]) {
            let actual = body.part_mut(part).stiffness;
            assert!((actual - expected * ratio).abs() < 0.000001, "{part:?}: {actual}");
        }
    };

    let factor = game.sandbox.muscle_strain_factor as f32;
    let rifle_strain = 15.0 * 0.05 * factor;
    assert_eq!(automatic.weapon().unwrap().fire_mode.as_deref(), Some("Auto"));
    check_shot(&mut game, automatic.id(), rifle_strain * 0.5);
    game.health_sync.get_mut(&ACTOR).unwrap()[2] = 2_000;
    game.tick_condition_sync(1_999);
    assert!(!game.outbox.iter().any(|out| out.kind == PacketType::PlayerDamage));
    game.tick_condition_sync(2_000);
    assert!(game.outbox.iter().any(|out| {
        out.kind == PacketType::PlayerDamage && out.target == Target::Player(ACTOR)
    }));

    let mut tail = automatic.weapon().unwrap();
    tail.fire_mode = Some("Single".into());
    game.inventory
        .apply_item_edits(
            &[ItemEdit {
                container: root(),
                remove: Some(automatic.id()),
                insert: Some(automatic.with_weapon(&tail).unwrap()),
            }],
            vec![],
        )
        .unwrap();
    check_shot(&mut game, automatic.id(), rifle_strain);
    check_shot(&mut game, single.id(), 20.0 * 0.05 * factor);

    assert_eq!(
        action(&mut game, 1, "ISUpgradeWeapon", &[("weapon", 101), ("part", 102)], None).state,
        TransactionState::Accept
    );
    finish(&mut game, 1);
    assert_eq!(owned(&mut game, 101).unwrap().weapon().unwrap().recoil_delay, 18);
    check_shot(&mut game, single.id(), 18.0 * 0.05 * factor);

    assert_eq!(
        action(&mut game, 2, "ISRemoveWeaponUpgrade", &[("weapon", 101)], Some("RecoilPad")).state,
        TransactionState::Accept
    );
    finish(&mut game, 2);
    assert_eq!(owned(&mut game, 101).unwrap().weapon().unwrap().recoil_delay, 20);
    check_shot(&mut game, single.id(), 20.0 * 0.05 * factor);
}

#[test]
fn firearm_accuracy_matches_the_stock_short_revolver_input_matrix() {
    use nec_game::firearm_aim::AimRecovery;
    use nec_proto::zombie::PlayerPosition;

    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    let revolver = give(&mut game, "Base.Revolver_Short", 101, 1);
    game.hands.insert(ACTOR, (revolver.id(), -1));
    let target: i16 = 2;
    for (distance, delay, movement, pain, target_flags, expected) in [
        (2.0, 0.0, 0.0, 0.0, 0, 100),
        (3.5, 0.0, 0.0, 0.0, 0, 65),
        (4.0, 0.0, 0.0, 0.0, 0, 60),
        (8.0, 0.0, 0.0, 0.0, 0, 35),
        (6.0, 10.0, 0.0, 0.0, 0, 34),
        (6.0, 25.0, 0.0, 0.0, 0, 18),
        (6.0, 0.0, 20.0, 0.0, 0, 33),
        (6.0, 0.0, 0.0, 20.0, 0, 43),
        (6.0, 0.0, 0.0, 0.0, PlayerPosition::RUNNING, 30),
        (6.0, 0.0, 0.0, 0.0, PlayerPosition::SPRINTING, 20),
        (6.0, 10.0, 20.0, 20.0, PlayerPosition::RUNNING, 5),
    ] {
        let position = (AT.0 + distance, AT.1, AT.2);
        game.positions.insert(target, position);
        let mut motion = target.to_be_bytes().to_vec();
        motion.push(0);
        for coordinate in [position.0, position.1, position.2].repeat(2) {
            motion.extend(coordinate.to_be_bytes());
        }
        motion.push(0);
        motion.extend(target_flags.to_be_bytes());
        motion.extend([0, 0, 0xff, 0xff]);
        game.latest_player_motion.insert(target, motion);
        game.player_aim_movement.insert(ACTOR, movement);
        game.bodies.get_mut(&ACTOR).unwrap()
            .part_mut(nec_game::body_damage::Part::HandR).additional_pain = pain;
        game.player_aiming_since.insert(
            ACTOR,
            (revolver.id(), game.now_ms(), Some(AimRecovery { delay, recoil: 0.0 })),
        );
        assert_eq!(
            game.firearm_pvp_hit_chance(ACTOR, target, revolver.id()),
            Some(expected),
            "distance={distance}, delay={delay}, movement={movement}, pain={pain}, flags={target_flags}",
        );
    }
}

#[test]
fn shotgun_accuracy_matches_the_stock_js2000_sight_curve() {
    use nec_game::firearm_aim::AimRecovery;

    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    let shotgun = give(&mut game, "Base.Shotgun", 101, 1);
    game.hands.insert(ACTOR, (shotgun.id(), -1));
    let target: i16 = 2;
    for (distance, delay, expected) in [
        (2.0, 0.0, 100),
        (3.5, 0.0, 67),
        (5.5, 0.0, 80),
        (8.0, 0.0, 65),
        (10.0, 0.0, 55),
        (12.0, 0.0, 44),
        (5.5, 40.0, 50),
        (8.0, 20.0, 45),
    ] {
        game.positions.insert(target, (AT.0 + distance, AT.1, AT.2));
        game.player_aiming_since.insert(
            ACTOR,
            (shotgun.id(), game.now_ms(), Some(AimRecovery { delay, recoil: 0.0 })),
        );
        assert_eq!(
            game.firearm_pvp_hit_chance(ACTOR, target, shotgun.id()),
            Some(expected),
            "distance={distance}, delay={delay}",
        );
    }
}

#[test]
fn firearm_accuracy_uses_stress_moodle_with_nicotine_withdrawal() {
    use nec_proto::health::{NICOTINE_WITHDRAWAL, STRESS};

    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    let pistol = give(&mut game, "Base.Pistol", 101, 1);
    game.hands.insert(ACTOR, (pistol.id(), -1));
    let target = 2;
    game.positions.insert(target, (AT.0 + 4.0, AT.1, AT.2));

    assert_eq!(game.firearm_pvp_hit_chance(ACTOR, target, pistol.id()), Some(46));
    game.bodies.get_mut(&ACTOR).unwrap().condition.stats[STRESS] = 0.3;
    assert_eq!(game.firearm_pvp_hit_chance(ACTOR, target, pistol.id()), Some(40));
    game.bodies.get_mut(&ACTOR).unwrap().condition.stats[NICOTINE_WITHDRAWAL] = 0.3;
    assert_eq!(game.firearm_pvp_hit_chance(ACTOR, target, pistol.id()), Some(34));
}

fn action(
    game: &mut Game,
    id: i8,
    kind: &str,
    items: &[(&str, i32)],
    slot: Option<&str>,
) -> NetTimedAction {
    fn utf(out: &mut Vec<u8>, value: &str) {
        out.extend((value.len() as u16).to_be_bytes());
        out.extend(value.as_bytes());
    }
    let mut data = vec![id as u8, 1, 0, 0];
    utf(&mut data, kind);
    utf(&mut data, "");
    data.extend((1 + items.len() as i32 + i32::from(slot.is_some())).to_be_bytes());
    data.push(1);
    utf(&mut data, "character");
    data.extend([8, 0, 1, 0]);
    for (key, id) in items {
        data.push(1);
        utf(&mut data, key);
        data.push(6);
        data.extend(ContainerId::PlayerInventory { player: 0 }.encode());
        data.extend(id.to_be_bytes());
    }
    if let Some(slot) = slot {
        data.push(1);
        utf(&mut data, "partType");
        data.push(1);
        utf(&mut data, slot);
    }
    game.outbox.clear();
    game.on_net_timed_action("127.0.0.1:1".parse().unwrap(), ACTOR, &data);
    let reply = game
        .outbox
        .iter()
        .find(|out| out.kind == PacketType::NetTimedAction)
        .unwrap();
    NetTimedAction::decode(&reply.payload).unwrap()
}

fn step(game: &mut Game, id: i8) {
    let due = game.timed.iter().find(|job| job.id == id).unwrap().due_ms;
    game.skew_ms += due.saturating_sub(game.now_ms()) + 1;
    game.tick();
}

fn finish(game: &mut Game, id: i8) {
    for _ in 0..16 {
        if !game.timed.iter().any(|job| job.id == id) {
            break;
        }
        step(game, id);
    }
    assert!(game
        .outbox
        .iter()
        .any(|out| out.kind == PacketType::NetTimedAction
            && NetTimedAction::decode(&out.payload)
                .is_ok_and(|reply| reply.id == id && reply.state == TransactionState::Done)));
}

#[test]
fn firearm_aim_recovery_stays_paused_until_a_rack_finishes_or_is_cancelled() {
    use nec_game::firearm_aim::AimRecovery;

    for cancel in [false, true] {
        let mut game = game(Box::new(MemoryStore::new()));
        join(&mut game);
        let pistol = give(&mut game, "Base.Pistol", 101, 1);
        game.hands.insert(ACTOR, (pistol.id(), -1));
        let target = 2;
        game.positions.insert(target, (AT.0 + 4.0, AT.1, AT.2));

        assert_eq!(
            action(&mut game, 3, "ISRackFirearm", &[("gun", pistol.id())], None).duration,
            Some(-1)
        );
        game.player_aiming_since.insert(
            ACTOR,
            (pistol.id(), game.now_ms(), Some(AimRecovery { delay: 30.0, recoil: 5.0 })),
        );
        let before = game.firearm_pvp_hit_chance(ACTOR, target, pistol.id()).unwrap();
        if cancel {
            game.skew_ms += 600;
            assert_eq!(game.firearm_pvp_hit_chance(ACTOR, target, pistol.id()), Some(before));
            game.cancel_timed_action(ACTOR, 3);
        } else {
            finish(&mut game, 3);
        }
        let (_, _, settled) = game.player_aiming_since[&ACTOR];
        let settled = settled.unwrap();
        assert_eq!(settled.delay, 30.0);
        assert_eq!(settled.recoil, 0.0);
        assert_eq!(game.firearm_pvp_hit_chance(ACTOR, target, pistol.id()), Some(before));
        game.skew_ms += 1_000;
        assert!(game.firearm_pvp_hit_chance(ACTOR, target, pistol.id()).unwrap() > before);
    }
}

fn int_at(packet: &Outgoing, extra: usize) -> i32 {
    let at = 2 + root().encode().len() + extra;
    i32::from_be_bytes(packet.payload[at..at + 4].try_into().unwrap())
}

#[test]
fn stock_firearms_loaded_weight_follows_equipment_and_a_shot_updates_both_players() {
    use nec_proto::item::{BaseFields, ItemAttachment};

    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    let observer = nec_proto::default_survivor_desc("observer", "");
    game.prepare_character(2, "observer", 0, &[], &observer, &[])
        .unwrap();
    game.player_ready(2, (61.5, 0.5, 0.0));
    game.remote_players.insert((2, ACTOR));

    let pistol = give(&mut game, "Base.Pistol", 100, 5);
    let mut tail = pistol.weapon().unwrap();
    tail.contains_clip = true;
    tail.round_chambered = true;
    let loaded = pistol.with_weapon(&tail).unwrap();
    game.inventory.remove_item(&root(), pistol.id()).unwrap();
    game.inventory.insert_item(&root(), loaded.clone()).unwrap();
    let weight = |game: &Game, expected: f32| {
        let hands = game.hands.get(&ACTOR).copied().unwrap_or((-1, -1));
        let actual =
            game.inventory
                .player_carry_weight(ACTOR, |id| id == hands.0 || id == hands.1, 0.3);
        assert!((actual - expected).abs() < 1e-5, "{actual} != {expected}");
    };
    weight(&game, 1.82);
    game.hands.insert(ACTOR, (100, -1));
    weight(&game, 1.82 * 0.3);
    game.hands.insert(ACTOR, (100, 100));
    weight(&game, 1.82 * 0.3);
    game.hands.remove(&ACTOR);

    let hotbar = loaded
        .with_attachment(&ItemAttachment {
            slot: 0,
            slot_type: "Holster Right".into(),
            model: "Holster Right".into(),
        })
        .unwrap();
    game.inventory.remove_item(&root(), 100).unwrap();
    game.inventory.insert_item(&root(), hotbar).unwrap();
    weight(&game, 1.82 * 0.7);
    game.hands.insert(ACTOR, (100, -1));
    weight(&game, 1.82 * 0.3);
    game.hands.remove(&ACTOR);

    let bag = give(&mut game, "Base.Bag_Schoolbag", 200, 0);
    let bag_id = ContainerId::InventoryContainer {
        player: ACTOR,
        world_item_id: bag.id(),
    };
    game.inventory.remove_item(&root(), 100).unwrap();
    game.inventory.insert_item(&bag_id, loaded.clone()).unwrap();
    weight(&game, 1.0 + 1.82);
    game.hands.insert(ACTOR, (200, -1));
    weight(&game, 0.3 + 1.82 * 0.3);
    game.inventory.remove_item(&bag_id, 100).unwrap();
    game.inventory.remove_item(&root(), 200).unwrap();
    game.inventory.insert_item(&root(), loaded).unwrap();
    game.hands.insert(ACTOR, (100, -1));

    let registry = game.inventory.catalog().lookup("Base.Sheet").unwrap();
    let ballast = ItemRecord::fresh_with(
        registry,
        300,
        &BaseFields {
            weight: Some(12.003 - 1.82 * 0.3),
            ..BaseFields::default()
        },
    );
    game.inventory.insert_item(&root(), ballast).unwrap();
    weight(&game, 12.003);
    game.sync_carry_change(ACTOR);
    assert_eq!(game.reported_carry[&ACTOR], (12, 1));
    game.outbox.clear();

    // Stock PlayerHit header plus an ordinary square entry without melee contacts.
    let mut shot = vec![0, 0];
    shot.extend(100i32.to_be_bytes());
    shot.push(1);
    shot.extend(153i32.to_be_bytes());
    shot.extend(ACTOR.to_be_bytes());
    shot.push(1);
    shot.extend([0; 38]); // default Character, Player and AttackVars fields
    shot.extend(100i32.to_be_bytes());
    shot.extend([0, 0]); // no hit data or tracers
    for coordinate in [AT.0, AT.1, AT.2] {
        shot.extend(coordinate.to_be_bytes());
    }
    game.on_player_hit(ACTOR, &shot);
    let fired = owned(&mut game, 100).unwrap();
    assert_eq!(fired.current_ammo_count(), Some(4));
    assert!(fired.weapon().unwrap().round_chambered);
    weight(&game, 11.997);
    assert_eq!(game.reported_carry[&ACTOR], (12, 0));
    // The shot clears Heavy Load, and the fixture remains barefoot.
    let expected_walk = (0.8f32 * 0.925 * 0.85).to_be_bytes();
    for player in [ACTOR, 2] {
        let injury = game
            .outbox
            .iter()
            .find(|out| {
                out.kind == PacketType::PlayerInjuries && out.target == Target::Player(player)
            })
            .unwrap();
        assert_eq!(&injury.payload[..2], &ACTOR.to_be_bytes());
        assert_eq!(&injury.payload[14..18], &expected_walk);
    }
}

#[test]
fn stock_firearms_magazine_steps_interrupt_compete_and_retry_without_losing_rounds() {
    let (store, fail) = fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = game(store);
    join(&mut game);
    give(&mut game, "Base.9mmClip", 100, 0);
    for id in 101..104 {
        give(&mut game, "Base.Bullets9mm", id, 0);
    }
    let bag = give(&mut game, "Base.Bag_Schoolbag", 200, 0);
    let bag_id = ContainerId::InventoryContainer {
        player: ACTOR,
        world_item_id: bag.id(),
    };
    let round = game.inventory.remove_item(&root(), 103).unwrap();
    game.inventory.insert_item(&bag_id, round).unwrap();

    assert_eq!(
        action(
            &mut game,
            1,
            "ISLoadBulletsInMagazine",
            &[("magazine", 100)],
            None
        )
        .duration,
        Some(-1)
    );
    assert_eq!(
        action(
            &mut game,
            2,
            "ISUnloadBulletsFromMagazine",
            &[("magazine", 100)],
            None
        )
        .state,
        TransactionState::Reject
    );
    step(&mut game, 1);
    assert_eq!(owned(&mut game, 100).unwrap().current_ammo_count(), Some(1));
    let fields = game
        .outbox
        .iter()
        .find(|out| out.kind == PacketType::SyncItemFields)
        .unwrap();
    assert!(fields.ordered_with_profile);
    assert_eq!(int_at(fields, 20), 1);
    game.on_net_timed_action(
        "127.0.0.1:1".parse().unwrap(),
        ACTOR,
        &NetTimedAction::reject(1, 0).encode(),
    );
    assert!(game.timed.is_empty());
    assert!(owned(&mut game, 101).is_none());
    assert!(owned(&mut game, 102).is_some());

    assert_eq!(
        action(
            &mut game,
            3,
            "ISLoadBulletsInMagazine",
            &[("magazine", 100)],
            None
        )
        .state,
        TransactionState::Accept
    );
    let Effect::Firearm(mut job) = game.timed.pop().unwrap().effect else {
        unreachable!()
    };
    game.outbox.clear();
    fail();
    assert!(game.advance_firearm_action(ACTOR, &mut job).is_err());
    assert!(game.outbox.is_empty());
    assert_eq!(owned(&mut game, 100).unwrap().current_ammo_count(), Some(1));
    assert!(owned(&mut game, 102).is_some());
    assert!(game
        .advance_firearm_action(ACTOR, &mut job)
        .unwrap()
        .is_some());
    assert!(game
        .advance_firearm_action(ACTOR, &mut job)
        .unwrap()
        .is_some());
    assert_eq!(owned(&mut game, 100).unwrap().current_ammo_count(), Some(3));
    assert!(game.inventory.items_in(&bag_id).unwrap().is_empty());

    assert_eq!(
        action(
            &mut game,
            4,
            "ISUnloadBulletsFromMagazine",
            &[("magazine", 100)],
            None
        )
        .state,
        TransactionState::Accept
    );
    finish(&mut game, 4);
    assert_eq!(owned(&mut game, 100).unwrap().current_ammo_count(), Some(0));
    let rounds = game.loose_ammo(
        ACTOR,
        game.inventory.catalog().lookup("Base.Bullets9mm").unwrap(),
        10,
    );
    assert_eq!(rounds.len(), 3);
    assert!(rounds.iter().all(|round| round.id > 103));
}

#[test]
fn stock_firearms_clip_rack_shot_ejection_and_parts_survive_cold_reload() {
    let path = std::env::temp_dir().join(format!("necrod-firearm-test-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut game = game(Box::new(SqliteStore::open(&path).unwrap()));
    join(&mut game);
    let pistol = give(&mut game, "Base.Pistol", 100, 0);
    let timing = |weapon: &WeaponTail| (weapon.aiming_time, weapon.reload_time);
    let bare = pistol.weapon().unwrap();
    assert_eq!(timing(&bare), (25, 30));
    let mut legacy = bare;
    legacy.aiming_time = 0;
    legacy.reload_time = 0;
    let legacy = ItemRecord::fresh_weapon(pistol.registry_id(), 104, &legacy);
    game.inventory.insert_item(&root(), legacy).unwrap();
    give(&mut game, "Base.9mmClip", 101, 5);
    let sight = give(&mut game, "Base.TritiumSights", 102, 0);
    let tool = give(&mut game, "Base.Screwdriver", 103, 0);
    let mut broken = tool.clone();
    broken.set_condition(0).unwrap();
    game.inventory
        .apply_item_edits(
            &[ItemEdit {
                container: root(),
                remove: Some(103),
                insert: Some(broken),
            }],
            vec![],
        )
        .unwrap();
    game.hands.insert(ACTOR, (100, -1));

    assert_eq!(
        action(
            &mut game,
            1,
            "ISUpgradeWeapon",
            &[("weapon", 100), ("part", 102)],
            None
        )
        .state,
        TransactionState::Reject
    );
    game.inventory
        .apply_item_edits(
            &[ItemEdit {
                container: root(),
                remove: Some(103),
                insert: Some(tool),
            }],
            vec![],
        )
        .unwrap();
    assert_eq!(
        action(
            &mut game,
            2,
            "ISUpgradeWeapon",
            &[("weapon", 100), ("part", 102)],
            None
        )
        .duration,
        Some(1000)
    );
    finish(&mut game, 2);
    assert!(owned(&mut game, 102).is_none());
    let mounted = owned(&mut game, 100).unwrap().weapon().unwrap();
    assert_eq!(mounted.attachments, [sight.clone()]);
    assert_eq!(timing(&mounted), (22, 30));
    let fields = game
        .outbox
        .iter()
        .find(|out| out.kind == PacketType::SyncHandWeaponFields)
        .unwrap();
    assert_eq!((int_at(fields, 36), int_at(fields, 28)), (22, 30));
    assert!(fields
        .payload
        .windows(sight.as_bytes().len())
        .any(|bytes| bytes == sight.as_bytes()));

    assert_eq!(
        action(
            &mut game,
            3,
            "ISInsertMagazine",
            &[("gun", 100), ("magazine", 101)],
            None
        )
        .duration,
        Some(-1)
    );
    finish(&mut game, 3);
    assert!(owned(&mut game, 101).is_none());
    let inserted = owned(&mut game, 100).unwrap();
    assert_eq!(inserted.current_ammo_count(), Some(5));
    assert!(inserted.weapon().unwrap().contains_clip);
    let fields = game
        .outbox
        .iter()
        .find(|out| out.kind == PacketType::SyncHandWeaponFields)
        .unwrap();
    assert_eq!(int_at(fields, 4), 5);
    assert!(fields.ordered_with_profile);

    assert_eq!(
        action(&mut game, 4, "ISRackFirearm", &[("gun", 100)], None).duration,
        Some(-1)
    );
    finish(&mut game, 4);
    let racked = owned(&mut game, 100).unwrap();
    assert_eq!(racked.current_ammo_count(), Some(4));
    assert!(racked.weapon().unwrap().round_chambered);
    game.charge_firearm_shot(ACTOR, 100).unwrap();
    let fired = owned(&mut game, 100).unwrap();
    assert_eq!(fired.current_ammo_count(), Some(3));
    let fired_tail = fired.weapon().unwrap();
    assert!(fired_tail.round_chambered);
    assert_eq!(timing(&fired_tail), (22, 30));

    drop(game);
    let mut game = self::game(Box::new(SqliteStore::open(&path).unwrap()));
    game.resume_profile(ACTOR, "shooter", 0).unwrap();
    game.player_ready(ACTOR, AT);
    assert_eq!(game.hands[&ACTOR], (100, -1));
    assert_eq!(owned(&mut game, 100).unwrap(), fired);
    assert_eq!(
        timing(&owned(&mut game, 104).unwrap().weapon().unwrap()),
        (0, 0)
    );
    assert!(game.firearm_spent.is_empty());
    assert_eq!(
        action(&mut game, 5, "ISEjectMagazine", &[("gun", 100)], None).state,
        TransactionState::Accept
    );
    finish(&mut game, 5);
    let ejected = game
        .inventory
        .player_inventory(ACTOR)
        .unwrap()
        .items
        .into_iter()
        .find(|item| item.registry_id() == game.inventory.catalog().lookup("Base.9mmClip").unwrap())
        .unwrap();
    assert_ne!(ejected.id(), 101);
    assert_eq!(ejected.current_ammo_count(), Some(3));
    let gun = owned(&mut game, 100).unwrap();
    assert_eq!(gun.current_ammo_count(), Some(0));
    assert!(!gun.weapon().unwrap().contains_clip && gun.weapon().unwrap().round_chambered);

    assert_eq!(
        action(
            &mut game,
            6,
            "ISRemoveWeaponUpgrade",
            &[("weapon", 100)],
            Some("Scope")
        )
        .state,
        TransactionState::Accept
    );
    finish(&mut game, 6);
    assert_eq!(owned(&mut game, 102).unwrap(), sight);
    let gun = owned(&mut game, 100).unwrap().weapon().unwrap();
    assert!(gun.attachments.is_empty());
    assert_eq!(timing(&gun), (25, 30));
    drop(game);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn stock_firearms_next_pump_can_start_during_the_previous_completion_delay() {
    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    give(&mut game, "Base.Shotgun", 100, 2);
    game.hands.insert(ACTOR, (100, -1));
    assert_eq!(
        action(&mut game, 1, "ISRackFirearm", &[("gun", 100)], None).state,
        TransactionState::Accept
    );
    step(&mut game, 1);
    assert!(owned(&mut game, 100).unwrap().weapon().unwrap().round_chambered);
    assert!(game.timed.iter().any(|job| job.id == 1));

    game.charge_firearm_shot(ACTOR, 100).unwrap();
    assert_eq!(
        action(&mut game, 2, "ISRackFirearm", &[("gun", 100)], None).state,
        TransactionState::Accept
    );
    finish(&mut game, 2);
    let gun = owned(&mut game, 100).unwrap();
    assert_eq!(gun.current_ammo_count(), Some(0));
    assert!(gun.weapon().unwrap().round_chambered);
    assert!(!game.firearm_spent.contains_key(&(ACTOR, 100)));
}

#[test]
fn stock_rifle_magazines_consume_installed_loose_rounds() {
    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    for (action_id, magazine_id, mag, round) in [
        (1, 100, "Base.556Clip", "Base.556Bullets"),
        (2, 102, "Base.M14Clip", "Base.308Bullets"),
    ] {
        give(&mut game, mag, magazine_id, 0);
        give(&mut game, round, magazine_id + 1, 0);
        assert_eq!(
            action(
                &mut game,
                action_id,
                "ISLoadBulletsInMagazine",
                &[("magazine", magazine_id)],
                None,
            )
            .state,
            TransactionState::Accept
        );
        finish(&mut game, action_id);
        assert_eq!(
            owned(&mut game, magazine_id).unwrap().current_ammo_count(),
            Some(1)
        );
        assert!(owned(&mut game, magazine_id + 1).is_none());
    }

    give(&mut game, "Base.L94_Rifle", 104, 0);
    give(&mut game, "Base.3030Bullets", 105, 0);
    game.hands.insert(ACTOR, (104, 104));
    assert_eq!(
        action(&mut game, 3, "ISReloadWeaponAction", &[("gun", 104)], None).state,
        TransactionState::Accept
    );
    finish(&mut game, 3);
    assert_eq!(owned(&mut game, 104).unwrap().current_ammo_count(), Some(1));
    assert!(owned(&mut game, 105).is_none());
}

#[test]
fn stock_firearms_internal_feed_consumes_live_rounds_and_racks_spent_without_creating_ammo() {
    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    let shotgun = give(&mut game, "Base.Shotgun", 100, 0);
    for id in 101..104 {
        give(&mut game, "Base.ShotgunShells", id, 0);
    }
    game.hands.insert(ACTOR, (shotgun.id(), -1));
    assert_eq!(
        action(&mut game, 1, "ISReloadWeaponAction", &[("gun", 100)], None).state,
        TransactionState::Accept
    );
    finish(&mut game, 1);
    assert_eq!(owned(&mut game, 100).unwrap().current_ammo_count(), Some(3));
    assert_eq!(
        action(&mut game, 2, "ISRackFirearm", &[("gun", 100)], None).state,
        TransactionState::Accept
    );
    finish(&mut game, 2);
    game.charge_firearm_shot(ACTOR, 100).unwrap();
    assert!(game.firearm_spent[&(ACTOR, 100)].chambered);
    assert!(
        !owned(&mut game, 100)
            .unwrap()
            .weapon()
            .unwrap()
            .round_chambered
    );
    assert_eq!(
        action(&mut game, 3, "ISRackFirearm", &[("gun", 100)], None).state,
        TransactionState::Accept
    );
    finish(&mut game, 3);
    assert!(!game.firearm_spent.contains_key(&(ACTOR, 100)));
    assert_eq!(owned(&mut game, 100).unwrap().current_ammo_count(), Some(1));
    assert_eq!(
        action(
            &mut game,
            4,
            "ISUnloadBulletsFromFirearm",
            &[("gun", 100)],
            None
        )
        .state,
        TransactionState::Accept
    );
    finish(&mut game, 4);
    let shotgun = owned(&mut game, 100).unwrap();
    assert_eq!(shotgun.current_ammo_count(), Some(0));
    assert!(shotgun.weapon().unwrap().round_chambered);
    let shells = game.loose_ammo(
        ACTOR,
        game.inventory
            .catalog()
            .lookup("Base.ShotgunShells")
            .unwrap(),
        10,
    );
    assert_eq!(shells.len(), 1);
}

#[test]
fn manual_chamber_uses_one_loose_round_and_awards_xp_once_on_all_stock_types() {
    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    for (index, (name, ammo)) in [
        ("Base.Pistol", "Base.Bullets9mm"),
        ("Base.Pistol2", "Base.Bullets45"),
        ("Base.Pistol3", "Base.Bullets44"),
        ("Base.AssaultRifle", "Base.556Bullets"),
        ("Base.AssaultRifle2", "Base.308Bullets"),
        ("Base.JS14_Rifle", "Base.556Bullets"),
        ("Base.TrapperCarbine", "Base.Bullets45"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = 100 + 2 * index as i32;
        give(&mut game, name, id, 0);
        game.hands.insert(ACTOR, (id, -1));
        let start = |game: &mut Game| action(game, 1, "ISChamberRound", &[("gun", id)], None);
        assert_eq!(start(&mut game).state, TransactionState::Reject);
        give(&mut game, ammo, id + 1, 0);
        let reply = start(&mut game);
        assert_eq!(reply.state, TransactionState::Accept, "{name}");
        assert_eq!(reply.duration, Some(2500));
        assert!(owned(&mut game, id + 1).is_some());
        game.skew_ms += 1500;
        game.tick();
        assert!(owned(&mut game, id + 1).is_some());
        assert!(
            !owned(&mut game, id)
                .unwrap()
                .weapon()
                .unwrap()
                .round_chambered
        );
        finish(&mut game, 1);
        assert!(owned(&mut game, id + 1).is_none());
        let item = owned(&mut game, id).unwrap();
        assert_eq!(item.current_ammo_count(), Some(0));
        assert!(item.weapon().unwrap().round_chambered);
        assert_eq!(
            game.bodies[&ACTOR].condition.skill_xp("Reloading"),
            (index + 1) as f32
        );
        give(&mut game, ammo, id + 1, 0);
        assert_eq!(start(&mut game).state, TransactionState::Reject);
        game.inventory.remove_item(&root(), id + 1).unwrap();
    }
}

#[test]
fn manual_chamber_checks_supported_action_and_revalidates_held_item_at_completion() {
    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    give(&mut game, "Base.Shotgun", 100, 0);
    give(&mut game, "Base.ShotgunShells", 101, 0);
    give(&mut game, "Base.Pistol", 102, 0);
    give(&mut game, "Base.Bullets9mm", 103, 0);
    game.hands.insert(ACTOR, (100, -1));
    let start = |game: &mut Game, id| action(game, 1, "ISChamberRound", &[("gun", id)], None).state;
    assert_eq!(start(&mut game, 100), TransactionState::Reject);
    assert_eq!(start(&mut game, 102), TransactionState::Reject);
    game.hands.insert(ACTOR, (102, -1));
    assert_eq!(start(&mut game, 102), TransactionState::Accept);
    game.hands.insert(ACTOR, (100, -1));
    step(&mut game, 1);
    assert!(owned(&mut game, 103).is_some());
    assert!(
        !owned(&mut game, 102)
            .unwrap()
            .weapon()
            .unwrap()
            .round_chambered
    );
    assert_eq!(game.bodies[&ACTOR].condition.skill_xp("Reloading"), 0.0);
}

#[test]
fn reload_bonus_depends_on_primary_item_and_equipped_gear() {
    let mut game = game(Box::new(MemoryStore::new()));
    join(&mut game);
    for (name, id) in [
        ("Base.Pistol", 100),
        ("Base.Revolver_Short", 101),
        ("Base.Hammer", 102),
        ("Base.Bag_ALICE_BeltSus", 103),
        ("Base.AmmoStrap_Bullets", 104),
        ("Base.Shotgun", 105),
    ] {
        let registry = game.inventory.catalog().lookup(name).unwrap();
        let it = game.inventory.build_item(registry, id).unwrap();
        game.inventory.insert_item(&root(), it).unwrap();
    }
    let check = |game: &mut Game, id, expected: f64| {
        game.hands.insert(ACTOR, (id, -1));
        assert!((game.reload_speed(ACTOR, false) - expected).abs() < 1e-6);
    };
    check(&mut game, 100, 0.8);
    game.complete_wear(ACTOR, 103).unwrap();
    check(&mut game, 100, 0.92);
    check(&mut game, 101, 0.8);
    game.complete_wear(ACTOR, 104).unwrap();
    check(&mut game, 101, 0.92);
    check(&mut game, 102, 0.92);
    check(&mut game, 105, 0.8);
    game.bodies
        .get_mut(&ACTOR)
        .unwrap()
        .condition
        .set_skill_level("Reloading", 3);
    check(&mut game, 105, 1.1);
    assert!((game.reload_speed(ACTOR, true) - 0.92).abs() < 1e-6);
}
