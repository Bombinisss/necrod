use super::*;
use nec_game::{
    fixtures::FakeMap,
    inventory::Inventory,
    loot::LootTables,
    scripts::{FluidProperties, FluidScript, ScriptCatalog, ScriptName},
};
use nec_persist::MemoryStore;
use nec_proto::{health::SavedProfile, item::Component};

fn game() -> Game {
    let catalog = ItemCatalog::from_scripts(&ScriptCatalog {
        items: [
            "SutureNeedle",
            "Tweezers",
            "Whiskey",
            "AlcoholWipes",
            "GlassForceps",
            "CraftNeedle",
            "CraftThread",
            "WoundWrap",
        ]
        .into_iter()
        .enumerate()
        .map(|(index, name)| ScriptName {
            module: if index < 4 { "Base" } else { "FieldMedic" }.into(),
            name: name.into(),
        })
        .collect(),
        item_scripts: vec![
            ItemScript::default(),
            ItemScript::default(),
            ItemScript {
                fluid: Some(FluidScript {
                    initial: Some(("Whiskey".into(), 0.6)),
                    ..FluidScript::default()
                }),
                ..ItemScript::default()
            },
            ItemScript {
                kind: "drainable".into(),
                alcohol_power: 4.0,
                use_delta: Some(0.2),
                ..ItemScript::default()
            },
            ItemScript {
                tags: vec!["base:removeglass".into()],
                ..ItemScript::default()
            },
            ItemScript {
                tags: vec!["base:sewingneedle".into()],
                ..ItemScript::default()
            },
            ItemScript {
                kind: "drainable".into(),
                use_delta: Some(0.1),
                tags: vec!["base:thread".into()],
                ..ItemScript::default()
            },
            ItemScript {
                bandage_power: 1.0,
                ..ItemScript::default()
            },
        ],
        fluids: [
            ("water".into(), FluidProperties::default()),
            (
                "whiskey".into(),
                FluidProperties {
                    alcohol: 0.4,
                    ..FluidProperties::default()
                },
            ),
            (
                "rubbingalcohol".into(),
                FluidProperties {
                    alcohol: 1.0,
                    ..FluidProperties::default()
                },
            ),
        ]
        .into(),
        ..ScriptCatalog::default()
    });
    let inventory = Inventory::new(
        Box::new(FakeMap),
        Box::new(MemoryStore::new()),
        catalog,
        LootTables::default(),
        42,
    );
    let mut game = Game::new(inventory);
    for (id, name) in [(0, "patient"), (1, "medic"), (2, "examiner")] {
        let descriptor = nec_proto::default_survivor_desc(name, "");
        game.prepare_character(id, name, 0, &[], &descriptor, &[])
            .unwrap();
        game.player_ready(id, (60.5 + f32::from(id) / 2.0, 0.5, 0.0));
    }
    game.medical.accepted.extend([(1, 0), (2, 0)]);
    game.on_medical_subscription(2, &[0, 0, 0, 0, 0]);
    game.tick_medical_views(1_000);
    game.outbox.clear();
    game
}

fn medicine(id: i32) -> ItemRef {
    ItemRef {
        container: ContainerId::PlayerInventory { player: 1 },
        id,
    }
}

#[test]
fn medical_departure_discards_consent_and_baselines_even_when_the_slot_is_reused() {
    let mut game = game();
    game.medical.accepted.remove(&(1, 0));
    game.on_medical_request(PacketType::RequestMedicalCheck, 1, &[0, 0, 0, 0]);
    assert!(game.medical.requests.contains(&(1, 0)));
    assert!(game.medical.viewing.contains_key(&(2, 0)));

    game.session_gone(0);
    assert!(game.medical.viewing.is_empty());
    assert!(game.medical.accepted.is_empty());
    assert!(game.medical.requests.is_empty());

    let descriptor = nec_proto::default_survivor_desc("patient", "");
    game.prepare_character(0, "patient", 0, &[], &descriptor, &[])
        .unwrap();
    game.player_ready(0, (60.5, 0.5, 0.0));
    game.on_medical_subscription(2, &[0, 0, 0, 0, 0]);
    game.on_medical_request(PacketType::AcceptMedicalCheck, 0, &[0, 0, 0, 1]);
    assert!(game.medical.viewing.is_empty());
    assert!(game.medical.accepted.is_empty());

    for viewer in [1, 2] {
        game.on_medical_request(PacketType::RequestMedicalCheck, viewer, &[0, 0, 0, 0]);
        game.on_medical_request(PacketType::AcceptMedicalCheck, 0, &[0, 0, 0, viewer as u8]);
        game.on_medical_subscription(viewer, &[0, 0, 0, 0, 0]);
    }
    assert_eq!(game.medical.viewing.len(), 2);
    game.session_gone(1);
    assert!(!game.medical.accepted.contains(&(1, 0)));
    assert!(!game.medical.viewing.contains_key(&(1, 0)));
    assert!(game.medical.accepted.contains(&(2, 0)));
    assert!(game.medical.viewing.contains_key(&(2, 0)));
}

