use super::*;
use nec_proto::table::{Command, Value};
use std::io::Read;

fn grid(game: &mut Game, id: i16) -> Vec<u8> {
    let response = game.player_visited(id).unwrap().unwrap();
    assert_eq!(&response[..4], &4_016_016u32.to_be_bytes());
    assert_eq!(
        &response[4..8],
        &((response.len() - 8) as u32).to_be_bytes()
    );
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(&response[8..])
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes.len(), 4_016_016);
    bytes
}

fn flags(bytes: &[u8], x: i32, y: i32) -> u8 {
    let (u, v) = ((x + 64_000) as usize / 32, (y + 64_000) as usize / 32);
    bytes[v * 1002 + u / 4] >> (2 * (u % 4)) & 3
}

fn map_command(game: &mut Game, id: i16, slot: u8, verb: &str) {
    let mut args = vec![(Value::Text("username".into()), Value::Text("Bob".into()))];
    if verb == "setKnownInSquares" {
        for (k, v) in [("x1", 12000), ("y1", 13000), ("x2", 12096), ("y2", 13100)] {
            args.push((Value::Text(k.into()), Value::Number(v as f64)));
        }
    }
    let mut body = vec![slot];
    body.extend(
        Command {
            slot,
            module: "map".into(),
            verb: verb.into(),
            args,
        }
        .encode_server(),
    );
    game.on_client_command(id, &body);
}

#[test]
fn owner_only_visited_and_known_bits_survive_save_disconnect_and_forget() {
    let mut g = game();
    assert!(g.player_visited(1).unwrap().is_none());
    bind(&mut g, 1, "Alice", "user");
    bind(&mut g, 2, "Bob", "user");
    g.update_visited();
    assert!(grid(&mut g, 1).iter().all(|b| *b == 0));
    g.positions.insert(1, (10624.5, 10284.5, 0.0));
    g.update_visited();
    let expected = grid(&mut g, 1);
    assert_eq!(flags(&expected, 10624, 10284), 3);
    assert_eq!(flags(&expected, 10599, 10259), 3);
    assert_eq!(flags(&expected, 10560, 10259), 0);
    assert!(grid(&mut g, 2).iter().all(|b| *b == 0));
    map_command(&mut g, 1, 1, "setKnownInSquares");
    assert_eq!(grid(&mut g, 1), expected);
    map_command(&mut g, 1, 0, "setKnownInSquares");
    let saved = grid(&mut g, 1);
    assert_eq!(flags(&saved, 12050, 13050), 2);
    assert_eq!(flags(&grid(&mut g, 2), 12050, 13050), 0);
    g.checkpoint_world().unwrap();
    g.update_visited();
    let mut writes = vec![];
    g.stage_visited(&mut writes);
    assert!(writes
        .iter()
        .all(|w| w.key != nec_persist::Key::Meta("visited:v1:Alice".into())));
    g.session_gone(1);
    bind(&mut g, 3, "Alice", "user");
    assert_eq!(grid(&mut g, 3), saved);
    map_command(&mut g, 3, 0, "forget");
    g.session_gone(3);
    bind(&mut g, 1, "Alice", "user");
    assert!(grid(&mut g, 1).iter().all(|b| *b == 0));
}

#[test]
fn shared_slots_skip_sleep_and_death_and_match_maximum_unit_rule() {
    let mut g = game();
    bind(&mut g, 4, "Dana", "user");
    g.player_visited(4).unwrap().unwrap();
    g.prepare_character(5, "Dana", 1, &[], &[], &[]).unwrap();
    g.stage_local(4, 5, 1, (4.0, 0.0, 0.0));
    g.reserve_local(4, 1, "LocalTwo".into(), (4.0, 0.0), 13)
        .unwrap();
    g.enter_local(4, 1, 13).unwrap();
    g.positions.insert(5, (521.0, 521.0, 0.0));
    g.bodies.get_mut(&5).unwrap().condition.asleep = true;
    g.update_visited();
    assert_eq!(flags(&grid(&mut g, 4), 501, 501), 0);
    g.bodies.get_mut(&5).unwrap().condition.asleep = false;
    g.dead.insert(5);
    g.update_visited();
    assert_eq!(flags(&grid(&mut g, 4), 501, 501), 0);
    g.dead.remove(&5);
    g.positions.insert(5, (510.0, 510.0, 0.0));
    g.update_visited();
    let bytes = grid(&mut g, 4);
    assert_eq!(flags(&bytes, 501, 501), 3);
    // (64000 + 535) / 32 = 2016, divisible by 32 after division.
    assert_eq!(flags(&bytes, 512, 512), 0);
    assert!(g.player_visited(5).unwrap().is_none());
}

