use super::*;

#[test]
fn hidden_authors_are_private_atomic_and_survive_offline_authors() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    let mut update = vec![1, 1];
    put_utf(&mut update, "Bob");
    let mut bad = update.clone();
    bad[1] = 2;
    put_utf(&mut bad, "Offline");
    game.on_hidden_authors(1, &bad);
    game.mark_services_joined(1);
    game.on_hidden_authors(1, &update);
    game.mark_services_joined(2);
    assert!(!game
        .outbox
        .iter()
        .any(|m| m.kind == PacketType::HiddenAuthors));
    game.services.online.remove(&2);
    game.mark_services_joined(1);
    let msg = game.outbox.last().unwrap();
    assert_eq!(msg.kind, PacketType::HiddenAuthors);
    assert_eq!(msg.target, Target::Player(1));
    assert_eq!(msg.payload, update);
    bind(&mut game, 2, "Bob", "user");
    update[0] = 0;
    game.on_hidden_authors(1, &update);
    game.mark_services_joined(1);
    assert_eq!(game.outbox.last().unwrap().payload, [1, 0]);
}

#[test]
fn hidden_authors_split_at_signed_byte_limit() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    for i in 2..130 {
        let name = format!("author{i}");
        bind(&mut game, i, &name, "user");
        let mut msg = vec![1, 1];
        put_utf(&mut msg, &name);
        game.on_hidden_authors(1, &msg);
    }
    game.mark_services_joined(1);
    let counts: Vec<_> = game
        .outbox
        .iter()
        .filter(|m| m.kind == PacketType::HiddenAuthors)
        .map(|m| m.payload[1])
        .collect();
    assert_eq!(counts, [127, 1]);
}