fn job(action: HealthAction, item: Option<ItemRef>, apply: bool) -> Job {
    Job {
        patient: 0,
        part: Some(1),
        action,
        item,
        sheet: None,
        water: None,
        recipe: None,
        apply,
        hand_pain: false,
        portion: 1.0,
        duration: 3000,
        drink: None,
    }
}

fn masks(game: &Game) -> Vec<u64> {
    game.outbox
        .iter()
        .filter(|event| event.kind == PacketType::BodyPartSync)
        .map(|event| {
            assert_eq!(event.target, Target::Player(0));
            u64::from_be_bytes(event.payload[3..11].try_into().unwrap())
        })
        .collect()
}

#[test]
fn treatment_catalog_properties_gate_distinct_tools_and_charges() {
    let mut game = game();
    let actor = 1;
    let container = ContainerId::PlayerInventory { player: actor };
    for (name, id) in [
        ("GlassForceps", 31),
        ("CraftNeedle", 32),
        ("CraftThread", 33),
        ("WoundWrap", 34),
    ] {
        let registry = game
            .inventory
            .catalog()
            .lookup(&format!("FieldMedic.{name}"))
            .unwrap();
        let item = game.inventory.build_item(registry, id).unwrap();
        game.inventory.insert_item(&container, item).unwrap();
    }
    let wound = game.bodies.get_mut(&0).unwrap().part_mut(Part::HandR);
    wound.glass = true;
    wound.bullet = true;
    wound.need_burn_wash = true;
    wound.deep_wounded = true;
    let glass = job(HealthAction::RemoveGlass, None, true);
    let bullet = job(HealthAction::RemoveBullet, None, true);
    assert!(game.check_health_action(actor, &glass).is_ok());
    assert!(game.check_health_action(actor, &bullet).is_err());
    let forceps = game.lookup_medical_item(&medicine(31)).unwrap();
    game.inventory.remove_item(&container, 31).unwrap();
    assert!(game.finish_health_action(actor, glass.clone()).is_err());
    assert!(game.bodies[&0].condition.body.parts[1].glass);
    game.inventory.insert_item(&container, forceps).unwrap();
    game.finish_health_action(actor, glass).unwrap();
    assert!(!game.bodies[&0].condition.body.parts[1].glass);
    assert!(game.lookup_medical_item(&medicine(31)).is_some());
    assert_eq!(masks(&game), [0x00480000]);
    assert!(game
        .check_health_action(actor, &job(HealthAction::Bandage, Some(medicine(34)), true))
        .is_ok());
    assert!(game
        .check_health_action(
            actor,
            &job(HealthAction::CleanBurn, Some(medicine(34)), true)
        )
        .is_err());
    let stitch = job(HealthAction::Stitch, Some(medicine(33)), true);
    let uses = |game: &mut Game| {
        game.lookup_medical_item(&medicine(33))
            .unwrap()
            .base_fields()
            .unwrap()
            .uses
            .unwrap()
    };
    let before = uses(&mut game);
    game.finish_health_action(actor, stitch).unwrap();
    assert!(game.bodies[&0].condition.body.parts[1].stitched);
    assert_eq!(uses(&mut game), before - 1);
    assert!(game.lookup_medical_item(&medicine(32)).is_some());
}

