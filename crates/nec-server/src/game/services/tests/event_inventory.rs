use super::*;
use nec_game::inventory::ItemCatalog;
use nec_proto::lifecycle::{HitTarget, PlayerHit};

#[test]
fn refill_container_rechecks_access_and_preserves_items_on_failed_removal() {
    use nec_proto::table::{Command, Value};
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 4242));
    game.set_world(data.world.clone());
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let near = (10621.5, 9442.5, 0.0);
    for actor in [1, 2] {
        game.positions.insert(actor, near);
        game.slots.insert(actor, 0);
    }
    let counter = ContainerId::ObjectContainer {
        x: 10621, y: 9441, z: 0, index: 1, container_index: 0,
    };
    let command = |slot, index| {
        let cmd = Command {
            slot,
            module: "object".into(),
            verb: "clearContainerExplore".into(),
            args: [("x", 10621.0), ("y", 9441.0), ("z", 0.0), ("index", 1.0),
                   ("containerIndex", index)]
                .into_iter().map(|(k, v)| (Value::Text(k.into()), Value::Number(v))).collect(),
        };
        let mut bytes = vec![slot];
        bytes.extend(cmd.encode_server());
        bytes
    };
    let first = game.inventory.open_container(&counter).unwrap();
    assert!(!first.is_empty());
    let request = command(0, 0.0);
    game.on_client_command(1, &request);
    assert!(game.inventory.is_explored(&counter).unwrap());
    assert_eq!(game.inventory.items_in(&counter).unwrap(), first);
    for item in &first {
        game.inventory.remove_item(&counter, item.id()).unwrap();
    }
    game.on_client_command(2, &request);
    game.on_client_command(1, &command(1, 0.0));
    game.on_client_command(1, &command(0, 1.0));
    game.on_client_command(1, &command(0, -2.0));
    game.on_client_command(1, &command(0, 0.5));
    game.positions.insert(1, (10630.5, 9442.5, 0.0));
    game.on_client_command(1, &request);
    assert!(game.inventory.is_explored(&counter).unwrap());
    game.positions.insert(1, near);
    fail();
    game.on_client_command(1, &request);
    assert!(game.inventory.is_explored(&counter).unwrap());
    game.on_client_command(1, &command(0, -1.0));
    game.on_client_command(1, &request);
    assert!(!game.inventory.is_explored(&counter).unwrap());
    fail();
    assert!(game.inventory.open_container(&counter).is_err());
    assert!(!game.inventory.is_explored(&counter).unwrap());
    let second = game.inventory.open_container(&counter).unwrap();
    assert!(!second.is_empty());
    assert!(second.iter().all(|i| first.iter().all(|old| old.id() != i.id())));
    assert_eq!(game.inventory.open_container(&counter).unwrap(), second);
    for item in second {
        game.inventory.remove_item(&counter, item.id()).unwrap();
    }
    game.console_command("setaccesslevel Alice user");
    assert!(!game.has_capability(1, "AddItem"));
    game.on_client_command(1, &request);
    assert!(game.inventory.is_explored(&counter).unwrap());
    assert!(game.inventory.open_container(&counter).unwrap().is_empty());
}

