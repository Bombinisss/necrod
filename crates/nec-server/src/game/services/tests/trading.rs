use super::*;
use PacketType::*;

fn send(game: &mut Game, from: i16, to: i16, kind: PacketType, tail: &[u8]) {
    let mut payload = vec![0, 0];
    put_i16(&mut payload, to);
    payload.extend(tail);
    game.on_trade(from, kind, &payload);
}

fn setup(game: &mut Game) -> [i32; 2] {
    bind(game, 1, "Dana", "user");
    bind(game, 2, "Bob", "user");
    bind(game, 3, "Amy", "user");
    let ids = [(1, "Dana"), (2, "Bob")].map(|(player, name)| {
        game.console_command(&format!("additem {name} Base.Item0 1"));
        game.inventory
            .items_in(&ContainerId::PlayerInventory { player })
            .unwrap()[0]
            .id()
    });
    game.outbox.clear();
    send(game, 1, 2, RequestTrading, &[]);
    send(game, 2, 1, AcceptTrading, &[]);
    assert_eq!(game.outbox.len(), 2);
    assert_eq!(game.outbox[0].payload, [0, 1, 0, 2]);
    assert_eq!(game.outbox[1].payload, [0, 2, 0, 1]);
    game.outbox.clear();
    ids
}

fn owned(game: &mut Game, player: i16) -> Vec<i32> {
    game.inventory
        .items_in(&ContainerId::PlayerInventory { player })
        .unwrap()
        .iter()
        .map(|i| i.id())
        .collect()
}

#[test]
fn trading_offer_edits_reset_both_seals_and_only_the_pair_can_settle() {
    let mut game = game();
    let [a, b] = setup(&mut game);
    send(&mut game, 3, 2, TradingUIAddItem, &a.to_be_bytes());
    send(&mut game, 2, 1, TradingUIAddItem, &a.to_be_bytes());
    send(&mut game, 2, 1, TradingUIUpdateState, &[1, 2]);
    game.on_trade(1, TradingUIAddItem, &[0, 2, 0, 2, 0, 0, 0, 1]);
    assert!(game.outbox.is_empty());
    send(&mut game, 1, 2, TradingUIAddItem, &a.to_be_bytes());
    send(&mut game, 1, 2, TradingUIAddItem, &a.to_be_bytes());
    assert_eq!(game.outbox.len(), 1);
    let item = game
        .inventory
        .items_in(&ContainerId::PlayerInventory { player: 1 })
        .unwrap()
        .remove(0);
    let packet = &game.outbox[0];
    assert_eq!(packet.target, Target::Player(2));
    assert_eq!(&packet.payload[..4], &[0, 1, 0, 2]);
    assert_eq!(
        &packet.payload[4..8],
        &(item.as_bytes().len() as i32).to_be_bytes()
    );
    assert_eq!(&packet.payload[8..], item.as_bytes());
    send(&mut game, 2, 1, TradingUIAddItem, &b.to_be_bytes());
    for (x, y) in [(1, 2), (2, 1)] {
        send(&mut game, x, y, TradingUIUpdateState, &[1]);
    }
    send(&mut game, 1, 2, TradingUIRemoveItem, &a.to_be_bytes());
    send(&mut game, 1, 2, TradingUIAddItem, &a.to_be_bytes());
    send(&mut game, 1, 2, TradingUIUpdateState, &[1]);
    game.outbox.clear();
    send(&mut game, 1, 2, TradingUIUpdateState, &[3]);
    assert!(game.outbox.is_empty());
    send(&mut game, 2, 1, TradingUIUpdateState, &[1]);
    send(&mut game, 1, 2, TradingUIUpdateState, &[2]);
    send(&mut game, 2, 1, TradingUIUpdateState, &[3]);
    assert_eq!(owned(&mut game, 1), [a]);
    send(&mut game, 1, 2, TradingUIUpdateState, &[1]);
    game.outbox.clear();
    send(&mut game, 1, 2, TradingUIUpdateState, &[3]);
    assert_eq!(owned(&mut game, 1), [b]);
    assert_eq!(owned(&mut game, 2), [a]);
    assert_eq!(game.outbox[0].payload, [0, 1, 0, 2, 3]);
    for player in [1, 2] {
        let kinds: Vec<_> = game
            .outbox
            .iter()
            .filter(|m| {
                m.target == Target::Player(player)
                    && matches!(
                        m.kind,
                        RemoveInventoryItemFromContainer | AddInventoryItemToContainer
                    )
            })
            .map(|m| m.kind)
            .collect();
        assert_eq!(
            kinds,
            [
                RemoveInventoryItemFromContainer,
                AddInventoryItemToContainer
            ]
        );
    }
    game.outbox.clear();
    send(&mut game, 2, 1, TradingUIUpdateState, &[3]);
    assert!(game.outbox.is_empty());
}