#[test]
fn stitch_commits_closed_wound_then_removal_reopens_the_right_kind() {
    let mut game = game();
    let needle = medicine(50);
    let item = game.inventory.build_item(0, needle.id).unwrap();
    game.inventory.insert_item(&needle.container, item).unwrap();
    let part = game.bodies.get_mut(&0).unwrap().part_mut(Part::HandR);
    part.deep_wounded = true;
    part.deep_wound_time = 38.0;
    part.bleeding = true;
    part.bleeding_time = 19.0;

    game.finish_health_action(1, job(HealthAction::Stitch, Some(needle.clone()), true))
        .unwrap();
    assert!(game.lookup_medical_item(&needle).is_none());
    let part = &game.bodies[&0].condition.body.parts[1];
    assert!(part.stitched && !part.stitch_xp && !part.deep_wounded && !part.bleeding);
    assert_eq!((part.deep_wound_time, part.bleeding_time), (0.0, 0.0));
    assert_eq!(game.bodies[&1].condition.doctor_xp, 3.75);
    assert_eq!(masks(&game), [0x00570188, 1 << 25]);

    for old_time in [8.0, 40.0, 48.0] {
        let part = game.bodies.get_mut(&0).unwrap().part_mut(Part::HandR);
        part.deep_wounded = false;
        part.deep_wound_time = 38.0; // Legacy applied stitches retained this timer.
        part.scratched = false;
        part.scratch_time = 0.0;
        part.stitched = true;
        part.stitch_time = old_time;
        game.outbox.clear();
        game.finish_health_action(1, job(HealthAction::Stitch, None, false))
            .unwrap();
        let part = &game.bodies[&0].condition.body.parts[1];
        assert!(!part.stitched);
        assert_eq!(part.stitch_time, 0.0);
        if old_time < 40.0 {
            assert!(part.deep_wounded && part.bleeding && !part.scratched);
            assert!((8.0..10.0).contains(&part.deep_wound_time));
            assert!((8.0..10.0).contains(&part.bleeding_time));
            assert_eq!(masks(&game), [0x00570188]);
        } else {
            assert!(part.scratched && !part.deep_wounded);
            assert_eq!(part.deep_wound_time, 0.0);
            let bounds = if old_time == 40.0 { 0.0..2.0 } else { 2.0..8.0 };
            assert!(bounds.contains(&part.scratch_time));
            assert_eq!(masks(&game), [0x00570188, 0x1040]);
        }
        let saved = game
            .inventory
            .store()
            .get(&Inventory::player_profile_key("patient", 0))
            .unwrap();
        assert_eq!(
            &SavedProfile::decode(&saved).unwrap().condition.body.parts[1],
            part
        );
        game.tick_medical_views(2_000 + old_time as u64 * 500);
        assert!(game.outbox.iter().any(|event| {
            event.kind == PacketType::BodyDamageUpdate && event.target == Target::Player(2)
        }));
    }
}

#[test]
fn extracting_a_bullet_replaces_bleeding_and_preserves_other_wounds() {
    let mut game = game();
    let tools = medicine(51);
    let tweezers = game.inventory.build_item(1, tools.id).unwrap();
    game.inventory
        .insert_item(&tools.container, tweezers)
        .unwrap();
    game.bodies.get_mut(&1).unwrap().condition.doctor_xp = 525.0;
    game.sandbox.injury_severity = 3;
    let patient = &mut game.bodies.get_mut(&0).unwrap().condition;
    patient.traits = vec!["base:fasthealer".into()];
    let part = &mut patient.body.parts[1];
    part.bullet = true;
    part.bandaged = true;
    part.stitched = true;
    part.bleeding_stemmed = true;
    part.cauterized = true;
    part.bleeding_time = 90.0;
    part.scratched = true;
    part.scratch_time = 10.0;
    part.glass = true;
    let mut rng = game.bite_rng.clone();
    let deep = (12.0 + 6.0 * random_unit(&mut rng) - 1.0) * 1.5;
    let scratch = 3.0 + 3.0 * random_unit(&mut rng);
    let wound = deep * (0.7 + 0.3 * random_unit(&mut rng));
    let glass = 5.0 + 5.0 * random_unit(&mut rng);
    let expected_bleeding = (scratch + wound + glass) * 1.5 * 0.2;

    game.finish_health_action(1, job(HealthAction::RemoveBullet, None, false))
        .unwrap();
    let part = &game.bodies[&0].condition.body.parts[1];
    assert!(!part.bullet && part.glass && part.scratched);
    assert!(part.deep_wounded && part.bleeding);
    assert!(!part.bandaged && !part.stitched && !part.bleeding_stemmed && !part.cauterized);
    assert_eq!(part.deep_wound_time, deep);
    assert!((part.bleeding_time - expected_bleeding).abs() < 0.00001);
    assert_eq!(part.additional_pain, 77.0);
    assert_eq!(masks(&game), [0x40460108, 0xb2]);
    assert!(game.lookup_medical_item(&tools).is_some());
    assert_eq!(game.bodies[&1].condition.doctor_xp, 530.0);
    assert!(game
        .finish_health_action(1, job(HealthAction::RemoveBullet, None, false))
        .is_err());
}

