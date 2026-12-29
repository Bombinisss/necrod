use super::*;

fn setup() -> (Game, nec_game::fixtures::World) {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    let state=br#"{"factions":{"oak":{"roster":{"title":"Oak","owner":"Cara","members":{"dan":"Dan"}},"tag":null},"elm":{"roster":{"title":"Elm","owner":"Alice","members":{"eve":"Eve"}},"tag":null}},"houses":{"220":{"roster":{"title":"Home","owner":"Alice","members":{"bob":"Bob"}},"rect":{"x":10,"y":10,"w":6,"h":4},"hit_points":0,"created":900,"visited":900,"respawn":{}}},"zones":{}}"#;
    game.inventory
        .store_mut()
        .set_meta(super::super::groups::KEY, state)
        .unwrap();
    game.load_services().unwrap();
    for (id, name) in [
        (1, "Alice"),
        (2, "Bob"),
        (3, "Cara"),
        (4, "Dan"),
        (5, "Eve"),
        (6, "Fay"),
        (7, "Greg"),
    ] {
        bind(&mut game, id, name, if id == 7 { "admin" } else { "user" });
    }
    game.setup_m7_options("War=true\nWarDuration=60\nWarStartDelay=60\nWarSafehouseHitPoints=2\nSafehouseAllowTrepass=false\nSafehouseAllowLoot=false\nSafeHouseRemovalTime=0",None,None).unwrap();
    (game, backing)
}

fn send(g: &mut Game, id: i16, state: i32) {
    let mut b = 220_i32.to_be_bytes().to_vec();
    put_utf(&mut b, "Cara");
    put_i32(&mut b, state);
    g.on_group_packet(id, PacketType::WarStateSync, &b);
}
fn states(g: &mut Game) -> Vec<i32> {
    g.outbox
        .drain(..)
        .filter(|m| m.kind == PacketType::WarSync)
        .map(|m| {
            let mut r = Reader::new(&m.payload);
            assert_eq!(r.i32().unwrap(), 220);
            assert_eq!(r.utf().unwrap(), "Cara");
            r.i32().unwrap()
        })
        .collect()
}
#[test]
fn war_only_grants_timed_access_to_participants_and_their_factions() {
    let (mut g, _) = setup();
    let source = ContainerId::ObjectContainer {
        x: 11,
        y: 10,
        z: 0,
        index: 1,
        container_index: 0,
    };
    send(&mut g, 4, 4);
    send(&mut g, 3, 4);
    send(&mut g, 6, 5);
    send(&mut g, 3, 1);
    send(&mut g, 1, 5);
    send(&mut g, 3, 6);
    assert_eq!(states(&mut g), [4, 5]);
    assert!(!g.house_interaction_allowed(3, 10, 10));
    assert!(!g.services.storage_snapshot_allowed(4, &source));
    g.skew_ms += 60_001;
    g.update_houses();
    assert_eq!(states(&mut g), [1]);
    for id in [1, 2, 3, 4, 5, 7] {
        assert!(g.house_interaction_allowed(id, 10, 10));
        assert!(g.services.storage_snapshot_allowed(id, &source));
    }
    assert!(!g.house_interaction_allowed(6, 10, 10));
    assert!(!g.services.storage_snapshot_allowed(6, &source));
    assert!(!g.belongs_to_safehouse_at(3, 10, 10));
    g.mark_services_joined(6);
    assert!(g
        .outbox
        .iter()
        .any(|m| m.target == Target::Player(6) && m.kind == PacketType::WarSync));
    assert_eq!(states(&mut g), [1]);
    send(&mut g, 3, 0);
    assert!(states(&mut g).is_empty());
    g.skew_ms += 60_001;
    g.update_houses();
    assert_eq!(states(&mut g), [0]);
    assert!(!g.services.storage_snapshot_allowed(4, &source));
    assert!(!g.house_interaction_allowed(3, 10, 10));
}

#[test]
fn war_declined_and_unanswered_claims_commit_once_and_release_at_threshold() {
    let (mut g, backing) = setup();
    send(&mut g, 3, 4);
    send(&mut g, 1, 3);
    assert_eq!(states(&mut g), [4, 3]);
    g.update_houses();
    g.skew_ms += 60_001;
    backing.fail_next_store_commit();
    g.update_houses();
    assert!(states(&mut g).is_empty());
    g.update_houses();
    assert!(g.outbox.iter().any(|m| m.kind == PacketType::SafehouseSync));
    assert_eq!(states(&mut g), [0]);
    g.load_services().unwrap();
    send(&mut g, 3, 4);
    g.skew_ms += 60_001;
    g.update_houses();
    assert!(g
        .outbox
        .iter()
        .any(|m| m.kind == PacketType::SafehouseRelease));
    assert!(!g.services.has_safehouse_at(10, 10));
    g.mark_services_joined(6);
    assert_eq!(states(&mut g), [4]);
}
#[test]
fn war_cancel_admin_end_and_option_shutdown() {
    let (mut g, _) = setup();
    send(&mut g, 3, 4);
    send(&mut g, 3, 6);
    g.skew_ms += 60_001;
    g.update_houses();
    assert_eq!(states(&mut g), [4, 6, 2]);
    assert!(!g.house_interaction_allowed(3, 10, 10));
    send(&mut g, 7, 0);
    assert_eq!(states(&mut g), [0]);
    send(&mut g, 3, 4);
    g.setup_m7_options("War=false", None, None).unwrap();
    g.update_houses();
    send(&mut g, 3, 4);
    assert_eq!(states(&mut g), [4, 0]);
}