#[test]
fn trading_failed_commit_keeps_both_inventories_and_cancels_the_pair() {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    let [a, b] = setup(&mut game);
    send(&mut game, 1, 2, TradingUIAddItem, &a.to_be_bytes());
    send(&mut game, 2, 1, TradingUIAddItem, &b.to_be_bytes());
    for (x, y) in [(1, 2), (2, 1)] {
        send(&mut game, x, y, TradingUIUpdateState, &[1]);
    }
    game.outbox.clear();
    backing.fail_next_store_commit();
    send(&mut game, 2, 1, TradingUIUpdateState, &[3]);
    assert_eq!(owned(&mut game, 1), [a]);
    assert_eq!(owned(&mut game, 2), [b]);
    assert_eq!(game.outbox.len(), 2);
    assert!(game
        .outbox
        .iter()
        .all(|m| m.kind == TradingUIUpdateState && m.payload[4] == 0));
}

#[test]
fn trading_refusal_close_and_disconnect_invalidate_requests_and_offers() {
    let mut game = game();
    let [a, _] = setup(&mut game);
    send(&mut game, 1, 2, TradingUIUpdateState, &[0]);
    assert_eq!(game.outbox.pop().unwrap().payload, [0, 1, 0, 2, 0]);
    send(&mut game, 1, 2, RequestTrading, &[]);
    send(&mut game, 2, 1, RejectTrading, &[]);
    assert_eq!(game.outbox.pop().unwrap().kind, RejectTrading);
    game.outbox.clear();
    send(&mut game, 2, 1, AcceptTrading, &[]);
    send(&mut game, 1, 2, TradingUIAddItem, &a.to_be_bytes());
    assert!(game.outbox.is_empty());
    send(&mut game, 1, 2, RequestTrading, &[]);
    send(&mut game, 2, 1, AcceptTrading, &[]);
    send(&mut game, 1, 2, TradingUIAddItem, &a.to_be_bytes());
    game.outbox.clear();
    game.leave_services(1);
    assert!(game.outbox.iter().any(|m| m.target == Target::Player(2)
        && m.kind == TradingUIUpdateState
        && m.payload == [0, 1, 0, 2, 0]));
    assert_eq!(owned(&mut game, 1), [a]);
}

#[test]
fn trading_stale_offer_does_not_remove_the_other_players_item() {
    let mut game = game();
    let [a, b] = setup(&mut game);
    send(&mut game, 1, 2, TradingUIAddItem, &a.to_be_bytes());
    send(&mut game, 2, 1, TradingUIAddItem, &b.to_be_bytes());
    for (x, y) in [(1, 2), (2, 1)] {
        send(&mut game, x, y, TradingUIUpdateState, &[1]);
    }
    game.inventory
        .commit_item_edits(
            &[nec_game::inventory::ItemEdit {
                container: ContainerId::PlayerInventory { player: 1 },
                remove: Some(a),
                insert: None,
            }],
            vec![],
        )
        .unwrap();
    game.outbox.clear();
    send(&mut game, 1, 2, TradingUIUpdateState, &[3]);
    assert!(owned(&mut game, 1).is_empty());
    assert_eq!(owned(&mut game, 2), [b]);
    assert_eq!(game.outbox.len(), 2);
    assert!(game
        .outbox
        .iter()
        .all(|m| m.kind == TradingUIUpdateState && m.payload[4] == 0));
}

#[test]
fn trading_one_sided_gift_needs_both_seals_and_can_be_finalized_by_receiver() {
    let mut game = game();
    let [a, b] = setup(&mut game);
    send(&mut game, 2, 1, TradingUIAddItem, &b.to_be_bytes());
    send(&mut game, 2, 1, TradingUIUpdateState, &[1]);
    send(&mut game, 1, 2, TradingUIUpdateState, &[3]);
    assert_eq!(owned(&mut game, 1), [a]);
    send(&mut game, 1, 2, TradingUIUpdateState, &[1]);
    send(&mut game, 1, 2, TradingUIUpdateState, &[3]);
    assert_eq!(owned(&mut game, 1), [a, b]);
    assert!(owned(&mut game, 2).is_empty());
}