#[test]
fn admin_deletion_and_whitelist_removal_clear_disk_and_ram_only_after_acceptance() {
    for panel in [true, false] {
        let (store, fail) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut g = new_game(store);
        bind(&mut g, 1, "Dana", "admin");
        bind(&mut g, 2, "Alice", "user");
        bind(&mut g, 3, "Bob", "user");
        g.player_visited(2).unwrap().unwrap();
        g.update_visited();
        g.checkpoint_world().unwrap();
        map_command(&mut g, 2, 0, "setKnownInSquares");
        let saved = grid(&mut g, 2);
        let remove = |g: &mut Game, id| {
            if panel {
                let mut payload = vec![1];
                payload.extend(strings(&["Alice", ""]));
                g.on_admin_packet(id, PacketType::NetworkUserAction, &payload);
            } else {
                g.service_command(Some(id), "/removeuserfromwhitelist Alice");
            }
        };
        remove(&mut g, 3);
        assert_eq!(grid(&mut g, 2), saved);
        fail();
        remove(&mut g, 1);
        assert_eq!(grid(&mut g, 2), saved);
        assert!(g
            .inventory
            .store_mut()
            .try_meta("visited:v1:Alice")
            .unwrap()
            .is_some());
        remove(&mut g, 1);
        assert!(!g.services.accounts.users.contains_key("alice"));
        if !panel {
            assert!(grid(&mut g, 2).iter().all(|b| *b == 0));
            g.update_visited();
        }
        assert!(!g.services.visited.contains_key("Alice"));
        g.session_gone(2);
        g.checkpoint_world().unwrap();
        assert!(g
            .inventory
            .store_mut()
            .try_meta("visited:v1:Alice")
            .unwrap()
            .is_none());
    }
}

#[test]
fn malformed_rows_never_replace_an_existing_map() {
    let mut g = game();
    bind(&mut g, 1, "Alice", "user");
    let name = "visited:v1:Alice";
    for data in [
        vec![0, 0],
        vec![0xff, 0xff, 0, 0, 0, 1, 1],
        vec![0, 0, 0, 0, 4, 0],
        vec![0, 0, 0, 0, 0, 1, 0],
        vec![0, 0, 0, 0, 0, 1, 1].repeat(2),
    ] {
        g.inventory
            .store_mut()
            .commit(&[nec_persist::StoreWrite::put(
                nec_persist::Key::Meta(name.into()),
                data.clone(),
            )])
            .unwrap();
        assert!(g.player_visited(1).is_err());
        g.update_visited();
        g.checkpoint_world().unwrap();
        assert_eq!(g.inventory.store_mut().try_meta(name).unwrap(), Some(data));
    }
}

#[test]
fn failed_unload_retries_and_drop_on_death_clears_only_affected_account() {
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut g = new_game(store);
    g.setup_m7_options("DropOffWhiteListAfterDeath=true", None, None)
        .unwrap();
    bind(&mut g, 1, "Alice", "user");
    bind(&mut g, 2, "Bob", "observer");
    for id in [1, 2] {
        g.player_visited(id).unwrap().unwrap();
    }
    g.update_visited();
    fail();
    g.unload_visited(1);
    assert!(g.services.visited.contains_key("Alice"));
    g.checkpoint_world().unwrap();
    assert!(!g.services.visited.contains_key("Alice"));
    assert_eq!(flags(&grid(&mut g, 1), 1, 0), 3);
    g.kill_player(1, 7, 0.0);
    g.kill_player(2, 7, 0.0);
    assert!(!g.services.visited.contains_key("Alice"));
    assert!(g
        .inventory
        .store_mut()
        .try_meta("visited:v1:Alice")
        .unwrap()
        .is_none());
    assert_eq!(flags(&grid(&mut g, 2), 2, 0), 3);
}