#[test]
fn health_cheat_disinfect_waives_only_pain_for_an_authorized_doctor() {
    for (role, requested, painless) in [
        ("user", true, false), ("admin", false, false), ("admin", true, true),
    ] {
        let mut game = game();
        game.console_command("adduser medic necrod-fixture");
        game.console_command(&format!("setrole medic {role}"));
        let login = nec_proto::Login {
            username: "medic".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, "127.0.0.1".parse().unwrap(), &login).unwrap();
        game.mark_services_joined(1);
        if requested {
            game.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 9]);
        }
        assert_eq!(game.player_health_cheat(1), painless);
        let bottle = medicine(52);
        let item = game.inventory.build_item(2, bottle.id).unwrap();
        game.inventory.insert_item(&bottle.container, item).unwrap();
        game.bodies.get_mut(&0).unwrap().part_mut(Part::HandR).scratch_time = 10.0;
        game.finish_health_action(1, job(HealthAction::Disinfect, Some(bottle.clone()), true)).unwrap();
        let hand = &game.bodies[&0].condition.body.parts[1];
        assert_eq!(hand.additional_pain == 0.0, painless);
        assert!((hand.alcohol_level - 1.6).abs() < 0.00001);
        let saved = game.lookup_medical_item(&bottle).unwrap();
        assert!((FluidContainer::from_item(&saved).unwrap().amount() - 0.45).abs() < 0.00001);
    }
}

#[test]
fn disinfect_uses_weighted_alcohol_and_rechecks_the_bottles_volume() {
    let mut game = game();
    let bottle = medicine(52);
    let whiskey = game.inventory.build_item(2, bottle.id).unwrap();
    game.inventory
        .insert_item(&bottle.container, whiskey.clone())
        .unwrap();
    game.bodies
        .get_mut(&0)
        .unwrap()
        .part_mut(Part::HandR)
        .scratch_time = 10.0;
    let action = job(HealthAction::Disinfect, Some(bottle.clone()), true);
    game.finish_health_action(1, action.clone()).unwrap();
    assert_eq!(masks(&game), [0x00608200]);
    assert!(game
        .outbox
        .iter()
        .any(|event| { event.kind == PacketType::ItemStats && event.target == Target::Player(1) }));
    assert!((game.bodies[&0].condition.body.parts[1].alcohol_level - 1.6).abs() < 0.00001);
    let first = game.lookup_medical_item(&bottle).unwrap();
    assert_eq!(first.id(), bottle.id);
    assert!((FluidContainer::from_item(&first).unwrap().amount() - 0.45).abs() < 0.00001);

    let refill = |water: f32, alcohol: f32| {
        let mut body = vec![0, 0x42, 2, 1, 1]; // Two stock components: Water and RubbingAlcohol.
        body.extend(water.to_be_bytes());
        body.extend([1, 3]);
        body.extend(alcohol.to_be_bytes());
        whiskey
            .with_components(&[Component { type_id: 2, body }])
            .unwrap()
    };
    let change_bottle = |game: &mut Game, replacement| {
        game.inventory
            .apply_item_edits(
                &[consumption::edited(bottle.clone(), replacement)],
                Vec::new(),
            )
            .unwrap();
    };
    change_bottle(&mut game, refill(0.25, 0.25));
    assert!(game.check_health_action(1, &action).is_ok());
    game.finish_health_action(1, action.clone()).unwrap();
    let saved = game.lookup_medical_item(&bottle).unwrap();
    let fluid = FluidContainer::from_item(&saved).unwrap();
    assert!(fluid
        .ingredients()
        .all(|(_, litres)| (litres - 0.175).abs() < 0.00001));
    assert!((game.bodies[&0].condition.body.parts[1].alcohol_level - 3.6).abs() < 0.00001);

    assert!(game.check_health_action(1, &action).is_ok());
    let below_dose = f32::from_bits(0.15_f32.to_bits() - 1);
    change_bottle(&mut game, refill(0.0, below_dose));
    game.outbox.clear();
    assert!(game.finish_health_action(1, action.clone()).is_err());
    assert!(game.outbox.is_empty());
    change_bottle(&mut game, refill(0.31, 0.19));
    assert!(game.finish_health_action(1, action).is_err());
    assert!(game.outbox.is_empty());

    let wipes = medicine(53);
    let item = game.inventory.build_item(3, wipes.id).unwrap();
    let uses = item.base_fields().unwrap().uses.unwrap();
    game.inventory.insert_item(&wipes.container, item).unwrap();
    game.finish_health_action(1, job(HealthAction::Disinfect, Some(wipes.clone()), true))
        .unwrap();
    assert_eq!(
        game.lookup_medical_item(&wipes)
            .unwrap()
            .base_fields()
            .unwrap()
            .uses,
        Some(uses - 1)
    );
    assert!((game.bodies[&0].condition.body.parts[1].alcohol_level - 7.6).abs() < 0.00001);
}