#[test]
fn trading_gift_to_second_local_player_leaves_primary_inventory_alone() {
    let mut game = game();
    bind(&mut game, 4, "Alice", "user");
    bind(&mut game, 8, "Bob", "user");
    game.console_command("additem Bob Base.Item0 1");
    let gift = owned(&mut game, 8)[0];
    let id = game.available_local(4, 1, "Alice", false).unwrap();
    game.prepare_character(id, "Alice", 1, &[], &[], &[])
        .unwrap();
    game.stage_local(4, id, 1, (110.5, 201.5, 0.0));
    game.reserve_local(4, 1, "Guest".into(), (110.5, 201.5), 13)
        .unwrap();
    game.enter_local(4, 1, 13).unwrap();
    let primary = owned(&mut game, 4);
    let mut expected = owned(&mut game, id);
    expected.push(gift);
    game.outbox.clear();
    send(&mut game, 8, id, RequestTrading, &[]);
    game.on_trade(4, AcceptTrading, &[0, 1, 0, 8]);
    assert_eq!(game.outbox.last().unwrap().payload, [0, 5, 0, 8]);
    send(&mut game, 8, id, TradingUIAddItem, &gift.to_be_bytes());
    send(&mut game, 8, id, TradingUIUpdateState, &[1]);
    send(&mut game, 4, 8, TradingUIUpdateState, &[1]);
    send(&mut game, 8, id, TradingUIUpdateState, &[3]);
    assert_eq!(owned(&mut game, 8), [gift]);
    game.on_trade(4, TradingUIUpdateState, &[0, 1, 0, 8, 1]);
    game.on_trade(4, TradingUIUpdateState, &[0, 1, 0, 8, 3]);
    assert_eq!(owned(&mut game, 4), primary);
    assert_eq!(owned(&mut game, id), expected);
    assert!(owned(&mut game, 8).is_empty());
}

#[test]
fn trading_apples_cross_fresh_and_rotten_boundaries_between_offer_and_settlement() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 81));
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    game.world_age = 2.0;
    game.sample_carried_food_clock();
    let apple = game.inventory.catalog().lookup("Base.Apple").unwrap();
    let from = ContainerId::PlayerInventory { player: 1 };
    let to = ContainerId::PlayerInventory { player: 2 };
    for (id, boundary) in [(701, 5.0), (702, 8.0)] {
        let item = game.inventory.build_item(apple, id).unwrap();
        let mut food = item.food().unwrap();
        food.age = boundary - 0.005;
        food.last_aged = game.world_age as f32;
        game.inventory
            .insert_item(&from, item.with_food(&food).unwrap())
            .unwrap();
        send(&mut game, 1, 2, RequestTrading, &[]);
        send(&mut game, 2, 1, AcceptTrading, &[]);
        send(&mut game, 1, 2, TradingUIAddItem, &id.to_be_bytes());
        send(&mut game, 1, 2, TradingUIUpdateState, &[1]);
        send(&mut game, 2, 1, TradingUIUpdateState, &[1]);
        game.world_age += 0.25;
        game.outbox.clear();
        send(&mut game, 2, 1, TradingUIUpdateState, &[3]);
        assert!(
            game.inventory
                .items_in(&from)
                .unwrap()
                .iter()
                .all(|i| i.id() != id)
        );
        let received: Vec<_> = game
            .inventory
            .items_in(&to)
            .unwrap()
            .into_iter()
            .filter(|item| item.id() == id)
            .collect();
        assert_eq!(received.len(), 1);
        let age = received[0].food().unwrap().age;
        assert!(age >= boundary && (age - food.age - 0.25 / 24.0).abs() < 0.00001);
        let payload = nec_proto::inventory::encode_add_items(&to, &received);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|out| out.kind == AddInventoryItemToContainer
                    && matches!(out.target, Target::Player(2))
                    && out.payload == payload)
                .count(),
            1
        );
    }
}

#[test]
fn trading_perishable_delivers_committed_age_to_recipient() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 81));
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    game.world_age = 2.0;
    game.sample_carried_food_clock();
    game.console_command("additem Alice Base.Apple 1");
    let from = ContainerId::PlayerInventory { player: 1 };
    let to = ContainerId::PlayerInventory { player: 2 };
    let offered = game
        .inventory
        .items_in(&from)
        .unwrap()
        .into_iter()
        .find(|item| item.food().is_some())
        .unwrap();
    let id = offered.id();
    send(&mut game, 1, 2, RequestTrading, &[]);
    send(&mut game, 2, 1, AcceptTrading, &[]);
    send(&mut game, 1, 2, TradingUIAddItem, &id.to_be_bytes());
    send(&mut game, 1, 2, TradingUIUpdateState, &[1]);
    send(&mut game, 2, 1, TradingUIUpdateState, &[1]);
    game.world_age += 0.25;
    game.outbox.clear();
    send(&mut game, 2, 1, TradingUIUpdateState, &[3]);
    let received = game
        .inventory
        .items_in(&to)
        .unwrap()
        .into_iter()
        .find(|item| item.id() == id)
        .unwrap();
    assert!(received.food().unwrap().age > offered.food().unwrap().age);
    let expected = nec_proto::inventory::encode_add_items(&to, &[received]);
    assert!(game
        .outbox
        .iter()
        .any(|out| out.kind == AddInventoryItemToContainer
            && matches!(out.target, Target::Player(2))
            && out.payload == expected));
}
