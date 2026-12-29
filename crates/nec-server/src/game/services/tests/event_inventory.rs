use super::*;
use nec_game::inventory::ItemCatalog;
use nec_proto::lifecycle::{HitTarget, PlayerHit};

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
            if unlimited {
                assert_eq!(after[0], before[0], "{case}");
            } else {
                let weapon = after[0].iter().find(|item| item.id() == weapon_id).unwrap();
                assert_eq!(weapon.current_ammo_count(), Some(0), "{case}");
                assert!(!weapon.weapon().unwrap().round_chambered, "{case}");
            }
        }
    }
}