#[test]
fn disinfect_nominal_stock_dose_empties_the_same_saved_bottle() {
    let nominal = 0.15_f32;
    let just_below = f32::from_bits(nominal.to_bits() - 1);
    let just_above = f32::from_bits(nominal.to_bits() + 1);
    for (volume, remainder) in [
        (just_below, None),
        (nominal, Some(0.0)),
        (just_above, Some(0.0)),
        (0.20, Some(0.05)),
    ] {
        let mut game = game();
        game.bodies
            .get_mut(&0)
            .unwrap()
            .part_mut(Part::HandR)
            .scratch_time = 10.0;
        let bottle = medicine(54);
        let item = game.inventory.build_item(2, bottle.id).unwrap();
        let fluid = FluidContainer::filled(1.0, "Whiskey", "Whiskey", volume).unwrap();
        let item = fluid.write_item(&item).unwrap();
        game.inventory
            .insert_item(&bottle.container, item.clone())
            .unwrap();
        let action = job(HealthAction::Disinfect, Some(bottle.clone()), true);

        assert_eq!(
            game.check_health_action(1, &action).is_ok(),
            remainder.is_some()
        );
        let completed = game.finish_health_action(1, action.clone());
        let Some(remainder) = remainder else {
            assert!(completed.is_err());
            assert!(game.outbox.is_empty());
            assert_eq!(game.lookup_medical_item(&bottle).unwrap(), item);
            assert_eq!(game.bodies[&0].condition.body.parts[1].alcohol_level, 0.0);
            continue;
        };
        completed.unwrap();
        assert_eq!(masks(&game), [0x00608200]);
        let alcohol_level = game.bodies[&0].condition.body.parts[1].alcohol_level;
        assert!((alcohol_level - 1.6).abs() < 0.00001);

        game.inventory.player_left(1);
        game.inventory.player_joined(1, "medic", 0);
        let restored = game.lookup_medical_item(&bottle).unwrap();
        assert_eq!(restored.id(), bottle.id);
        assert_eq!(restored.base_fields(), item.base_fields());
        let fluid = FluidContainer::from_item(&restored).unwrap();
        assert!((fluid.amount() - remainder).abs() < 0.00001);
        if remainder == 0.0 {
            assert_eq!(fluid.ingredients().count(), 0);
            assert!(game.finish_health_action(1, action).is_err());
        }

        let saved = game
            .inventory
            .store()
            .get(&Inventory::player_profile_key("patient", 0))
            .unwrap();
        assert_eq!(
            SavedProfile::decode(&saved).unwrap().condition.body.parts[1].alcohol_level,
            alcohol_level
        );
        game.tick_medical_views(2_000);
        assert!(game.outbox.iter().any(|event| {
            event.kind == PacketType::BodyDamageUpdate && event.target == Target::Player(2)
        }));
    }
}
