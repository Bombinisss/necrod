use super::*;
use nec_proto::item::{BagTail, ItemContainerData, ItemRecord};

fn request(id: i16, username: &str) -> Vec<u8> {
    let mut out = id.to_be_bytes().to_vec();
    put_utf(&mut out, username);
    out
}

#[test]
fn inventory_view_is_private_and_never_joins_an_offline_target() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.console_command("additem Bob Base.Item0 2");
    game.save_profile(2);
    game.outbox.clear();
    let kind = PacketType::PlayerInventory;
    assert!(!game.authorize_packet(2, kind.id()));
    // Permission enforcement may queue a sanction, never an inventory reply.
    assert!(game.outbox.iter().all(|m| m.kind != kind));
    game.outbox.clear();
    game.staff_inventory(2, kind, &request(1, "Dana"));
    game.staff_inventory(1, kind, &request(-1, "Unknown"));
    game.staff_inventory(1, kind, &[0, 2, 0, 3]);
    let query = request(2, "Bob");
    let mut bad = query.clone();
    bad.push(0);
    game.staff_inventory(1, kind, &bad);
    assert!(game.outbox.is_empty());
    game.staff_inventory(1, kind, &query);
    assert_eq!(game.outbox.len(), 1);
    let response = game.outbox.pop().unwrap();
    assert_eq!((response.kind, response.target), (kind, Target::Player(1)));
    assert!(response.payload.starts_with(&query));
    let live = &response.payload[query.len()..];
    assert_eq!(&live[..4], &1_i32.to_be_bytes());
    game.session_gone(2);
    game.outbox.clear();
    let offline = request(-1, "Bob");
    game.staff_inventory(1, kind, &offline);
    assert_eq!(game.outbox.len(), 1);
    let reply = &game.outbox[0];
    assert_eq!(reply.target, Target::Player(1));
    assert!(reply.payload.starts_with(&offline));
    let saved = &reply.payload[offline.len()..];
    assert_eq!(&saved[8..12], &8_f32.to_be_bytes());
    assert_eq!(&saved[12..], &live[12..]);
    assert!(!game.has_login(2));
    assert!(!game.bodies.contains_key(&2));
}

#[test]
fn inventory_view_preserves_counts_ids_and_immediate_parent() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let mut contents = ItemContainerData::new("Bag", 10);
    contents.items.push(ItemRecord::plain(0, 9));
    let mut inner = ItemContainerData::new("Inner", 5);
    inner.items.push(ItemRecord::plain(0, 60));
    inner.items.push(ItemRecord::plain(0, 61));
    contents.items.push(ItemRecord::fresh_bag(
        1,
        52,
        &BagTail {
            container_id: 53,
            weight_reduction: 0,
            contents: inner,
        },
    ));
    let mut root = ItemContainerData::new("none", 50);
    root.items.push(ItemRecord::plain(0, -123));
    root.items.push(ItemRecord::plain(0, 47));
    root.items.push(ItemRecord::fresh_bag(
        1,
        50,
        &BagTail {
            container_id: 51,
            weight_reduction: 20,
            contents,
        },
    ));
    // The client stops at the declared row count. An undercount in a
    // nested bag hides an unrelated item at the end of the outer list.
    root.items.push(ItemRecord::fresh_bag(
        1,
        54,
        &BagTail {
            container_id: 55,
            weight_reduction: 0,
            contents: ItemContainerData::new("Last", 5),
        },
    ));
    game.inventory.set_player_inventory(2, root).unwrap();
    game.hands.insert(2, (50, -1));
    let req = request(2, "Bob");
    game.staff_inventory(1, PacketType::PlayerInventory, &req);
    let mut r = nec_proto::Reader::new(&game.outbox[0].payload[req.len()..]);
    assert_eq!(r.i32().unwrap(), 6);
    assert!(r.f32().unwrap().is_finite());
    assert!(r.f32().unwrap() > 0.);
    for (name, id, parent, worn, count, category, container) in [
        ("Item0", -123, -1, 0, 2, "Item", "none"),
        ("Item1", 50, -1, 1, 1, "Container", "none"),
        ("Item0", 9, 50, 0, 1, "Item", "Bag"),
        ("Item1", 52, 50, 0, 1, "Container", "Bag"),
        ("Item0", 60, 52, 0, 2, "Item", "Inner"),
        ("Item1", 54, -1, 0, 1, "Container", "none"),
    ] {
        assert_eq!(r.utf().unwrap(), "Base");
        assert_eq!(r.utf().unwrap(), name);
        assert_eq!(r.i64().unwrap(), id);
        assert_eq!(r.i64().unwrap(), parent);
        assert_eq!(r.u8().unwrap(), worn);
        assert!(r.f32().unwrap().is_finite());
        assert_eq!(r.i32().unwrap(), count);
        assert_eq!(r.utf().unwrap(), category);
        assert_eq!(r.utf().unwrap(), container);
        assert_eq!(r.u8().unwrap(), 0);
    }
    r.finish().unwrap();
}