#[test]
fn player_event_ammunition_uses_inventory_and_requires_an_authorized_role_flag() {
    let media = nec_game::find_media_dir().expect("installed stock content");
    let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
    let catalog = ItemCatalog::from_scripts(&scripts);
    let (_, request) = crate::game::tests::pvp_fixture(true);
    let event = PlayerHit::decode(&request).unwrap();
    let weapon_id = event.weapon;
    assert!(!event.entries[0].standing_shove && !event.entries[0].stomp);

    let cases = [
        ("user", false, "Base.Revolver_Short", 0, false, false),
        ("user", true, "Base.Revolver_Short", 0, false, false),
        ("admin", false, "Base.Revolver_Short", 0, false, false),
        ("admin", true, "Base.Revolver_Short", 0, false, true),
        ("admin", true, "Base.Revolver_Short", 5, false, true),
        ("admin", true, "Base.Pistol", 0, false, true),
        ("user", false, "Base.Revolver_Short", 1, false, true),
        ("user", false, "Base.Pistol", 0, true, true),
    ];
    let root = |player| ContainerId::PlayerInventory { player };
    for (role, requested, item_type, count, chambered, accepted) in cases {
        let case = format!(
            "{role}, flag request={requested}, {item_type}, ammo={count}, chambered={chambered}"
        );
        let mut game = Game::new(Inventory::new(
            Box::new(nec_game::fixtures::FakeMap),
            Box::new(MemoryStore::new()),
            catalog.clone(),
            LootTables::default(),
            1,
        ));
        game.setup_m7_options("AntiCheatHit=3", None, None).unwrap();
        bind(&mut game, 1, "Alice", role);
        bind(&mut game, 2, "Bob", "user");
        game.set_relevant_range(1, 19);
        game.set_relevant_range(2, 19);
        game.health_rules.pvp = true;
        game.health_rules.safety = false;

        let registry = game.inventory.catalog().lookup(item_type).unwrap();
        let info = game.inventory.catalog().info(registry).unwrap();
        assert!(game
            .inventory
            .catalog()
            .ammo_registry(&info.script)
            .is_some());
        let weapon = game.inventory.build_item(registry, weapon_id).unwrap();
        let mut tail = weapon.weapon().unwrap();
        tail.round_chambered = chambered;
        let weapon = weapon
            .with_weapon(&tail)
            .unwrap()
            .with_current_ammo_count(count)
            .unwrap();
        game.inventory.insert_item(&root(1), weapon).unwrap();
        game.hands.insert(1, (weapon_id, -1));

        let extra = if requested { vec![0, 0, 0, 0, 0, 1, 3] } else { vec![0; 6] };
        game.read_extra(1, &extra).unwrap();
        let unlimited = role == "admin" && requested;
        assert_eq!(game.services.online[&1].extra[6] != 0, unlimited, "{case}");
        if requested && role == "user" {
            // Even a stale flag must fail the current role capability check.
            game.services.online.get_mut(&1).unwrap().extra[6] = 1;
        }
        assert_eq!(game.player_unlimited_ammo(1), unlimited, "{case}");

        let before = [1, 2].map(|id| game.inventory.items_in(&root(id)).unwrap());
        let target_body = game.bodies[&2].clone();
        // Discovery itself includes the initial equipment. Observe only
        // subsequent updates, as an already-present spectator would.
        assert!(game.ensure_remote_player(2, 1));
        assert!(game.ensure_remote_player(1, 2));
        game.outbox.clear();
        game.on_player_hit(1, &request);
        let relay = game
            .outbox
            .iter()
            .find(|message| {
                message.kind == PacketType::PlayerHit && message.target == Target::Player(2)
            })
            .unwrap_or_else(|| panic!("no player event relay for {case}"));
        let relay = PlayerHit::decode(&relay.payload).unwrap();
        assert_eq!(relay.entries.len(), usize::from(accepted), "{case}");

        let after = [1, 2].map(|id| game.inventory.items_in(&root(id)).unwrap());
        if !accepted {
            assert_eq!(after, before, "{case}");
            assert_eq!(game.bodies[&2], target_body, "{case}");
        } else {
            assert!(matches!(
                relay.entries[0].target,
                HitTarget::Player { id: 2, .. }
            ));
            let weapon = after[0].iter().find(|item| item.id() == weapon_id).unwrap();
            let remaining = (count - 1).max(0);
            assert_eq!(weapon.current_ammo_count(), Some(remaining), "{case}");
            assert!(!weapon.weapon().unwrap().round_chambered, "{case}");
            let fields: Vec<_> = game.outbox.iter()
                .filter(|m| m.kind == PacketType::SyncHandWeaponFields).collect();
            assert_eq!(fields.len(), 1, "{case}");
            assert_eq!(fields[0].target, Target::Player(1), "{case}");
            let payload = &fields[0].payload;
            assert_eq!(payload[9..13], remaining.to_be_bytes(), "{case}");
            let spent = i32::from(item_type == "Base.Revolver_Short");
            assert_eq!(payload[15..19], spent.to_be_bytes(), "{case}");
            assert!(!game.outbox.iter().any(|m| m.kind == PacketType::Equip), "{case}");
        }
    }
}
