use super::{bind, game, Game, PacketType};
use nec_proto::health::{SavedProfile, HUNGER, THIRST, UNHAPPINESS};

fn edit(id: i16, mask: i32, values: &[f32]) -> Vec<u8> {
    let mut bytes = id.to_be_bytes().to_vec();
    bytes.extend(mask.to_be_bytes());
    bytes.extend(values.iter().flat_map(|v| v.to_be_bytes()));
    bytes
}

fn saved(game: &Game, id: i16) -> SavedProfile {
    let key = game.inventory.loaded_player_profile_key(id).unwrap();
    SavedProfile::decode(&game.inventory.store().get(&key).unwrap()).unwrap()
}

#[test]
fn body_stats_masks_are_ordered_and_persist_only_the_selected_fields() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let kind = PacketType::SyncPlayerStats;
    let before = game.bodies[&1].condition.clone();
    let mut expected = before.stats;
    for (index, v) in [(HUNGER, 0.36), (THIRST, 0.48), (UNHAPPINESS, 38.0)] {
        expected[index] = v;
        game.on_admin_packet(1, kind, &edit(1, 1 << index, &[v]));
    }
    assert_eq!(saved(&game, 1).condition.stats, expected);
    let all: Vec<_> = (0..24).map(|i| if i == 5 { -2.0 } else { 105.0 }).collect();
    game.on_admin_packet(1, kind, &edit(1, 0xffffff, &all));
    let after = saved(&game, 1).condition;
    assert_eq!(
        after.stats,
        [
            1., 100., 100., 1., 1., -1., 100., 1., 1., 100., 1., 0.51, 100., 100., 100., 1., 1.,
            1., 40., 1., 100., 100., 100., 100.
        ]
    );
    assert_eq!(after.nutrition, before.nutrition);
    assert_eq!(after.fitness_xp, before.fitness_xp);
    assert!(!game.outbox.iter().any(|m| matches!(
        m.kind,
        PacketType::PlayerStats | PacketType::SyncPlayerStats
    ) && m.target != super::Target::Player(1)));
}

#[test]
fn body_stats_reject_partial_invalid_unauthorized_and_revoked_writes() {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let kind = PacketType::SyncPlayerStats;
    let current = game.bodies[&1].condition.clone();
    let nutrition = [1650., 107., 109., 105., 85.];
    let packet = edit(1, -1, &nutrition);
    let denied = edit(2, 1 << HUNGER, &[0.4]);
    let bob = game.bodies[&2].condition.stats;
    game.on_admin_packet(2, kind, &denied);
    assert_eq!(game.bodies[&2].condition.stats, bob);
    game.on_admin_packet(2, kind, &packet);
    game.services.accounts.users.get_mut("alice").unwrap().role = "user".into();
    game.on_admin_packet(1, kind, &packet);
    game.services.accounts.users.get_mut("alice").unwrap().role = "admin".into();
    game.dead.insert(1);
    game.on_admin_packet(1, kind, &packet);
    game.dead.remove(&1);
    for bad in [
        edit(1, 3, &[0.9]),
        edit(1, 1, &[0.9, 1.]),
        edit(1, 0x01000001, &[0.9]),
        edit(1, 3, &[0.9, f32::NAN]),
        edit(1, -1, &[1., 2., 3., 4., f32::INFINITY]),
        edit(1, -1, &[1., 2., 3., 4., -1.]),
        edit(1, -1, &[1., 2., 3., 4., 131.]),
        edit(1, -1, &[1., 2., 3., f32::NAN, 85.]),
    ] {
        game.on_admin_packet(1, kind, &bad);
    }
    for end in 0..packet.len() {
        game.on_admin_packet(1, kind, &packet[..end]);
    }
    // Panel initialization with unchanged values must not consume this failure.
    backing.fail_next_store_commit();
    game.on_admin_packet(1, kind, &edit(1, -1, &current.nutrition));
    game.on_admin_packet(1, kind, &packet);
    assert_eq!(game.bodies[&1].condition.stats, current.stats);
    assert_eq!(game.bodies[&1].condition.nutrition, current.nutrition);
    assert!(game.outbox.is_empty());
    game.on_admin_packet(1, kind, &packet);
    assert_eq!(saved(&game, 1).condition.nutrition, nutrition);
    assert_eq!(game.bodies[&1].condition.nutrition, nutrition);
    game.on_admin_packet(1, kind, &edit(1, -1, &[-2500., -501., 1002., 1001., 35.]));
    assert_eq!(
        saved(&game, 1).condition.nutrition,
        [-2200., -500., 1000., 1000., 35.]
    );
}
