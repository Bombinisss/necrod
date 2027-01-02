use std::net::{IpAddr, Ipv4Addr};

use nec_persist::{MemoryStore, Store};
use nec_proto::inventory::{ContainerId, ItemTransaction, TransactionEntry, TransactionState};
use nec_proto::services::{put_i16, put_i32, put_utf, Reader};
use nec_proto::{Login, PacketType};

use super::{accounts::Account, canonical, Game, Online, Target, ACCOUNTS_KEY, FIXTURE_VERIFIER};
use nec_game::{inventory::Inventory, loot::LootTables};

mod debug_story;
mod hidden_authors;
mod health_cheat;
mod body_stats;
mod event_inventory;
mod inspection;
mod trading;
mod war;
mod worldgen;
mod zombie_edits;
mod visited;
mod words;

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn new_game(store: Box<dyn Store>) -> Game {
    Game::new(Inventory::new(
        Box::new(nec_game::fixtures::FakeMap),
        store,
        nec_game::fixtures::catalog(),
        LootTables::default(),
        1,
    ))
}

fn game() -> Game {
    new_game(Box::new(MemoryStore::new()))
}

#[test]
fn logout_closes_only_the_departing_users_whispers_on_both_sides_of_the_pair() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Carol", "user");
    bind(&mut game, 4, "Dave", "user");
    for (id, names) in [(1, ["Alice", "Bob"]), (2, ["Bob", "Carol"]), (1, ["Alice", "Carol"])] {
        game.on_chat(id, PacketType::PlayerStartPMChat, &strings(&names));
    }
    assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::PlayerJoinChat).count(), 6);
    game.outbox.clear();
    game.session_gone(2);
    let leaves: Vec<_> = game.outbox.iter().filter(|p| p.kind == PacketType::PlayerLeaveChat)
        .map(|p| p.target).collect();
    assert_eq!(leaves, [Target::Player(1), Target::Player(3)]);
    assert!(!game.outbox.iter().any(|p| p.kind == PacketType::RemoveChatTab));
    game.outbox.clear();
    game.on_chat(3, PacketType::PlayerStartPMChat, &strings(&["Carol", "Alice"]));
    assert!(game.outbox.is_empty());
    bind(&mut game, 2, "NewPlayer", "user");
    game.on_chat(1, PacketType::PlayerStartPMChat, &strings(&["Alice", "NewPlayer"]));
    assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::PlayerJoinChat).count(), 2);
}

#[test]
fn chat_games_broadcast_results_but_only_play_audio_within_six_tiles() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");
    game.positions.insert(2, (7.0, 6.0, 0.0));
    game.positions.insert(3, (7.1, 0.0, 0.0));
    for (line, messages, sound) in [
        ("/card", 3, "ChatDrawCard"),
        ("/roll 1", 3, "ChatRollDice"),
        ("/roll -1", 3, "ChatRollDice"),
        ("/ROLL 10", 1, "ChatRollDice"),
        ("/roll 12 extra", 3, ""),
    ] {
        game.outbox.clear();
        assert!(game.handle_chat_game(1, "Alice", line));
        let chat: Vec<_> = game.outbox.iter()
            .filter(|m| m.kind == PacketType::ChatMessageToPlayer).collect();
        assert_eq!(chat.len(), messages);
        assert!(chat.iter().all(|m| m.payload == chat[0].payload));
        if messages == 1 { assert_eq!(chat[0].target, Target::Player(1)); }
        let sounds: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::PlayWorldSound).collect();
        if sound.is_empty() {
            assert!(sounds.is_empty());
        } else {
            assert_eq!(sounds.len(), 2);
            assert!(sounds.iter().all(|m| m.target != Target::Player(3)
                && m.payload.windows(sound.len()).any(|s| s == sound.as_bytes())));
        }
    }
}

#[test]
fn statistics_commands_check_role_and_use_daily_queue_counts() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    assert!(game.service_command(Some(2), "stats list").unwrap().contains("has not right"));
    assert_eq!(game.service_command(Some(1), "stats list").unwrap(),
               "game, performance, pool, connection, network, ");
    assert!(game.console_command("stats version").starts_with("42.23.0 necrod-"));
    assert_eq!(game.console_command("stats pool list"), "");
    game.record_queue_zombie_death(true);
    game.record_queue_zombie_death(false);
    game.record_queue_reanimation();
    let daily = game.connection_statistics();
    assert_eq!(daily.len(), 7);
    assert!(daily.contains(&("zombies-killed-today", 2.0)));
    assert!(daily.contains(&("zombies-killed-by-fire-today", 1.0)));
    assert!(daily.contains(&("zombified-players-today", 1.0)));
    assert_eq!(game.connection_statistics(), daily);
    game.world_age += 24.0;
    assert!(game.connection_statistics().iter().all(|(_, v)| *v == 0.0));
}

#[test]
fn debug_commands_require_capability_and_follow_connection_lifetime() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    for line in ["debugplayer Alice", "sts 2", "setTimeSpeed 0", "log packet all"] {
        assert!(game.service_command(Some(2), line).unwrap().contains("has not right"));
    }
    assert!(!game.services.online[&1].debug_player);
    assert_eq!(game.time_speed, 1.0);
    assert!(game.outbox.is_empty());
    assert_eq!(game.console_command("debugplayer missing"), "no such user");
    assert_eq!(game.service_command(Some(1), "debugplayer boB").unwrap(), "debug on");
    assert!(game.services.online[&2].debug_player);
    assert_eq!(game.console_command("debugplayer Bob"), "debug off");
    assert_eq!(game.console_command("debugplayer Bob"), "debug on");
    game.leave_services(2);
    assert_eq!(game.console_command("debugplayer Bob"), "no such user");
    bind(&mut game, 2, "Bob", "user");
    assert_eq!(game.console_command("debugplayer Bob"), "debug on");
}

#[test]
fn time_speed_scales_server_elapsed_time_and_sends_frame_adjusted_client_speed() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    for bad in ["sts", "sts -1", "sts +1", "sts 0.5", "sts 2 3", "sts 999999999999999"] {
        assert!(game.console_command(bad).starts_with("Set the time multiplier"));
    }
    assert!(game.outbox.is_empty());
    for (line, speed) in [("sts 2", 2), ("setTimeSpeed 0", 0), ("sts 1", 1)] {
        game.outbox.clear();
        assert_eq!(game.service_command(Some(1), line).unwrap(),
                   format!("Multiplier was set on the following value: {speed}.0"));
        let packets: Vec<_> = game.outbox.iter().filter(|p| p.kind == PacketType::SetMultiplier).collect();
        assert_eq!(packets.len(), 1);
        assert!(matches!(packets[0].target, Target::Near));
        assert_eq!(packets[0].payload, (speed as f32 * 4.8).to_be_bytes());
        let age = game.world_age;
        let drying = game.drying_clock;
        game.advance_condition(game.last_condition_ms + 1000);
        let delta = 24.0 * f64::from(speed) / (60.0 * game.sandbox.minutes_per_day());
        assert!((game.world_age - age - delta).abs() < 1e-8);
        assert!((game.drying_clock - drying - 24.0 * f64::from(speed)).abs() < 1e-8);
    }
}

#[test]
fn client_log_filters_affect_only_command_auditing_and_use_fixed_destinations() {
    use nec_proto::table::{Command, Value::Text};
    use std::fs;
    let dir = std::env::temp_dir().join(format!("necrod-client-logs-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    let path = dir.join("ServerOptions.ini");
    game.setup_m7_options("", Some(&path), None).unwrap();
    let command = |module: &str, verb: &str, name: &str, line: &str| Command {
        slot: 0, module: module.into(), verb: verb.into(),
        args: vec![(Text("loggerName".into()), Text(name.into())),
                   (Text("logText".into()), Text(line.into()))],
    };
    for verb in ["update", "fixPart", "damageWindow", "installPart", "uninstallPart"] {
        game.log_client_command(1, &command("vehicle", verb, "", ""));
    }
    let audit = fs::read_to_string(dir.join("cmd.log")).unwrap();
    assert_eq!(audit.lines().count(), 4);
    assert!(!audit.contains("update"));
    game.setup_m7_options("ClientCommandFilter=+ISLogSystem.writeLog;-ISLogSystem.*", Some(&path), None).unwrap();
    for (name, line) in [("PerkLog", "login"), ("ClientActionLog", "sit"),
        ("PerkLog", "line\nextra"), ("arbitrary", "ignored")] {
        game.log_client_command(1, &command("ISLogSystem", "writeLog", name, line));
    }
    assert_eq!(fs::read_to_string(dir.join("cmd.log")).unwrap(), audit);
    assert!(!dir.join("arbitrary.log").exists());
    for (file, line) in [("PerkLog.log","login"), ("ClientActionLog.log","sit")] {
        let content = fs::read_to_string(dir.join(file)).unwrap();
        assert_eq!(content.lines().count(), 1);
        assert!(content.trim_end().ends_with(line));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn moderation_checks_roles_and_delivers_the_kick_reason_and_local_sound_once() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");
    game.bodies.get_mut(&3).unwrap().condition.traits.push("base:deaf".into());
    for command in ["kick Bob", "banuser Bob", "unbanuser Bob"] {
        assert!(game.moderation_command(Some(3), command).unwrap().contains("has not right"));
    }
    assert_eq!(game.console_command("kick Alice"), "This user can't be kicked.");
    assert_eq!(game.console_command("banuser Alice"), "This user can't be banned.");
    assert!(game.console_command("kick bob").contains("doesn't exist"));
    assert!(game.console_command("kick Bob -r \"incomplete").starts_with("Usage"));
    assert_eq!(game.outbox.len(), 3);
    assert!(game.outbox.iter().all(|m| m.target == Target::Player(3) && m.kind == PacketType::ChatMessageToPlayer));
    game.outbox.clear();
    game.on_receive_command(1, &strings(&[r#"/kickuser Bob -r "test reason""#]));
    let replies: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::ChatMessageToPlayer).collect();
    assert_eq!(replies.len(), 2);
    assert!(replies[0].payload.ends_with(b"User Bob kicked.\0\x01"));
    assert!(replies[1].payload.ends_with(b"Safety: \"Bob\" store true"));
    assert_eq!(game.services.accounts.logs["bob"].last().unwrap().text, "test reason");
    assert_eq!(game.services.accounts.users["bob"].kicks, 1);
    assert!(game.outbox.iter().any(|m| m.kind == PacketType::Kicked && m.target == Target::Player(2)
        && m.payload == strings(&["UI_Policy_KickReason", "test reason"])));
    let sounds: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::PlaySoundEveryPlayer).collect();
    assert_eq!(sounds.len(), 1);
    let mut expected = strings(&["RumbleThunder"]);
    for xyz in [1, 0, 0] { put_i32(&mut expected, xyz); }
    assert_eq!(sounds[0].target, Target::Player(1));
    assert_eq!(sounds[0].payload, expected);
}

#[test]
fn panel_moderation_targets_one_user_and_unbans_offline_after_reload() {
    for (action, release) in [(1, 2), (3, 4), (3, 2)] {
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = new_game(store);
        bind(&mut game, 1, "Alice", "admin");
        bind(&mut game, 2, "Bob", "user");
        bind(&mut game, 3, "Cara", "user");
        let address = game.services.online[&2].address;
        game.services.online.get_mut(&3).unwrap().address = address;
        let command = |game: &mut Game, id, action, who, reason| {
            let mut payload = vec![action];
            payload.extend(strings(&[who, reason]));
            game.on_admin_packet(id, PacketType::BanUnbanUserAction, &payload);
        };
        command(&mut game, 3, action, "Bob", "Denied");
        fail();
        command(&mut game, 1, action, "Bob", "Trial");
        assert!(game.outbox.is_empty());
        assert!(game.services.online.contains_key(&2));
        command(&mut game, 1, action, "Bob", "Trial");
        let kicks: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::Kicked).collect();
        assert_eq!(kicks.len(), 1);
        assert_eq!(kicks[0].target, Target::Player(2));
        assert_eq!(kicks[0].payload, strings(&["You were banned", ""]));
        assert!(game.services.online.contains_key(&3));
        assert!(!game.services.online.contains_key(&2));
        game.load_services().unwrap();
        assert!(game.services.accounts.banned_users.contains_key("bob"));
        assert_eq!(game.services.accounts.banned_ips.contains_key(&address), action == 3);
        let panel = game.outbox.iter().find(|m| m.kind == PacketType::NetworkUsers).unwrap();
        let ip = address.to_string();
        assert_eq!(
            panel.payload.windows(ip.len()).filter(|row| *row == ip.as_bytes()).count(),
            usize::from(action == 3)
        );
        command(&mut game, 1, release, "Bob", "");
        game.load_services().unwrap();
        assert!(!game.services.accounts.banned_users.contains_key("bob"));
        assert!(!game.services.accounts.banned_ips.contains_key(&address));
        game.outbox.clear();
        command(&mut game, 1, 0, "Cara", "Trial");
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::Kicked
            && m.target == Target::Player(3)
            && m.payload == strings(&["UI_Policy_KickReason", "Trial"])));
    }
}

#[test]
fn unban_uses_the_current_user_default_without_restoring_staff_or_elevating_a_delegate() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "observer");
    bind(&mut game, 3, "Jo", "moderator");
    let edit = |game: &mut Game, name: &str| {
        let mut bytes = vec![3];
        bytes.extend(strings(&["defaultForUser", name]));
        game.on_role_packet(1, PacketType::RolesEdit, &bytes);
        assert_eq!(game.services.accounts.default_user().name, name);
    };
    let release = |game: &mut Game, id| {
        let mut bytes = vec![2];
        bytes.extend(strings(&["Bob", ""]));
        game.outbox.clear();
        game.on_admin_packet(id, PacketType::BanUnbanUserAction, &bytes);
    };
    game.console_command("banuser Bob");
    game.load_services().unwrap();
    assert_eq!(game.services.accounts.users["bob"].role, "banned");
    edit(&mut game, "admin");
    release(&mut game, 3);
    assert!(game.outbox.is_empty());
    assert!(game.services.accounts.banned_users.contains_key("bob"));
    edit(&mut game, "priority");
    fail();
    release(&mut game, 1);
    assert!(game.outbox.is_empty());
    assert_eq!(game.services.accounts.role_for("Bob").name, "banned");
    release(&mut game, 1);
    game.load_services().unwrap();
    assert_eq!(game.services.accounts.role_for("Bob").name, "priority");
    assert!(!game.services.accounts.banned_users.contains_key("bob"));
    edit(&mut game, "user");
    game.console_command("unbanuser Bob");
    assert_eq!(game.services.accounts.role_for("Bob").name, "priority");
    game.console_command("banuser Bob");
    // Simulate an older save with the previous staff role behind the ban.
    game.services.accounts.users.get_mut("bob").unwrap().role = "observer".into();
    assert_eq!(game.services.accounts.role_for("Bob").name, "banned");
    game.console_command("unbanuser Bob");
    game.load_services().unwrap();
    assert_eq!(game.services.accounts.role_for("Bob").name, "user");
}

#[test]
fn moderation_ip_and_account_bans_commit_before_disconnect_and_unban_together() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let address = game.services.online[&2].address;
    let cmd = r#"banuser Bob -ip -r "test ban""#;
    fail();
    assert_eq!(game.console_command(cmd), "Could not save ban state.");
    assert!(game.services.online.contains_key(&2));
    assert!(game.outbox.is_empty());
    assert!(game.services.accounts.banned_ips.is_empty());
    assert!(game.services.accounts.banned_users.is_empty());
    game.setup_m7_options("BanKickGlobalSound=false", None, None).unwrap();
    assert_eq!(game.console_command(cmd), "System banned user Bob");
    assert!(!game.outbox.iter().any(|m| m.kind == PacketType::PlaySoundEveryPlayer));
    assert!(game.outbox.iter().any(|m| m.kind == PacketType::Kicked && m.payload == strings(&["You were banned", ""])));
    game.load_services().unwrap();
    assert_eq!(game.services.accounts.banned_ips[&address].reason, "test ban");
    assert_eq!(game.login_account(4, LOCAL, &login("Bob")).unwrap_err(), "Banned");
    assert_eq!(game.login_account(5, address, &login("Other")).unwrap_err(), "Banned");
    assert_eq!(game.console_command("unbanuser Bob"), "System unbanned user Bob");
    game.load_services().unwrap();
    assert!(!game.services.accounts.banned_ips.contains_key(&address));
    assert!(!game.services.accounts.banned_users.contains_key("bob"));
}

#[test]
fn scheduled_world_save_uses_elapsed_minutes_and_keeps_manual_saves_independent() {
    let mut game = game();
    assert!(game.setup_m7_options("SaveWorldEveryMinutes=-1", None, None).is_err());
    game.tick_world_save(90_000);
    assert_eq!(game.services.last_scheduled_save_ms, 0);
    game.setup_m7_options("SaveWorldEveryMinutes=1", None, None).unwrap();
    game.world_age = 80.0;
    game.tick_world_save(90_001);
    assert_eq!(super::super::health::load_world_age(&game.inventory), 80.0);
    game.world_age = 81.0;
    assert_eq!(game.console_command("save"), "World saved");
    game.world_age = 200.0;
    game.tick_world_save(150_001);
    assert_eq!(super::super::health::load_world_age(&game.inventory), 81.0);
    game.tick_world_save(150_002);
    assert_eq!(super::super::health::load_world_age(&game.inventory), 200.0);
    game.setup_m7_options("SaveWorldEveryMinutes=0", None, None).unwrap();
    game.tick_world_save(u64::MAX);
    assert_eq!(game.services.last_scheduled_save_ms, 150_002);
}

#[test]
fn remote_quit_requires_permission_and_a_successful_checkpoint() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    fail();
    assert!(game.service_command(Some(2), "/quit").unwrap().contains("has not right"));
    assert_ne!(game.service_command(Some(1), "/quit extra").unwrap(), "Quit");
    assert_eq!(game.service_command(Some(1), "/quit").unwrap(), "World save failed");
    assert!(!game.shutdown_requested);
    assert!(game.outbox.is_empty());
    game.positions.insert(2, (32.0, 7.0, 0.0));
    game.on_receive_command(1, &strings(&["/quit"]));
    assert!(game.shutdown_requested);
    game.close_services();
    assert_eq!(game.outbox.len(), 3);
    assert_eq!(game.outbox[0].kind, PacketType::ChatMessageToPlayer);
    assert_eq!(game.outbox[0].target, Target::Player(1));
    assert!(game.outbox[0].payload.ends_with(b"Quit\0\x01"));
    for (id, msg) in [1, 2].into_iter().zip(&game.outbox[1..]) {
        assert_eq!(msg.kind, PacketType::ServerQuit);
        assert_eq!(msg.target, Target::Connection(id));
        assert!(msg.payload.is_empty());
    }
    let mut reopened = Game::new(game.inventory);
    assert_eq!(reopened.resume_profile(3, "Bob", 0).unwrap().position, (32.0, 7.0, 0.0));
    assert_eq!(reopened.console_command("QUIT"), "Quit");
    assert!(reopened.shutdown_requested);
}

#[test]
fn world_save_commits_profiles_and_clock_together_and_reports_failure() {
    let path = std::env::temp_dir().join(format!(
        "necrod-save-{}-{}.db", std::process::id(), super::accounts::timestamp()
    ));
    let open = || Box::new(nec_persist::SqliteStore::open(&path).unwrap());
    {
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(open());
        let mut game = new_game(store);
        bind(&mut game, 1, "Alice", "admin");
        bind(&mut game, 2, "Bob", "user");
        game.positions.insert(2, (31.0, 7.0, 0.0));
        game.world_age = 40.0;
        fail();
        assert!(game.service_command(Some(2), "/save").unwrap().contains("has not right"));
        assert_eq!(game.console_command("save"), "World save failed");
        assert_eq!(game.service_command(Some(1), "/save").as_deref(), Some("World saved"));
        game.positions.insert(2, (90.0, 0.0, 0.0));
        game.world_age = 50.0;
        fail();
        assert_eq!(game.console_command("save"), "World save failed");
    }
    {
        let mut game = new_game(open());
        assert_eq!(game.world_age, 40.0);
        assert_eq!(game.resume_profile(3, "Bob", 0).unwrap().position, (31.0, 7.0, 0.0));
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn overloaded_admission_checks_configuration_and_preserves_existing_sessions() {
    let mut game = game();
    for bad in ["MaxPacketsPerSecond=99", "MaxPacketsPerSecond=1001", "DenyLoginOnOverloadedServer=yes"] {
        assert!(game.setup_m7_options(bad, None, None).is_err());
    }
    game.login_account(1, LOCAL, &login("Alice")).unwrap();
    game.queue_physics(1, PacketType::VehiclePhysicsReliable, &[]);
    game.drain_physics(|| std::time::Duration::from_millis(71));
    assert_eq!(game.login_account(2, LOCAL, &login("Bob")).unwrap_err(), "Server is too busy.");
    assert!(!game.services.accounts.users.contains_key("bob"));
    assert!(game.has_login(1));
    game.setup_m7_options("DenyLoginOnOverloadedServer=false", None, None).unwrap();
    game.login_account(2, LOCAL, &login("Bob")).unwrap();
    game.setup_m7_options("MaxPlayers=2", None, None).unwrap();
    assert_eq!(game.login_account(3, LOCAL, &login("Cara")).unwrap_err(), "ServerFull");
    game.drain_physics(|| std::time::Duration::ZERO);
    game.setup_m7_options("", None, None).unwrap();
    game.login_account(3, LOCAL, &login("Cara")).unwrap();
}

#[test]
fn ping_limit_precedes_account_creation_and_checks_the_current_role_after_join() {
    let mut game = game();
    assert_eq!(game.ping_limit(), 0);
    assert!(game.setup_m7_options("PingLimit=-1", None, None).is_err());
    game.setup_m7_options("PingLimit=100", None, None).unwrap();
    assert_eq!(game.login_with_ping(1, LOCAL, &login("Alice"), Some(101)), Err("Ping".into()));
    assert!(!game.services.accounts.users.contains_key("alice"));
    assert!(!game.has_login(1));
    game.login_with_ping(1, LOCAL, &login("Alice"), Some(100)).unwrap();
    game.kick_for_ping(1);
    assert!(game.has_login(1));
    game.mark_services_joined(1);
    let mut admin = Account::new("Bob", "admin".to_owned());
    admin.set_password(Some(FIXTURE_VERIFIER)).unwrap();
    game.services.accounts.users.insert("bob".into(), admin);
    game.login_with_ping(2, LOCAL, &login("Bob"), Some(500)).unwrap();
    game.mark_services_joined(2);
    game.kick_for_ping(2);
    assert!(game.has_login(2));
    game.kick_for_ping(1);
    assert!(!game.has_login(1));
    assert!(game.outbox.iter().any(|row| row.kind == PacketType::Kicked
        && row.target == Target::Player(1)
        && row.payload == strings(&["UI_Policy_Kick", "UI_OnConnectFailed_Ping"])));
}

#[test]
fn removezombies_filters_tiles_and_roles_and_retires_saved_ids_atomically() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.positions.insert(1, (10.5, 20.5, 0.0));
    for (id, x, y, z) in [(7, 11.99, 19.0, 0), (8, 10.5, 20.5, 1),
                         (9, 10.5, 20.5, 0), (10, 130.5, 20.5, 0), (11, 12.0, 20.5, 0)] {
        let mut packet = nec_proto::zombie::ZombiePacket::new(id, x, y);
        packet.health = 1000;
        packet.z = Some(z);
        game.zombies.insert(packet);
    }
    game.zombies.zombie_mut(9).unwrap().reanimated_player = true;
    let identity = game.save_ordinary_zombie(7).unwrap();
    let key = nec_persist::Key::Meta(format!("zombie:ordinary:{identity}"));
    let command = "/removezombies -x 10 -y 20 -z 0 -radius 1";
    assert!(game.service_command(Some(2), command).unwrap().contains("has not right"));
    assert_eq!(game.service_command(None, "removezombies -z -32").as_deref(), Some("invalid z"));
    fail();
    assert!(game.service_command(Some(1), command).unwrap().contains("save failed"));
    assert_eq!(game.zombies.len(), 5);
    assert!(game.inventory.store().get(&key).is_some());
    assert_eq!(game.service_command(Some(1), command).as_deref(), Some("Zombies removed."));
    assert!(!game.zombies.contains(7));
    assert!(game.inventory.store().get(&key).is_none());
    assert_eq!(game.zombies.len(), 4);
    game.service_command(None, &format!("{command} -reanimated 1.0"));
    assert!(!game.zombies.contains(9));
    game.service_command(None, "removezombies -remove true");
    assert_eq!(game.zombies.len(), 3);
    game.service_command(Some(1), "removezombies -remove TRUE");
    assert_eq!(game.zombies.len(), 1);
    assert!(game.zombies.contains(10));
}

#[test]
fn dedicated_horde_reaction_flags_stay_local_and_zombies_cannot_enable_god_mode() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut game = game();
    game.set_world(std::sync::Arc::new(
        nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap(),
    ));
    game.sandbox.zombies = nec_game::population::ZombiePopulation::Legacy(1);
    bind(&mut game, 1, "Alice", "admin");
    game.positions.insert(1, (10640.5, 9463.5, 0.0));
    let command = "/createhorde2 -x 10647 -y 9463 -z 0 -heightOffset 1.25 -isInvulnerable true -health 0.75 -isRagdolling true -onFire true";
    assert_eq!(game.service_command(Some(1), command).as_deref(), Some("Horde spawned."));
    let [id] = game.zombies.ordinary_ids()[..] else { panic!("expected one zombie") };
    let packet = game.zombies.packet(id).unwrap().clone();
    assert_eq!(packet.z, Some(1));
    assert_eq!(packet.boolean_variables, Some(1026 | 64));
    let state = game.zombies.zombie(id).unwrap();
    assert!(state.knocked_down && state.use_physics_hit_reaction && !state.on_ground);
    assert!(!game.take_saved_zombie_health(id, 0.1).unwrap().3);
    assert_eq!(game.zombies.health(id), Some(0.65));
    assert!(game.take_saved_zombie_health(id, 1.0).unwrap().3);
    game.zombies.kill(id);
    game.zombies.insert(packet);
    let state = game.zombies.zombie(id).unwrap();
    assert!(!state.knocked_down && !state.use_physics_hit_reaction);
}

#[test]
fn horde_commands_require_capability_and_a_loaded_location() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    for command in ["/createhorde 1 Bob", "/createhorde2 -x 1 -y 0 -z 0"] {
        assert!(game.service_command(Some(2), command).unwrap().contains("has not right"));
        assert_eq!(game.service_command(Some(1), command).as_deref(), Some("invalid location"));
    }
    assert_eq!(game.service_command(None, "createhorde 1").as_deref(),
        Some("Specify a player to create the horde near to."));
    assert_eq!(game.service_command(None, "createhorde 1 absent").as_deref(),
        Some("User \"absent\" not found"));
    assert_eq!(game.zombies.len(), 0);
}

#[test]
fn owner_rotation_counts_only_visible_players_and_tracks_options() {
    let mut game = game();
    game.setup_m7_options("SwitchZombiesOwnershipEachUpdate=true", None, None).unwrap();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    assert!(!game.rotate_zombie_owners());
    bind(&mut game, 3, "Charlie", "user");
    assert!(game.rotate_zombie_owners());
    game.setup_m7_options("SwitchZombiesOwnershipEachUpdate=false", None, None).unwrap();
    assert!(!game.rotate_zombie_owners());
}

#[test]
fn whitelist_command_checks_authority_exact_name_and_durable_removal() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    game.setup_m7_options("Open=false", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "admin");
    let remove = "/removeuserfromwhitelist \"Alice\"";
    assert!(game.service_command(Some(1), remove).unwrap().contains("has not right"));
    for command in ["removeuserfromwhitelist", "removeuserfromwhitelist Alice Bob",
        "removeuserfromwhitelist \"Alice"] {
        assert!(game.console_command(command).starts_with("Usage"));
    }
    assert_eq!(game.console_command("removeuserfromwhitelist alice"), "User alice removed from white list");
    assert!(game.services.accounts.users.contains_key("alice"));
    fail();
    assert_eq!(game.console_command(remove), "Account change failed.");
    assert!(game.services.accounts.users.contains_key("alice"));
    assert_eq!(game.service_command(Some(2), remove).unwrap(), "User Alice removed from white list");
    assert!(game.has_login(1));
    assert_eq!(game.console_command(remove), "User Alice removed from white list");
    game.session_gone(1);
    game.load_services().unwrap();
    assert_eq!(game.login_account(3, LOCAL, &login("Alice")).unwrap_err(), "UnknownUsername");
    assert!(game.services.accounts.users.contains_key("bob"));
}

#[test]
fn death_whitelist_removal_survives_reload_and_denies_closed_replacement() {
    let mut game = game();
    game.setup_m7_options("Open=false\nDropOffWhiteListAfterDeath=true", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "observer");
    game.kill_player(1, 7, 0.0);
    game.kill_player(2, 7, 0.0);
    assert!(game.has_login(1), "the death screen stays connected");
    assert!(game.services.accounts.users.contains_key("bob"));
    assert!(game.admit_character_creation(2));
    assert!(!game.admit_character_creation(1));
    assert!(!game.has_login(1));
    assert!(game.outbox.iter().any(|m| m.kind == PacketType::Kicked
        && m.target == Target::Player(1)
        && m.payload.ends_with(b"UI_OnConnectFailed_AccessDenied")));
    game.load_services().unwrap();
    assert!(!game.services.accounts.users.contains_key("alice"));
    assert!(game.services.accounts.users.contains_key("bob"));
    assert_eq!(game.login_account(3, LOCAL, &login("Alice")).unwrap_err(), "UnknownUsername");
    game.services.accounts.add_account("Alice", Some(FIXTURE_VERIFIER)).unwrap();
    assert_eq!(game.login_account(3, LOCAL, &login("Alice")).unwrap(), "Alice");
}

#[test]
fn open_rejoin_after_death_preserves_identity_without_restoring_privileges() {
    let mut game = game();
    game.setup_m7_options("DropOffWhiteListAfterDeath=true", None, None).unwrap();
    bind(&mut game, 1, "Alice", "priority");
    game.services.accounts.users.get_mut("alice").unwrap().set_password(Some(FIXTURE_VERIFIER)).unwrap();
    game.kill_player(1, 7, 0.0);
    assert!(game.admit_character_creation(1));
    game.session_gone(1);
    assert!(!game.services.accounts.users.contains_key("alice"));
    let mut wrong = login("Alice");
    wrong.password = super::accounts::stock_token("different").unwrap();
    assert!(game.login_account(2, LOCAL, &wrong).is_err());
    assert_eq!(game.login_account(2, LOCAL, &login("Alice")).unwrap(), "Alice");
    assert_eq!(game.effective_role(2).name, "user");
    assert!(!game.services.accounts.dropped.contains_key("alice"));
}

#[test]
fn whitelist_change_is_atomic_with_the_corpse_and_disabled_by_default() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    game.inventory.player_joined(1, "Alice", 0);
    game.names.insert(1, "Alice".to_owned());
    game.positions.insert(1, (60.5, 0.5, 0.0));
    game.services.accounts.add_account("Alice", None).unwrap();
    assert!(game.stage_whitelist_death(1, &mut vec![]).unwrap().is_none());
    game.setup_m7_options("DropOffWhiteListAfterDeath=true", None, None).unwrap();
    fail();
    game.kill_player(1, 7, 0.0);
    assert!(!game.is_dead(1));
    assert!(game.services.accounts.users.contains_key("alice"));
    game.skew_ms = crate::game::CORPSE_SAVE_RETRY_MS;
    game.tick();
    assert!(game.is_dead(1));
    assert_eq!(game.inventory.corpses_on(60, 0, 0), 1);
    assert!(!game.services.accounts.users.contains_key("alice"));
}

#[test]
fn coop_spawns_only_at_own_local_player_and_saves_under_the_account_slot() {
    let mut game = game();
    bind(&mut game, 4, "Alice", "user");
    bind(&mut game, 8, "Bob", "user");
    game.positions.insert(4, (110.9, 201.2, 2.0));
    assert_eq!(game.replacement_spawn(4, 1, "WithPlayer1"), None);
    game.setup_m7_options("PlayerRespawnWithOther=true", None, None).unwrap();
    assert_eq!(game.replacement_spawn(4, 1, "WithPlayer1"), Some((110, 201, 2)));
    assert_eq!(game.replacement_spawn(4, 1, "WithPlayer10"), None);
    assert_eq!(game.available_local(4, 4, "Alice", false), None);
    let id = game.available_local(4, 1, "Alice", false).unwrap();
    assert_eq!(id, 5);
    game.prepare_character(id, "Alice", 1, &[], &[], &[]).unwrap();
    let spawn = (110.5, 201.5, 2.0);
    game.stage_local(4, id, 1, spawn);
    assert!(game.enter_local(4, 1, 13).is_err());
    let reserve = |game: &mut Game, owner, name: &str| {
        game.reserve_local(owner, 1, name.to_owned(), (110.5, 201.5), 13)
    };
    assert!(reserve(&mut game, 8, "Guest").is_err());
    assert!(reserve(&mut game, 4, "bob").is_err());
    assert!(game.reserve_local(4, 1, "Guest".into(), (1.0, 2.0), 13).is_err());
    reserve(&mut game, 4, "Guest").unwrap();
    assert_eq!(game.local_player(4, 1), None);
    assert_eq!(game.enter_local(4, 1, 13).unwrap(), (id, spawn, "Guest".into()));
    assert_eq!(game.local_player(4, 1), Some(id));
    assert_eq!(game.local_player(8, 1), None);
    assert_eq!(game.replacement_spawn(4, 2, "WithPlayer2"), Some((110, 201, 2)));
    assert_eq!(game.replacement_spawn(8, 2, "WithPlayer2"), None);
    assert!(!game.ensure_remote_player(4, id));
    assert!(game.ensure_remote_player(8, id));
    assert!(game.available_local(4, 1, "Alice", false).is_none());
    game.setup_m7_options("AllowCoop=false", None, None).unwrap();
    assert_eq!(game.connection_owner(id), 4);
    assert_eq!(reserve(&mut game, 8, "Other").unwrap_err(), "Coop players not allowed");
    game.cancel_pending_local(4, 1);
    let motion = |game: &mut Game, owner, slot| {
        let mut update = crate::game::tests::player_update(slot, 111.0, 202.0);
        update.extend([0; 19]);
        game.outbox.clear();
        game.on_player_motion(PacketType::PlayerUpdateReliable, owner, &update);
        game.outbox.iter().filter(|out| out.kind == PacketType::PlayerUpdateReliable)
            .map(|out| (out.target, i16::from_be_bytes(out.payload[..2].try_into().unwrap())))
            .collect::<Vec<_>>()
    };
    game.positions.insert(8, (110.5, 202.0, 0.0));
    assert_eq!(motion(&mut game, 8, 0), vec![(Target::Player(4), 8)]);
    assert_eq!(motion(&mut game, 8, 0), vec![(Target::Player(4), 8)]);
    assert_eq!(motion(&mut game, 4, 1), vec![(Target::Player(8), 5)]);
    assert_eq!(game.positions[&4], (110.9, 201.2, 2.0));
    let saved = game.positions[&id];
    assert_eq!(saved, (111.0, 202.0, 0.0));
    game.session_gone(4);
    assert!(!game.positions.contains_key(&id));
    assert_eq!(game.coop_count(), 0);
    assert!(game.resume_profile(13, "Guest", 1).is_none());
    assert_eq!(game.resume_profile(13, "Alice", 1).unwrap().position, saved);
}

#[test]
fn death_options_use_only_the_dead_local_slot_and_announce_once() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    game.positions.insert(1, (110.9, 201.5, 2.0));
    game.kill_player(1, 2, 0.0);
    assert!(game.is_dead(1));
    assert_eq!(game.replacement_spawn(1, 0, "WithPlayer1"), None);
    assert!(!game.outbox.iter().any(|m| m.kind == PacketType::ChatMessageToPlayer));
    game.setup_m7_options(
        "PlayerRespawnWithSelf=true\nPlayerRespawnWithOther=true\nAnnounceDeath=true",
        None, None,
    ).unwrap();
    assert_eq!(game.replacement_spawn(1, 0, "WithPlayer1"), Some((110, 201, 2)));
    for region in ["WithPlayer", "WithPlayer0", "WithPlayer2", "WithPlayer5", "Town"] {
        assert_eq!(game.replacement_spawn(1, 0, region), None);
    }
    assert_eq!(game.replacement_spawn(2, 0, "WithPlayer1"), None);
    game.finish_respawn(1);
    assert!(!game.death_squares.contains_key(&1));
    game.outbox.clear();
    game.kill_player(2, 1, 0.0);
    game.kill_player(2, 1, 0.0);
    let notices: Vec<_> = game.outbox.iter()
        .filter(|m| m.kind == PacketType::ChatMessageToPlayer).collect();
    assert_eq!(notices.len(), 2);
    for id in [1, 2] {
        assert!(notices.iter().any(|m| m.target == Target::Player(id)
            && m.payload == b"\x00\x00\x00\x05\x00\x06Server\x00\x0cBob is dead.\x00\x01"));
    }
}

#[test]
fn death_announcement_uses_player_names_for_player_attribution() {
    let mut game = game();
    game.setup_m7_options("AnnounceDeath=true", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    game.kill_player_by(2, (1, crate::game::CHARACTER_PLAYER), 0.0);
    assert!(game.outbox.iter().any(|m| m.kind == PacketType::ChatMessageToPlayer
        && m.payload.ends_with(b"Kill: \"Alice\" killed \"Bob\"\x00\x01")));
}

#[test]
fn map_reload_changes_new_plants_only_and_keeps_the_active_world() {
    use std::{fs, sync::Arc};
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut world = nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap();
    let sprite = |n| world.tiles().sprite_id(&format!("vegetation_indoor_01_{n}")).unwrap();
    let (source, old, new) = (sprite(7), sprite(8), sprite(11));
    world.set_potted_plants(9, source, vec![old]);
    let map = Arc::new(world);
    let mut game = game();
    game.set_world(map.clone());
    let dir = std::env::temp_dir().join(format!("necrod-new-plants-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let root = dir.join("lua/server/Map/MapObjects");
    fs::create_dir_all(&root).unwrap();
    let script = root.join("MORandomPottedPlant.lua");
    fs::write(&script, r#"local RANDOM_SPRITES = { "vegetation_indoor_01_11" }
MapObjects.OnNewWithSprite("vegetation_indoor_01_7", NewObject, 5)"#).unwrap();
    fs::create_dir_all(dir.join("lua/shared/Sandbox")).unwrap();
    let preset = dir.join("lua/shared/Sandbox/Apocalypse.lua");
    fs::write(&preset, "return {Version=6,Zombies=4}").unwrap();
    game.setup_m7_options("Seed=initial", None, Some(&dir)).unwrap();
    let zombies = game.sandbox.zombies.multiplier();
    let square = || map.square(10616,10271,0).unwrap().sprites[1];
    assert_eq!(square(),old);
    fs::write(preset, "return {Version=6,Zombies=6}").unwrap();
    assert_eq!(game.console_command("reloadlua Sandbox/Apocalypse.lua"),"Lua file reloaded");
    assert_eq!(game.map_seed(),"initial");
    assert_eq!(game.sandbox.zombies.multiplier(),zombies);
    assert_eq!(game.console_command("reloadlua MORandomPottedPlant.lua"),"Lua file reloaded");
    assert_eq!(square(),old);
    fs::write(script,"local RANDOM_SPRITES = {}").unwrap();
    assert_eq!(game.console_command("reloadalllua"),"Lua reload failed");
    fs::remove_dir_all(dir).unwrap();
    assert!(map.square(10775,9418,0).unwrap().sprites.contains(&new));
    assert_eq!(square(),old);
}

#[test]
fn script_reload_updates_overlay_rules_body_slots_and_zombie_outfits() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut game = game();
    let map = std::sync::Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap());
    game.set_world(map.clone());
    game.setup_m7_options("", None, Some(&media)).unwrap();
    let tiles = map.tiles();
    let fridge = tiles.sprite_id("appliances_refrigeration_01_16").unwrap();
    let sq = map.square(10616, 10240, 0).unwrap();
    assert!(game.tile_overlays.for_square(tiles, &sq, 10616, 10240).is_empty());
    assert!(!game.storage_overlays.has(fridge));
    assert_eq!(game.live_population.outfits.entry_count(), 0);
    assert_eq!(game.inventory.catalog().body_locations().order("base:bandage"), None);
    let initial = game.live_population.clone();
    for file in ["FloorStreetOverlays.lua", "WorldFiller.lua", "ZombiesZoneDefinition.lua", "BodyLocations.lua", "SuburbsDistributions.lua"] {
        assert_eq!(game.console_command(&format!("reloadlua {file}")), "Lua file reloaded", "{file}");
    }
    assert!(game.tile_overlays.for_square(tiles, &sq, 10616, 10240)
        .contains(&(0, tiles.sprite_id("floors_overlay_street_01_61").unwrap())));
    assert!(game.storage_overlays.has(fridge));
    assert!(game.live_population.outfits.entry_count() > 0);
    assert_eq!(game.live_population.table.male, initial.table.male);
    assert_eq!(game.live_population.spawn_origins, initial.spawn_origins);
    assert_eq!(game.inventory.catalog().body_locations().order("base:bandage"), Some(0));
    assert_eq!(game.console_command("reloadlua ISMapDefinitions.lua"), "Unknown Lua file");
}

#[test]
fn script_commands_reload_live_values_and_preserve_session_options() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("necrod-defines-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir_all(dir.join("lua/shared")).unwrap();
    let mut game = game();
    game.setup_m7_options("PVP=false", None, Some(&dir)).unwrap();
    game.health_rules.pvp = false;
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let file = dir.join("lua/shared/defines.lua");
    let write = |v: f32| fs::write(&file, format!("EquippedOrWornEncumbranceMultiplier = {v},")).unwrap();
    let old = game.health_rules.equipped_carry_multiplier;
    write(0.7);
    for cmd in ["/checkModsNeedUpdate", "/reloadlua defines.lua", "/reloadalllua", "/reloadluaall"] {
        assert!(game.service_command(Some(2), cmd).unwrap().contains("has not right"));
    }
    for name in ["Defines.lua", "../defines.lua", "missing.lua"] {
        assert_eq!(game.console_command(&format!("reloadlua {name}")), "Unknown Lua file");
    }
    assert_eq!(game.health_rules.equipped_carry_multiplier, old);
    assert_eq!(game.service_command(Some(1), "/reloadlua shared/defines.lua").unwrap(), "Lua file reloaded");
    assert_eq!(game.health_rules.equipped_carry_multiplier, 0.7);
    for (alias, value) in [("reloadluaall", 0.4), ("reloadalllua", 0.6)] {
        write(value);
        assert_eq!(game.console_command(alias), "Lua files reloaded");
        assert_eq!(game.health_rules.equipped_carry_multiplier, value);
        assert!(!game.health_rules.pvp);
    }
    fs::create_dir_all(dir.join("lua/server/Items")).unwrap();
    fs::write(dir.join("lua/server/Items/Distributions.lua"), "incomplete").unwrap();
    write(0.1);
    assert_eq!(game.console_command("reloadalllua"), "Lua reload failed");
    assert_eq!(game.health_rules.equipped_carry_multiplier, 0.6);
    assert!(game.console_command("checkModsNeedUpdate").starts_with("Checking started."));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ambient_commands_log_the_authorized_executor_only() {
    use nec_game::commands::Caller;
    let mut game = game();
    let dir = std::env::temp_dir().join(format!("necrod-events-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    game.setup_m7_options("", Some(&dir.join("events.ini")), None).unwrap();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    for command in ["/chopper start", "/gunshot"] {
        let reply = game.run_command(Caller::Player("Bob"), Some(2), command);
        assert!(reply.contains("has not right"));
        game.run_command(Caller::Player("Alice"), Some(1), command);
    }
    game.console_command("chopper stop");
    let log = std::fs::read_to_string(dir.join("admin.log")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(log.lines().count(), 3);
    for expected in ["Alice did chopper", "Alice did gunshot", "admin did chopper"] {
        assert!(log.lines().any(|line| line.ends_with(expected)));
    }
}

#[test]
fn voiceban_controls_only_the_joined_speaker_and_expires_on_leave() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let frame = [47, 0, 0, 2, 0, 0, 0, 64, 1, 2];
    assert!(game.accept_voice_frame(2, &frame));
    assert!(!game.accept_voice_frame(1, &frame));
    assert!(!game.accept_voice_frame(2, &frame[..7]));
    assert!(game.service_command(Some(2), "/voiceban Alice").unwrap().contains("has not right"));
    assert_eq!(game.service_command(Some(1), "/voiceban bOb -true").unwrap(), "User Bob voice is banned.");
    assert!(!game.accept_voice_frame(2, &frame));
    assert!(!game.services.online[&2].muted);
    assert_eq!(game.console_command("voiceban Bob -false"), "User Bob voice is unbanned.");
    assert!(game.accept_voice_frame(2, &frame));
    assert_eq!(game.console_command("voiceban Bob"), "User Bob voice is banned.");
    game.leave_services(2);
    assert!(!game.accept_voice_frame(2, &frame));
    bind(&mut game, 2, "Bob", "user");
    assert!(game.accept_voice_frame(2, &frame));
}

#[test]
fn voice_channel_startup_options_match_stock_wire_and_reject_invalid_bounds() {
    let mut game = game();
    game.setup_m7_options("", None, None).unwrap();
    let expected = [45, 0,0,0,1, 0,0,93,192, 0,0,0,20, 0,0,0,5, 0,0,31,64,
        65,32,0,0, 66,200,0,0, 0,0,0,1];
    assert_eq!(game.voice_open_reply(), expected);
    for line in ["VoiceEnable=yes","VoiceMinDistance=NaN","VoiceMaxDistance=100001","VoiceMinDistance=-1"] {
        assert!(game.setup_m7_options(line, None, None).is_err());
    }
    game.setup_m7_options("VoiceEnable=false\nVoiceMinDistance=2.5\nVoiceMaxDistance=42\nVoice3D=false", None, None).unwrap();
    let bytes = game.voice_open_reply();
    assert_eq!(bytes[4], 0);
    assert_eq!(bytes[32], 0);
    assert_eq!(bytes[21..25], 2.5f32.to_be_bytes());
    assert_eq!(bytes[25..29], 42f32.to_be_bytes());
    assert!(game.public_options().contains(&("VoiceMaxDistance", "42.0")));
    bind(&mut game, 2, "Bob", "user");
    assert!(!game.accept_voice_frame(2, &[47,0,0,2,0,0,0,64]));
}

#[test]
fn distant_reliable_motion_tracks_live_rank_without_granting_proximity() {
    use PacketType::{PlayerUpdateReliable as Reliable, PlayerUpdateUnreliable as Unreliable};
    let mut game = game();
    for (id, name, role) in [(1, "Alice", "user"), (2, "Bob", "user"),
        (3, "Jen", "observer"), (4, "Dana", "admin"), (5, "Max", "admin")] {
        bind(&mut game, id, name, role);
        game.positions.insert(id, (f32::from(id) * 500., 0., 0.));
    }
    let send = |game: &mut Game, id: i16, kind| {
        game.outbox.clear();
        let mut bytes = nec_proto::zombie::PlayerPosition {
            player: id, x: game.positions[&id].0, y: 0., z: 0.,
        }.disconnected_snapshot(&[]);
        let end = bytes.len();
        bytes[end - 3] = 0;
        game.on_player_motion(kind, id, &bytes);
        let mut ids: Vec<_> = game.outbox.iter().filter_map(|out| match out.target {
            // First proximity also delivers the other player's cached
            // snapshot in reverse. Count only the mover being tested.
            Target::Player(to) if matches!(out.kind, Reliable | Unreliable)
                && out.payload.starts_with(&id.to_be_bytes()) => Some(to),
            _ => None,
        }).collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(send(&mut game, 1, Reliable), [3, 4, 5]);
    assert!(send(&mut game, 1, Unreliable).is_empty());
    assert_eq!(send(&mut game, 4, Reliable), [5]);
    assert!(!game.remote_players.contains(&(4, 1)));
    game.console_command("setaccesslevel Jen user");
    assert_eq!(send(&mut game, 1, Reliable), [4, 5]);
    game.leave_services(5);
    game.positions.insert(4, (501., 0., 0.));
    assert_eq!(send(&mut game, 1, Reliable), [4]);
    assert_eq!(send(&mut game, 1, Reliable), [4]);
    assert_eq!(send(&mut game, 1, Unreliable), [4]);
}

#[test]
fn hear_all_route_requires_listener_permission_and_stops_on_role_loss() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "admin");
    game.positions.insert(2, (111., 0., 0.));
    let route = [1, 0, 0, 0, 0];
    assert!(!game.voice_audible(1, 2));
    game.sync_voice_routes(2, &route);
    assert!(game.voice_audible(1, 2));
    assert!(!game.voice_audible(2, 1));
    game.console_command("setaccesslevel Bob user");
    assert!(!game.voice_audible(1, 2));
    game.sync_voice_routes(2, &route);
    assert!(!game.voice_audible(1, 2));
}

#[test]
fn voice_routes_use_exclusive_direct_range_and_matching_radio_channels() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    game.positions.insert(1, (100.5, 0., 0.));
    game.positions.insert(2, (199., 0., 0.));
    assert!(game.voice_audible(1,2));
    assert!(!game.voice_audible(1,1));
    game.positions.insert(2, (200., 0., 0.));
    assert!(!game.voice_audible(1,2));
    game.outbox.clear();
    game.sync_voice_routes(2, &[1,0,0,0,4]);
    assert!(game.outbox.is_empty());
    let route = |freq:i32, x, range| {
        let mut bytes=vec![1];
        for field in [8,0,100,x,0,freq,range,x,0] {bytes.extend(field.to_be_bytes())}
        bytes
    };
    game.sync_voice_routes(1, &route(88100,100,150));
    assert_eq!(game.outbox[0].kind, PacketType::SyncRadioData);
    assert_eq!(game.outbox[0].payload[..3], [0,1,0]);
    game.sync_voice_routes(2, &route(88700,200,0));
    assert!(!game.voice_audible(1,2));
    game.sync_voice_routes(2, &route(88100,200,0));
    assert!(game.voice_audible(1,2));
    assert!(!game.voice_audible(2,1));
}

#[test]
fn radio_speech_options_publish_stock_defaults_and_validate_overrides() {
    let mut game = game();
    for (name, default) in [
        ("DisableRadioStaff", false),
        ("DisableRadioAdmin", true),
        ("DisableRadioGM", true),
        ("DisableRadioOverseer", false),
        ("DisableRadioModerator", false),
        ("DisableRadioInvisible", true),
    ] {
        game.setup_m7_options("", None, None).unwrap();
        assert!(game.public_options().contains(&(name, default.to_string().as_str())));
        let changed = (!default).to_string();
        let ini = format!("{name}={}", changed.to_uppercase());
        game.setup_m7_options(&ini, None, None).unwrap();
        assert!(game.public_options().contains(&(name, changed.as_str())));
        assert!(game.setup_m7_options(&format!("{name}=maybe"), None, None).is_err());
    }
}

#[test]
fn configured_spawn_and_client_limits_match_stock_defaults_and_ranges() {
    let mut game = game();
    for point in ["", "0,0,0", "0,0,1", "1,2", "1,2,3,4", "1,bad,0"] {
        game.setup_m7_options(&format!("SpawnPoint={point}"), None, None).unwrap();
        assert_eq!(game.configured_spawn(), None);
    }
    let defaults = game.public_options();
    assert!(defaults.contains(&("ChatMessageSlowModeTime", "3")));
    assert!(defaults.contains(&("ItemNumbersLimitPerContainer", "0")));
    game.setup_m7_options(
        "SpawnPoint= 10642, 9463, -1\nChatMessageSlowModeTime=30\nItemNumbersLimitPerContainer=9000",
        None, None,
    ).unwrap();
    assert_eq!(game.configured_spawn(), Some((10642, 9463, -1)));
    for invalid in ["ChatMessageSlowModeTime=0", "ChatMessageSlowModeTime=31",
        "ItemNumbersLimitPerContainer=-1", "ItemNumbersLimitPerContainer=9001"] {
        assert!(game.setup_m7_options(invalid, None, None).is_err());
    }
}

#[test]
fn upload_declaration_allocates_sixty_percent_and_stays_server_side() {
    let mut game = game();
    for (options, bytes_per_second) in [
        ("", 0.0),
        ("UploadMbps=0", 0.0),
        ("UploadMbps=0.02", 1_500.0),
        ("UploadMbps=100", 7_500_000.0),
    ] {
        game.setup_m7_options(options, None, None).unwrap();
        assert_eq!(game.movement_egress_bytes_per_second(), bytes_per_second);
        assert!(!game
            .public_options()
            .iter()
            .any(|(key, _)| *key == "UploadMbps"));
    }
    for invalid in ["bad", "-1", "NaN", "inf", "1e308"] {
        let error = game
            .setup_m7_options(&format!("UploadMbps={invalid}"), None, None)
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "invalid UploadMbps option");
    }
}

fn reserve(game: &mut Game, id: i16, username: &str, role: &str) {
    let key = canonical(username);
    game.services
        .accounts
        .users
        .entry(key)
        .or_insert(Account::new(username, role.to_owned()));
    game.services.online.insert(
        id,
        Online {
            validation: Default::default(),
            tag: None,
            username: username.to_owned(),
            address: IpAddr::V4(Ipv4Addr::new(127, 0, 0, id as u8)),
            joined: true,
            extra: [0; 27],
            admin_flags: [0; 27],
            muted: false,
            general_muted: false,
            voice: Default::default(),
            debug_player: false,
            latency: 0,
        },
    );
}

fn bind(game: &mut Game, id: i16, username: &str, role: &str) {
    reserve(game, id, username, role);
    game.prepare_character(id, username, 0, &[], &[], &[])
        .unwrap();
    game.player_ready(id, (f32::from(id), 0.0, 0.0));
    game.initial_chat(id);
    game.outbox.clear();
}

fn strings(fields: &[&str]) -> Vec<u8> {
    let mut body = Vec::new();
    for field in fields {
        put_utf(&mut body, field);
    }
    body
}

fn login(username: &str) -> Login {
    Login {
        username: username.to_owned(),
        password: FIXTURE_VERIFIER.to_owned(),
        client_version: "42.23.0".to_owned(),
        auth_type: 1,
    }
}

#[test]
fn direct_ip_verifier_matches_stock_and_legacy_staff_require_local_provisioning() {
    assert_eq!(
        super::accounts::stock_token("necrod-fixture"),
        Ok(FIXTURE_VERIFIER.to_owned())
    );
    let mut store = MemoryStore::new();
    nec_game::commands::assign_role(&mut store, "Legacy Admin", "admin").unwrap();
    let mut game = new_game(Box::new(store));
    game.load_services().unwrap();
    assert_eq!(
        game.login_account(1, LOCAL, &login("legacy admin"))
            .unwrap_err(),
        "UnknownUsername"
    );
    assert!(game
        .services
        .accounts
        .clone()
        .add_remote_account("Legacy Admin", Some(FIXTURE_VERIFIER))
        .is_err());
    assert_eq!(
        game.console_command("adduser \"Legacy Admin\" necrod-fixture"),
        "Account updated."
    );
    assert_eq!(
        game.login_account(1, LOCAL, &login("legacy admin"))
            .as_deref(),
        Ok("Legacy Admin")
    );
    assert_eq!(game.effective_role(1).name, "admin");
    assert!(game.has_capability(1, "RolesWrite"));
    let saved = game.inventory.store().meta(ACCOUNTS_KEY).unwrap();
    assert!(!String::from_utf8_lossy(&saved).contains(FIXTURE_VERIFIER));
    assert!(String::from_utf8_lossy(&saved).contains("$argon2id$"));
    assert_eq!(
        game.login_account(2, LOCAL, &login("LEGACY ADMIN"))
            .unwrap_err(),
        "AlreadyConnected"
    );
}

#[test]
fn queue_prioritizes_staff_and_releases_only_the_current_loader() {
    let mut game = game();
    game.setup_m7_options("LoginQueueEnabled=true\nMaxPlayers=8", None, None).unwrap();
    for (id, name, role) in [(1, "Alice", "admin"), (2, "Bob", "user"),
        (3, "Cara", "priority"), (4, "Dana", "user")] {
        bind(&mut game, id, name, role);
        game.services.online.get_mut(&id).unwrap().joined = false;
    }
    game.request_login_queue(1);
    assert_eq!(game.outbox.pop().unwrap().payload, [1]);
    game.request_login_queue(2);
    let first = game.outbox.pop().unwrap();
    assert_eq!(first.kind, PacketType::LoginQueueRequest);
    assert_eq!(first.target, Target::Connection(2));
    assert_eq!(first.payload.len(), 70);
    assert_eq!(&first.payload[..6], &[2, 1, 0, 8, 0, 0]);
    game.request_login_queue(2);
    assert!(game.outbox.is_empty());
    game.request_login_queue(3);
    game.outbox.clear();
    game.request_login_queue(4);
    let order: Vec<_> = game.outbox.iter().map(|m| (m.target, m.payload[1])).collect();
    assert_eq!(order, [(Target::Connection(3), 1), (Target::Connection(2), 2),
        (Target::Connection(4), 3)]);
    game.outbox.clear();
    game.login_queue_done(2);
    assert!(game.outbox.is_empty());
    game.login_queue_done(1);
    assert_eq!(game.outbox[0].target, Target::Connection(3));
    assert_eq!(game.outbox[0].payload, [1]);
    assert_eq!(&game.outbox[1].payload[..6], &[2, 1, 0, 8, 0, 1]);
    game.leave_services(2);
    game.outbox.clear();
    game.leave_services(3);
    game.tick_login_queue(4000);
    assert!(!game.waiting_for_login(4));
    assert!(game.outbox.iter().any(|m| m.target == Target::Connection(4) && m.payload == [1]));
}

#[test]
fn queue_refresh_reports_counters_and_disabling_it_releases_waiters() {
    let mut game = game();
    game.setup_m7_options("LoginQueueEnabled=true\nMaxPlayers=1000", None, None).unwrap();
    for (id, name) in [(1, "Alice"), (2, "Bob")] {
        bind(&mut game, id, name, "user");
        game.services.online.get_mut(&id).unwrap().joined = false;
        game.request_login_queue(id);
    }
    game.tick_login_queue(0);
    game.outbox.clear();
    game.record_queue_zombie_death(true);
    game.record_queue_zombie_death(false);
    game.record_queue_reanimation();
    game.record_queue_player_death(1, crate::game::CHARACTER_ZOMBIE);
    game.tick_login_queue(19_999);
    assert!(game.outbox.is_empty());
    game.tick_login_queue(20_000);
    let update = game.outbox.pop().unwrap();
    assert_eq!(update.target, Target::Connection(2));
    assert_eq!(&update.payload[2..4], &1000i16.to_be_bytes());
    let counters: Vec<_> = update.payload[10..38].chunks_exact(4)
        .map(|b| i32::from_be_bytes(b.try_into().unwrap())).collect();
    assert_eq!(counters, [1, 2, 1, 0, 1, 0, 0]);
    game.setup_m7_options("LoginQueueEnabled=false", None, None).unwrap();
    game.tick_login_queue(24_000);
    assert_eq!(game.outbox.pop().unwrap().payload, [1]);
    assert!(!game.waiting_for_login(2));
}

#[test]
fn queue_timeout_releases_without_kicking_or_overriding_the_next_turn() {
    let mut game = game();
    assert_eq!(game.services.options.int("LoginQueueConnectTimeout"), 60);
    for value in [19, 1201] {
        assert!(game.setup_m7_options(&format!("LoginQueueConnectTimeout={value}"), None, None).is_err());
    }
    game.setup_m7_options("LoginQueueEnabled=true\nLoginQueueConnectTimeout=20", None, None).unwrap();
    for (id, name) in [(1, "Alice"), (2, "Bob"), (3, "Cara")] {
        bind(&mut game, id, name, "user");
        game.services.online.get_mut(&id).unwrap().joined = false;
        game.request_login_queue(id);
    }
    let now = game.now_ms();
    game.tick_login_queue(now + 16_000);
    assert!(game.waiting_for_login(2));
    game.tick_login_queue(now + 20_001);
    assert!(game.has_login(1));
    assert!(!game.waiting_for_login(2));
    game.login_queue_done(1);
    assert!(game.waiting_for_login(3));
    game.mark_services_joined(2);
    game.tick_login_queue(now + 24_000);
    assert!(!game.waiting_for_login(3));
}

#[test]
fn stock_id_pool_preserves_the_default_and_wraps_without_stealing_guests() {
    let mut game = game();
    assert_eq!(game.claim_transport_id(), Some(0));
    assert_eq!(game.claim_transport_id(), Some(4));
    bind(&mut game, 4, "Alice", "user");
    game.setup_m7_options("MaxPlayers=1000", None, None).unwrap();
    game.next_online_id = 5;
    assert_eq!(game.claim_transport_id(), Some(5)); // Handshake only, no account yet.
    let guest = game.available_local(4, 1, "Alice", false).unwrap();
    assert_eq!(guest, 1023);
    let at = (110.5, 201.5, 2.0);
    game.positions.insert(4, at);
    game.prepare_character(guest, "Alice", 1, &[], &[], &[]).unwrap();
    game.stage_local(4, guest, 1, at);
    game.reserve_local(4, 1, "Guest".into(), (110.5, 201.5), 13).unwrap();
    assert_eq!(game.roster_names(4, "Alice").collect::<Vec<_>>(), ["Alice", "Guest"]);
    game.enter_local(4, 1, 13).unwrap();
    assert_eq!(game.local_player(4, 1), Some(guest));
    let mut seen = std::collections::HashSet::from([0, 4, 5, guest]);
    while let Some(id) = game.claim_transport_id() {
        assert!((0..1024).contains(&id) && seen.insert(id));
    }
    assert_eq!(seen.len(), 1024);
    game.release_transport_id(5);
    assert_eq!(game.claim_transport_id(), Some(5));
    assert!(game.claim_transport_id().is_none());
    assert_eq!(game.connection_owner(guest), 4);
}

#[test]
fn admission_keeps_the_default_and_counts_high_ids_on_reconnect() {
    let mut game = game();
    assert_eq!(game.max_players(), 32);
    for maximum in [254, 255, 256, 500, 750, 1_000] {
        game.setup_m7_options(&format!("MaxPlayers={maximum}"), None, None).unwrap();
        assert_eq!(game.max_players(), maximum);
        assert!(game.public_options().contains(&("MaxPlayers", maximum.to_string().as_str())));
        let legacy = maximum.min(254).to_string();
        assert!(game.client_options().contains(&("MaxPlayers", legacy.as_str())));
    }
    // Reserve accounts without generating a million unrelated chat deliveries.
    for index in 0..999i16 {
        assert_eq!(game.claim_transport_id(), Some(index));
        reserve(&mut game, index, &format!("Peer{index}"), "user");
    }
    assert_eq!(game.claim_transport_id(), Some(999));
    assert_eq!(game.login_account(999, LOCAL, &login("Last")).unwrap(), "Last");
    assert_eq!(game.claim_transport_id(), Some(1000));
    assert_eq!(game.login_account(1000, LOCAL, &login("Extra")).unwrap_err(), "ServerFull");
    assert!(!game.has_login(1000));
    game.leave_services(999);
    game.release_transport_id(999);
    assert_eq!(game.claim_transport_id(), Some(1001));
    assert_eq!(game.login_account(1001, LOCAL, &login("Last")).unwrap(), "Last");
    assert!(game.has_login(1001));
    assert!(!game.has_login(999));
    assert_eq!(game.services.online.len(), 1000);
    for id in [252, 255, 256, 510, 750, 998] {
        assert_eq!(game.services.online[&id].username, format!("Peer{id}"));
    }
}

#[test]
fn admission_checks_unicode_before_capacity_and_does_not_save_rejected_accounts() {
    let mut game = game();
    assert_eq!(game.max_players(), 32);
    for bad in ["MaxPlayers=0", "MaxPlayers=1001", "AllowNonAsciiUsername=maybe",
        "MaxAccountsPerUser=-1", "LoginQueueEnabled=x"] {
        assert!(game.setup_m7_options(bad, None, None).is_err());
    }
    game.setup_m7_options("MaxPlayers=1", None, None).unwrap();
    game.login_account(1, LOCAL, &login("Alice")).unwrap();
    // Login already reserves the slot while character creation is pending.
    assert_eq!(game.login_account(2, LOCAL, &login("René")).unwrap_err(), "NonAsciiCharacters");
    game.setup_m7_options("MaxPlayers=1\nAllowNonAsciiUsername=true", None, None).unwrap();
    assert_eq!(game.login_account(2, LOCAL, &login("René")).unwrap_err(), "ServerFull");
    assert!(!game.has_login(2));
    assert!(!game.services.accounts.users.contains_key("rené"));
    game.setup_m7_options("MaxPlayers=2\nAllowNonAsciiUsername=true\nMaxAccountsPerUser=1", None, None).unwrap();
    // MaxAccountsPerUser only counts Steam accounts on stock, not direct-IP logins.
    assert_eq!(game.login_account(2, LOCAL, &login("René")).unwrap(), "René");
    game.setup_m7_options("MaxPlayers=1", None, None).unwrap();
    assert!(game.has_login(2));
    assert_eq!(game.login_account(3, LOCAL, &login("Charlie")).unwrap_err(), "ServerFull");
}

#[test]
fn admission_separates_hidden_players_from_always_join_permission() {
    let mut game = game();
    game.setup_m7_options("MaxPlayers=1", None, None).unwrap();
    bind(&mut game, 1, "Dana", "admin");
    game.login_account(2, LOCAL, &login("Bob")).unwrap();
    game.services.accounts.add_account("Jen", Some(FIXTURE_VERIFIER)).unwrap();
    game.services.accounts.users.get_mut("jen").unwrap().role = "observer".into();
    game.login_account(3, LOCAL, &login("Jen")).unwrap();
    game.leave_services(2);
    assert_eq!(game.login_account(4, LOCAL, &login("Eve")).unwrap_err(), "ServerFull");
    game.leave_services(3);
    assert_eq!(game.login_account(4, LOCAL, &login("Eve")).unwrap(), "Eve");
}

#[test]
fn closed_admission_rejects_an_unknown_name_and_checks_version_and_wire_mode() {
    let mut game = game();
    game.setup_m7_options("Open=false", None, None).unwrap();
    assert_eq!(
        game.login_account(1, LOCAL, &login("Bob")).unwrap_err(),
        "UnknownUsername"
    );
    let mut request = login("Bob");
    request.auth_type = 0;
    assert_eq!(
        game.login_account(1, LOCAL, &request).unwrap_err(),
        "WrongAuthenticationMethod"
    );
    request.client_version = "42.22.1".to_owned();
    assert_eq!(
        game.login_account(1, LOCAL, &request).unwrap_err(),
        "ClientVersionMismatch##42.22.1##42.23.0"
    );
    assert!(!game.has_login(1));
}

#[test]
fn direct_ip_rejects_second_factor_modes_before_account_binding() {
    let mut game = game();
    game.setup_m7_options("Open=false", None, None).unwrap();
    game.services.accounts.add_account("Bob", Some(FIXTURE_VERIFIER)).unwrap();
    let mut request = login("Bob");
    for mode in [2, 3] {
        request.auth_type = mode;
        assert_eq!(
            game.login_account(1, LOCAL, &request).unwrap_err(),
            "WrongAuthenticationMethod"
        );
        assert!(!game.has_login(1));
    }
    request.auth_type = 1;
    assert_eq!(game.login_account(1, LOCAL, &request).unwrap(), "Bob");
}

#[test]
fn fast_move_is_role_gated_and_god_mode_protects_lethal_landings() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    assert!(!game.player_fast_move(1));
    for id in [1, 2] {
        game.services.online.get_mut(&id).unwrap().extra[15] = 1;
    }
    assert!(game.player_fast_move(1));
    assert!(!game.player_fast_move(2));
    for protected in [true, false] {
        game.services.online.get_mut(&1).unwrap().extra[3] = u8::from(protected);
        game.bite_rng = nec_game::loot::Rng::new(15);
        assert!(game.apply_landing(1, [1.0, 0.0, 0.0], 8.876846, false, Some(&[])));
        assert_eq!(game.pending_player_deaths.contains_key(&1), !protected);
        if protected {
            assert_eq!(game.bodies[&1].overall(), 100.0);
        }
    }
}

#[test]
fn build_cheat_requires_both_permission_and_an_active_toggle() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    assert!(!game.player_build_cheat(1));
    for id in [1, 2] {
        game.services.online.get_mut(&id).unwrap().extra[super::BUILD_CHEAT] = 1;
    }
    assert!(game.player_build_cheat(1));
    assert!(!game.player_build_cheat(2));
}

#[test]
fn staff_commands_separate_self_permissions_and_forced_target_flags() {
    let mut game = game();
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    game.services.help = super::help::Help::load(Some(&media));
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Jen", "observer");
    for (id, line) in [(2, "/godmode"), (2, "/invisible"), (2, "/noclip"),
        (3, "/godmodplayer Bob"), (3, "/invisibleplayer Bob"), (3, "/noclipplayer Bob -true")] {
        game.on_receive_command(id, &strings(&[line]));
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox.pop().unwrap().target, Target::Player(id));
        assert_eq!(game.services.online[&2].extra, [0; 27]);
    }
    for (line, ordinals) in [
        ("godmod -true", &[0][..]), ("invisible", &[0, 1]), ("noclip -true", &[0, 1, 15])
    ] {
        game.outbox.clear();
        game.staff_mode_command(Some(3), line).unwrap();
        let packet = game.outbox.iter().find(|p| p.kind == PacketType::Cheats).unwrap();
        assert_eq!(packet.target, Target::Near);
        assert_eq!(&packet.payload[..2], &3i16.to_be_bytes());
        assert_eq!(&packet.payload[2..6], &(ordinals.len() as i32).to_be_bytes());
        assert_eq!(&packet.payload[6..], ordinals);
    }
    assert_eq!(game.staff_mode_command(Some(3), "noclip -false").unwrap(), "User Jen will collide.");
    game.bodies.get_mut(&2).unwrap().condition.body.parts[0].health = 40.;
    game.outbox.clear();
    assert_eq!(game.console_command("godmodeplayer \"BOB\" -true"), "User Bob is now invincible.");
    assert_eq!(game.bodies[&2].condition.body.parts[0].health, 100.);
    assert_eq!(game.effective_role(2).name, "user");
    assert_eq!(game.console_command("invisibleplayer Bob -true"), "User Bob is now invisible.");
    assert_eq!(game.console_command("noclipplayer Bob -false"), "User Bob will collide.");
    assert!(game.player_god_mode(2) && game.player_invisible(2));
    assert!(game.outbox.iter().any(|p| p.kind == PacketType::ExtraInfo
        && p.payload == [0, 2, 0, 0, 0, 2, 0, 1]));
    // Clearing self cheats cannot override the independent staff state.
    game.read_extra(2, &[0; 6]).unwrap();
    assert!(game.player_god_mode(2) && game.player_invisible(2));
    assert_eq!(game.services.online[&2].extra[17], 0);
    assert_eq!(game.console_command("godmodplayer -true"), "Wrong arguments!");
    assert_eq!(game.console_command("godmode"), "User admin not found.");
    assert_eq!(game.console_command("invisibleplayer Gone"), "User Gone not found.");
    game.outbox.clear();
    for (invalid, suffix) in [
        ("godmodeplayer Bob -bad", "GodModPlayer"),
        ("godmod Bob", "GodMod"),
        ("invisibleplayer", "InvisiblePlayer"),
        ("invisible Bob", "Invisible"),
        ("noclip Bob", "NoClip"),
        ("noclip Bob -true", "NoClip"),
        ("noclipplayer", "NoClipPlayer"),
    ] {
        let expected = game.services.help.description(suffix);
        assert!(expected.contains("Use:"));
        assert_eq!(game.staff_mode_command(Some(1), invalid), Some(expected.clone()));
        assert_eq!(game.console_command(invalid), expected);
    }
    assert_eq!(game.services.online[&2].admin_flags[17], 0);
    assert!(game.outbox.is_empty());
}

#[test]
fn named_noclip_persists_on_an_ordinary_character_until_revoked() {
    let mut game = game();
    game.console_command("adduser Dana necrod-fixture");
    bind(&mut game, 1, "Dana", "user");
    for (id, value) in [(1, true), (2, false)] {
        let reply = game.console_command(&format!("noclipplayer Dana -{value}"));
        assert!(reply.starts_with("User Dana "));
        game.session_gone(id);
        game.login_account(id + 1, LOCAL, &login("Dana")).unwrap();
        let profile = game.resume_profile(id + 1, "Dana", 0).unwrap();
        assert_eq!(profile.extra_info_flags.0[15], value);
        assert_eq!(game.services.online[&(id + 1)].admin_flags[17] != 0, value);
        assert_eq!(game.services.online[&(id + 1)].extra, [0; 27]);
        game.player_ready(id + 1, (2., 0., 0.));
        game.mark_services_joined(id + 1);
    }
}

#[test]
fn god_power_change_saves_healing_and_extinguishing_with_the_correct_flag() {
    for forced in [false, true] {
        let (store, fail) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = new_game(store);
        bind(&mut game, 1, "Dana", if forced { "user" } else { "admin" });
        game.mark_services_joined(1);
        let body = game.bodies.get_mut(&1).unwrap();
        body.condition.body.parts[0].health = 60.;
        body.condition.body.parts[0].burn_time = 75.;
        body.on_fire = true;
        game.save_profile(1);
        let key = game.inventory.loaded_player_profile_key(1).unwrap();
        let read = |g: &Game| {
            nec_proto::health::SavedProfile::decode(&g.inventory.store().get(&key).unwrap()).unwrap()
        };
        assert!(read(&game).on_fire);
        game.pending_load_injuries.insert(
            1, vec![nec_game::condition::LoadInjury::new(4, 1.0, 1.0)],
        );
        let toggle = |g: &mut Game| {
            if forced {
                g.console_command("godmodeplayer Dana -true");
            } else {
                g.read_extra(1, &[0, 0, 0, 0, 0, 1, 0]).unwrap();
            }
        };
        game.outbox.clear();
        fail();
        toggle(&mut game);
        assert!(!game.player_god_mode(1));
        assert!(game.player_on_fire(1) && read(&game).on_fire);
        assert_eq!(game.pending_load_injuries[&1].len(), 1);
        assert_eq!(game.bodies[&1].condition.body.parts[0].health, 60.);
        assert!(!game.outbox.iter().any(|o| matches!(
            o.kind, PacketType::ExtraInfo | PacketType::ObjectChange | PacketType::PlayerHealth
        )));
        game.outbox.clear();
        toggle(&mut game);
        let saved = read(&game);
        assert!(game.player_god_mode(1));
        assert_eq!(saved.admin_overrides[0], forced);
        assert_eq!(saved.self_cheats.0[0], !forced);
        assert!(!saved.on_fire && !game.player_on_fire(1));
        assert!(!game.pending_load_injuries.contains_key(&1));
        assert_eq!(saved.condition.body.parts[0].health, 100.);
        assert_eq!(saved.condition.body.parts[0].burn_time, 0.);
        assert!(game.outbox.iter().any(|o| {
            o.target == Target::Player(1) && o.kind == PacketType::ObjectChange
                && o.payload == [1, 0, 1, 34]
        }));
    }
}

#[test]
fn named_overrides_and_self_cheats_restore_independently() {
    let mut game = game();
    game.console_command("adduser Dana necrod-fixture");
    game.console_command("setrole Dana admin");
    bind(&mut game, 1, "Dana", "admin");
    game.console_command("godmodeplayer Dana -true");
    game.console_command("invisibleplayer Dana -true");
    game.read_extra(1, &[0, 0, 0, 0, 0, 4, 2, 6, 10, 15]).unwrap();
    game.session_gone(1);
    game.login_account(2, LOCAL, &login("Dana")).unwrap();
    let profile = game.resume_profile(2, "Dana", 0).unwrap();
    assert!(game.player_god_mode(2) && game.player_invisible(2));
    assert!(game.player_build_cheat(2));
    assert_eq!(profile.self_cheats, game.saved_self_cheats(2));
    let mut selected = Vec::new();
    profile.self_cheats.write(&mut selected);
    assert_eq!(selected, [0, 0, 0, 4, 2, 6, 10, 15]);
    let mut flags = Vec::new();
    profile.extra_info_flags.write(&mut flags);
    assert_eq!(flags, [0, 0, 0, 2, 0, 1]);
    game.player_ready(2, (2., 0., 0.));
    game.mark_services_joined(2);
    game.console_command("godmodeplayer Dana -false");
    assert!(!game.player_god_mode(2) && game.player_invisible(2));
    game.session_gone(2);
    game.login_account(3, LOCAL, &login("Dana")).unwrap();
    game.resume_profile(3, "Dana", 0).unwrap();
    assert!(!game.player_god_mode(3) && game.player_invisible(3));
    assert!(game.player_build_cheat(3));
    game.player_ready(3, (2., 0., 0.));
    game.mark_services_joined(3);
    game.session_gone(3);
    game.console_command("setrole Dana user");
    game.login_account(4, LOCAL, &login("Dana")).unwrap();
    let filtered = game.resume_profile(4, "Dana", 0).unwrap();
    assert_eq!(filtered.self_cheats, Default::default());
    assert!(!game.player_build_cheat(4));
    assert!(game.player_invisible(4));
}

#[test]
fn god_mode_holds_the_last_carry_capacity_until_strength_updates_again() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    let toggle = |g: &mut Game, enabled| {
        let mut bytes = vec![0, 0];
        let mut bits = [0; 27];
        bits[3] = u8::from(enabled);
        super::player_cheats(&bits).write(&mut bytes);
        g.read_extra(1, &bytes).unwrap();
    };
    toggle(&mut game, true);
    assert!(game.player_god_mode(1));
    game.reported_carry.remove(&1); // new connection without a strength update
    let sample = |g: &mut Game| {
        g.sync_carry_change(1);
        g.reported_carry[&1].0
    };
    assert_eq!(sample(&mut game), 8);
    toggle(&mut game, false);
    assert_eq!(sample(&mut game), 12);
    toggle(&mut game, true);
    game.bodies.get_mut(&1).unwrap().condition.set_skill_level("Strength", 8);
    assert_eq!(sample(&mut game), 12);
    toggle(&mut game, false);
    assert_eq!(sample(&mut game), 16);
}

#[test]
fn god_mode_restores_existing_injury_only_after_an_authorized_toggle() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let toggle = |_: i16, enabled: bool| {
        if enabled { vec![0, 0, 0, 0, 0, 1, 0] } else { vec![0; 6] }
    };
    for bad in [&[0, 1, 0, 0, 0, 1, 0][..], &[0, 0, 0, 0, 0, 1, 25], &[0, 0, 0, 0, 0, 2, 0]] {
        assert!(game.read_extra(1, bad).is_none());
        assert!(!game.player_god_mode(1));
    }
    for id in [2, 1] {
        let condition = &mut game.bodies.get_mut(&id).unwrap().condition;
        condition.doctor_xp = 91.0;
        condition.body.parts[0].health = 50.0;
        condition.body.parts[0].bullet = true;
        condition.body.parts[0].bleeding = true;
        condition.body.parts[0].wetness = 17.0;
        let before = condition.clone();
        game.outbox.clear();
        game.read_extra(id, &toggle(id, true)).unwrap();
        let body = &game.bodies[&id];
        if id == 2 {
            assert_eq!(body.condition, before);
            assert!(!game.player_god_mode(id));
            continue;
        }
        assert!(game.player_god_mode(id));
        assert_eq!(body.overall(), 100.0);
        assert!(!body.condition.body.parts[0].bullet);
        assert!(!body.condition.body.parts[0].bleeding);
        assert_eq!(body.condition.body.parts[0].wetness, 17.0);
        assert_eq!(body.condition.doctor_xp, 91.0);
        for kind in [PacketType::PlayerHealth, PacketType::PlayerDamage, PacketType::PlayerStats] {
            assert!(game.outbox.iter().any(|m| m.kind == kind && m.target == Target::Player(id)));
        }
        game.read_extra(id, &toggle(id, false)).unwrap();
        assert!(!game.player_god_mode(id));
        assert_eq!(game.bodies[&id].overall(), 100.0);
    }
}

#[test]
fn role_grants_refresh_repeat_assignments_and_audit_only_after_commit() {
    let dir = std::env::temp_dir().join(format!("necrod-role-log-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    game.setup_m7_options("", Some(&dir.join("options.ini")), None).unwrap();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.remote_players.insert((1, 2));
    let mut payload = vec![5];
    payload.extend(strings(&["Bob", "observer"]));
    let set = PacketType::NetworkUserAction;
    game.on_admin_packet(2, set, &payload);
    fail();
    game.on_admin_packet(1, set, &payload);
    assert!(game.outbox.is_empty());
    assert_eq!(game.effective_role(2).name, "user");
    assert!(!dir.join("admin.log").exists());
    game.on_admin_packet(1, set, &payload);
    assert!(game.player_invisible(2));
    game.services.online.get_mut(&2).unwrap().extra[4] = 0;
    game.outbox.clear();
    game.on_admin_packet(1, set, &payload);
    assert!(!game.player_invisible(2));
    for id in [1, 2] {
        let messages: Vec<_> = game.outbox.iter()
            .filter(|m| m.target == Target::Player(id))
            .map(|m| m.kind)
            .collect();
        let mut expected = vec![PacketType::PlayerRole, PacketType::Cheats];
        if id == 1 {
            expected.push(PacketType::NetworkUsers);
        }
        assert_eq!(messages, expected);
    }
    game.console_command("setaccesslevel Bob user");
    assert_eq!(game.effective_role(2).name, "user");
    assert!(!game.services.accounts.logs.contains_key("bob"));
    let log = std::fs::read_to_string(dir.join("admin.log")).unwrap();
    assert_eq!(log.matches("Alice granted observer access level on Bob").count(), 2);
    assert_eq!(log.matches("admin granted user access level on Bob").count(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn role_commands_commit_before_replication_and_respect_both_ranks() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Alice Smith", "user");
    bind(&mut game, 2, "Bob", "admin");
    bind(&mut game, 3, "Carol", "moderator");
    let grant = "/grantadmin \"Alice Smith\"";
    assert!(game.service_command(Some(1), grant).unwrap().contains("has not right"));
    let denied = "You do not have sufficient rights to set this access level.";
    assert_eq!(game.service_command(Some(3), grant).unwrap(), denied);
    assert_eq!(game.service_command(Some(3), "/setaccesslevel Bob user").unwrap(), denied);
    assert!(game.console_command("grantadmin absent").contains("not in the whitelist"));
    assert!(game.console_command("grantadmin bob").contains("not in the whitelist"));
    assert!(game.console_command("grantadmin \"Bob").starts_with("Usage"));
    assert!(!game.services.accounts.users.contains_key("absent"));
    fail();
    assert_eq!(game.service_command(Some(2), grant).unwrap(), "Account change failed.");
    assert_eq!(game.effective_role(1).name, "user");
    assert!(game.outbox.is_empty());
    assert_eq!(game.service_command(Some(2), grant).unwrap(), "User Alice Smith is now admin");
    assert!(game.player_god_mode(1) && game.player_invisible(1));
    for cmd in ["removeadmin \"Alice Smith\"", "setaccesslevel \"Alice Smith\" none",
        "setaccesslevel \"Alice Smith\" ADMIN"] {
        assert!(game.console_command(cmd).contains("unknown, list of access level:"));
        assert_eq!(game.effective_role(1).name, "admin");
    }
    assert_eq!(game.console_command("setaccesslevel \"Alice Smith\" user"), "User Alice Smith is now user");
    assert!(!game.player_god_mode(1) && !game.player_invisible(1));
    assert_eq!(game.service_command(Some(3), "/setaccesslevel \"Alice Smith\" priority").unwrap(),
        "User Alice Smith is now priority");
    game.load_services().unwrap();
    assert_eq!(game.services.accounts.role_for("Alice Smith").name, "priority");
}

#[test]
fn live_role_changes_toggle_only_new_modes_and_filter_hidden_player_discovery() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Jen", "observer");
    game.bodies.get_mut(&1).unwrap().condition.body.parts[0].health = 40.;
    game.remote_players.insert((2, 1));
    game.remote_players.insert((3, 1));
    assert_eq!(game.console_command("setaccesslevel Alice admin"), "User Alice is now admin");
    assert_eq!(game.bodies[&1].condition.body.parts[0].health, 100.);
    assert!(game.player_god_mode(1) && game.player_invisible(1));
    assert_eq!(game.services.online[&1].extra[17], 1);
    for viewer in [1, 2, 3] {
        assert!(game.outbox.iter().any(|p| p.target == Target::Player(viewer)
            && p.kind == PacketType::PlayerRole && p.payload.starts_with(&[0, 1, 0, 5])));
        assert!(game.outbox.iter().any(|p| p.target == Target::Player(viewer)
            && p.kind == PacketType::Cheats && p.payload == [0, 1, 0, 0, 0, 3, 0, 1, 15]));
    }
    game.outbox.clear();
    game.on_player_data_request(2, &1i16.to_be_bytes());
    assert!(game.outbox.is_empty());
    assert!(!game.ensure_remote_player(2, 1));
    game.on_player_data_request(3, &1i16.to_be_bytes());
    assert!(game.outbox.iter().any(|p| p.target == Target::Player(3)
        && p.kind == PacketType::ConnectedPlayer));
    game.console_command("godmodeplayer Alice -false");
    assert!(game.player_god_mode(1), "admin override and self mode are independent");
    game.staff_mode_command(Some(1), "godmode -false").unwrap();
    assert!(!game.player_god_mode(1));
    game.console_command("setaccesslevel Alice observer");
    assert!(!game.player_god_mode(1) && game.player_invisible(1));
    game.console_command("setaccesslevel Alice user");
    assert!(!game.player_invisible(1));
    assert_eq!(game.services.online[&1].extra[17], 0);
    assert!(game.ensure_remote_player(2, 1));
    game.console_command("setaccesslevel Alice priority");
    assert!(!game.player_invisible(1) && !game.player_god_mode(1));
}

#[test]
fn each_self_power_obeys_individual_role_edits_and_revocation() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let mut create = vec![0];
    put_utf(&mut create, "Limited");
    game.on_role_packet(1, PacketType::RolesEdit, &create);
    let change = |game: &mut Game, capability: &str| {
        let mut edit = vec![2];
        edit.extend(strings(&["Limited", "Single power"]));
        for _ in 0..4 {
            edit.extend(1f32.to_be_bytes());
        }
        put_i16(&mut edit, 2);
        edit.extend(strings(&["LoginOnServer", capability]));
        game.on_role_packet(1, PacketType::RolesEdit, &edit);
    };
    // The panel checks ManipulateZombie, while CheatsPacket checks
    // UseZombieDontAttackCheat. Neither permission implies the other.
    change(&mut game, "ManipulateZombie");
    game.console_command("setaccesslevel Bob Limited");
    assert!(game.has_capability(2, "ManipulateZombie"));
    let mut all = vec![0, 0, 0, 0, 0, 25];
    all.extend(0..25);
    game.read_extra(2, &all).unwrap();
    assert_eq!(game.services.online[&2].extra, [0; 27]);
    for &flag in &super::CHEAT_FLAGS {
        let grant = super::FLAGS[flag].unwrap();
        change(&mut game, grant);
        assert!(game.has_capability(2, grant), "{grant}");
        assert!(!game.has_capability(2, "ManipulateZombie"));
        game.read_extra(2, &all).unwrap();
        let expected = super::FLAGS.map(|cap| u8::from(cap == Some(grant)));
        assert_eq!(game.services.online[&2].extra, expected, "{grant}");
        let saved = game.saved_self_cheats(2);
        change(&mut game, "ManipulateZombie");
        assert_eq!(game.services.online[&2].extra, [0; 27], "{grant}");
        game.restore_self_cheats(2, saved);
        assert_eq!(game.services.online[&2].extra, [0; 27], "{grant}");
    }
}

#[test]
fn changing_a_live_role_revokes_privileges_admin_chat_and_god_mode() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "admin");
    game.services.online.get_mut(&2).unwrap().extra[3] = 1;
    game.outbox.clear();
    let mut payload = vec![5];
    payload.extend(strings(&["Bob", "user"]));
    game.on_admin_packet(1, PacketType::NetworkUserAction, &payload);
    assert!(game.has_login(2));
    assert!(!game.has_capability(2, "AdminChat"));
    assert_eq!(game.services.online[&2].extra[3], 0);
    assert!(game
        .outbox
        .iter()
        .any(|p| p.target == Target::Player(2) && p.kind == PacketType::PlayerRole));
    assert!(game
        .outbox
        .iter()
        .any(|p| p.target == Target::Player(2) && p.kind == PacketType::PlayerLeaveChat));
    assert!(game
        .outbox
        .iter()
        .all(|p| p.kind != PacketType::NetworkUsers || p.target == Target::Player(1)));
    game.outbox.clear();
    game.on_admin_packet(2, PacketType::RequestNetworkUsers, &[]);
    assert!(game.outbox.is_empty());
}

#[test]
fn instant_build_timing_is_independent_of_build_cheat_and_precedes_handy() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    let normal = game.build_duration_ms(1);
    game.read_extra(1, &[0, 0, 0, 0, 0, 1, 6]).unwrap();
    assert_eq!(game.build_duration_ms(1), normal);
    game.read_extra(1, &[0, 0, 0, 0, 0, 1, 13]).unwrap();
    assert!(!game.player_build_cheat(1));
    assert_eq!(game.build_duration_ms(1), 20);
    game.bodies.get_mut(&1).unwrap().condition.traits.push("base:handy".into());
    assert_eq!(game.build_duration_ms(1), -980);
    let before = game.now_ms();
    let deadline = game.build_deadline(-980);
    assert!((before + 1_800_000..=game.now_ms() + 1_800_000).contains(&deadline));
    game.read_extra(1, &[0; 6]).unwrap();
    // A live trait edit changes the timer, not previously earned XP.
    assert_eq!(game.build_skill(1), 0);
    assert_eq!(game.build_duration_ms(1), (200 - 50) * 20);

    // Creating a new character with Handy grants the starting level too.
    reserve(&mut game, 2, "Lee", "user");
    game.prepare_character(2, "Lee", 0, &[], &[], &["base:handy".into()]).unwrap();
    game.player_ready(2, (2.0, 0.0, 0.0));
    assert_eq!(game.build_skill(2), 1);
    assert_eq!(game.build_duration_ms(2), (200 - 5 - 50) * 20);
}

#[test]
fn unlimited_endurance_resets_only_the_authorized_player_until_disabled_or_revoked() {
    use nec_proto::health::ENDURANCE;
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "admin");
    bind(&mut game, 3, "Pat", "user");
    let enable = [0, 0, 0, 0, 0, 1, 2];
    for player in [2, 3] {
        game.bodies.get_mut(&player).unwrap().condition.stats[ENDURANCE] = 0.3;
        game.read_extra(player, &enable).unwrap();
    }
    let stamina = |game: &Game, id| game.bodies[&id].condition.stats[ENDURANCE];
    assert_eq!(stamina(&game, 2), 1.0);
    assert!(stamina(&game, 3) < 0.4);
    assert!(!game.player_god_mode(2) && !game.player_unlimited_carry(2));
    let check_tick = |game: &mut Game, active| {
        game.bodies.get_mut(&2).unwrap().condition.stats[ENDURANCE] = 0.3;
        game.advance_condition(game.last_condition_ms + 500);
        assert_eq!(stamina(game, 2) == 1.0, active);
        assert!(stamina(game, 3) < 0.4);
    };
    check_tick(&mut game, true);
    game.read_extra(2, &[0; 6]).unwrap();
    check_tick(&mut game, false);
    game.read_extra(2, &enable).unwrap();
    check_tick(&mut game, true);
    let mut demote = vec![5];
    demote.extend(strings(&["Bob", "user"]));
    game.on_admin_packet(1, PacketType::NetworkUserAction, &demote);
    assert!(!game.player_unlimited_endurance(2));
    game.read_extra(2, &enable).unwrap();
    check_tick(&mut game, false);
}

#[test]
fn carry_ammo_exemption_requires_authorized_flag_and_ends_on_role_revocation() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "admin");
    bind(&mut game, 3, "Pat", "user");
    for player in [2i16, 3] {
        let item = game
            .inventory
            .build_item(8, 100 + i32::from(player))
            .unwrap();
        game.inventory
            .insert_item(&ContainerId::PlayerInventory { player }, item)
            .unwrap();
        game.sync_carry_change(player);
        assert_eq!(game.reported_carry[&player], (12, 4));
    }
    let extra = |_: i16, flags: &[usize]| {
        let mut bytes = vec![0, 0];
        let mut bits = [0; 27];
        for &flag in flags {
            bits[flag] = 1;
        }
        super::player_cheats(&bits).write(&mut bytes);
        bytes
    };
    game.read_extra(2, &extra(2, &[3, 4, 5, 6])).unwrap();
    assert_eq!(game.reported_carry[&2], (12, 4));
    game.read_extra(3, &extra(3, &[8])).unwrap();
    assert_eq!(game.reported_carry[&3], (12, 4));
    assert!(!game.player_unlimited_carry(3));
    game.read_extra(2, &extra(2, &[8])).unwrap();
    assert!(game.player_unlimited_carry(2));
    assert_eq!(game.reported_carry[&2], (12, 0));
    game.read_extra(2, &extra(2, &[])).unwrap();
    assert_eq!(game.reported_carry[&2], (12, 4));
    game.read_extra(2, &extra(2, &[8])).unwrap();
    let mut payload = vec![5];
    payload.extend(strings(&["Bob", "user"]));
    game.on_admin_packet(1, PacketType::NetworkUserAction, &payload);
    assert!(!game.player_unlimited_carry(2));
    assert_eq!(game.reported_carry[&2], (12, 4));
}

#[test]
fn stats_ui_requires_edit_permission_and_sufficient_rank() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "observer");
    bind(&mut game, 3, "Cara", "moderator");
    game.descriptors.insert(1, nec_proto::default_survivor_desc("Ben", "Oak"));
    let mut bytes = 1i16.to_be_bytes().to_vec();
    bytes.extend(strings(&["River", "Bert", "Elm", "base:unemployed", ""]));
    bytes.extend([2, 255, 0, 0, 255]);
    for sender in [2, 3] {
        game.on_admin_packet(sender, PacketType::ChangePlayerStats, &bytes);
        assert_eq!(game.player_display_name("Alice"), "Alice");
        assert!(game.outbox.is_empty());
    }
    game.on_admin_packet(1, PacketType::ChangePlayerStats, &bytes);
    assert_eq!(game.player_display_name("Alice"), "River");
    assert_eq!(game.services.online[&1].tag, Some((String::new(), [1., 0., 0.])));
}

#[test]
fn check_stats_trait_edit_keeps_live_skills_and_rechecks_authority() {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");
    let kind = PacketType::PlayerXp;
    let snapshot = game.bodies[&2].condition.clone();
    let mut panel = snapshot.clone();
    panel.traits.push("base:fastlearner".to_string());
    let add = panel.player_xp(2);
    // Between opening the panel and clicking OK the target earned XP.
    game.bodies.get_mut(&2).unwrap().condition.add_skill_xp("Cooking", 42.0);
    let mut malformed = add.clone();
    malformed.push(0);
    game.on_admin_packet(1, kind, &malformed);
    game.on_admin_packet(1, kind, &add[..add.len() - 1]);
    game.on_admin_packet(3, kind, &add);
    for name in ["base:fastlearner", "base:brave", "base:not-a-trait"] {
        let mut invalid = panel.clone();
        if name == "base:not-a-trait" {
            invalid.traits.clear();
        }
        invalid.traits.push(name.to_string());
        game.on_admin_packet(1, kind, &invalid.player_xp(2));
    }
    game.dead.insert(2);
    game.on_admin_packet(1, kind, &add);
    game.dead.remove(&2);
    assert_eq!(game.bodies[&2].condition.traits, snapshot.traits);
    assert!(game.outbox.is_empty());
    backing.fail_next_store_commit();
    game.on_admin_packet(1, kind, &add);
    assert_eq!(game.bodies[&2].condition.traits, snapshot.traits);
    assert!(game.outbox.is_empty());
    game.on_admin_packet(1, kind, &add);
    game.on_admin_packet(1, kind, &add);
    let key = game.inventory.loaded_player_profile_key(2).unwrap();
    let saved = |g: &Game| {
        nec_proto::health::SavedProfile::decode(&g.inventory.store().get(&key).unwrap()).unwrap()
    };
    let actual = saved(&game).condition;
    assert_eq!(actual.traits, panel.traits);
    assert_eq!(actual.skill_xp("Cooking"), 42.0);
    assert_eq!(game.outbox.len(), 2);
    for id in [2, 3] {
        let msg = game.outbox.iter().find(|m| m.target == Target::Player(id)).unwrap();
        assert_eq!(msg.kind, kind);
        assert_eq!(msg.payload, actual.player_xp(2));
    }
    game.outbox.clear();
    let remove = snapshot.player_xp(2);
    game.services.accounts.users.get_mut("alice").unwrap().role = "user".into();
    game.on_admin_packet(1, kind, &remove);
    assert!(game.outbox.is_empty());
    assert_eq!(game.bodies[&2].condition.traits, panel.traits);
    game.services.accounts.users.get_mut("alice").unwrap().role = "admin".into();
    game.on_admin_packet(1, kind, &remove);
    assert_eq!(saved(&game).condition.traits, snapshot.traits);
    assert_eq!(saved(&game).condition.skill_xp("Cooking"), 42.0);
}

#[test]
fn stats_profession_change_does_not_replay_starting_levels_or_boosts_on_resume() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let desc = nec_proto::default_survivor_desc("Ben", "Oak");
    let boosts = std::collections::BTreeMap::from([("Fishing".to_string(), 1)]);
    game.descriptors.insert(2, nec_proto::player::survivor_desc_with_skill_boosts(&desc, &boosts).unwrap());
    game.bodies.get_mut(&2).unwrap().condition.traits.push("base:fastlearner".to_string());
    let mut packet = 2i16.to_be_bytes().to_vec();
    packet.extend(strings(&["Bob", "Ben", "Oak", "base:engineer", ""]));
    packet.extend([2, 255, 255, 255, 255]);
    game.on_admin_packet(1, PacketType::ChangePlayerStats, &packet);
    assert_eq!(game.build_skill(2), 0);
    let mut trial = game.bodies[&2].condition.clone();
    game.award_xp(2, &mut trial, "Electricity", 40.0);
    assert_eq!(trial.skill_xp("Electricity"), 13.0);
    let p = game.resume_profile(2, "Bob", 0).unwrap();
    assert_eq!(nec_proto::survivor_desc_profession(&p.descriptor).as_deref(), Some("engineer"));
    assert_eq!(nec_proto::player::survivor_desc_skill_boosts(&p.descriptor), Some(boosts));
    game.player_ready(2, p.position);
    assert_eq!(game.build_skill(2), 0);
    let mut after = game.bodies[&2].condition.clone();
    game.award_xp(2, &mut after, "Woodwork", 40.0);
    game.award_xp(2, &mut after, "Fishing", 40.0);
    assert_eq!(after.skill_xp("Woodwork"), 13.0);
    assert_eq!(after.skill_xp("Fishing"), 52.0);
}

#[test]
fn check_stats_audit_follows_successful_commits_only() {
    let dir = std::env::temp_dir().join(format!("necrod-stats-log-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    game.setup_m7_options("", Some(&dir.join("options.ini")), None).unwrap();
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    game.load_experience(Some(&media), None);
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.descriptors.insert(2, nec_proto::default_survivor_desc("Ben", "Oak"));
    let send = |g: &mut Game, first, last, name, job, muted: bool| {
        let mut bytes = 2i16.to_be_bytes().to_vec();
        bytes.extend(strings(&[name, first, last, job, ""]));
        bytes.extend([2 | u8::from(muted), 255, 255, 255, 255]);
        g.on_admin_packet(1, PacketType::ChangePlayerStats, &bytes);
    };
    backing.fail_next_store_commit();
    send(&mut game, "Failed", "Oak", "Bob", "base:unemployed", false);
    send(&mut game, "Robin", "Oak", "Bob", "base:unemployed", false);
    send(&mut game, "Robin", "Oak", "Bob", "base:unemployed", false);
    send(&mut game, "Robin", "Wood", "Bob", "base:unemployed", false);
    send(&mut game, "Robin", "Wood", "Elmwood", "base:unemployed", false);
    send(&mut game, "Robin", "Wood", "Elmwood", "base:engineer", false);
    send(&mut game, "Robin", "Wood", "Elmwood", "base:engineer", true);
    send(&mut game, "Robin", "Wood", "Elmwood", "base:engineer", false);
    let command = "/addxp Bob Cooking=25 -false";
    assert!(game.xp_command(Some(2), command).unwrap().contains("not right"));
    backing.fail_next_store_commit();
    assert!(game.xp_command(Some(1), command).unwrap().contains("Unable"));
    assert!(game.xp_command(Some(1), command).unwrap().contains("Added"));
    let log = std::fs::read_to_string(dir.join("admin.log")).unwrap();
    let expected = [
        "Dana Changed Bob forename in Robin",
        "Dana Changed Bob surname in Wood",
        r#"Dana Changed display name "Bob" to "Elmwood""#,
        "Dana Changed Elmwood profession to Engineer",
        "Dana Banned Elmwood from using /all chat",
        "Dana Allowed Elmwood from using /all chat",
        "Dana added 25.0 Cooking xp's to Bob",
    ];
    let entries: Vec<_> = log.lines().collect();
    assert_eq!(entries.len(), expected.len(), "{log}");
    for (line, suffix) in entries.iter().zip(expected) {
        assert!(line.ends_with(suffix), "{line}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn identity_edit_commits_before_relay_and_preserves_login_and_character_fields() {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");
    let desc = nec_proto::default_survivor_desc("Ben", "Oak");
    game.descriptors.insert(2, desc.clone());
    let kind = PacketType::ChangePlayerStats;
    let mut request = 2i16.to_be_bytes().to_vec();
    request.extend(strings(&["River Vale", "Bert", "Elm", "base:unemployed", "Hi"]));
    request.extend([0b101, 255, 204, 102, 51]); // muted + faction PvP, ABGR
    game.on_admin_packet(1, kind, &request[..request.len()-1]);
    let mut invalid = request.clone();
    invalid.push(1);
    game.on_admin_packet(1, kind, &invalid);
    assert!(game.outbox.is_empty());
    backing.fail_next_store_commit();
    game.on_admin_packet(1, kind, &request);
    assert_eq!(game.player_display_name("Bob"), "Bob");
    assert_eq!(game.descriptors[&2], desc);
    assert!(game.outbox.is_empty());
    assert!(!game.services.online[&2].general_muted);
    game.on_admin_packet(1, kind, &request);
    assert_eq!(game.outbox.len(), 2);
    for id in [2, 3] {
        let m = game.outbox.iter().find(|m| m.target == Target::Player(id)).unwrap();
        assert_eq!(m.kind, kind);
        assert_eq!(m.payload, request);
    }
    assert_eq!(game.names[&2], "Bob");
    assert_eq!(game.service_player("River Vale"), None);
    assert!(game.services.online[&2].general_muted);
    assert!(!game.services.online[&2].muted);
    let mut profile = nec_proto::join::ConnectedPlayer::new(0, 2, (0.,0.,0.), "Bob");
    game.apply_player_identity(2, &mut profile);
    assert_eq!(profile.tag_prefix, "Hi");
    assert_eq!(profile.tag_colour, [0.2, 0.4, 0.8]);
    assert!(!profile.show_tag && profile.faction_pvp);
    assert_eq!(profile.display_name, "River Vale");
    game.load_services().unwrap();
    assert_eq!(game.player_display_name("Bob"), "River Vale");
    assert_eq!(nec_proto::player::survivor_desc_full_name(&game.descriptors[&2]).unwrap(), "Bert Elm");
}

#[test]
fn server_los_console_request_checks_role_slot_and_loaded_square() {
    let media = nec_game::find_media_dir().unwrap();
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = game();
    game.set_world(data.world.clone());
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    for id in [1, 2] {
        game.positions.insert(id, (10699.5, 9381.5, 0.));
        game.slots.insert(id, 0);
    }
    game.outbox.clear();
    let query = |x:i32| {
        let mut bytes = vec![1];
        for value in [x, 9381, 0] {
            bytes.extend(value.to_be_bytes());
        }
        bytes
    };
    assert_eq!(game.server_los_report(1, &query(10699)).unwrap(),
               "LOS: isCouldSee(10699,9381,0) = true LosUtil = Clear");
    assert_eq!(game.server_los_report(1, &query(10696)).unwrap(),
               "LOS: isCouldSee(10696,9381,0) = false LosUtil = Blocked");
    assert!(game.server_los_report(2, &query(10699)).is_none());
    assert!(game.server_los_report(1, &query(10699)[..12]).is_none());
    assert!(game.server_los_report(1, &query(8100)).is_none());
    game.slots.insert(1, 1);
    assert!(game.server_los_report(1, &query(10699)).is_none());
    assert!(game.outbox.is_empty());
    assert_eq!(PacketType::ServerLOS.reliability(), nec_proto::Reliability::Unreliable);
    assert_eq!(PacketType::ServerLOS.send_priority(), 1);
}

#[test]
fn population_debug_replies_are_private_and_role_gated() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.outbox.clear();
    for payload in [&[1,0,0][..], &[1,0,1], &[2]] {
        game.on_population_debug(2, payload);
    }
    for payload in [&[1][..], &[1,0], &[2,0], &[3]] {
        game.on_population_debug(1, payload);
    }
    assert!(game.outbox.is_empty());
    game.on_population_debug(1, &[1,0,0]);
    assert_eq!(game.outbox.len(), 1);
    assert_eq!(game.outbox[0].payload, [1,0,0,0,0]);
    game.on_population_debug(1, &[1,0,1]);
    assert_eq!(game.outbox.len(), 3);
    assert_eq!(game.outbox[2].payload, [2,0,0,0,0]);
    game.on_population_debug(1, &[2]);
    assert_eq!(game.outbox.len(), 4);
    for msg in &game.outbox {
        assert!(matches!(msg.target, Target::Player(1)));
        assert_eq!(msg.kind, PacketType::ServerDebugInfo);
    }
    for kind in [PacketType::PopmanDebugCommand, PacketType::ServerDebugInfo] {
        assert_eq!(kind.reliability(), nec_proto::Reliability::Unreliable);
        assert_eq!(kind.send_priority(), 1);
    }
}

#[test]
fn packet_rate_options_isolate_connections_and_reject_before_sanctions() {
    let mut game = game();
    game.setup_m7_options("MaxPacketsPerSecond=100", None, None)
        .unwrap();
    assert!(game
        .public_options()
        .contains(&("AntiCheatPacketRate", "3")));
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    let now = std::time::Instant::now();
    let kind = PacketType::ClientCommand;
    for n in 1..=302 {
        assert_eq!(game.admit_packet(1, kind, now), n <= 200);
    }
    assert!(game.has_login(1));
    assert!(game.admit_packet(1, PacketType::PlayerUpdateReliable, now));
    assert!(game.admit_packet(2, kind, now));
    game.setup_m7_options("AntiCheatPacketRate=4\nMaxPacketsPerSecond=100", None, None)
        .unwrap();
    assert!(game.admit_packet(1, kind, now));
    game.session_gone(1);
    bind(&mut game, 1, "Alice", "user");
    game.setup_m7_options("AntiCheatPacketRate=2\nMaxPacketsPerSecond=100", None, None)
        .unwrap();
    assert!(game.admit_packet(1, kind, now));
    assert!(game
        .setup_m7_options("AntiCheatPacketRate=5", None, None)
        .is_err());
}

#[test]
fn packet_rate_disconnect_policies_only_act_on_joined_nonexempt_connections() {
    for (policy, role, joined, disconnected) in [
        (1, "user", true, true),
        (2, "user", true, true),
        (2, "user", false, false),
        (2, "admin", true, false),
        (3, "user", true, false),
        (4, "user", true, false),
    ] {
        let mut game = game();
        let options = format!("MaxPacketsPerSecond=100\nAntiCheatPacketRate={policy}");
        game.setup_m7_options(&options, None, None).unwrap();
        bind(&mut game, 1, "Alice", role);
        game.services.online.get_mut(&1).unwrap().joined = joined;
        let now = std::time::Instant::now();
        for n in 1..=301 {
            assert!(game.has_login(1));
            assert_eq!(
                game.admit_packet(1, PacketType::ClientCommand, now),
                n <= 200 || policy == 4
            );
        }
        assert_eq!(!game.has_login(1), disconnected, "{policy} {role} {joined}");
        assert_eq!(
            game.services.accounts.banned_users.contains_key("alice"),
            policy == 1
        );
        assert_eq!(
            game.services.accounts.users["alice"].kicks,
            i32::from(disconnected && policy == 2)
        );
    }
}

#[test]
fn packet_rate_summary_reaches_only_admin_chat_once_per_interval_and_on_exit() {
    let mut game = game();
    game.setup_m7_options("MaxPacketsPerSecond=100", None, None)
        .unwrap();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "admin");
    let now = std::time::Instant::now();
    for _ in 0..103 {
        assert!(game.admit_packet(1, PacketType::ClientCommand, now));
    }
    game.flush_packet_rates(1, false);
    assert!(game.outbox.is_empty());
    game.skew_ms += 600_001;
    game.flush_packet_rates(1, false);
    game.flush_packet_rates(1, false);
    assert_eq!(game.outbox.len(), 1);
    let summary = game.outbox.pop().unwrap();
    assert_eq!(summary.target, Target::Player(2));
    assert_eq!(summary.kind, PacketType::ChatMessageToPlayer);
    assert!(
        String::from_utf8_lossy(&summary.payload).contains("limit 100 has exceeded on 3 packets")
    );
    let later = now + std::time::Duration::from_secs(601);
    for _ in 0..101 {
        assert!(game.admit_packet(1, PacketType::ClientCommand, later));
    }
    game.session_gone(1);
    assert!(game.outbox.iter().any(|out| out.target == Target::Player(2)
        && String::from_utf8_lossy(&out.payload).contains("has exceeded on 1 packets")));
}

#[test]
fn packet_capabilities_follow_the_current_role_even_without_sanctions() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.setup_m7_options("AntiCheatPermission=4", None, None).unwrap();
    let mut restricted = 0;
    for id in 0..=PacketType::DebugRemoveItem.id() {
        let rule = crate::packet_checks::privileged_packet(id);
        if let (Some((name, _)), Some(kind)) = (rule, PacketType::from_id(id)) {
            assert_eq!(format!("{kind:?}"), name);
        }
        assert!(game.authorize_packet(1, id));
        assert_eq!(game.authorize_packet(2, id), rule.is_none(), "id {id}");
        restricted += usize::from(rule.is_some());
    }
    assert_eq!(restricted, 42);
    assert!(game.services.online[&2].validation.user_log_counters().is_empty());
    game.setup_m7_options("AntiCheatPermission=3", None, None).unwrap();
    assert!(!game.authorize_packet(2, PacketType::Statistics.id()));
    assert!(!game.authorize_packet(2, 224)); // InventoryRequestItem
    assert_eq!(game.services.online[&2].validation.user_log_counters(), [("Capability", 2)]);
    assert!(game.has_login(2));
    game.console_command("setrole Bob admin");
    assert!(game.authorize_packet(2, PacketType::Statistics.id()));
    assert!(game.authorize_packet(2, 224));
}

#[test]
fn ordinary_stats_edit_never_changes_identity_and_default_policy_disconnects_only_sender() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.on_admin_packet(2, PacketType::ChangePlayerStats, &[0, 1]);
    assert!(game.has_login(1));
    assert!(!game.has_login(2));
    assert!(game.outbox.iter().any(|m| m.target == Target::Player(2) && m.kind == PacketType::Kicked));
    assert!(game.outbox.iter().any(|m| m.target == Target::Player(1)
        && m.kind == PacketType::ChatMessageToPlayer
        && m.payload.ends_with(b"Safety: \"Bob\" store true")));
    assert_eq!(game.player_display_name("Alice"), "Alice");
    assert!(!game.outbox.iter().any(|m| m.kind == PacketType::ChangePlayerStats));
}

#[test]
fn scoreboard_and_players_include_reserved_local_names_in_connection_slot_order() {
    let mut game = game();
    bind(&mut game, 4, "Alice", "user");
    bind(&mut game, 8, "Bob", "user");
    bind(&mut game, 12, "Carol", "admin");
    game.record_latency(4, 37);
    game.services.accounts.users.get_mut("alice").unwrap().display_name = Some("Cloud".into());
    let board = |game: &mut Game, actor, rows: &[(&str, &str, i16)]| {
        game.outbox.clear();
        game.on_admin_packet(actor, PacketType::ScoreboardUpdate, &[]);
        let mut expected = Vec::new();
        put_i32(&mut expected, rows.len() as i32);
        for &(name, display, ping) in rows {
            put_utf(&mut expected, name);
            put_utf(&mut expected, display);
            put_i16(&mut expected, ping);
        }
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].target, Target::Player(actor));
        assert_eq!(game.outbox[0].payload, expected);
    };
    game.setup_m7_options("DisableScoreboard=true", None, None).unwrap();
    let spawn = (110.5, 201.5, 0.0);
    for (slot, name) in [(3, "Third"), (1, "First")] {
        let id = game.available_local(4, slot, "Alice", false).unwrap();
        game.prepare_character(id, "Alice", slot, &[], &[], &[]).unwrap();
        game.stage_local(4, id, slot, spawn);
        assert!(!game.console_command("players").contains(name));
        game.reserve_local(4, slot, name.into(), (spawn.0, spawn.1), 13).unwrap();
    }
    assert_eq!(game.console_command("players"),
        "Players connected (5): \n-Alice\n-First\n-Third\n-Bob\n-Carol\n");
    let own = ("Cloud", "Cloud", 37);
    let first = ("First", "First", 37);
    let third = ("Third", "Third", 37);
    let bob = ("Bob", "Bob", 0);
    let admin = ("Carol", "Carol", 0);
    board(&mut game, 4, &[own, first, third]);
    board(&mut game, 8, &[bob]);
    board(&mut game, 12, &[("Alice", "Cloud", 37), first, third, bob, admin]);
    game.cancel_pending_local(4, 3);
    game.enter_local(4, 1, 13).unwrap();
    game.setup_m7_options("HideAdminsInPlayerList=true", None, None).unwrap();
    board(&mut game, 8, &[own, first, bob]);
    game.session_gone(4);
    assert_eq!(game.console_command("players"), "Players connected (2): \n-Bob\n-Carol\n");
    board(&mut game, 8, &[bob]);
}

#[test]
fn scoreboard_filters_joined_players_by_role_and_returns_private_direct_ip_rows() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Carol", "admin");
    bind(&mut game, 4, "Loading", "user");
    game.services.online.get_mut(&4).unwrap().joined = false;
    game.record_latency(2, 123);
    let kind = PacketType::ScoreboardUpdate;
    game.on_admin_packet(4, PacketType::RequestNetworkUsers, &[]);
    game.on_admin_packet(1, kind, &[1]);
    assert!(game.outbox.is_empty());
    for (hide, disable, visible) in [
        (false, false, 3),
        (true, false, 2),
        (false, true, 1),
        (true, true, 1),
    ] {
        let ini = format!("HideAdminsInPlayerList={hide}\nDisableScoreboard={disable}");
        game.setup_m7_options(&ini, None, None).unwrap();
        game.on_admin_packet(4, kind, &[]);
        let loading = game.outbox.pop().unwrap();
        assert_eq!(loading.target, Target::Connection(4));
        assert_eq!(loading.kind, kind);
        let expected = if disable { 0i32 } else { visible };
        assert_eq!(&loading.payload[..4], &expected.to_be_bytes());
        for (actor, count) in [(1, visible), (3, 3)] {
            game.on_admin_packet(actor, kind, &[]);
            assert_eq!(game.outbox.len(), 1);
            let reply = game.outbox.pop().unwrap();
            assert_eq!(reply.target, Target::Player(actor));
            assert_eq!(reply.kind, kind);
            let mut expected = Vec::new();
            put_i32(&mut expected, count);
            for name in ["Alice", "Bob", "Carol"].into_iter().take(count as usize) {
                put_utf(&mut expected, name);
                put_utf(&mut expected, name);
                put_i16(&mut expected, if name == "Bob" { 123 } else { 0 });
            }
            assert_eq!(reply.payload, expected);
        }
    }
    for option in ["HideAdminsInPlayerList", "DisableScoreboard"] {
        assert!(game.setup_m7_options(&format!("{option}=bad"), None, None).is_err());
    }
}

#[test]
fn network_users_request_and_refresh_start_with_the_stock_roles_snapshot() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.record_latency(2, 42);
    let mut add_role = vec![0];
    add_role.extend(strings(&["Tester"]));
    game.on_role_packet(1, PacketType::RolesEdit, &add_role);
    game.outbox.clear();
    game.on_role_packet(1, PacketType::RequestRoles, &[]);
    let roles = game.outbox.pop().unwrap();
    assert_eq!(roles.kind, PacketType::Roles);

    let decode = |body: &[u8], expected_count| {
        assert!(body.starts_with(&roles.payload));
        let mut read = Reader::new(body);
        let count = read.u8().unwrap();
        assert_eq!(count, 8);
        let mut names = Vec::new();
        for _ in 0..count {
            names.push(read.utf().unwrap());
            read.utf().unwrap(); // description
            for _ in 0..4 {
                read.f32().unwrap(); // RGBA
            }
            read.i32().unwrap(); // position
            let caps = read.u8().unwrap();
            read.take(usize::from(caps)).unwrap();
            read.bool().unwrap(); // read-only
        }
        assert!(names.iter().any(|name| name == "Tester"));
        for default in [
            "banned",
            "user",
            "user",
            "priority",
            "observer",
            "gm",
            "gm",
            "moderator",
            "admin",
        ] {
            assert_eq!(read.utf().unwrap(), default);
        }
        let count = read.i32().unwrap();
        assert_eq!(count, expected_count);
        let mut rows = Vec::new();
        for _ in 0..count {
            assert_eq!(read.utf().unwrap(), "servertest");
            let username = read.utf().unwrap();
            read.utf().unwrap(); // Last connection
            let role = read.utf().unwrap();
            assert!(names.contains(&role));
            assert_eq!(read.u8().unwrap(), 0); // Password mode in NetworkUser
            assert_eq!(read.utf().unwrap(), ""); // Steam ID
            assert_eq!(read.utf().unwrap(), username);
            let online = read.bool().unwrap();
            assert_eq!(read.u8().unwrap(), u8::from(online)); // Disconnected or UDPRakNet
            for _ in 0..3 {
                assert_eq!(read.i32().unwrap(), 0); // Warnings, suspicion and kicks
            }
            assert!(read.bool().unwrap()); // Whitelisted
            assert_eq!(read.utf().unwrap(), ""); // IP ban
            assert_eq!(read.utf().unwrap(), ""); // Steam ID ban
            let ping = read.i16().unwrap();
            rows.push((username, role, online, ping));
        }
        read.finish().unwrap();
        rows
    };

    game.on_admin_packet(1, PacketType::RequestNetworkUsers, &[]);
    let initial = game.outbox.pop().unwrap();
    assert_eq!(
        (initial.kind, initial.target),
        (PacketType::NetworkUsers, Target::Player(1))
    );
    let mut expected = vec![
        ("Bob".to_owned(), "user".to_owned(), true, 42),
        ("Dana".to_owned(), "admin".to_owned(), true, 0),
    ];
    assert_eq!(decode(&initial.payload, 2), expected);

    let mut add_user = vec![0];
    add_user.extend(strings(&["Zoe", ""]));
    game.on_admin_packet(1, PacketType::NetworkUserAction, &add_user);
    let refresh = game.outbox.pop().unwrap();
    assert_eq!(
        (refresh.kind, refresh.target),
        (PacketType::NetworkUsers, Target::Player(1))
    );
    expected.push(("Zoe".to_owned(), "user".to_owned(), false, 0));
    assert_eq!(decode(&refresh.payload, 3), expected);
    assert!(game.outbox.is_empty());
}

#[test]
fn chat_binds_author_and_sends_a_private_message_only_to_the_other_member() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");

    game.on_chat(
        1,
        PacketType::PlayerStartPMChat,
        &strings(&["Alice", "Bob"]),
    );
    let joins: Vec<_> = game
        .outbox
        .iter()
        .filter(|p| p.kind == PacketType::PlayerJoinChat)
        .collect();
    assert_eq!(joins.len(), 2);
    let id = i32::from_be_bytes(joins[0].payload[6..10].try_into().unwrap());
    game.outbox.clear();
    let mut forged = id.to_be_bytes().to_vec();
    forged.extend(strings(&["Bob", "Forged"]));
    game.on_chat(1, PacketType::ChatMessageFromPlayer, &forged);
    game.on_chat(3, PacketType::ChatMessageFromPlayer, &forged);
    assert!(game.outbox.is_empty());

    let mut message = id.to_be_bytes().to_vec();
    message.extend(strings(&["Alice", "Hello Bob"]));
    game.on_chat(1, PacketType::ChatMessageFromPlayer, &message);
    assert_eq!(game.outbox.len(), 1);
    assert_eq!(game.outbox[0].target, Target::Player(2));
    assert_eq!(game.outbox[0].payload, message);
    game.session_gone(2);
    game.outbox.clear();
    game.on_chat(1, PacketType::ChatMessageFromPlayer, &message);
    assert!(game.outbox.is_empty());
}

#[test]
fn faction_race_consumes_a_single_invitation_and_live_flags_gate_pvp() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");
    for (id, name, owner) in [(1, "Oak", "Alice"), (3, "Elm", "Cara")] {
        game.on_group_packet(id, PacketType::FactionCreate, &strings(&[name, owner]));
        game.on_group_packet(
            id,
            PacketType::FactionInvite,
            &strings(&[name, owner, "Bob"]),
        );
    }
    game.outbox.clear();
    let mut oak = strings(&["Oak", "Alice", "Bob"]);
    oak.push(1);
    game.on_group_packet(2, PacketType::FactionAccept, &oak);
    let mut elm = strings(&["Elm", "Cara", "Bob"]);
    elm.push(1);
    game.on_group_packet(2, PacketType::FactionAccept, &elm);
    assert!(game.group_chat_member(2, 4, "oak"));
    assert!(!game.group_chat_member(2, 4, "elm"));
    assert_eq!(
        game.outbox
            .iter()
            .filter(|p| p.kind == PacketType::FactionSync)
            .count(),
        1
    );
    assert!(!game.group_pvp_allowed(1, 2, false));
    assert!(game.group_pvp_allowed(3, 2, false));
    let mut flags = Vec::new();
    put_i16(&mut flags, 1);
    flags.extend([0, 1]);
    game.on_group_packet(2, PacketType::FactionStats, &flags); // cannot toggle Alice's setting
    assert!(!game.group_pvp_allowed(1, 2, false));
    game.on_group_packet(1, PacketType::FactionStats, &flags);
    assert!(game.group_pvp_allowed(1, 2, false));
    assert!(!game.group_pvp_allowed(1, 2, true));
    game.on_group_packet(
        1,
        PacketType::FactionChangeTitle,
        &strings(&["Oak", "Birch"]),
    );
    assert!(game.group_chat_member(2, 4, "birch"));
    assert!(!game.group_chat_member(2, 4, "oak"));
}

#[test]
fn overlapping_join_announces_only_visible_players_after_admission_and_checksum() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    game.login_account(4, LOCAL, &login("Bob")).unwrap();
    game.loading_checksum(4, true);
    game.introduce_joined_player(1);
    assert!(game.outbox.is_empty());
    game.request_login_queue(4);
    game.outbox.clear();
    game.loading_checksum(4, false);
    game.introduce_joined_player(1);
    assert!(game.outbox.is_empty());
    game.loading_checksum(4, true);
    game.services.online.get_mut(&1).unwrap().extra[4] = 1;
    game.introduce_joined_player(1);
    assert!(game.outbox.is_empty());
    game.services.online.get_mut(&1).unwrap().extra[4] = 0;
    game.introduce_joined_player(1);
    game.introduce_joined_player(1);
    assert!(game.outbox.iter().all(|m| m.target == Target::Connection(4)));
    let profiles: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::ConnectedPlayer).collect();
    assert_eq!(profiles.len(), 1);
    let early = profiles[0].payload.clone();
    assert_eq!(early[..2], 1i16.to_be_bytes());
    assert!(!game.remote_players.contains(&(4, 1)));
    game.prepare_character(4, "Bob", 0, &[], &[], &[]).unwrap();
    assert!(game.player_ready(4, (2.0, 0.0, 0.0)));
    game.mark_services_joined(4);
    game.outbox.clear();
    game.introduce_joined_player(4);
    assert!(game.outbox.iter().any(|m| m.target == Target::Player(4)
        && m.kind == PacketType::ConnectedPlayer && m.payload == early));
    game.outbox.clear();
    game.session_gone(1);
    assert!(!game.outbox.iter().any(|m| m.target == Target::Connection(4)
        && m.kind == PacketType::PlayerTimeout));
}

#[test]
fn overlapping_join_retires_stale_profiles_before_reuse() {
    for reason in ["disconnect", "hidden", "checksum", "observer left"] {
        let mut game = game();
        bind(&mut game, 1, "Alice", "user");
        game.login_account(4, LOCAL, &login("Bob")).unwrap();
        game.request_login_queue(4);
        game.loading_checksum(4, true);
        game.introduce_joined_player(1);
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::ConnectedPlayer));
        game.outbox.clear();
        match reason {
            "disconnect" => game.session_gone(1),
            "hidden" => {
                game.services.online.get_mut(&1).unwrap().extra[4] = 1;
                game.mark_services_joined(4);
            }
            "checksum" => game.loading_checksum(4, false),
            _ => {
                game.session_gone(4);
                game.session_gone(1);
            }
        }
        assert_eq!(game.outbox.iter().filter(|m| m.kind == PacketType::PlayerTimeout
            && m.target == Target::Connection(4) && m.payload == 1i16.to_be_bytes()).count(),
            usize::from(reason != "observer left"), "{reason}");
    }
}

#[test]
fn world_map_rechecks_membership_on_identity_requests_and_excludes_dead_or_loading_players() {
    let mut game = game();
    for (id, name) in [(1, "Alice"), (2, "Bob"), (3, "Cara")] {
        bind(&mut game, id, name, "user");
    }
    game.setup_m7_options("MapRemotePlayerVisibility=2", None, None).unwrap();
    game.on_group_packet(1, PacketType::FactionCreate, &strings(&["Oak", "Alice"]));
    let mut invite = strings(&["Oak", "Alice", "Bob"]);
    game.on_group_packet(1, PacketType::FactionInvite, &invite);
    invite.push(1);
    game.on_group_packet(2, PacketType::FactionAccept, &invite);
    game.outbox.clear();
    game.tick_world_map(1000);
    assert_eq!(game.outbox.len(), 2);
    for (receiver, other) in [(1, 2), (2, 1)] {
        assert!(game.outbox.iter().any(|m| m.target == Target::Player(receiver)
            && m.kind == PacketType::WorldMapPlayerPosition
            && m.payload.starts_with(&[0, 0, 1, 0, other, 0, 1])));
    }
    game.outbox.clear();
    game.tick_world_map(1999);
    game.on_map_request(3, &[0, 1, 0, 2]);
    game.on_map_request(1, &[0, 2, 0, 2]);
    assert!(game.outbox.is_empty());
    game.on_map_request(1, &[0, 4, 0, 1, 0, 2, 0, 2, 0, 3]);
    assert_eq!(game.outbox.len(), 1);
    assert!(game.outbox[0].payload.starts_with(b"\x01\x00\x01\x00\x02\x00\x01\x00\x03Bob"));
    game.on_group_packet(1, PacketType::FactionRemoveMember, &strings(&["Oak", "Bob"]));
    game.outbox.clear();
    game.on_map_request(1, &[0, 1, 0, 2]);
    game.tick_world_map(2000);
    assert!(game.outbox.is_empty());
    game.setup_m7_options("MapRemotePlayerVisibility=4", None, None).unwrap();
    game.dead.insert(2);
    game.services.online.get_mut(&3).unwrap().joined = false;
    game.on_map_request(1, &[0, 2, 0, 2, 0, 3]);
    game.on_map_request(3, &[0, 1, 0, 1]);
    assert!(game.outbox.is_empty());
    for mode in [0, 5] {
        assert!(game.setup_m7_options(&format!("MapRemotePlayerVisibility={mode}"), None, None).is_err());
    }
}

#[test]
fn map_disguise_uses_wearer_capability_and_safehouse_bounds_even_for_owner() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 81));
    let state = br#"{"factions":{},"houses":{"220":{"roster":{"title":"Home","owner":"Alice","members":{"bob":"Bob"}},"rect":{"x":10,"y":10,"w":6,"h":4},"hit_points":0,"created":900,"visited":900,"respawn":{}}},"zones":{}}"#;
    game.inventory.store_mut().set_meta(super::groups::KEY, state).unwrap();
    game.load_services().unwrap();
    let ini = "MapRemotePlayerVisibility=4\nUsernameDisguises=true\nDisableSafehouseWhenOwnerConnected=true";
    game.setup_m7_options(ini, None, None).unwrap();
    for (id, name, role) in [(1, "Alice", "user"), (2, "Bob", "user"), (3, "Cara", "user"), (4, "Dana", "admin")] {
        bind(&mut game, id, name, role);
        game.worn_garments.insert(id, vec![nec_proto::equip::WornGarment {
            item_id: i32::from(id),
            detached: false,
            item_type: "Base.Hat_BalaclavaFull".into(),
            location: "base:mask".into(),
            texture_choice: 0,
            base_texture: 0,
            tint: [1.0; 4],
        }]);
    }
    let check = |game: &mut Game, id: u8, revision: u8, disguised: u8| {
        game.outbox.clear();
        game.on_map_request(if id == 4 { 1 } else { 4 }, &[0, 1, 0, id]);
        let body = &game.outbox[0].payload;
        assert_eq!(&body[..7], &[1, 0, 1, 0, id, 0, revision]);
        assert_eq!(body[body.len() - 2], disguised);
    };
    check(&mut game, 1, 1, 1);
    for id in 1..=4 {
        game.positions.insert(id, (10.0, 13.99, 1.0));
    }
    check(&mut game, 1, 2, 0);
    check(&mut game, 2, 1, 0);
    check(&mut game, 3, 1, 0);
    check(&mut game, 4, 1, 1);
    game.positions.insert(1, (16.0, 13.99, 1.0));
    check(&mut game, 1, 3, 1);
    game.setup_m7_options(&format!("{ini}\nSafehouseDisableDisguises=false"), None, None).unwrap();
    check(&mut game, 2, 2, 1);
    game.setup_m7_options("MapRemotePlayerVisibility=4", None, None).unwrap();
    check(&mut game, 2, 3, 0);
}

#[test]
fn world_map_shared_safehouse_allows_only_the_owner_and_member_to_find_each_other() {
    let mut game = game();
    let state = br#"{"factions":{},"houses":{"220":{"roster":{"title":"Home","owner":"Alice","members":{"bob":"Bob"}},"rect":{"x":10,"y":10,"w":6,"h":4},"hit_points":0,"created":900,"visited":900,"respawn":{}}},"zones":{}}"#;
    game.inventory.store_mut().set_meta(super::groups::KEY, state).unwrap();
    game.load_services().unwrap();
    game.setup_m7_options("MapRemotePlayerVisibility=2", None, None).unwrap();
    for (id, name) in [(1, "Alice"), (2, "Bob"), (3, "Cara")] {
        bind(&mut game, id, name, "user");
    }
    game.tick_world_map(1000);
    assert_eq!(game.outbox.len(), 2);
    for (receiver, other) in [(1, 2), (2, 1)] {
        assert!(game.outbox.iter().any(|m| m.target == Target::Player(receiver)
            && m.payload.starts_with(&[0, 0, 1, 0, other, 0, 1])));
    }
}

#[test]
fn faction_flags_replicate_independently_to_both_peers_and_track_membership() {
    let mut game = game();
    for (id, name) in [(1, "oakone"), (2, "oaktwo"), (3, "witness")] {
        bind(&mut game, id, name, "user");
    }
    for id in 1..=3 {
        for other in 1..=3 {
            if id != other {
                game.remote_players.insert((id, other));
            }
        }
    }
    game.on_group_packet(1, PacketType::FactionCreate, &strings(&["Oak", "oakone"]));
    let mut invite = strings(&["Oak", "oakone", "oaktwo"]);
    game.on_group_packet(1, PacketType::FactionInvite, &invite);
    invite.push(1);
    game.on_group_packet(2, PacketType::FactionAccept, &invite);
    assert!(game.group_chat_member(2, 4, "oak"));
    for flags in [[false, false], [true, false], [false, true], [true, true], [false, false]] {
        for (id, enabled) in [(1_i16, flags[0]), (2, flags[1])] {
            let mut payload = id.to_be_bytes().to_vec();
            payload.extend([u8::from(id == 1), u8::from(enabled)]);
            game.outbox.clear();
            game.on_group_packet(id, PacketType::FactionStats, &payload);
            assert_eq!(game.faction_stats_for(id).as_ref(), Some(&payload));
            let updates: Vec<_> = game.outbox.iter()
                .filter(|m| m.kind == PacketType::FactionStats)
                .collect();
            assert_eq!(updates.len(), 2);
            for recipient in [3, 3 - id] {
                assert!(updates.iter().any(|m| m.target == Target::Player(recipient) && m.payload == payload));
            }
        }
        for (a, b) in [(1, 2), (2, 1)] {
            assert_eq!(game.group_pvp_allowed(a, b, false), flags[0] || flags[1]);
            assert!(!game.group_pvp_allowed(a, b, true));
            assert!(game.group_pvp_allowed(a, 3, true));
        }
    }
}

#[test]
fn player_event_policy_reads_stock_counts_and_keeps_relay_rejections_separate() {
    use crate::game::tests::player_swing;
    use nec_proto::lifecycle::PlayerHit;
    let media = nec_game::find_media_dir().unwrap();
    let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
    let catalog = nec_game::inventory::ItemCatalog::from_scripts(&scripts);
    let mut game = Game::new(Inventory::new(
        Box::new(nec_game::fixtures::FakeMap), Box::new(MemoryStore::new()),
        catalog, LootTables::default(), 1,
    ));
    game.setup_m7_options("AntiCheatHit=3", None, None).unwrap();
    for (id, name) in [(1,"Alice"), (2,"Bob"), (3,"Cara")] {
        bind(&mut game, id, name, "user");
        game.set_relevant_range(id, 19);
    }
    game.health_rules.pvp = true;
    game.health_rules.safety = false;
    let request = player_swing(1, 2);
    let check = |game: &mut Game, expected: usize| {
        game.outbox.clear();
        game.on_player_hit(1, &request);
        for id in [2,3] {
            let packet = game.outbox.iter().find(|m| m.kind == PacketType::PlayerHit
                && m.target == Target::Player(id)).unwrap();
            assert_eq!(PlayerHit::decode(&packet.payload).unwrap().entries.len(), expected);
        }
    };
    let counts = |game: &Game| game.services.online[&1].validation.user_log_counters();
    assert_eq!(game.player_weapon(1, 0).unwrap().max_hit_count, Some(3));
    for _ in 0..9 { check(&mut game, 1); }
    check(&mut game, 0);
    assert_eq!(counts(&game), [("HitWeapon", 1)]);
    game.skew_ms += 1500;
    check(&mut game, 1);
    game.positions.insert(2, (12.0, 0.0, 0.0));
    check(&mut game, 0);
    assert_eq!(counts(&game), [("HitWeapon", 2)]);
    game.set_relevant_range(1, 1);
    game.positions.insert(2, (60.0, 0.0, 0.0));
    game.on_player_hit(1, &request);
    assert_eq!(counts(&game), [("HitLongDistance", 1), ("HitWeapon", 2)]);
    assert!(game.has_login(1));
    assert!(game.services.online[&2].validation.user_log_counters().is_empty());
}

#[test]
fn safety_account_actions_are_separate_from_gameplay_permission() {
    use crate::game::tests::{player_swing, player_update};
    for (policy, role, action) in [
        (1, "user", Some("Banned")), (2, "user", Some("Kicked")),
        (3, "user", Some("SuspiciousActivity")), (4, "user", None), (1, "admin", None),
    ] {
        let mut game = game();
        game.setup_m7_options(&format!("AntiCheatSafety={policy}"), None, None).unwrap();
        for (id, name, role) in [(1, "Alice", role), (2, "Bob", "user"), (3, "Cara", "user")] {
            bind(&mut game, id, name, role);
            game.set_relevant_range(id, 19);
            game.on_player_update(id, &player_update(0, f32::from(id), 0.5));
        }
        let before = game.bodies[&2].clone();
        game.health_rules.pvp = false;
        game.outbox.clear();
        game.on_player_hit(1, &player_swing(1, 2));
        assert_eq!(game.bodies[&2], before);
        assert!(game.outbox.iter().filter(|m| m.kind == PacketType::PlayerHit).all(|m| {
            nec_proto::lifecycle::PlayerHit::decode(&m.payload).unwrap().entries.is_empty()
        }));
        let log = game.services.accounts.logs.get("alice").and_then(|v| v.last());
        assert_eq!(log.map(|row| row.kind.as_str()), action);
        assert_eq!(game.has_login(1), !matches!(action, Some("Banned" | "Kicked")));
        assert_eq!(game.services.accounts.banned_users.contains_key("alice"), action == Some("Banned"));
        assert!(game.has_login(2) && game.has_login(3));
    }
}

#[test]
fn safety_zone_reports_only_during_the_saved_transition() {
    use crate::game::tests::{player_swing, player_update};
    for id in [1, 2] {
        let mut game = game();
        game.setup_m7_options("AntiCheatSafety=3", None, None).unwrap();
        game.health_rules.safety = false;
        for (i, name) in [(1, "Alice"), (2, "Bob")] {
            bind(&mut game, i, name, "user");
            game.set_relevant_range(i, 19);
            game.on_player_update(i, &player_update(0, f32::from(i), 0.5));
        }
        bind(&mut game, 3, "staff", "admin");
        game.on_group_packet(3, PacketType::SyncNonPvpZone, &zone(id, id + 1, false));
        game.sync_safety_zones(game.now_ms());
        assert!(game.safety_zone_since.contains_key(&(id as i16)));
        for _ in 0..2 {
            game.outbox.clear();
            game.on_player_hit(1, &player_swing(1, 2));
            assert_eq!(game.services.online[&1].validation.user_log_counters(), [("Safety", 1)]);
            assert!(game.services.online[&2].validation.user_log_counters().is_empty());
            assert!(game.outbox.iter().any(|m| m.kind == PacketType::PlayerHit
                && m.target == Target::Player(2) && m.payload == [0, 1, 0, 0, 0, 0, 0]));
            game.skew_ms += 2000;
        }
    }
}

#[test]
fn faction_handler_rechecks_live_permissions_before_unarmed_relay() {
    use crate::game::tests::{player_swing, player_update};
    let mut game = game();
    // Keep this multi-row permission matrix connected, with no account actions.
    game.setup_m7_options("AntiCheatSafety=4", None, None).unwrap();
    for (id, name, role) in [(1, "oakone", "user"), (2, "oaktwo", "user"), (3, "witness", "user")] {
        bind(&mut game, id, name, role);
        game.set_relevant_range(id, 19);
    }
    for id in 1..=3 {
        game.on_player_update(id, &player_update(0, f32::from(id), 0.5));
    }
    let request = player_swing(1, 2);
    let check = |game: &mut Game, expected: bool| {
        game.outbox.clear();
        let before = game.bodies[&2].overall();
        game.on_player_hit(1, &request);
        let relays: Vec<_> = game.outbox.iter()
            .filter(|packet| packet.kind == PacketType::PlayerHit)
            .collect();
        assert_eq!(relays.len(), 3);
        for id in [1, 2, 3] {
            let packet = relays.iter().find(|p| p.target == Target::Player(id)).unwrap();
            let event = nec_proto::lifecycle::PlayerHit::decode(&packet.payload).unwrap();
            assert_eq!(event.entries.len(), usize::from(expected));
            if expected {
                assert!(matches!(event.entries[0].target,
                    nec_proto::lifecycle::HitTarget::Player { id: 2, .. }));
            } else {
                assert_eq!(packet.payload, [0, 1, 0, 0, 0, 0, 0]);
            }
        }
        assert_eq!(game.bodies[&2].overall(), before);
    };
    game.health_rules.safety = false;
    check(&mut game, true);
    game.health_rules.pvp = false;
    check(&mut game, false);
    game.health_rules.pvp = true;
    game.health_rules.safety = true;
    check(&mut game, false);
    game.health_rules.safety = false;
    game.services.online.get_mut(&2).unwrap().extra[3] = 1;
    check(&mut game, false);
    game.services.online.get_mut(&2).unwrap().extra[3] = 0;
    check(&mut game, true);

    bind(&mut game, 4, "staff", "admin");
    game.positions.remove(&4);
    for (left, right) in [(1, 2), (2, 3)] {
        game.on_group_packet(4, PacketType::SyncNonPvpZone, &zone(left, right, false));
        check(&mut game, false);
        game.on_group_packet(4, PacketType::SyncNonPvpZone, &zone(left, right, true));
        check(&mut game, true);
    }

    game.on_group_packet(1, PacketType::FactionCreate, &strings(&["Oak", "oakone"]));
    let mut invite = strings(&["Oak", "oakone", "oaktwo"]);
    game.on_group_packet(1, PacketType::FactionInvite, &invite);
    invite.push(1);
    game.on_group_packet(2, PacketType::FactionAccept, &invite);
    check(&mut game, false);
    for (id, flag, expected) in [(1, 1, true), (2, 1, true), (1, 0, true), (2, 0, false)] {
        game.on_group_packet(id, PacketType::FactionStats, &[0, id as u8, 0, flag]);
        check(&mut game, expected);
    }
}

#[test]
fn faction_handler_rechecks_non_melee_events_without_mutating_denied_players() {
    use crate::game::tests::{player_update, pvp_fixture};
    use nec_proto::lifecycle::{HitTarget, PlayerHit};

    let (mut game, request) = pvp_fixture(true);
    // Keep this multi-row permission matrix connected, with no account actions.
    game.setup_m7_options("AntiCheatSafety=4", None, None).unwrap();
    for id in 1..=3 {
        bind(&mut game, id, &id.to_string(), "user");
        game.set_relevant_range(id, 19);
        game.on_player_update(id, &player_update(0, f32::from(id), 0.5));
    }
    bind(&mut game, 4, "staff", "admin");
    game.positions.remove(&4);
    let player = |player| ContainerId::PlayerInventory { player };
    let armor = game.inventory.build_item(1, 782).unwrap();
    game.inventory.insert_item(&player(2), armor).unwrap();
    game.complete_wear(2, 782).unwrap();
    let keepsake = game.inventory.build_item(1, 783).unwrap();
    game.inventory.insert_item(&player(3), keepsake).unwrap();
    let check = |game: &mut Game, accepted: bool| {
        let body = game.bodies[&2].clone();
        let witness = game.bodies[&3].clone();
        let possessions = game.inventory.items_in(&player(3)).unwrap();
        let before = [1, 2].map(|id| game.inventory.items_in(&player(id)).unwrap());
        game.outbox.clear();
        game.on_player_hit(1, &request);
        assert_eq!(game.bodies[&3], witness);
        assert_eq!(game.inventory.items_in(&player(3)).unwrap(), possessions);
        let relays: Vec<_> = game.outbox.iter()
            .filter(|m| m.kind == PacketType::PlayerHit)
            .collect();
        assert_eq!(relays.len(), 3);
        for id in [1, 2, 3] {
            let packet = relays.iter().find(|m| m.target == Target::Player(id)).unwrap();
            let event = PlayerHit::decode(&packet.payload).unwrap();
            assert_eq!(event.player, 1);
            assert_eq!(event.entries.len(), usize::from(accepted));
            if accepted {
                assert!(matches!(event.entries[0].target, HitTarget::Player { id: 2, .. }));
            } else {
                assert_eq!(&packet.payload[2..6], &request[2..6]);
                assert_eq!(&packet.payload[6..], &[0]);
            }
        }
        assert_eq!(relays[0].payload, relays[1].payload, "peer and witness event payloads");
        if !accepted {
            assert_eq!(game.bodies[&2], body);
            assert_eq!([1, 2].map(|id| game.inventory.items_in(&player(id)).unwrap()), before);
            assert!(!game.outbox.iter().any(|m| m.kind == PacketType::PlayerHealth));
        }
    };
    game.health_rules.safety = false;
    game.on_group_packet(1, PacketType::FactionCreate, &strings(&["Oak", "1"]));
    game.on_group_packet(2, PacketType::FactionCreate, &strings(&["Elm", "2"]));
    assert!(game.group_chat_member(1, 4, "oak") && game.group_chat_member(2, 4, "elm"));
    check(&mut game, true);
    game.health_rules.pvp = false;
    check(&mut game, false);
    game.health_rules.pvp = true;
    game.health_rules.safety = true;
    check(&mut game, false);
    game.health_rules.safety = false;
    game.services.online.get_mut(&2).unwrap().extra[3] = 1;
    check(&mut game, false);
    game.services.online.get_mut(&2).unwrap().extra[3] = 0;
    for (id, left, right, outside) in [(1, 1, 2, 0.99), (2, 2, 3, 1.99)] {
        game.on_group_packet(4, PacketType::SyncNonPvpZone, &zone(left, right, false));
        check(&mut game, false);
        // Check the authoritative decision before and after the zone
        // notification, then again with the same settled position.
        game.sync_safety_zones(game.now_ms());
        assert!(game.safety_zone_since.contains_key(&id));
        check(&mut game, false);
        game.skew_ms += 3_000;
        game.sync_safety_zones(game.now_ms());
        check(&mut game, false);
        assert!(game.on_player_update(id, &player_update(0, outside, 0.5)));
        assert!(game.non_pvp_zone_at(left, 0));
        check(&mut game, true);
        game.sync_safety_zones(game.now_ms());
        assert!(!game.safety_zone_since.contains_key(&id));
        check(&mut game, true);
        assert!(game.on_player_update(id, &player_update(0, f32::from(id), 0.5)));
        game.sync_safety_zones(game.now_ms());
        check(&mut game, false);
        game.on_group_packet(4, PacketType::SyncNonPvpZone, &zone(left, right, true));
        check(&mut game, true);
        game.sync_safety_zones(game.now_ms());
        assert!(!game.safety_zone_since.contains_key(&id));
    }
    game.on_group_packet(2, PacketType::FactionDisband, &strings(&["Elm"]));
    let mut invite = strings(&["Oak", "1", "2"]);
    game.on_group_packet(1, PacketType::FactionInvite, &invite);
    invite.push(1);
    game.on_group_packet(2, PacketType::FactionAccept, &invite);
    assert!(game.group_chat_member(2, 4, "oak"));
    check(&mut game, false);
    for (id, flag) in [(1, 1), (2, 1), (1, 0), (2, 0)] {
        game.on_group_packet(id, PacketType::FactionStats, &[0, id as u8, 0, flag]);
        assert_eq!(game.faction_stats_for(id).unwrap()[3], flag);
        check(&mut game, false);
    }
    game.on_group_packet(1, PacketType::FactionRemoveMember, &strings(&["Oak", "2"]));
    assert!(!game.group_chat_member(2, 4, "oak"));
    check(&mut game, true);
}

fn zone(x1: i32, x2: i32, remove: bool) -> Vec<u8> {
    let mut body = Vec::new();
    for value in [x1, 0, x2, 4, -1] {
        put_i32(&mut body, value);
    }
    put_utf(&mut body, "Park");
    body.push(u8::from(remove));
    body
}

#[test]
fn pvp_history_refresh_and_clear_use_ten_native_rows_and_authoritative_positions() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.positions.insert(2, (12.5, 13.5, 0.0));
    game.positions.insert(1, (15.5, 16.5, 0.0));
    game.record_pvp(2, 1);
    let sent = game.outbox.iter().find(|p| p.kind == PacketType::PVPEvents).unwrap().payload.clone();
    let mut read = Reader::new(&sent);
    assert!(!read.bool().unwrap());
    assert_eq!(read.i32().unwrap(), 10);
    assert_eq!(read.utf().unwrap().len(), 21);
    assert_eq!(read.utf().unwrap(), "Bob");
    assert_eq!(read.utf().unwrap(), "Alice");
    assert_eq!(read.f32().unwrap(), 12.5);
    assert_eq!(read.f32().unwrap(), 13.5);
    assert_eq!(read.f32().unwrap(), 0.0);
    assert_eq!(read.take(9 * 18).unwrap(), &[0; 9 * 18]);
    read.finish().unwrap();
    game.outbox.clear();
    let mut request = sent.clone();
    request[0] = 1;
    game.on_admin_packet(1, PacketType::PVPEvents, &[2]);
    game.on_admin_packet(2, PacketType::PVPEvents, &request);
    game.on_admin_packet(1, PacketType::PVPEvents, &request[..request.len() - 1]);
    assert!(game.outbox.is_empty());
    let mut empty = vec![0, 0, 0, 0, 10];
    empty.resize(185, 0);
    game.on_admin_packet(1, PacketType::PVPEvents, &empty);
    assert_eq!(game.outbox.pop().unwrap().payload, sent);
    game.on_admin_packet(1, PacketType::PVPEvents, &request);
    assert_eq!(game.outbox.pop().unwrap().payload, empty);
    game.on_admin_packet(1, PacketType::PVPEvents, &sent);
    assert_eq!(game.outbox.pop().unwrap().payload, empty);
}

#[test]
fn pvp_history_permission_is_independent_of_admin_chat_and_public_death_notices() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "observer");
    bind(&mut game, 3, "Cara", "user");
    bind(&mut game, 4, "Dana", "user");
    assert!(game.has_capability(2, "PVPLogTool"));
    assert!(!game.has_capability(2, "AdminChat"));
    game.record_pvp(3, 4);
    for id in [1, 2] {
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::PVPEvents && m.target == Target::Player(id)));
    }
    let notices: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::ChatMessageToPlayer).collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].target, Target::Player(1));
    assert!(notices[0].payload.starts_with(&4i32.to_be_bytes()));
    game.outbox.clear();
    game.announce_player_death(4, (3, crate::game::CHARACTER_PLAYER));
    assert_eq!(game.outbox.len(), 1);
    assert_eq!(game.outbox[0].target, Target::Player(1));
    assert_eq!(game.outbox[0].payload,
        nec_proto::command::encode_chat_message(4, "Server", "Kill: \"Cara\" killed \"Dana\""));
    game.outbox.clear();
    game.setup_m7_options("PVPLogToolChat=false\nAnnounceAnimalDeath=true", None, None).unwrap();
    game.record_pvp(3, 4);
    assert_eq!(game.outbox.len(), 2);
    assert!(game.outbox.iter().all(|m| m.kind == PacketType::PVPEvents));
    game.outbox.clear();
    game.announce_animal_death(3, "Hazel");
    assert_eq!(game.outbox.len(), 4);
    assert!(game.outbox.iter().all(|m| m.payload.starts_with(&5i32.to_be_bytes())));
}

#[test]
fn pending_safety_exit_holds_account_and_times_out_the_observer_once() {
    let mut game = game();
    assert_eq!(game.services.safety_disconnect_ms(), 120_000);
    game.setup_m7_options("SafetyToggleTimer=25\nSafetyDisconnectDelay=5", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    game.remote_players.insert((2, 1));
    game.on_change_safety(1, &nec_proto::lifecycle::SafetyState::default().encode_update(0));
    let before = game.now_ms();
    game.outbox.clear();
    game.transport_gone(1);
    let deadline = game.delayed_exits[&1].deadline;
    assert!((before + 10_000..=game.now_ms() + 10_000).contains(&deadline));
    assert_eq!(game.zombie_connections().len(), 1);
    assert_eq!(game.login_account(3, LOCAL, &login("Alice")).unwrap_err(), "AlreadyConnected");
    game.finish_delayed_exits(deadline);
    let snapshots: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::PlayerUpdateReliable).collect();
    assert_eq!(snapshots.len(), 2);
    for msg in snapshots {
        assert_eq!(msg.target, Target::Player(2));
        assert_eq!(msg.payload[36], 1);
        assert_eq!(nec_proto::zombie::PlayerPosition::decode_update(&msg.payload).unwrap().player, 1);
    }
    assert!(game.positions.contains_key(&1));
    assert!(!game.outbox.iter().any(|m| m.kind == PacketType::PlayerTimeout));
    game.finish_delayed_exits(deadline + 1);
    game.finish_delayed_exits(deadline + 2);
    assert!(!game.positions.contains_key(&1));
    assert!(!game.services.online.contains_key(&1));
    assert_eq!(game.outbox.iter().filter(|m| m.kind == PacketType::PlayerTimeout
        && m.target == Target::Player(2) && m.payload == [0, 1]).count(), 1);
    bind(&mut game, 3, "Alice", "user");
    let restored = game.restore_join_safety(3);
    assert!(!restored.enabled);
    assert_eq!(restored.toggle, 0.0);
    game.transport_gone(3);
    assert!(game.delayed_exits.is_empty());
    assert!(!game.positions.contains_key(&3));
}

#[test]
fn safety_cooldown_waits_for_toggle_extends_exit_and_releases_on_death() {
    use crate::game::tests::{player_swing, player_update};
    let mut game = game();
    game.setup_m7_options("SafetyToggleTimer=2\nSafetyCooldownTimer=3\nAntiCheatSafety=3", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    let request = nec_proto::lifecycle::SafetyState::default().encode_update(0);
    for id in 1..=2 {
        game.set_relevant_range(id, 19);
        game.on_player_update(id, &player_update(0, f32::from(id), 0.5));
    }
    let event = player_swing(1, 2);
    game.on_player_hit(1, &event);
    assert_eq!(game.services.online[&1].validation.user_log_counters(), [("Safety", 1)]);
    assert_eq!(game.safety_state(1).cooldown, 0.0);
    game.on_change_safety(1, &request);
    game.outbox.clear();
    game.on_player_hit(1, &event);
    game.on_player_hit(1, &event);
    assert_eq!(game.outbox.iter().filter(|m| m.kind == PacketType::ChangeSafety).count(), 2);
    assert_eq!(game.safety_state(1).cooldown, 6.0);
    game.skew_ms += 3000;
    game.on_change_safety(1, &request);
    let state = game.safety_state(1);
    assert_eq!(state.toggle, 0.0);
    assert!((4.5..=5.0).contains(&state.cooldown));
    game.transport_gone(1);
    let due = game.delayed_exits[&1].deadline;
    game.record_safety_contact(2, 1, 1);
    assert_eq!(game.delayed_exits[&1].deadline, due + 3000);
    assert_eq!(game.safety_state(2).cooldown, 0.0);
    game.dead.insert(1);
    game.finish_delayed_exits(game.now_ms());
    assert!(!game.positions.contains_key(&1));
    assert!(game.delayed_exits.is_empty());
    assert!(game.safety_cooldowns.is_empty());
}

#[test]
fn zero_safety_delay_allows_immediate_disconnect_and_restores_cooldown() {
    let mut game = game();
    assert!(game.setup_m7_options("SafetyDisconnectDelay=61", None, None).is_err());
    game.setup_m7_options("SafetyDisconnectDelay=0", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    game.on_change_safety(1, &nec_proto::lifecycle::SafetyState::default().encode_update(0));
    game.record_safety_contact(1, 2, 1);
    game.transport_gone(1);
    assert!(!game.positions.contains_key(&1));
    game.skew_ms += 10_000;
    bind(&mut game, 2, "Alice", "user");
    assert!(game.restore_join_safety(2).cooldown > 2.5);
    game.skew_ms += 3001;
    assert_eq!(game.safety_state(2).cooldown, 0.0);
}

#[test]
fn reconnect_safety_follows_the_account_until_a_forced_policy_reset() {
    let mut game = game();
    game.setup_m7_options("PVP=true\nSafetySystem=true", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    let toggle = nec_proto::lifecycle::SafetyState::default().encode_update(0);
    game.on_change_safety(1, &toggle);
    game.skew_ms += 3000;
    game.session_gone(1);
    bind(&mut game, 1, "Other", "user");
    assert!(game.restore_join_safety(1).enabled);
    bind(&mut game, 2, "Alice", "user");
    let restored = game.restore_join_safety(2);
    assert!(!restored.enabled);
    assert_eq!(restored.toggle, 0.0);
    game.session_gone(2);
    game.health_rules.pvp = false;
    game.reload_player_safety();
    game.health_rules.pvp = true;
    bind(&mut game, 3, "Alice", "user");
    assert!(game.restore_join_safety(3).enabled);
}

#[test]
fn zone_changes_republish_each_players_safety_on_entry_and_exit() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");
    game.health_rules.pvp = true;
    game.health_rules.safety = true;
    let request = nec_proto::lifecycle::SafetyState::default().encode_update(0);
    game.on_change_safety(2, &request);
    let check = |game: &mut Game, expected: &[i16]| {
        game.outbox.clear();
        game.sync_safety_zones(game.now_ms());
        assert_eq!(game.outbox.len(), expected.len() * 2);
        for &id in expected {
            let action = if game.player_in_safety_zone(id) { "store" } else { "restore" };
            let text = format!("Safety: \"{}\" {action} {}", game.names[&id], game.safety_state(id).enabled);
            let notice = nec_proto::command::encode_chat_message(4, "Server", &text);
            assert!(game.outbox.iter().any(|m| m.kind == PacketType::ChatMessageToPlayer
                && m.target == Target::Player(1) && m.payload == notice));
        }
        for &id in expected {
            let wire = game.outbox.iter().find(|m| m.payload.starts_with(&id.to_be_bytes())).unwrap();
            assert_eq!(wire.kind, PacketType::ChangeSafety);
            assert_eq!(wire.target, Target::Near);
            let mut state = game.safety_state(id);
            // The live timer can advance between publication and this read.
            let sent = f32::from_be_bytes(wire.payload[8..12].try_into().unwrap());
            assert!((state.toggle - sent).abs() < 0.1);
            state.toggle = sent;
            assert_eq!(wire.payload, state.encode_update(id));
        }
    };
    game.on_group_packet(1, PacketType::SyncNonPvpZone, &zone(2, 4, false));
    check(&mut game, &[2, 3]);
    let paused = game.safety_state(2).toggle;
    assert!(paused > 0.0);
    game.skew_ms += 60_000;
    check(&mut game, &[]);
    assert_eq!(game.safety_state(2).toggle, paused);
    game.on_change_safety(3, &request);
    assert!(game.outbox.is_empty());
    game.positions.insert(3, (4.0, 0.5, 0.0));
    check(&mut game, &[3]);
    game.on_group_packet(1, PacketType::SyncNonPvpZone, &zone(2, 4, true));
    check(&mut game, &[2]);
    assert!((game.safety_state(2).toggle - paused).abs() < 0.1);
    game.skew_ms += 60_000;
    assert_eq!(game.safety_state(2).toggle, 0.0);
    check(&mut game, &[]);
}

#[test]
fn zone_metadata_preserves_overlap_priority_on_reload_and_recreation() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    let edit = |game: &mut Game, name: &str, remove| {
        let mut body = Vec::new();
        for value in [2, 0, 4, 4, 6] {
            put_i32(&mut body, value);
        }
        put_utf(&mut body, name);
        body.push(u8::from(remove));
        game.on_group_packet(1, PacketType::SyncNonPvpZone, &body);
    };
    let titles = |game: &Game| {
        let bytes = game.metadata();
        assert_eq!(&bytes[4..8], &2_i32.to_be_bytes());
        [&bytes[30..34], &bytes[56..60]].concat()
    };
    edit(&mut game, "West", false);
    edit(&mut game, "East", false);
    edit(&mut game, "West", false);
    assert_eq!(titles(&game), b"WestEast");
    game.load_services().unwrap();
    assert_eq!(titles(&game), b"WestEast");
    bind(&mut game, 1, "Dana", "admin");
    edit(&mut game, "West", true);
    edit(&mut game, "West", false);
    game.load_services().unwrap();
    assert_eq!(titles(&game), b"EastWest");

    let legacy = br#"{"factions":{},"houses":{},"zones":{"West":{"x":2,"y":0,"w":2,"h":4}}}"#;
    game.inventory.store_mut().set_meta(super::groups::KEY, legacy).unwrap();
    game.load_services().unwrap();
    bind(&mut game, 1, "Dana", "admin");
    edit(&mut game, "East", false);
    game.load_services().unwrap();
    assert_eq!(titles(&game), b"WestEast");
}

#[test]
fn zone_requires_staff_and_uses_committed_normalized_exclusive_bounds() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");
    game.on_group_packet(2, PacketType::SyncNonPvpZone, &zone(4, 2, false));
    assert!(game.group_pvp_allowed(2, 3, false));
    game.positions.insert(3, (4.0, 0.0, 0.0));
    game.on_group_packet(1, PacketType::SyncNonPvpZone, &zone(4, 2, false));
    assert!(!game.group_pvp_allowed(2, 3, false));
    assert!(game.non_pvp_zone_at(3, 1));
    assert!(!game.non_pvp_zone_at(4, 1));
    assert!(game.group_pvp_allowed(1, 3, true));
    assert_eq!(
        game.outbox.last().unwrap().target,
        Target::OthersOfPlayer(1)
    );
    assert_eq!(
        &game.metadata()[8..28],
        &[2_i32, 0, 4, 4, 6].map(i32::to_be_bytes).concat()
    );
    game.on_group_packet(1, PacketType::SyncNonPvpZone, &zone(90, 100, true));
    assert!(game.group_pvp_allowed(2, 3, false));
    assert!(!game.non_pvp_zone_at(3, 1));
}

#[test]
fn safehouse_visitor_door_sync_only_toggles_a_nearby_unlocked_door_with_trespass() {
    use crate::game::tests::door_packet;
    use nec_game::object_state::{door_of, set_door_status};

    let mut game = game();
    let state = br#"{"factions":{},"houses":{"424":{"roster":{"title":"Home","owner":"Alice","members":{}},"rect":{"x":18,"y":10,"w":6,"h":4},"hit_points":0,"created":900,"visited":900,"respawn":{}}},"zones":{}}"#;
    game.inventory
        .store_mut()
        .set_meta(super::groups::KEY, state)
        .unwrap();
    game.load_services().unwrap();
    bind(&mut game, 1, "Bob", "user");
    let peer = "127.0.0.1:1".parse().unwrap();
    let at = (19, 10, 0);
    game.positions.insert(1, (18.5, 10.5, 0.0));
    game.setup_m7_options("SafehouseAllowTrepass=false", None, None)
        .unwrap();
    assert!(!game.house_interaction_allowed(1, 19, 10));
    let request = door_packet(true);
    let door = nec_proto::timed_action::ObjectRef { x: 19, y: 10, z: 0, index: 1 };
    assert!(game.toggle_door(1, 1, door).is_err());
    game.on_sync_iso_object(peer, Some(1), &request);
    assert_eq!(door_of(game.inventory.store(), at, 1), None);
    game.setup_m7_options("SafehouseAllowTrepass=true", None, None)
        .unwrap();
    assert!(!game.house_interaction_allowed(1, 19, 10));
    game.positions.insert(1, (28.5, 10.5, 0.0));
    assert!(game.toggle_door(1, 1, door).is_err());
    game.on_sync_iso_object(peer, Some(1), &request);
    assert_eq!(door_of(game.inventory.store(), at, 1), None);
    game.positions.insert(1, (18.5, 10.5, 0.0));
    let locked = (false, true, true, 75);
    set_door_status(game.inventory.store_mut(), at, 1, locked, Some(73)).unwrap();
    assert!(game.toggle_door(1, 1, door).is_err());
    game.on_sync_iso_object(peer, Some(1), &request);
    assert_eq!(door_of(game.inventory.store(), at, 1), Some(locked));
    set_door_status(
        game.inventory.store_mut(),
        at,
        1,
        (false, false, false, 75),
        Some(73),
    )
    .unwrap();
    game.outbox.clear();
    game.on_sync_iso_object(peer, Some(1), &request);
    game.on_sync_iso_object(peer, Some(1), &request);
    assert_eq!(
        door_of(game.inventory.store(), at, 1),
        Some((true, false, false, 75))
    );
    assert_eq!(
        nec_game::object_state::door_health_of(game.inventory.store(), at, 1),
        Some(73)
    );
    assert_eq!(game.outbox.len(), 1);
    assert_eq!(game.outbox[0].kind, PacketType::SyncIsoObject);
    game.on_sync_iso_object(peer, Some(1), &door_packet(false));
    assert_eq!(
        door_of(game.inventory.store(), at, 1),
        Some((false, false, false, 75))
    );
    game.finish_door_attempt(1, 1, door).unwrap();
    assert_eq!(door_of(game.inventory.store(), at, 1), Some((true, false, false, 75)));
    assert_eq!(nec_game::object_state::door_health_of(game.inventory.store(), at, 1), Some(73));
}

#[test]
fn safehouse_validation_applies_policy_without_granting_invalid_edits() {
    use PacketType::*;
    let state = br#"{"factions":{},"houses":{"220":{"roster":{"title":"Home","owner":"Alice","members":{"bob":"Bob"}},"rect":{"x":10,"y":10,"w":6,"h":4},"hit_points":0,"created":900,"visited":900,"respawn":{}}},"zones":{}}"#;
    for policy in 1..=4 {
        let mut game = game();
        game.inventory.store_mut().set_meta(super::groups::KEY, state).unwrap();
        game.load_services().unwrap();
        game.setup_m7_options(&format!("AntiCheatSafeHouse={policy}"), None, None).unwrap();
        bind(&mut game, 1, "Alice", "user");
        bind(&mut game, 2, "Bob", "user");
        bind(&mut game, 3, "Cara", "user");
        bind(&mut game, 4, "Dana", "admin");
        let key = 220_i32.to_be_bytes();
        let body = |names: &[&str], tail: &[u8]| [key.as_slice(), &strings(names), tail].concat();
        game.on_group_packet(3, SafehouseRelease, &body(&[], &[1]));
        game.on_group_packet(3, SafehouseRelease, &999_i32.to_be_bytes());
        game.on_group_packet(3, SafehouseChangeOwner, &body(&["Absent"], &[]));
        game.on_group_packet(3, SafehouseChangeMember, &body(&["Alice"], &[]));
        game.on_group_packet(3, SafehouseChangeTitle, &body(&[""], &[]));
        game.on_group_packet(3, SafehouseInvite, &body(&["Bob", ""], &[]));
        assert!(!game.services.accounts.logs.contains_key("cara"));
        game.on_group_packet(3, SafehouseRelease, &key);
        assert!(game.group_chat_member(2, 5, "220"));
        assert_eq!(game.services.accounts.banned_users.contains_key("cara"), policy == 1);
        assert_eq!(game.services.accounts.users["cara"].kicks, i32::from(policy == 2));
        assert_eq!(game.has_login(3), policy >= 3);
        assert_eq!(game.services.accounts.logs.contains_key("cara"), policy != 4);
        if policy != 3 { continue; }
        for (kind, payload, reason) in [
            (SafehouseChangeMember, body(&["Bob"], &[]), "sender is not owner"),
            (SafehouseChangeRespawn, body(&["Cara"], &[1]), "not member"),
            (SafehouseChangeTitle, body(&["New"], &[]), "owner not found"),
            (SafehouseChangeOwner, body(&["Cara"], &[]), "owner not found"),
            (SafehouseInvite, body(&["Bob", "Cara"], &[]), "owner not found"),
            (SafehouseAccept, body(&["Bob", "Alice"], &[1]), "player not found"),
        ] {
            // Isolate each reason outside the shared activity-log window.
            game.skew_ms += 1_001;
            game.on_group_packet(3, kind, &payload);
            let log = &game.services.accounts.logs["cara"].last().unwrap().text;
            assert!(log.contains(reason) && log.contains(&format!("{kind:?}")), "{log}");
            assert!(game.group_chat_member(2, 5, "220"));
        }
        game.on_group_packet(2, SafehouseAccept, &body(&["Bob", "Alice"], &[1]));
        assert!(game.services.accounts.logs["bob"].last().unwrap().text.contains("already member"));
        game.outbox.clear();
        for (id, kind, payload) in [
            (2, SafehouseChangeRespawn, body(&["Bob"], &[1])),
            (1, SafehouseChangeRespawn, body(&["Bob"], &[0])),
            (4, SafehouseChangeTitle, body(&["Updated"], &[])),
        ] {
            game.on_group_packet(id, kind, &payload);
        }
        assert_eq!(game.outbox.iter().filter(|m| m.kind == SafehouseSync).count(), 3);
    }
}

#[test]
fn safehouse_claim_checks_age_residence_and_occupants_at_commit() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
    let mut game = game();
    game.set_world(data.world.clone());
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    game.setup_m7_options(
        "PlayerSafehouse=true\nSafehouseDaySurvivedToClaim=1\nSafehouseAllowNonResidential=false",
        None,
        None,
    )
    .unwrap();
    let claim = |game: &mut Game, id: i16, pos: (f32, f32, f32), accepted: bool| {
        game.positions.insert(id, pos);
        let mut bytes = id.to_be_bytes().to_vec();
        put_utf(&mut bytes, "Home");
        for value in [pos.0, pos.1, pos.2] {
            bytes.extend(value.to_be_bytes());
        }
        game.outbox.clear();
        game.on_group_packet(id, PacketType::SafehouseClaim, &bytes);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|m| m.kind == PacketType::SafehouseSync)
                .count(),
            usize::from(accepted),
            "claim by {id} at {pos:?}"
        );
    };
    let home = (10779.0, 9424.0, 0.0);
    let shed = (10728.0, 9410.0, 0.0);
    game.bodies.get_mut(&1).unwrap().condition.hours_survived = 23.999;
    claim(&mut game, 1, home, false);
    game.bodies.get_mut(&1).unwrap().condition.hours_survived = 24.0;
    claim(&mut game, 1, shed, false);
    game.positions.insert(2, (10775.0, 9416.0, 0.0));
    claim(&mut game, 1, home, false);
    game.positions.insert(2, (10755.0, 9418.0, 0.0));
    // With no other occupants, the regional spawn alone prevents this claim.
    data.spawn_regions = vec![nec_game::SpawnRegionData {
        name: "Cedar".into(),
        file: String::new(),
        points: vec![("unemployed".into(), vec![(10779.0, 9424.0, 0.0)])],
    }];
    game.set_spawn_buildings(&data);
    claim(&mut game, 1, home, false);
    data.spawn_regions.clear();
    game.set_spawn_buildings(&data);
    claim(&mut game, 1, home, true);
    game.positions.insert(1, (10755.0, 9418.0, 0.0));
    game.bodies.get_mut(&2).unwrap().condition.hours_survived = 24.0;
    claim(&mut game, 2, home, false);
    assert!(game.belongs_to_safehouse_at(1, 10779, 9424));
    assert!(!game.belongs_to_safehouse_at(2, 10779, 9424));
    game.setup_m7_options(
        "PlayerSafehouse=true\nSafehouseDaySurvivedToClaim=1\nSafehouseAllowNonResidential=true",
        None,
        None,
    )
    .unwrap();
    assert!(game.has_login(1) && game.has_login(2));
    assert!(!game.services.accounts.logs.contains_key("alice"));
    assert!(!game.services.accounts.logs.contains_key("bob"));
    game.setup_m7_options("PlayerSafehouse=true\nSafehouseDaySurvivedToClaim=1\nSafehouseAllowNonResidential=true\nAntiCheatSafeHouse=3",
        None, None).unwrap();
    claim(&mut game, 1, shed, false);
    assert!(game.services.accounts.logs["alice"].last().unwrap().text.contains("already member"));
    game.positions.insert(1, (10755.0, 9418.0, 0.0));
    claim(&mut game, 2, shed, true);
}

#[test]
fn safehouse_editor_assigns_the_selected_online_owner_only_after_commit() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut data = nec_game::GameData::load_default(&media, "Muldraugh, KY").unwrap();
    game.set_world(data.world.clone());
    game.setup_m7_options("PlayerSafehouse=true", None, Some(&media)).unwrap();
    game.set_spawn_buildings(&data);
    bind(&mut game, 8, "Porter", "admin");
    bind(&mut game, 0, "Cedar", "user");
    bind(&mut game, 4, "Oak", "user");
    let claim = |caller, owner: i16, x, game: &mut Game| {
        let mut body = owner.to_be_bytes().to_vec();
        put_utf(&mut body, "Meadow");
        for value in [x, 9430, 6, 4] {
            put_i32(&mut body, value);
        }
        game.on_group_packet(caller, PacketType::SafezoneClaim, &body);
    };
    claim(4, 0, 10760, &mut game);
    claim(8, 999, 10760, &mut game);
    game.services.online.get_mut(&4).unwrap().joined = false;
    claim(8, 4, 10760, &mut game);
    game.services.online.get_mut(&4).unwrap().joined = true;
    fail();
    claim(8, 4, 10760, &mut game);
    assert!(game.outbox.is_empty());
    assert!(!game.belongs_to_safehouse_at(4, 10760, 9430));
    claim(8, 4, 10760, &mut game);
    claim(8, 4, 10770, &mut game);
    assert_eq!(game.outbox.iter().filter(|p| p.kind == PacketType::SafehouseSync).count(), 1);
    let location = b"\x00\x0dMuldraugh, KY";
    assert!(game.metadata().windows(location.len()).any(|s| s == location));
    game.load_services().unwrap();
    assert!(game.metadata().windows(location.len()).any(|s| s == location));
    assert!(game.belongs_to_safehouse_at(4, 10765, 9433));
    assert!(!game.belongs_to_safehouse_at(4, 10770, 9430));
    assert!(!game.belongs_to_safehouse_at(8, 10760, 9430));
    assert!(!game.belongs_to_safehouse_at(0, 10760, 9430));

    // A changed region selection must not rename an existing claim. Old
    // saves lacking the field acquire a name from the available regions.
    data.spawn_regions.retain(|r| r.name == "Rosewood, KY");
    game.set_spawn_buildings(&data);
    assert!(game.metadata().windows(location.len()).any(|s| s == location));
    let key = super::groups::KEY;
    let mut legacy: serde_json::Value = super::load(game.inventory.store(), key).unwrap().unwrap();
    for house in legacy["houses"].as_object_mut().unwrap().values_mut() {
        assert_eq!(house.as_object_mut().unwrap().remove("location").unwrap(), "Muldraugh, KY");
    }
    super::save(game.inventory.store_mut(), key, &legacy).unwrap();
    game.load_services().unwrap();
    game.set_spawn_buildings(&data);
    let rosewood = b"Rosewood, KY";
    assert!(game.metadata().windows(rosewood.len()).any(|s| s == rosewood));
}

#[test]
fn competing_safehouse_rectangles_have_one_durable_winner_in_either_order() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let map = std::sync::Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap());
    for (first, second, offset) in [(1_i16, 2_i16, 0), (2, 1, 0), (1, 2, 1), (2, 1, 1)] {
        let mut game = game();
        game.set_world(map.clone());
        game.setup_m7_options("AdminSafehouse=true", None, None)
            .unwrap();
        bind(&mut game, 1, "Alice", "admin");
        bind(&mut game, 2, "Bob", "admin");
        for id in [first, second] {
            let mut body = id.to_be_bytes().to_vec();
            put_utf(&mut body, "Home");
            for value in [10775 + if id == 2 { offset } else { 0 }, 9416, 6, 6] {
                put_i32(&mut body, value);
            }
            game.on_group_packet(id, PacketType::SafezoneClaim, &body);
        }
        assert_eq!(
            game.outbox
                .iter()
                .filter(|m| m.kind == PacketType::SafehouseSync)
                .count(),
            1
        );
        game.load_services().unwrap();
        assert!(game.belongs_to_safehouse_at(first, 10778, 9417));
        assert!(!game.belongs_to_safehouse_at(second, 10778, 9417));
    }
}

#[test]
fn safehouse_expiry_revokes_only_member_chats_after_the_last_visit_deadline() {
    let mut game = game();
    let state = br#"{"factions":{},"houses":{"220":{"roster":{"title":"Home","owner":"Alice","members":{"bob":"Bob"}},"rect":{"x":10,"y":10,"w":6,"h":4},"hit_points":0,"created":900,"visited":900,"respawn":{"bob":"Bob"}}},"zones":{}}"#;
    game.inventory
        .store_mut()
        .set_meta(super::groups::KEY, state)
        .unwrap();
    game.load_services().unwrap();
    game.setup_m7_options("SafeHouseRemovalTime=0", None, None)
        .unwrap();
    for (id, name) in [(1, "Alice"), (2, "Bob"), (3, "Cara")] {
        bind(&mut game, id, name, "user");
    }
    game.expire_houses_at(9_000_000);
    assert!(game.group_chat_member(1, 5, "220"));
    game.setup_m7_options("SafeHouseRemovalTime=1\nSafehouseAllowRespawn=true", None, None)
        .unwrap();
    game.positions.insert(2, (11.0, 11.0, 0.0));
    game.expire_houses_at(10_000_000);
    game.positions.insert(2, (30.0, 30.0, 0.0));
    game.positions.insert(3, (11.0, 11.0, 0.0));
    game.expire_houses_at(13_600_000);
    assert!(game.group_chat_member(2, 5, "220"));
    assert_eq!(game.safehouse_spawn(2), Some((12, 13, 0)));
    game.forget_chat_player(1);
    let setup = game.initial_chat(1);
    let (_, join) = setup
        .iter()
        .find(|(kind, body)| {
            *kind == PacketType::PlayerJoinChat && body.starts_with(&5_i32.to_be_bytes())
        })
        .unwrap();
    let mut message = join[6..10].to_vec();
    message.extend(strings(&["Alice", "Home"]));
    game.outbox.clear();
    game.on_chat(1, PacketType::ChatMessageFromPlayer, &message);
    assert!(game
        .outbox
        .iter()
        .any(|m| m.target == Target::Player(2) && m.kind == PacketType::ChatMessageToPlayer));
    game.outbox.clear();
    game.expire_houses_at(13_600_001);
    assert_eq!(game.safehouse_spawn(2), None);
    assert!(!game.services.has_safehouse_at(11, 11));
    let leaves: Vec<_> = game
        .outbox
        .iter()
        .filter(|m| m.kind == PacketType::PlayerLeaveChat)
        .collect();
    assert_eq!(leaves.len(), 2);
    for id in [1, 2] {
        assert!(leaves.iter().any(|m| m.target == Target::Player(id)
            && m.payload[..4] == join[6..10]
            && m.payload[4..] == 5_i32.to_be_bytes()));
        assert!(!game.group_chat_member(id, 5, "220"));
    }
    assert_eq!(game.outbox.iter().filter(|m| m.kind == PacketType::SafehouseRelease
        && m.payload == 220_i32.to_be_bytes()).count(), 1);
    game.outbox.clear();
    game.on_chat(1, PacketType::ChatMessageFromPlayer, &message);
    game.expire_houses_at(14_000_000);
    assert!(game.outbox.is_empty());
    game.load_services().unwrap();
    assert!(!game.services.has_safehouse_at(11, 11));
}

#[test]
fn safehouse_construction_respects_connected_members_independently_of_trespass() {
    let mut game = new_game(Box::new(MemoryStore::new()));
    let state = br#"{"factions":{},"houses":{"220":{"roster":{"title":"Home","owner":"Alice","members":{"bob":"Bob"}},"rect":{"x":10,"y":10,"w":6,"h":4},"hit_points":0,"created":900,"visited":900,"respawn":{}}},"zones":{}}"#;
    game.inventory.store_mut().set_meta(super::groups::KEY, state).unwrap();
    game.load_services().unwrap();
    bind(&mut game, 3, "Cara", "user");
    bind(&mut game, 4, "Dana", "admin");
    game.setup_m7_options("SafehouseAllowTrepass=true\nDisableSafehouseWhenOwnerConnected=true", None, None).unwrap();
    assert!(!game.house_construction_allowed(3, 11, 10));
    assert!(game.house_construction_allowed(4, 11, 10));
    bind(&mut game, 2, "Bob", "user");
    assert!(game.house_construction_allowed(2, 11, 10));
    assert!(game.house_construction_allowed(3, 11, 10));
    assert!(!game.house_interaction_allowed(3, 11, 10));
    game.setup_m7_options("SafehouseAllowTrepass=true\nDisableSafehouseWhenOwnerConnected=false", None, None).unwrap();
    assert!(!game.house_construction_allowed(3, 11, 10));
}

#[test]
fn safehouse_access_is_rechecked_at_inventory_commit_after_membership_changes() {
    let store = Box::new(MemoryStore::new());
    let mut game = new_game(store);
    let state = br#"{"factions":{},"houses":{"220":{"roster":{"title":"Home","owner":"Alice","members":{"bob":"Bob"}},"rect":{"x":10,"y":10,"w":6,"h":4},"hit_points":0,"created":900,"visited":900,"respawn":{"bob":"Bob"}}},"zones":{}}"#;
    game.inventory
        .store_mut()
        .set_meta(super::groups::KEY, state)
        .unwrap();
    game.load_services().unwrap();
    game.setup_m7_options("SafehouseAllowLoot=false\nSafehouseAllowRespawn=true\nSafehouseAllowTrepass=false\nSafeHouseRemovalTime=0", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    assert_eq!(game.safehouse_spawn(2), Some((12, 13, 0)));
    let source = ContainerId::ObjectContainer {
        x: 11,
        y: 10,
        z: 0,
        index: 1,
        container_index: 0,
    };
    assert!(game.services.storage_snapshot_allowed(1, &source));
    assert!(game.services.storage_snapshot_allowed(2, &source));
    assert!(!game.services.storage_snapshot_allowed(3, &source));
    bind(&mut game, 3, "Visitor", "user");
    assert!(!game.services.storage_snapshot_allowed(3, &source));
    let item = nec_proto::item::ItemRecord::plain(7, 4_000_000);
    game.inventory.insert_item(&source, item).unwrap();
    let request = ItemTransaction {
        id: 4,
        state: TransactionState::Request,
        player: 2,
        duration: None,
        offset: None,
        direction: None,
        extra: None,
        entries: vec![TransactionEntry {
            item_id: 4_000_000,
            source: source.clone(),
            destination: ContainerId::PlayerInventory { player: 2 },
        }],
    };
    game.on_item_transaction("127.0.0.1:9999".parse().unwrap(), 2, &request.encode());
    assert_eq!(
        ItemTransaction::decode(&game.outbox.last().unwrap().payload)
            .unwrap()
            .state,
        TransactionState::Accept
    );
    let mut kick = 220_i32.to_be_bytes().to_vec();
    put_utf(&mut kick, "Bob");
    game.on_group_packet(1, PacketType::SafehouseChangeMember, &kick);
    let sync = game.outbox.iter().find(|p| p.kind == PacketType::SafehouseSync).unwrap();
    let mut group = Reader::new(&sync.payload);
    assert_eq!(group.utf().unwrap(), "Home");
    assert_eq!(group.utf().unwrap(), "Alice");
    assert_eq!(group.i16().unwrap(), 1);
    assert_eq!(group.utf().unwrap(), "Alice");
    assert_eq!(game.safehouse_spawn(2), None);
    assert!(!game.services.house_container_allowed(2, &source));
    game.skew_ms += 120_000;
    game.tick();
    assert!(game
        .outbox
        .iter()
        .any(|p| p.kind == PacketType::ItemTransaction
            && p.target == Target::Player(2)
            && ItemTransaction::decode(&p.payload).unwrap().state == TransactionState::Reject));
    assert!(game
        .inventory
        .open_container(&source)
        .unwrap()
        .iter()
        .any(|item| item.id() == 4_000_000));
}

#[test]
fn tickets_are_private_durable_and_accept_only_one_answer() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");
    bind(&mut game, 4, "Robin", "user");
    let mut create = vec![0];
    put_utf(&mut create, "Support");
    game.on_role_packet(1, PacketType::RolesEdit, &create);
    let mut edit = vec![2];
    edit.extend(strings(&["Support", "Ticket replies"]));
    for _ in 0..4 {
        edit.extend(1f32.to_be_bytes());
    }
    put_i16(&mut edit, 2);
    edit.extend(strings(&["LoginOnServer", "AnswerTickets"]));
    game.on_role_packet(1, PacketType::RolesEdit, &edit);
    game.console_command("setaccesslevel Robin Support");
    assert!(game.has_capability(4, "AnswerTickets"));
    assert!(!game.has_capability(4, "CanSeeMessageForAdmin"));
    game.outbox.clear();
    let mut ticket = strings(&["Cara", "I need assistance"]);
    put_i32(&mut ticket, -1);
    game.on_admin_packet(2, PacketType::AddTicket, &ticket);
    let mut notice = strings(&["user Bob added a ticket <LINE> <LINE> I need assistance"]);
    for _ in 0..3 {
        put_i32(&mut notice, -1);
    }
    let notices: Vec<_> = game.outbox.iter().filter(|p| p.kind == PacketType::MessageForAdmin).collect();
    assert_eq!(notices.len(), 2);
    for id in [1, 4] {
        assert!(notices.iter().any(|p| p.target == Target::Player(id) && p.payload == notice));
    }
    assert!(game.outbox.iter().all(|p| p.target != Target::Player(3)));
    game.outbox.clear();
    game.on_admin_packet(3, PacketType::ViewTickets, &strings(&["Bob"]));
    assert_eq!(game.outbox.len(), 1);
    let private = game.outbox.pop().unwrap();
    assert_eq!(private.target, Target::Player(3));
    assert_eq!(private.kind, PacketType::ViewTickets);
    assert_eq!(private.payload, 0_i32.to_be_bytes());
    let mut answer = strings(&["Bob", "We can help"]);
    put_i32(&mut answer, 1);
    game.on_admin_packet(3, PacketType::AddTicket, &answer);
    assert!(game.outbox.is_empty());
    game.on_admin_packet(1, PacketType::AddTicket, &answer);
    assert_eq!(game.outbox.len(), 1);
    let snapshot = game.outbox.pop().unwrap().payload;
    let mut expected = 1_i32.to_be_bytes().to_vec();
    expected.extend(strings(&["Bob", "I need assistance"]));
    put_i32(&mut expected, 1);
    expected.extend([0, 1]);
    expected.extend(strings(&["Dana", "We can help"]));
    put_i32(&mut expected, 2);
    expected.extend([0]);
    assert_eq!(snapshot, expected);
    game.on_admin_packet(1, PacketType::AddTicket, &answer);
    assert!(game.outbox.is_empty());
    let mut viewed = strings(&["Dana"]);
    put_i32(&mut viewed, 1);
    game.on_admin_packet(1, PacketType::ViewedTicket, &viewed);
    let viewed_snapshot = game.outbox.pop().unwrap().payload;
    assert_ne!(viewed_snapshot, snapshot);
    let saved = game
        .inventory
        .store()
        .meta(super::admin::TICKETS_KEY)
        .unwrap();
    let mut store = MemoryStore::new();
    store.set_meta(super::admin::TICKETS_KEY, &saved).unwrap();
    let mut restarted = new_game(Box::new(store));
    restarted.load_services().unwrap();
    bind(&mut restarted, 2, "Bob", "user");
    restarted.on_admin_packet(2, PacketType::ViewTickets, &strings(&[""]));
    assert_eq!(restarted.outbox[0].payload, viewed_snapshot);
    bind(&mut restarted, 1, "Dana", "admin");
    let mut second = strings(&["Bob", "Another request"]);
    put_i32(&mut second, -1);
    restarted.on_admin_packet(2, PacketType::AddTicket, &second);
    let list = &restarted.outbox.last().unwrap().payload;
    assert_eq!(&list[..4], &2_i32.to_be_bytes());
    assert_eq!(&list[4..viewed_snapshot.len()], &viewed_snapshot[4..]);
    let remaining = list[viewed_snapshot.len()..].to_vec();
    let mut row = Reader::new(&remaining);
    assert_eq!(row.utf().unwrap(), "Bob");
    assert_eq!(row.utf().unwrap(), "Another request");
    assert_eq!(row.i32().unwrap(), 3);
    restarted.on_admin_packet(1, PacketType::RemoveTicket, &1_i32.to_be_bytes());
    let mut expected = 1_i32.to_be_bytes().to_vec();
    expected.extend(remaining);
    assert_eq!(restarted.outbox.last().unwrap().payload, expected);
    restarted.load_services().unwrap();
    bind(&mut restarted, 2, "Bob", "user");
    restarted.on_admin_packet(2, PacketType::ViewTickets, &strings(&["Bob"]));
    assert_eq!(restarted.outbox.last().unwrap().payload, expected);
}

#[test]
fn shared_map_symbols_require_authorship_and_durable_removal() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let mut add = vec![3, 0, 0, 0, 0, 0];
    put_utf(&mut add, "Bob");
    add.extend([1, 1]);
    add.extend([0; 30]);
    put_utf(&mut add, "ArrowEast");
    fail();
    game.on_map_symbol(1, &add);
    game.on_map_symbol(2, &add);
    assert!(game.outbox.is_empty());
    assert_eq!(game.map_symbol_snapshot(), [0; 5]);
    game.login_account(3, LOCAL, &login("Loading")).unwrap();
    game.outbox.clear();
    game.on_map_symbol(2, &add);
    let saved = game.map_symbol_snapshot();
    assert_eq!(game.outbox.len(), 2);
    assert_eq!(game.outbox[0].target, Target::Connection(3));
    assert_eq!(game.outbox[1].target, Target::Near);
    assert_eq!(game.outbox[0].payload, game.outbox[1].payload);
    assert_eq!(game.outbox.pop().unwrap().kind, PacketType::WorldMap);
    game.outbox.clear();
    game.on_map_symbol(1, &[4, 0, 0, 0, 1]);
    let cmd = "removemapsymbolsforuser Bob";
    assert!(game.service_command(Some(2), cmd).unwrap().contains("has not right"));
    assert_eq!(game.console_command("removemapsymbolsforuser bob"), "removed 0 symbols");
    fail();
    assert_eq!(game.console_command(cmd), "Map symbol removal failed.");
    assert!(game.outbox.is_empty());
    assert_eq!(game.map_symbol_snapshot(), saved);
    let mut reopened = Game::new(game.inventory);
    reopened.load_services().unwrap();
    assert_eq!(reopened.map_symbol_snapshot(), saved);
    assert_eq!(reopened.console_command(cmd), "removed 1 symbols");
    assert_eq!(reopened.outbox.last().unwrap().payload, [4, 0, 0, 0, 1]);
    assert_eq!(reopened.console_command(cmd), "removed 0 symbols");
    let mut empty = Game::new(reopened.inventory);
    empty.load_services().unwrap();
    assert_eq!(empty.map_symbol_snapshot(), [0; 5]);
}

#[test]
fn stock_account_names_and_optional_console_password_are_distinct_from_login() {
    let mut g = game();
    bind(&mut g, 1, "Dana", "admin");
    for invalid in ["A", "AdminCrew", "ADMIN", "Odd.Name", "A/B", "A\\B", "A;B",
        "A@B", "A$B", "A,B", "A'B", "A?B", "A\0B", "A\"B",
        "Clerk1234567890123456789012345678"] {
        assert!(!super::accounts::stock_name(invalid), "{invalid}");
        assert_eq!(g.login_account(2, LOCAL, &login(invalid)).unwrap_err(), "InvalidUsername");
        assert!(!g.services.accounts.users.contains_key(&canonical(invalid)));
    }
    assert!(super::accounts::stock_name("admin"));
    for name in ["Clerk+Two", "Clerk:Four", "Clerk!Two", "Map Clerk", "MintRed",
                 "Clerk123456789012345678901234567", "RenéTest", "Clerk™"] {
        assert_eq!(g.console_command(&format!("adduser \"{name}\"")),
                   format!("User {name} created without password"));
        assert!(g.services.accounts.users.contains_key(&canonical(name)));
    }
    assert_eq!(g.console_command("adduser mintred"), "A user with this name already exists");
    assert_eq!(g.login_account(2, LOCAL, &login("Clerk+Two")).unwrap_err(), "UserPasswordRequired");
    assert_eq!(g.service_command(Some(1), "adduser Renée").unwrap(),
               "User Renée created without password");
    assert_eq!(g.login_account(2, LOCAL, &login("RenéTest")).unwrap_err(), "NonAsciiCharacters");
    assert_eq!(g.console_command("setpassword RenéTest necrod-fixture"), "Account updated.");
    g.setup_m7_options("AllowNonAsciiUsername=true", None, None).unwrap();
    g.load_services().unwrap();
    assert_eq!(g.login_account(2, LOCAL, &login("RenéTest")).unwrap(), "RenéTest");
    let wide = "界".repeat(32);
    assert!(super::accounts::stock_name(&wide));
    assert!(super::accounts::stock_name(&"😀".repeat(16)));
    assert!(!super::accounts::stock_name(&"😀".repeat(17)));
    assert_eq!(g.login_account(3, LOCAL, &login(&wide)).unwrap(), wide);
}

#[test]
fn optional_console_adduser_never_reclaims_a_removed_identity_or_logs_a_secret() {
    let dir = std::env::temp_dir().join(format!("necrod-create-log-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut g = new_game(store);
    g.setup_m7_options("", Some(&dir.join("options.ini")), None).unwrap();
    let log = dir.join("admin.log");
    fail();
    assert_eq!(g.console_command("adduser Temp"), "Account change failed.");
    assert!(!g.services.accounts.users.contains_key("temp"));
    assert!(!log.exists());
    assert_eq!(g.console_command("adduser Temp necrod-fixture"), "Account updated.");
    g.console_command("removeuserfromwhitelist Temp");
    assert_eq!(g.console_command("adduser Temp"), "Trusted provisioning required");
    assert!(g.services.accounts.dropped.contains_key("temp"));
    assert_eq!(g.console_command("adduser Other"), "User Other created without password");
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("System created user Temp with password"));
    assert!(text.contains("System created user Other without password"));
    assert_eq!(text.matches("created user").count(), 2);
    assert!(!text.contains("necrod-fixture"));
    std::fs::remove_file(log).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn client_account_commands_protect_secrets_and_only_revoke_after_commit() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    for line in ["adduser Other necrod-fixture", "setpassword Alice necrod-fixture"] {
        let reply = game.service_command(Some(2), line).unwrap();
        assert!(reply.contains("has not right") && !reply.contains("necrod-fixture"));
    }
    assert!(!game.services.accounts.users.contains_key("other"));
    assert_eq!(game.service_command(Some(1), "adduser \"River Vale\"").unwrap(),
               "User River Vale created without password");
    assert_eq!(game.login_account(3, LOCAL, &login("River Vale")).unwrap_err(), "UserPasswordRequired");
    assert_eq!(game.service_command(Some(1), "adduser \"river vale\"").unwrap(),
               "A user with this name already exists");
    assert_eq!(game.service_command(Some(1), "setpassword \"River Vale\" necrod-fixture").unwrap(),
               "Password updated.");
    assert_eq!(game.login_account(3, LOCAL, &login("River Vale")).unwrap(), "River Vale");
    game.mark_services_joined(3);
    let cmd = "setpassword \"River Vale\" another-fixture";
    fail();
    assert_eq!(game.service_command(Some(1), cmd).unwrap(), "Account change failed.");
    assert!(game.has_login(3));
    assert_eq!(game.service_command(Some(1), cmd).unwrap(), "Password updated.");
    assert!(!game.has_login(3));
    let mut reopened = Game::new(game.inventory);
    reopened.load_services().unwrap();
    let saved = reopened.inventory.store().meta(ACCOUNTS_KEY).unwrap();
    for secret in [FIXTURE_VERIFIER, "necrod-fixture", "another-fixture"] {
        assert!(!String::from_utf8_lossy(&saved).contains(secret));
    }
    assert_eq!(reopened.login_account(4, LOCAL, &login("River Vale")).unwrap_err(),
               "InvalidUsernamePassword");
    let mut new_login = login("River Vale");
    new_login.password = super::accounts::stock_token("another-fixture").unwrap();
    assert_eq!(reopened.login_account(5, LOCAL, &new_login).unwrap(), "River Vale");
}

#[test]
fn client_password_change_is_bound_to_the_caller_and_cannot_clear_recovery() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.services.accounts.users.get_mut("bob").unwrap().set_password(Some(FIXTURE_VERIFIER)).unwrap();
    assert_eq!(game.service_command(Some(2), "changepwd wrong new").unwrap(),
               "Wrong password for user Bob");
    assert!(game.has_login(2));
    let change = format!("changepwd {FIXTURE_VERIFIER} new-fixture");
    assert_eq!(game.service_command(Some(2), &change).unwrap(), "Password updated.");
    assert!(!game.has_login(2));
    assert!(game.has_login(1));
    game.services.accounts.users.get_mut("bob").unwrap().reset_password();
    assert_eq!(game.service_command(Some(1), "setpassword Bob ignored").unwrap(),
               "Trusted provisioning required");
    assert!(game.services.accounts.users["bob"].requires_recovery());
}

#[test]
fn account_panel_separates_audit_from_history_and_deletes_incidents_atomically() {
    let dir = std::env::temp_dir().join(format!("necrod-user-log-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    game.setup_m7_options("", Some(&dir.join("options.ini")), None).unwrap();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let send = |game: &mut Game, id, action, arg: &str| {
        let mut body = vec![action];
        body.extend(strings(&["Mint", arg]));
        game.outbox.clear();
        game.on_admin_packet(id, PacketType::NetworkUserAction, &body);
    };
    send(&mut game, 2, 0, "");
    assert!(game.outbox.is_empty());
    assert!(!game.services.accounts.users.contains_key("mint"));
    send(&mut game, 1, 0, "");
    game.services.accounts.users.get_mut("mint").unwrap().totp_secret = Some("fixture".into());
    for (op, value) in [(4, FIXTURE_VERIFIER), (2, ""), (3, "")] {
        send(&mut game, 1, op, value);
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox[0].kind, PacketType::NetworkUsers);
        assert_eq!(game.outbox[0].target, Target::Player(1));
    }
    let mint = &game.services.accounts.users["mint"];
    assert!(mint.totp_secret.is_none() && mint.requires_recovery());
    assert!(!game.services.accounts.logs.contains_key("mint"));
    game.services.accounts.log("mint", "WarningPoint", "test", "Dana", 3);
    game.services.accounts.log("bob", "WarningPoint", "keep", "Dana", 1);
    let path = dir.join("admin.log");
    let audit = std::fs::read_to_string(&path).unwrap();
    assert_eq!(audit.lines().count(), 4);
    assert!(!audit.contains(FIXTURE_VERIFIER));
    send(&mut game, 2, 1, "");
    assert!(game.outbox.is_empty());
    fail();
    send(&mut game, 1, 1, "");
    assert!(game.outbox.is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), audit);
    assert_eq!(game.services.accounts.user_counters("mint")[0], 3);
    assert!(game.services.accounts.users.contains_key("mint"));
    send(&mut game, 1, 1, "");
    assert!(std::fs::read_to_string(&path).unwrap().contains("Dana deleted account Mint"));
    let mut reopened = Game::new(game.inventory);
    reopened.load_services().unwrap();
    let accounts = &reopened.services.accounts;
    assert!(!accounts.users.contains_key("mint"));
    assert!(!accounts.logs.contains_key("mint"));
    assert_eq!(accounts.user_counters("bob")[0], 1);
    assert!(accounts.retired.contains("mint"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn password_management_supports_stock_empty_add_and_revokes_after_reset() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    for (action, value) in [(0, ""), (4, FIXTURE_VERIFIER)] {
        let mut body = vec![action];
        body.extend(strings(&["Bob", value]));
        game.on_admin_packet(1, PacketType::NetworkUserAction, &body);
    }
    assert_eq!(
        game.login_account(2, LOCAL, &login("Bob")).as_deref(),
        Ok("Bob")
    );
    game.mark_services_joined(2);
    game.outbox.clear();
    let mut reset = vec![3];
    reset.extend(strings(&["Bob", ""]));
    game.on_admin_packet(1, PacketType::NetworkUserAction, &reset);
    assert!(!game.has_login(2));
    assert!(game
        .outbox
        .iter()
        .any(|p| p.kind == PacketType::Kicked && p.target == Target::Player(2)));
    let mut update = vec![4];
    update.extend(strings(&["Bob", FIXTURE_VERIFIER]));
    game.on_admin_packet(1, PacketType::NetworkUserAction, &update);
    assert_eq!(
        game.login_account(2, LOCAL, &login("Bob")).unwrap_err(),
        "UserPasswordRequired"
    );
}

#[test]
fn role_edits_from_low_role_cannot_grant_authority_or_publish_a_new_snapshot() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let mut new_role = vec![0];
    new_role.extend(strings(&["Trial"]));
    game.on_role_packet(2, PacketType::RolesEdit, &new_role);
    assert!(game.outbox.is_empty());
    game.on_role_packet(1, PacketType::RolesEdit, &new_role);
    let before_banned = |game: &Game| {
        let accounts = &game.services.accounts;
        accounts.role("Trial").unwrap().position < accounts.role("banned").unwrap().position
    };
    assert!(before_banned(&game));
    assert_eq!(game.outbox.len(), 2);
    for id in [1, 2] {
        assert!(game.outbox.iter().any(|m| m.target == Target::Player(id)
            && m.kind == PacketType::Roles
            && m.payload == game.services.accounts.snapshot()));
    }
    game.outbox.clear();
    game.on_role_packet(2, PacketType::RequestRoles, &[]);
    assert!(game.outbox.is_empty());
    for (direction, first) in [(1u8, false), (255, true)] {
        let mut movement = vec![4, direction];
        movement.extend(strings(&["Trial"]));
        game.on_role_packet(1, PacketType::RolesEdit, &movement);
        assert_eq!(before_banned(&game), first);
        assert_eq!(game.outbox.len(), 2);
        game.outbox.clear();
    }
    let mut invalid = new_role.clone();
    invalid.push(255);
    game.outbox.clear();
    game.on_role_packet(1, PacketType::RolesEdit, &invalid);
    assert!(game.outbox.is_empty());
}

#[test]
fn safehouse_commands_bind_invites_and_publish_only_committed_rosters() {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    let state = br#"{"factions":{},"houses":{"220":{"roster":{"title":"Oak Cottage","owner":"Alice","members":{}},"rect":{"x":10,"y":10,"w":6,"h":4},"hit_points":0,"created":900,"visited":900,"respawn":{}}},"zones":{}}"#;
    game.inventory.store_mut().set_meta(super::groups::KEY, state).unwrap();
    game.load_services().unwrap();
    game.setup_m7_options("SafehouseAllowTrepass=false", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Dana", "admin");
    let invite = r#"addtosafehouse "Oak Cottage" Bob"#;
    let kick = r#"kickfromsafehouse "Oak Cottage" Bob"#;
    let release = r#"releasesafehouse "Oak Cottage""#;
    for line in [invite, kick, release] {
        game.on_receive_command(1, &strings(&[&format!("/{line}")]));
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox.pop().unwrap().target, Target::Player(1));
    }
    assert_eq!(game.console_command("releasesafehouse oak"), "Safehouse oak not found");
    assert!(game.console_command(invite).contains("invited"));
    let offer = game.outbox.pop().unwrap();
    assert_eq!(offer.kind, PacketType::SafehouseInvite);
    assert_eq!(offer.target, Target::Player(2));
    let mut reply = 220_i32.to_be_bytes().to_vec();
    reply.extend(strings(&["Bob", "admin"]));
    assert_eq!(offer.payload, reply);
    reply.push(1);
    game.on_group_packet(3, PacketType::SafehouseAccept, &reply);
    backing.fail_next_store_commit();
    game.on_group_packet(2, PacketType::SafehouseAccept, &reply);
    assert!(game.outbox.is_empty());
    assert!(!game.group_chat_member(2, 5, "220"));
    game.on_group_packet(2, PacketType::SafehouseAccept, &reply);
    assert!(game.group_chat_member(2, 5, "220"));
    assert!(game.outbox.iter().any(|m| m.kind == PacketType::SafehouseAccept && m.target == Target::Near));
    game.outbox.clear();
    game.positions.insert(2, (11.5, 12.5, 0.0));
    game.bodies.get_mut(&2).unwrap().condition.asleep = true;
    backing.fail_next_store_commit();
    assert_eq!(game.console_command(kick), "Unable to save safehouse.");
    assert!(game.outbox.is_empty());
    assert!(game.group_chat_member(2, 5, "220"));
    assert!(game.console_command(kick).contains("kicked"));
    assert_eq!(game.positions[&2], (9.0, 9.0, 0.0));
    assert!(!game.bodies[&2].condition.asleep);
    assert!(!game.group_chat_member(2, 5, "220"));
    assert!(game.console_command(invite).contains("invited"));
    game.outbox.clear();
    backing.fail_next_store_commit();
    assert_eq!(game.console_command(release), "Unable to save safehouse.");
    assert!(game.outbox.is_empty());
    assert!(game.console_command(release).contains("released"));
    game.outbox.clear();
    game.on_group_packet(2, PacketType::SafehouseAccept, &reply);
    assert!(game.outbox.is_empty());
    game.load_services().unwrap();
    assert!(!game.services.has_safehouse_at(11, 12));
}

#[test]
fn noclip_policy_tracks_authored_windows_both_ways_and_corrects_only_the_sender() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut game = game();
    game.set_world(std::sync::Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap()));
    bind(&mut game, 1, "Alice", "user");
    let a = (10752, 9413, 0);
    let b = (10751, 9413, 0);
    let index = game.site(a).unwrap().sprites.iter().position(|&sprite| {
        matches!(game.map.as_ref().unwrap().tiles().class_of(sprite),
            Some(nec_world::ObjectClass::Window(w)) if !w.north)
    }).unwrap() as i16;
    game.positions.insert(1, (10751.5, 9413.5, 0.0));
    let next = (10752.5, 9413.5, 0.0);
    assert!(!game.reject_blocked_motion(1, next, -1, PacketType::PlayerUpdateReliable));
    game.setup_m7_options("AntiCheatNoClip=3", None, None).unwrap();
    assert!(game.reject_blocked_motion(1, next, -1, PacketType::PlayerUpdateReliable));
    assert_eq!(game.positions[&1], (10751.5, 9413.5, 0.0));
    let corrections: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::Teleport).collect();
    assert_eq!(corrections.len(), 1);
    assert_eq!(corrections[0].target, Target::Player(1));
    assert_eq!(corrections[0].payload, nec_proto::command::encode_teleport(1, 10751.5, 9413.5, 0.0));
    assert!(game.blocked_passage(1, a, b).is_some());
    game.clip_get_up_state(1, true);
    assert!(!game.reject_blocked_motion(1, next, -1, PacketType::PlayerUpdateReliable));
    game.clip_get_up_state(1, false);
    game.validation_teleport(1);
    assert!(!game.reject_blocked_motion(1, next, -1, PacketType::PlayerUpdateReliable));
    game.skew_ms += 501;
    assert!(game.reject_blocked_motion(1, next, -1, PacketType::PlayerUpdateReliable));
    let mut pane = game.authored_window_state(a, index, false);
    for (open,destroyed,allowed) in [(true,false,true),(false,false,false),(false,true,true)] {
        pane.open=open;
        pane.destroyed=destroyed;
        nec_game::object_state::set_window_sync(game.inventory.store_mut(), a, index, &pane).unwrap();
        assert_eq!(game.blocked_passage(1, a, b).is_none(),allowed);
        assert_eq!(game.blocked_passage(1, b, a).is_none(),allowed);
    }
    assert!(game.has_login(1));
}

#[test]
fn noclip_policy_checks_long_motion_and_staff_modes_on_installed_terrain() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut game = game();
    game.set_world(std::sync::Arc::new(nec_game::WorldMap::open(&media, "Muldraugh, KY").unwrap()));
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "admin");
    game.setup_m7_options("AntiCheatNoClip=2", None, None).unwrap();
    for id in [1,2] {game.positions.insert(id,(10765.5,9424.5,0.0));}
    let next=(10769.5,9424.5,0.0);
    assert_eq!(game.blocked_passage(1,(10765,9424,0),(10769,9424,0)),Some("Long"));
    assert!(!game.reject_blocked_motion(1,(10765.9,9424.9,0.0),-1, PacketType::PlayerUpdateReliable));
    game.services.online.get_mut(&2).unwrap().extra[17]=1;
    assert!(!game.reject_blocked_motion(2,next,-1, PacketType::PlayerUpdateReliable));
    game.services.online.get_mut(&2).unwrap().extra[17]=0;
    assert!(game.reject_blocked_motion(2,next,-1, PacketType::PlayerUpdateReliable));
    for n in 1..=4 {
        assert!(game.reject_blocked_motion(1,next,-1, PacketType::PlayerUpdateReliable));
        assert_eq!(game.has_login(1), n<4);
        assert_eq!(game.services.accounts.logs["alice"][0].text,
            "PlayerPacketReliable: Long blocked (10765,9424,0) => (10769,9424,0) len=4.000000");
    }
}

#[test]
fn movement_modes_respect_authoritative_god_state_and_role_transitions() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    game.setup_m7_options("AntiCheatPermission=3", None, None).unwrap();
    let kind = PacketType::PlayerUpdateReliable;
    let god = 1 << 10;
    let debug = 1 << 11;
    game.console_command("godmodplayer Alice -true");
    assert!(game.player_god_mode(1));
    assert!(!game.reject_player_mode(1, god, kind, 50_000));
    assert!(game.reject_player_mode(1, debug, kind, 50_000));
    game.console_command("godmodplayer Alice -false");
    assert!(!game.player_god_mode(1));
    assert!(!game.reject_player_mode(1, god, kind, game.now_ms()));
    assert!(game.reject_player_mode(1, god, kind, game.now_ms() + 501));
    assert!(game.reject_player_mode(2, god, kind, game.now_ms()));
    game.console_command("setaccesslevel Alice admin");
    assert!(!game.reject_player_mode(1, god | debug, kind, 50_000));
    game.console_command("setaccesslevel Alice user");
    assert!(!game.reject_player_mode(1, debug, kind, game.now_ms()));
    game.role_changed_at(1, 10_000);
    assert!(!game.reject_player_mode(1, debug, kind, 12_000));
    assert!(game.reject_player_mode(1, debug, kind, 12_001));
    assert!(game.has_login(1));
}

#[test]
fn movement_modes_filter_both_channels_before_motion_and_count_separately() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    game.setup_m7_options("AntiCheatPermission=3", None, None).unwrap();
    let send = |game: &mut Game, kind, flags: i16, x| {
        let mut bytes = nec_proto::zombie::PlayerPosition {
            player: 1, x, y: 10.0, z: 0.0,
        }.disconnected_snapshot(&[]);
        let end = bytes.len();
        bytes[end-3] = 0;
        bytes[28..30].copy_from_slice(&flags.to_be_bytes());
        game.on_player_motion(kind, 1, &bytes);
    };
    send(&mut game, PacketType::PlayerUpdateReliable, 1 << 3, 10.0);
    send(&mut game, PacketType::PlayerUpdateReliable, 1 << 10, 11.0);
    send(&mut game, PacketType::PlayerUpdateUnreliable, 1 << 11, 12.0);
    assert_eq!(game.positions[&1].0, 10.0);
    assert_eq!(game.services.online[&1].validation.user_log_counters(), [("Power", 2)]);
    game.setup_m7_options("AntiCheatPermission=4", None, None).unwrap();
    send(&mut game, PacketType::PlayerUpdateUnreliable, 1 << 10, 13.0);
    assert_eq!(game.positions[&1].0, 13.0);
    assert!(!game.player_god_mode(1));
    game.setup_m7_options("AntiCheatPermission=2", None, None).unwrap();
    send(&mut game, PacketType::PlayerUpdateReliable, 1 << 10, 14.0);
    assert!(!game.has_login(1));
}

#[test]
fn speed_validation_rejects_both_player_channels_and_resets_after_teleport() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    game.start_validation(1, 0);
    let send = |game: &mut Game, time, kind, x| {
        game.skew_ms = time;
        let mut bytes = nec_proto::zombie::PlayerPosition {
            player: 1, x, y: 10.0, z: 0.0,
        }.disconnected_snapshot(&[]);
        let end = bytes.len();
        bytes[end-3] = 0;
        game.on_player_motion(kind, 1, &bytes);
    };
    send(&mut game, 16_000, PacketType::PlayerUpdateReliable, 10.0);
    send(&mut game, 17_200, PacketType::PlayerUpdateUnreliable, 45.0);
    assert_eq!(game.positions[&1].0, 10.0);
    send(&mut game, 17_250, PacketType::PlayerUpdateReliable, 46.0);
    assert_eq!(game.positions[&1].0, 10.0);
    assert!(game.teleport_service_player(1, (110.0, 10.0, 0.0)));
    send(&mut game, 19_000, PacketType::PlayerUpdateUnreliable, 110.0);
    // Both reports count toward the kick, only one is logged within 50 ms.
    assert_eq!(game.services.accounts.logs["alice"].len(), 1);
    send(&mut game, 35_000, PacketType::PlayerUpdateReliable, 110.0);
    send(&mut game, 36_500, PacketType::PlayerUpdateReliable, 170.0);
    assert!(game.has_login(1));
    send(&mut game, 36_510, PacketType::PlayerUpdateUnreliable, 170.0);
    assert!(!game.has_login(1));
}

#[test]
fn speed_validation_respects_global_switch_roles_and_vehicle_setting() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "admin");
    game.setup_m7_options("SpeedLimit=30.5", None, None).unwrap();
    for player in [1,2] {
        game.start_validation(player,0);
        let sample = |g: &mut Game, now, x| g.speed_limit_exceeded(player, player, now, [x, 1.0], true, None);
        assert!(!sample(&mut game,15_000,500.0));
        assert!(!sample(&mut game,15_001,10.0));
        assert!(!sample(&mut game,16_001,200.0));
        assert!(!sample(&mut game,17_001,71.0));
        assert_eq!(sample(&mut game,19_001,133.0),player==1);
    }
    game.setup_m7_options("AntiCheatSpeed=4", None, None).unwrap();
    assert!(!game.speed_limit_exceeded(1, 1, 19_002, [133.0, 1.0], true, None));
}

#[test]
fn player_validation_timeout_uses_four_periods_and_resets_on_motion() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    game.start_validation(1, 0);
    game.tick_validation(30_000);
    assert!(!game.services.accounts.logs.contains_key("alice"));
    game.skew_ms = 25_000;
    assert!(game.on_player_update(1, &crate::game::tests::player_update(1, 3.0, 4.0)));
    game.tick_validation(31_000);
    assert!(!game.services.accounts.logs.contains_key("alice"));
    for time in [56_000, 86_000, 116_000] {
        game.tick_validation(time);
        assert!(game.has_login(1));
    }
    game.tick_validation(146_000);
    assert!(!game.has_login(1));
}

#[test]
fn validation_cooldown_includes_loading_and_preserves_its_phase() {
    let mut game = game();
    game.setup_m7_options("AntiCheatPacketException=3\nAntiCheatPlayer=4", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    let online = game.services.online.get_mut(&1).unwrap();
    online.validation = super::validation::State::connected(10_000);
    online.joined = false;
    game.tick_validation(160_001);
    game.start_validation(1, 200_000);
    game.mark_services_joined(1);
    game.packet_failure(1, "PacketType", "unknown");
    let counters = |game: &Game| game.services.online[&1].validation.user_log_counters();
    game.tick_validation(310_000);
    assert_eq!(counters(&game), [("PacketType", 1)]);
    game.tick_validation(310_001);
    assert_eq!(counters(&game), [("PacketType", 0)]);
}

#[test]
fn player_validation_skips_loading_death_and_fast_forward() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    game.start_validation(1, 0);
    game.services.online.get_mut(&1).unwrap().joined = false;
    game.tick_validation(31_000);
    game.mark_services_joined(1);
    game.dead.insert(1);
    game.tick_validation(62_000);
    game.dead.remove(&1);
    game.clock_fast_forward = true;
    game.tick_validation(93_000);
    game.clock_fast_forward = false;
    game.tick_validation(123_000);
    assert!(!game.services.accounts.logs.contains_key("alice"));
    game.tick_validation(123_001);
    assert_eq!(game.services.accounts.logs["alice"].len(), 1);
}

#[test]
fn validation_log_window_is_shared_but_does_not_delay_kicks() {
    let mut timer = super::validation::State::default();
    assert!(timer.should_log(0));
    assert!(!timer.should_log(1000));
    assert!(timer.should_log(1001));
    let mut game = game();
    game.setup_m7_options("AntiCheatPacketException=3", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "user");
    game.packet_failure(1, "PacketType", "unknown");
    game.packet_failure(1, "PacketException", "error");
    game.packet_failure(2, "PacketException", "error");
    assert_eq!(game.services.accounts.logs["alice"].len(), 1);
    assert_eq!(game.services.accounts.logs["bob"][0].text, "error");
    game.skew_ms += 1100;
    game.packet_failure(1, "PacketType", "unknown");
    assert_eq!(game.services.accounts.logs["alice"][0].amount, 2);
    game.setup_m7_options("AntiCheatPacketException=2", None, None).unwrap();
    game.packet_failure(1, "PacketException", "error");
    assert!(!game.has_login(1));
    let rows = &game.services.accounts.logs["alice"];
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].kind, "Kicked");
    assert_eq!(rows[1].text, "error");
}

#[test]
fn packet_failures_observe_live_policy_and_staff_exemption() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "admin");
    game.packet_failure(1, "PacketType", "unknown");
    assert!(!game.services.accounts.logs.contains_key("alice"));
    game.setup_m7_options("AntiCheatPacketException=3", None, None).unwrap();
    game.packet_failure(1, "PacketType", "unknown");
    assert_eq!(game.services.accounts.logs["alice"].last().unwrap().kind, "SuspiciousActivity");
    assert!(game.has_login(1));
    game.setup_m7_options("AntiCheatPacketException=1", None, None).unwrap();
    for player in [2, 1] {
        game.packet_failure(player, "PacketRakNet", "unknown");
    }
    assert!(game.has_login(2));
    assert!(!game.has_login(1));
    assert!(game.services.accounts.banned_users.contains_key("alice"));
    assert!(!game.services.accounts.banned_users.contains_key("bob"));
}

#[test]
fn xp_validation_uses_join_and_admin_baselines_and_requires_two_reports() {
    let mut game = game();
    game.setup_m7_options("AntiCheatPlayer=4", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    game.bodies.get_mut(&1).unwrap().condition.doctor_xp = 4500.0;
    game.start_validation(1, 0);
    game.tick_validation(60_001);
    assert!(!game.services.accounts.logs.contains_key("alice"));
    assert!(game.console_command("addxp Alice Doctor=3000").starts_with("Added"));
    game.tick_validation(120_001);
    assert!(!game.services.accounts.logs.contains_key("alice"));
    game.bodies.get_mut(&1).unwrap().condition.doctor_xp += 251.0;
    game.tick_validation(180_000);
    assert!(!game.services.accounts.logs.contains_key("alice"));
    game.tick_validation(180_001);
    assert_eq!(game.services.accounts.logs["alice"].last().unwrap().kind, "SuspiciousActivity");
    assert!(game.has_login(1));
    game.bodies.get_mut(&1).unwrap().condition.doctor_xp += 251.0;
    game.tick_validation(240_001);
    assert!(!game.has_login(1));
    assert_eq!(game.services.accounts.users["alice"].kicks, 1);
}

#[test]
fn xp_validation_respects_boosts_sandbox_and_trait_categories() {
    let mut game = game();
    game.setup_m7_options("AntiCheatPlayer=4", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    let desc = nec_proto::default_survivor_desc("Alice", "Doe");
    let boosts = [("Woodwork".to_owned(), 2), ("Fitness".to_owned(), 5)].into();
    game.descriptors.insert(1, nec_proto::player::survivor_desc_with_skill_boosts(&desc, &boosts).unwrap());
    game.load_experience(None, Some("SandboxVars = { MultiplierConfig = { GlobalToggle = false, Global = 9, Woodwork = 2, Doctor = 0.5 } }"));
    game.start_validation(1, 0);
    let c = &mut game.bodies.get_mut(&1).unwrap().condition;
    c.traits = vec!["base:fastlearner".into(), "base:crafty".into()];
    c.add_skill_xp("Woodwork", 4495.0);
    c.fitness_xp += 1659.0;
    c.doctor_xp += 1299.0;
    game.tick_validation(60_001);
    assert!(!game.services.accounts.logs.contains_key("alice"));
    game.bodies.get_mut(&1).unwrap().condition.doctor_xp += 326.0;
    game.tick_validation(120_001);
    assert_eq!(game.services.accounts.logs["alice"].len(), 1);
    game.bodies.get_mut(&1).unwrap().condition.fitness_xp += 1661.0;
    game.tick_validation(180_001);
    assert!(game.has_login(1)); // first report cooled at 150 seconds
    game.bodies.get_mut(&1).unwrap().condition.add_skill_xp("Woodwork", 4496.0);
    game.tick_validation(240_001);
    assert!(!game.has_login(1));
}

#[test]
fn xp_validation_tracks_book_expiry_across_one_sample() {
    let mut game = game();
    game.setup_m7_options("AntiCheatPlayer=4", None, None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    let c = &mut game.bodies.get_mut(&1).unwrap().condition;
    c.set_skill_level("Woodwork", 4);
    c.book_bonuses.insert("Woodwork".into(), nec_proto::health::BookBonus {
        min: 5, max: 6, multiplier: 8.0,
    });
    game.start_validation(1, 0);
    let c = &mut game.bodies.get_mut(&1).unwrap().condition;
    c.book_bonuses.remove("Woodwork");
    c.add_skill_xp("Woodwork", 1500.0);
    game.tick_validation(60_001);
    assert!(!game.services.accounts.logs.contains_key("alice"));
    game.bodies.get_mut(&1).unwrap().condition.add_skill_xp("Woodwork", 1500.0);
    game.tick_validation(120_001);
    assert_eq!(game.services.accounts.logs["alice"].len(), 1);
}

#[test]
fn xp_validation_skips_disabled_fast_forward_and_exempt_sessions() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "admin");
    game.setup_m7_options("AntiCheatPlayer=4\nAntiCheatXP=4", None, None).unwrap();
    for id in [1, 2] {
        game.start_validation(id, 0);
        game.bodies.get_mut(&id).unwrap().condition.doctor_xp += 2000.0;
    }
    game.tick_validation(60_001);
    assert!(game.services.accounts.logs.is_empty());
    game.setup_m7_options("AntiCheatPlayer=4\nAntiCheatXP=3", None, None).unwrap();
    game.clock_fast_forward = true;
    game.tick_validation(61_000);
    assert!(game.services.accounts.logs.is_empty());
    game.clock_fast_forward = false;
    game.tick_validation(62_000);
    assert_eq!(game.services.accounts.logs["alice"].len(), 1);
    assert!(!game.services.accounts.logs.contains_key("bob"));
    // Loading a character on the same connection preserves the report.
    game.start_validation(1, 62_500);
    assert_eq!(game.services.online[&1].validation.user_log_counters(), [("XPUpdate", 1)]);
    game.session_gone(1);
    bind(&mut game, 1, "Alice", "user");
    game.start_validation(1, 63_000);
    assert!(game.services.online[&1].validation.user_log_counters().is_empty());
    game.bodies.get_mut(&1).unwrap().condition.doctor_xp += 2000.0;
    game.setup_m7_options("AntiCheatPlayer=4\nAntiCheatXP=2", None, None).unwrap();
    game.tick_validation(123_001);
    assert!(game.has_login(1));
}

#[test]
fn addxp_commits_unlock_and_feedback_once_even_after_losing_the_level() {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 2, "Bob", "user");
    let command = "addxp Bob Electricity=525";
    backing.fail_next_store_commit();
    assert_eq!(game.console_command(command), "Unable to update player.");
    assert!(!game.knows_literal_recipe(2, "Generator"));
    assert!(game.outbox.is_empty());
    game.console_command(command);
    assert!(game.knows_literal_recipe(2, "Generator"));
    assert!(game.read_generator_manual(2).is_none());
    let mut expected = 2_i16.to_be_bytes().to_vec();
    expected.extend(strings(&["[col=0,255,0]Learned Generator[/]", "[br/]"]));
    let halo: Vec<_> = game.outbox.iter().filter(|e| e.kind == PacketType::HaloText).collect();
    assert_eq!(halo.len(), 1);
    assert_eq!(halo[0].target, Target::Player(2));
    assert_eq!(halo[0].payload, expected);
    game.outbox.clear();
    game.console_command("addxp Bob Electricity=-1");
    assert_eq!(game.bodies[&2].condition.skill_level("Electricity"), 2);
    assert!(game.knows_literal_recipe(2, "Generator"));
    game.console_command("addxp Bob Electricity=1");
    game.sync_skill_unlocks(2);
    assert!(!game.outbox.iter().any(|e| matches!(e.kind, PacketType::HaloText | PacketType::SyncPlayerFields)));
}

#[test]
fn addxp_enforces_permissions_and_commits_before_private_replication() {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let cmd = "addxp BOB Woodwork=80";
    assert!(game.xp_command(Some(2), cmd).unwrap().contains("not right"));
    assert_eq!(game.console_command("addxp absent Cooking=1"), "No such user");
    assert!(game.console_command("addxp Bob cooking=1").contains("\nCooking\n"));
    for bad in ["Cooking=NaN", "Cooking=inf", "Cooking", "Cooking=3 -x"] {
        assert!(game.console_command(&format!("addxp Bob {bad}")).starts_with("Give XP"));
    }
    backing.fail_next_store_commit();
    assert_eq!(game.console_command(cmd), "Unable to update player.");
    assert!(game.outbox.is_empty());
    assert_eq!(game.bodies[&2].condition.skill_level("Woodwork"), 0);
    assert_eq!(game.console_command(cmd), "Added 80.0 Woodwork xp's to Bob");
    assert_eq!(game.bodies[&2].condition.skill_level("Woodwork"), 1);
    assert_eq!(game.outbox.len(), 2);
    assert!(game.outbox.iter().all(|m| m.target == Target::Player(2)));
    assert_eq!(game.outbox[0].kind, PacketType::ObjectChange);
    assert_eq!(game.outbox[0].payload, [1, 0, 2, 40]);
    assert_eq!(game.outbox[1].kind, PacketType::PlayerXp);
    game.outbox.clear();
    game.on_receive_command(1, &strings(&["/addxp Bob Woodwork=-40 -true"]));
    assert_eq!(game.bodies[&2].condition.other_skill_xp["Woodwork"], 70.0);
    assert!(!game.outbox.iter().any(|m| m.kind == PacketType::ObjectChange));
}

#[test]
fn stock_population_worker_keeps_boot_gate_and_refreshes_only_on_successful_reload() {
    let path = std::env::temp_dir().join(format!("necrod-pop-reload-{}.ini", std::process::id()));
    for (initial, changed) in [(3, 6), (6, 3)] {
        let mut game = game();
        bind(&mut game, 1, "Alice", "admin");
        game.setup_m7_options("", Some(&path), None).unwrap();
        let startup = nec_game::population::Sandbox::parse(&format!(
            "VERSION = 6, Zombies = {initial}, ZombieVoronoiNoise = false, ZombieConfig = {{ PopulationMultiplier = 1.2 }}"
        ));
        game.set_sandbox(startup.clone());
        let target = |g: &Game| g.initial_chunk_population(g.population_config(), (0, 0), 255).0;
        assert_eq!(target(&game) > 0, initial == 3);
        let mut packet = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut packet,
            &[
                ("Zombies", if changed == 3 { "3" } else { "6" }),
                ("ZombieConfig.PopulationMultiplier", if changed == 3 { "1.2" } else { "0.0" }),
                ("ZombieConfig.PopulationStartMultiplier", "1.5"),
                ("ZombieConfig.RespawnHours", "10.0"),
                ("ZombieConfig.RedistributeHours", "8.0"),
                ("ZombieVoronoiNoise", "true"),
                ("Distribution", "2"),
                ("ZombieLore.Strength", "1"),
            ],
            "Extinction",
        );
        game.on_sandbox_options(1, &packet).unwrap();
        assert_eq!(game.sandbox.zombies.multiplier() > 0.0, changed == 3);
        assert_eq!(game.sandbox.strength, 1);
        assert_eq!(target(&game) > 0, initial == 3);
        std::fs::write(&path, "AntiCheatPlayer=8").unwrap();
        assert!(game.reload_m7_options().is_err());
        assert_eq!(game.population_config(), &startup);
        std::fs::write(&path, "").unwrap();
        game.reload_m7_options().unwrap();
        assert_eq!(target(&game), 0);
        let timing = &game.population_config().population_timing;
        assert_eq!(timing.respawn_hours, 10.0);
        assert_eq!(timing.redistribute_hours, 8.0);
        assert_eq!(timing.start_multiplier, 1.5);
        assert!(!timing.uniform_distribution && !timing.voronoi_noise);
        let mut reopened = Game::new(game.inventory);
        reopened.set_sandbox(startup);
        reopened.load_services().unwrap();
        assert_eq!(reopened.population_config().zombies.multiplier() > 0.0, changed == 3);
        let timing = &reopened.population_config().population_timing;
        assert!(timing.uniform_distribution && timing.voronoi_noise);
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn live_alarm_options_preserve_existing_buildings_across_reload() {
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 8));
    game.set_world(data.world.clone());
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let packet = |frequency, decay, modifier| {
        let mut body = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut body,
            &[("Alarm", frequency), ("AlarmDecay", decay), ("AlarmDecayModifier", modifier)],
            "Apocalypse",
        );
        body
    };
    let armed = packet("6", "2", "-1");
    assert!(game.on_sandbox_options(2, &armed).is_none());
    game.on_sandbox_options(1, &armed).unwrap();
    game.load_building_alarms().unwrap();
    let rolls = |game: &Game| game.inventory.store().try_meta("building-alarms/v1").unwrap().unwrap();
    let initial = rolls(&game);
    type Entry = (((i32, i32), usize), Option<i32>);
    let records: Vec<Entry> = serde_json::from_slice(&initial).unwrap();
    assert_eq!(records.len(), data.world.large_buildings().len());
    assert!(records.iter().any(|(_, days)| days.is_none()));
    assert!(records.iter().any(|(_, days)| days.is_some_and(|d| d > 0)));
    assert!(records.iter().all(|(_, days)| days.is_none_or(|d| (0..30).contains(&d))));

    let off = packet("1", "1", "2147483647");
    assert!(game.on_sandbox_options(2, &off).is_none());
    assert_eq!(game.sandbox.house_alarm_frequency, 6);
    game.on_sandbox_options(1, &off).unwrap();
    assert_eq!(game.sandbox.house_alarm_frequency, 1);
    assert_eq!(game.sandbox.house_alarm_decay, 1);
    assert_eq!(rolls(&game), initial);
    let mut reopened = Game::new(game.inventory);
    reopened.set_world(data.world.clone());
    reopened.load_services().unwrap();
    reopened.load_building_alarms().unwrap();
    assert_eq!(reopened.sandbox.house_alarm_frequency, 1);
    assert_eq!(reopened.sandbox.house_alarm_decay, 1);
    assert_eq!(reopened.sandbox_setting("AlarmDecayModifier"), Some("2147483647"));
    assert_eq!(rolls(&reopened), initial);
}

#[test]
fn disabling_infinite_pumps_and_restoring_power_commit_first_balances_with_settings() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load_default(&dir, "Muldraugh, KY").unwrap();
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = Game::new(data.inventory(store, 9));
    game.set_world(data.world.clone());
    game.set_vehicle_content(data.vehicles.clone(), Default::default())
        .unwrap();
    game.set_sandbox(data.population.sandbox.clone());
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.positions.insert(1, (10654.5, 10623.5, 0.));
    game.positions.insert(2, (10653.5, 10623.5, 0.));
    let options = |infinite, power, fraction| {
        let mut p = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut p,
            &[
                ("FuelStationGasInfinite", infinite),
                ("FuelStationGasMin", fraction),
                ("FuelStationGasMax", fraction),
                ("FuelStationGasEmptyChance", "0"),
                ("ElecShutModifier", power),
            ],
            "Apocalypse",
        );
        p
    };
    let on = options("true", "14", "0.4");
    let off = options("false", "14", "0.35");
    let key = "m8:pump:10654:10623:0:1";
    game.on_sandbox_options(1, &on).unwrap();
    let (wx, wy) = (10654 / 8, 10623 / 8);
    let terrain = data.world.chunk(wx, wy).unwrap();
    game.dynamic_chunk_objects(wx, wy, &terrain);
    assert!(game.inventory.store().meta(key).is_none());
    game.outbox.clear();
    assert!(game.on_sandbox_options(2, &off).is_none());
    fail();
    assert!(game.on_sandbox_options(1, &off).is_none());
    assert!(game.sandbox.pump.infinite);
    assert!(game.inventory.store().meta(key).is_none());
    assert!(game.outbox.is_empty());
    game.on_sandbox_options(1, &off).unwrap();
    let old = game.inventory.store().meta(key).unwrap();
    assert_eq!(&old[4..], &7000_f32.to_be_bytes());
    for id in [1, 2] {
        assert!(game
            .outbox
            .iter()
            .any(|m| m.kind == PacketType::ObjectModData
                && m.target == Target::Player(id)
                && m.payload.ends_with(&7000_f64.to_be_bytes())));
    }
    game.on_sandbox_options(1, &on).unwrap();
    game.dynamic_chunk_objects(wx, wy, &terrain);
    game.on_sandbox_options(1, &options("false", "0", "0.25"))
        .unwrap();
    let next = "m8:pump:10654:10629:0:1";
    let adjacent = data.world.chunk(wx, wy + 1).unwrap();
    game.dynamic_chunk_objects(wx, wy + 1, &adjacent);
    assert!(game.inventory.store().meta(next).is_none());
    game.on_sandbox_options(1, &options("false", "14", "0.25"))
        .unwrap();
    assert_eq!(
        &game.inventory.store().meta(next).unwrap()[4..],
        &5000_f32.to_be_bytes()
    );
    assert_eq!(game.inventory.store().meta(key).unwrap(), old);
}

#[test]
fn live_sandbox_utility_cutoffs_reach_mapped_appliances_and_piped_water() {
    use crate::game::medical::cleaning::Water;
    use nec_proto::timed_action::ObjectRef;

    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let data = nec_game::GameData::load_default(&assets, "Muldraugh, KY").unwrap();
    let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 8));
    game.set_world(data.world.clone());
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.world_age = 167.0;
    let check = |game: &mut Game, water: bool, power: bool| {
        let sink = ObjectRef { x: 10753, y: 9410, z: 0, index: 2 };
        match game.fixture_water_source(sink) {
            Some(Water::Infinite) => assert!(water),
            Some(Water::Reserve { available, .. }) => {
                assert!(!water);
                assert_eq!(available, 20.0);
            }
            _ => panic!("missing piped sink"),
        }
        assert_eq!(game.appliance_powered((10748, 9410, 0)), power);
    };
    check(&mut game, true, true);
    for (water, power) in [("0", "14"), ("0", "0"), ("14", "0"), ("14", "14"), ("7", "7")] {
        let mut body = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut body,
            &[("WaterShutModifier", water), ("ElecShutModifier", power)],
            "Apocalypse",
        );
        assert!(game.on_sandbox_options(2, &body).is_none());
        game.on_sandbox_options(1, &body).unwrap();
        check(&mut game, water != "0", power != "0");
    }
    // Stock dedicated copies the selector without rolling a new shutoff day.
    // TimeSinceApo, in contrast, offsets the age used by both services.
    for (water, power, age) in [("1", "9", "1"), ("9", "1", "1"), ("9", "9", "2"), ("7", "8", "1")] {
        let mut body = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut body,
            &[("WaterShut", water), ("ElecShut", power), ("TimeSinceApo", age)],
            "Apocalypse",
        );
        let before = game.services.sandbox_wire.clone();
        assert!(game.on_sandbox_options(2, &body).is_none());
        assert_eq!(before, game.services.sandbox_wire);
        game.on_sandbox_options(1, &body).unwrap();
        assert_eq!(game.sandbox_setting("WaterShutModifier"), Some("7"));
        assert_eq!(game.sandbox_setting("ElecShutModifier"), Some("7"));
        check(&mut game, age == "1", age == "1");
    }
    let mut reopened = Game::new(game.inventory);
    reopened.set_world(data.world.clone());
    reopened.load_services().unwrap();
    assert_eq!(reopened.sandbox_setting("WaterShut"), Some("7"));
    assert_eq!(reopened.sandbox_setting("ElecShut"), Some("8"));
    assert_eq!(reopened.sandbox.time_since_apocalypse, 1);
    // Stock mains use strict < in double precision, but the grid uses <= in float.
    for (age, water, power) in [(167.99, true, true), (168.0, false, true), (168.01, false, false)] {
        reopened.world_age = age;
        check(&mut reopened, water, power);
    }
}

#[test]
fn sandbox_preset_label_changes_only_on_authorized_committed_edits() {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let mut packet = Vec::new();
    nec_proto::connection::write_sandbox_options(
        &mut packet,
        &[("Zombies", "3"), ("ZombieConfig.PopulationMultiplier", "1.2"),
          ("ZombieConfig.PopulationStartMultiplier", "1.5"),
          ("ZombieConfig.PopulationPeakMultiplier", "2.0")],
        "Extinction",
    );
    assert!(game.on_sandbox_options(2, &packet).is_none());
    assert_eq!(game.sandbox_preset(), "Apocalypse");
    backing.fail_next_store_commit();
    assert!(game.on_sandbox_options(1, &packet).is_none());
    assert_eq!(game.sandbox_preset(), "Apocalypse");
    assert!(game.inventory.store().meta("m7:sandbox:v1").is_none());
    assert!(game.outbox.iter().all(|m| m.kind != PacketType::SandboxOptions));
    game.on_sandbox_options(1, &packet).unwrap();
    assert_eq!(game.sandbox_preset(), "Extinction");
    assert_eq!(game.sandbox.zombies.stock_options(), (3, 1.2));
    assert_eq!(game.sandbox.population_timing.start_multiplier, 1.5);
    assert_eq!(game.sandbox.population_timing.peak_multiplier, 2.0);
    let relay = game.outbox.iter().find(|m| m.kind == PacketType::SandboxOptions).unwrap();
    assert_eq!(super::options::decode_sandbox(&relay.payload).unwrap().1, "Extinction");
}

#[test]
fn sandbox_xp_rates_follow_accepted_edits_and_survive_restart() {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let payload = |values: &[(&str, &str)]| {
        let mut bytes = Vec::new();
        nec_proto::connection::write_sandbox_options(&mut bytes, values, "");
        bytes
    };
    let grant = |game: &mut Game, expected| {
        game.console_command("addxp Bob Mechanics=4 -true");
        assert_eq!(game.bodies[&2].condition.skill_xp("Mechanics"), expected);
    };
    grant(&mut game, 1.0);
    let global = payload(&[
        ("MultiplierConfig.Global", "2"), ("MultiplierConfig.Mechanics", "3"),
        ("LevelForMediaXPCutoff", "7"),
    ]);
    backing.fail_next_store_commit();
    assert!(game.on_sandbox_options(1, &global).is_none());
    assert_eq!(game.experience.media_cutoff, 3);
    grant(&mut game, 2.0);
    game.on_sandbox_options(1, &global).unwrap();
    grant(&mut game, 4.0);
    let individual = payload(&[("MultiplierConfig.GlobalToggle", "false")]);
    assert!(game.on_sandbox_options(2, &individual).is_none());
    grant(&mut game, 6.0);
    game.on_sandbox_options(1, &individual).unwrap();
    grant(&mut game, 9.0);
    game.on_sandbox_options(1, &payload(&[("MultiplierConfig.Mechanics", "0")])).unwrap();
    grant(&mut game, 9.0);
    game.console_command("addxp Bob Mechanics=4 -false");
    assert_eq!(game.bodies[&2].condition.skill_xp("Mechanics"), 13.0);
    assert_eq!(game.experience.media_cutoff, 7);
    let mut reopened = Game::new(game.inventory);
    reopened.load_experience(None, Some("SandboxVars = { MultiplierConfig = { Mechanics = 5, Axe = 6 } }"));
    reopened.load_services().unwrap();
    assert_eq!(reopened.experience.sandbox_rate("Mechanics"), 0.0);
    assert_eq!(reopened.experience.sandbox_rate("Axe"), 6.0);
    assert_eq!(reopened.experience.media_cutoff, 7);
}

#[test]
fn addxp_targets_only_an_entered_coop_character_without_aliasing_accounts() {
    let mut game = game();
    bind(&mut game, 4, "Dana", "user");
    game.prepare_character(5, "Dana", 1, &[], &[], &[]).unwrap();
    game.stage_local(4, 5, 1, (4.0, 0.0, 0.0));
    game.reserve_local(4, 1, "LocalTwo".into(), (4.0, 0.0), 13).unwrap();
    let cmd = "addxp localtwo Woodwork=2000";
    assert_eq!(game.console_command(cmd), "No such user");
    game.enter_local(4, 1, 13).unwrap();
    assert_eq!(game.service_player("LocalTwo"), None);
    assert!(game.xp_command(Some(4), cmd).unwrap().contains("not right"));
    game.outbox.clear();
    assert_eq!(game.console_command(cmd), "Added 2000.0 Woodwork xp's to LocalTwo");
    assert_eq!(game.bodies[&4].condition.skill_level("Woodwork"), 0);
    assert_eq!(game.bodies[&5].condition.skill_level("Woodwork"), 4);
    assert!(game.outbox.iter().all(|m| m.target == Target::Player(5)));
    let sync = game.outbox.iter().find(|m| m.kind == PacketType::PlayerXp).unwrap();
    assert_eq!(sync.payload[..2], [0, 5]);
    game.release_locals(4);
    assert_eq!(game.console_command(cmd), "No such user");
}

#[test]
fn addxp_obeys_sleep_protein_and_passive_level_limits() {
    let mut game = game();
    bind(&mut game, 2, "Bob", "user");
    let condition = &mut game.bodies.get_mut(&2).unwrap().condition;
    condition.asleep = true;
    condition.nutrition[1] = 100.0;
    let initial = condition.strength_xp;
    game.console_command("addxp Bob Strength=10");
    assert_eq!(game.bodies[&2].condition.strength_xp, initial);
    game.bodies.get_mut(&2).unwrap().condition.asleep = false;
    game.console_command("addxp Bob Strength=10");
    assert_eq!(game.bodies[&2].condition.strength_xp, initial + 15.0);
    game.console_command("addxp Bob Fitness=1000000");
    assert_eq!(game.bodies[&2].condition.skill_level("Fitness"), 10);
    assert_eq!(game.bodies[&2].condition.stats[nec_proto::health::FITNESS], 1.0);
    game.console_command("addxp Bob Fitness=-1000000");
    assert_eq!(game.bodies[&2].condition.fitness_xp, 0.0);
    assert_eq!(game.bodies[&2].condition.stats[nec_proto::health::FITNESS], -1.0);
}

#[test]
fn staff_panel_teleports_move_one_player_and_refresh_only_the_operator() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Jen", "user");
    for (kind, name, moved, destination) in [
        (PacketType::TeleportUserAction, "Bob", 2, 1),
        (PacketType::TeleportToHimUserAction, "Jen", 1, 3),
    ] {
        let action = |name| {
            let mut payload = vec![0];
            payload.extend(strings(&[name, ""]));
            payload
        };
        let before = game.positions.clone();
        game.on_admin_packet(2, kind, &action("Dana"));
        game.on_admin_packet(1, kind, &action("Absent"));
        assert_eq!(game.positions, before);
        assert!(game.outbox.is_empty());
        game.on_admin_packet(1, kind, &action(name));
        let mut expected = before;
        expected.insert(moved, expected[&destination]);
        assert_eq!(game.positions, expected);
        let sent: Vec<_> = game.outbox.drain(..).map(|p| (p.kind, p.target)).collect();
        assert_eq!(sent, [
            (PacketType::Teleport, Target::Player(moved)),
            (PacketType::PlayerInjuries, Target::Player(moved)),
            (PacketType::NetworkUsers, Target::Player(1)),
        ]);
    }
}

#[test]
fn teleport_panel_resolves_exact_names_and_rechecks_liveness_and_delegation() {
    let mut game = game();
    game.setup_m7_options("SafetyToggleTimer=25\nSafetyDisconnectDelay=5", None, None).unwrap();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Jen", "observer");
    game.services.accounts.users.get_mut("bob").unwrap().display_name = Some("Birch".into());
    let action = |name| {
        let mut bytes = vec![0];
        bytes.extend(strings(&[name, ""]));
        bytes
    };
    let bring = PacketType::TeleportUserAction;
    let visit = PacketType::TeleportToHimUserAction;
    let before = game.positions.clone();
    game.on_admin_packet(3, bring, &action("Bob"));
    game.on_admin_packet(1, visit, &action("birch"));
    game.on_admin_packet(1, visit, &action("BOB"));
    game.services.accounts.users.get_mut("jen").unwrap().display_name = Some("Birch".into());
    game.on_admin_packet(1, visit, &action("Birch"));
    assert_eq!(game.positions, before);
    assert!(game.outbox.is_empty());
    game.services.accounts.users.get_mut("jen").unwrap().display_name = None;
    game.on_admin_packet(3, visit, &action("Birch"));
    assert_eq!(game.positions[&3], before[&2]);
    assert!(game.outbox.iter().all(|m| m.kind != PacketType::NetworkUsers));
    game.outbox.clear();
    game.services.accounts.users.get_mut("jen").unwrap().role = "user".into();
    game.on_admin_packet(3, visit, &action("Alice"));
    assert!(game.outbox.is_empty());
    game.on_change_safety(2, &nec_proto::lifecycle::SafetyState::default().encode_update(0));
    game.transport_gone(2);
    let deadline = game.delayed_exits[&2].deadline;
    game.outbox.clear();
    let before = game.positions.clone();
    for kind in [visit, bring] {
        game.on_admin_packet(1, kind, &action("Bob"));
        game.on_admin_packet(1, kind, &action("Birch"));
    }
    assert_eq!(game.positions, before);
    assert!(game.outbox.is_empty());
    game.finish_delayed_exits(deadline);
    assert!(game.positions.contains_key(&2));
    game.finish_delayed_exits(deadline + 1);
    game.outbox.clear();
    game.on_admin_packet(1, bring, &action("Bob"));
    assert!(!game.positions.contains_key(&2));
    assert!(game.outbox.is_empty());
}

#[test]
fn teleport_commands_log_only_successful_moves() {
    let dir = std::env::temp_dir().join(format!("necrod-teleport-log-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let mut game = game();
    game.setup_m7_options("", Some(&dir.join("options.ini")), None).unwrap();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.on_receive_command(2, &strings(&["/tp Alice"]));
    game.on_receive_command(1, &strings(&["/tp missing"]));
    game.on_receive_command(1, &strings(&["/tp bob"]));
    game.on_receive_command(1, &strings(&["/tpto 10645,10266,0"]));
    game.on_receive_command(1, &strings(&["/teleportplayer Bob alice"]));
    game.console_command("teleportto Bob 10643,10265,0");
    let log = std::fs::read_to_string(dir.join("admin.log")).unwrap();
    let lines: Vec<_> = log.lines().filter(|line| line.contains(" teleport")).collect();
    assert_eq!(lines.len(), 4, "{log}");
    for (line, expected) in lines.iter().zip([
        "Alice teleport to Bob",
        "Alice teleported to 10645,10266,0",
        "Alice teleported Bob to Alice",
        "admin teleported to 10643,10265,0",
    ]) {
        assert!(line.contains(expected), "{line}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn teleport_commands_bind_permissions_to_argument_count_and_reply_privately() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Jen", "observer");
    for (caller, line) in [(2, "/tp Dana"), (2, "/teleportplayer Bob Dana"),
        (3, "/tp Dana Jen"), (3, "/tpp Jen Dana")] {
        game.on_receive_command(caller, &strings(&[line]));
        assert_eq!(game.outbox.len(), 1);
        let reply = game.outbox.pop().unwrap();
        assert_eq!(reply.kind, PacketType::ChatMessageToPlayer);
        assert_eq!(reply.target, Target::Player(caller));
        assert!(String::from_utf8_lossy(&reply.payload).contains("not right"));
    }
    game.on_receive_command(3, &strings(&["/teleport \"DANA\""]));
    assert_eq!(game.positions[&3], game.positions[&1]);
    let reply = game.outbox.iter().find(|m| m.kind == PacketType::ChatMessageToPlayer).unwrap();
    assert_eq!(reply.target, Target::Player(3));
    let mut reader = nec_proto::Reader::new(&reply.payload);
    reader.i32().unwrap();
    assert_eq!(reader.utf().unwrap(), "Server");
    assert_eq!(reader.utf().unwrap(), "teleported to Dana");
    game.outbox.clear();
    game.on_receive_command(1, &strings(&["/tpp \"BOB\" jen"]));
    let tp = game.outbox.iter().find(|m| m.kind == PacketType::Teleport).unwrap();
    assert_eq!(tp.target, Target::Player(2));
    assert_eq!(nec_proto::command::decode_teleport(&tp.payload).unwrap(), (2, 1.0, 0.0, 0.0));
    let reply = game.outbox.iter().find(|m| m.kind == PacketType::ChatMessageToPlayer).unwrap();
    assert_eq!(reply.target, Target::Player(1));
    assert!(String::from_utf8_lossy(&reply.payload).contains("teleported Bob to Jen"));
}

#[test]
fn teleport_console_requires_two_live_players() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    assert!(game.console_command("tp Dana").starts_with("Need player"));
    assert!(game.console_command("tpp Bob").contains("Use /teleportplayer"));
    assert_eq!(game.console_command("teleport missing Bob"), "Can't find player missing");
    assert_eq!(game.console_command("teleport Dana none"), "Can't find player none");
    assert!(game.outbox.is_empty());
    assert_eq!(game.console_command("teleportplayer BOB dana"), "teleported Bob to Dana");
    assert_eq!(game.positions[&2], game.positions[&1]);
    game.outbox.clear();
    game.services.online.get_mut(&1).unwrap().joined = false;
    assert_eq!(game.console_command("tp Bob Dana"), "Can't find player Dana");
    assert!(game.outbox.is_empty());
}

#[test]
fn removeitem_only_mutates_the_executor_after_a_successful_save() {
    use nec_proto::inventory::ContainerId;
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let inv = ContainerId::PlayerInventory { player: 1 };
    game.console_command("additem Dana Base.Item0 3");
    let items = game.inventory.items_in(&inv).unwrap();
    assert_eq!(items.len(), 3);
    game.hands.insert(1, (items[0].id(), items[2].id()));
    game.outbox.clear();
    let cmd = "removeitem Base.Item0 2";
    assert_eq!(game.console_command(cmd), "User admin not found.");
    assert!(game.remove_item_command(Some(2), cmd).unwrap().contains("not right"));
    for bad in ["Item0 -1", "Item0 2147483648", "Item0", "Bob Item0 1"] {
        assert!(game.remove_item_command(Some(1), &format!("removeitem {bad}"))
            .unwrap().starts_with("Remove items"));
    }
    backing.fail_next_store_commit();
    assert_eq!(game.remove_item_command(Some(1), cmd).unwrap(), "Could not save inventory.");
    assert_eq!(game.inventory.items_in(&inv).unwrap(), items);
    assert_eq!(game.hands[&1].0, items[0].id());
    assert!(game.outbox.is_empty());
    game.on_receive_command(1, &strings(&["/removeitem Base.Item0 2"]));
    assert_eq!(game.inventory.items_in(&inv).unwrap(), items[2..]);
    assert_eq!(game.hands[&1], (-1, items[2].id()));
    let removals: Vec<_> = game.outbox.iter()
        .filter(|m| m.kind == PacketType::RemoveInventoryItemFromContainer).collect();
    assert_eq!(removals.len(), 2);
    for (m, item) in removals.iter().zip(&items) {
        assert_eq!(m.target, Target::Player(1));
        assert_eq!(m.payload, nec_proto::inventory::encode_remove_items(&inv, &[item.id()]));
    }
}

#[test]
fn removeitem_zero_is_root_only_and_counted_removal_consumes_nested_uses() {
    use nec_proto::{inventory::ContainerId, item::ItemRecord};
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Dana", "admin");
    let root = ContainerId::PlayerInventory { player: 1 };
    let inner = ContainerId::InventoryContainer { player: 1, world_item_id: 501 };
    let mut bag = nec_game::fixtures::bag_item(1, 10);
    bag.set_id(501);
    game.inventory.insert_item(&root, bag).unwrap();
    game.inventory.insert_item(&inner, ItemRecord::plain(0, 502).with_uses(4).unwrap()).unwrap();
    game.inventory.insert_item(&root, ItemRecord::plain(0, 503)).unwrap();
    let remove = |game: &mut Game, n| game.remove_item_command(Some(1),
        &format!("removeitem Item0 {n}")).unwrap();
    assert_eq!(remove(&mut game, 0), "Dana removed 1 items Item0 from inventory");
    assert_eq!(remove(&mut game, 0), "Dana removed 0 items Item0 from inventory");
    assert_eq!(remove(&mut game, 2), "Dana removed 2 items Item0 from inventory");
    let left = game.inventory.items_in(&inner).unwrap();
    assert_eq!(left[0].base_fields().unwrap().uses, Some(2));
    assert_eq!(remove(&mut game, i32::MAX), "Dana removed 2 items Item0 from inventory");
    assert!(game.inventory.items_in(&inner).unwrap().is_empty());
    assert_eq!(game.inventory.items_in(&root).unwrap()[0].id(), 501);
}

#[test]
fn addkey_preserves_lock_label_model_and_commit_before_private_delivery() {
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let scripts = nec_game::scripts::scan(&media.join("scripts")).unwrap();
    let catalog = nec_game::inventory::ItemCatalog::from_scripts(&scripts);
    let reg = catalog.lookup("Base.Key1").unwrap();
    assert_eq!(catalog.info(reg).unwrap().script.indexed_model_count, 5);
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = Game::new(Inventory::new(
        Box::new(nec_game::fixtures::FakeMap), store, catalog, LootTables::default(), 1,
    ));
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob Smith", "user");
    let inv = ContainerId::PlayerInventory { player: 2 };
    let command = "/addkey \"bob smith\" 33331 \"Side Door\"";
    assert!(game.service_command(Some(2), command).unwrap().contains("has not right"));
    assert_eq!(game.console_command("addkey 12"), "Pass username");
    assert_eq!(game.console_command("addkey missing 12"), "No such user");
    for bad in ["addkey Alice -1", "addkey Alice 99999999999", "addkey Alice 12 \"broken"] {
        assert!(game.console_command(bad).starts_with("Usage"));
    }
    fail();
    assert_eq!(game.console_command(command), "Could not save inventory.");
    assert!(!game.inventory.has_building_key(2, 33331));
    assert!(game.outbox.is_empty());
    game.on_receive_command(1, &strings(&[command]));
    let items = game.inventory.items_in(&inv).unwrap();
    assert_eq!(items.len(), 1);
    let key = &items[0];
    assert_eq!(key.registry_id(), reg);
    assert_eq!(key.key().unwrap().key_id, 33331);
    assert_eq!(key.base_fields().unwrap().key_id, Some(33331));
    assert_eq!(key.key().unwrap().number_of_key, 0);
    assert_eq!(key.saved_display_name(), Some("Side Door"));
    assert!(matches!(key.model_index(), Some(0..=4)));
    assert!(game.inventory.has_building_key(2, 33331));
    assert!(!game.inventory.has_building_key(1, 33331));
    assert_eq!(game.outbox.len(), 2);
    assert_eq!(game.outbox[0].target, Target::Player(2));
    assert_eq!(game.outbox[0].kind, PacketType::AddInventoryItemToContainer);
    assert_eq!(game.outbox[0].payload, nec_proto::inventory::encode_add_items(&inv, &items));
    assert_eq!(game.outbox[1].target, Target::Player(1));
    game.console_command("addkey \"Bob Smith\" 33331");
    let both = game.inventory.items_in(&inv).unwrap();
    assert_eq!(both.len(), 2);
    assert_ne!(both[0].id(), both[1].id());
    game.service_command(Some(1), &format!("addkey 0 \"{}😀\"", "a".repeat(255))).unwrap();
    let own = game.inventory.items_in(&ContainerId::PlayerInventory { player: 1 }).unwrap();
    assert_eq!(own[0].saved_display_name().unwrap().len(), 255);
    game.kill_player(2, 7, 0.0);
    assert_eq!(game.console_command(command), "User Bob Smith not found.");
}

#[test]
fn inspector_transfer_destination_is_a_slot_on_the_calling_connection() {
    use nec_proto::PacketType::*;
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");
    game.console_command("additem Bob Base.Item0 1");
    let inventory = |player| ContainerId::PlayerInventory { player };
    let original = game.inventory.items_in(&inventory(2)).unwrap();
    assert_eq!(original.len(), 1);
    game.outbox.clear();
    // Online ID 3 is connected, but Dana has no local player in slot 3.
    for (sender, slot) in [(1, 3), (3, 0)] {
        let mut by_id = vec![0, 2, 0, slot, 0];
        put_i32(&mut by_id, original[0].id());
        let mut by_type = vec![0, 2, 0, slot, 1];
        put_utf(&mut by_type, "Base.Item0");
        for request in [by_id, by_type] {
            game.staff_inventory(sender, InventoryRequestItem, &request);
            assert!(game.outbox.is_empty());
            assert_eq!(game.inventory.items_in(&inventory(2)).unwrap(), original);
            for player in [1, 3] {
                assert!(game.inventory.items_in(&inventory(player)).unwrap().is_empty());
            }
        }
    }
}

#[test]
fn inspector_moves_items_atomically_and_distinguishes_id_from_type() {
    use nec_proto::PacketType::*;
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let src = ContainerId::PlayerInventory { player: 2 };
    let dst = ContainerId::PlayerInventory { player: 1 };
    game.console_command("additem Bob Base.Item0 2");
    let original = game.inventory.items_in(&src).unwrap();
    assert_eq!(original.len(), 2);
    let mut request = vec![0, 2, 0, 0, 0];
    put_i32(&mut request, original[0].id());
    game.outbox.clear();
    game.staff_inventory(2, InventoryRemoveItem, &[&[0, 2][..], &request[5..]].concat());
    backing.fail_next_store_commit();
    game.staff_inventory(1, InventoryRequestItem, &request);
    assert!(game.outbox.is_empty());
    assert_eq!(game.inventory.items_in(&src).unwrap(), original);
    assert!(game.inventory.items_in(&dst).unwrap().is_empty());
    game.staff_inventory(1, InventoryRequestItem, &request);
    game.staff_inventory(1, InventoryRequestItem, &request);
    assert_eq!(game.inventory.items_in(&dst).unwrap(), original[..1]);
    assert_eq!(game.inventory.items_in(&src).unwrap(), original[1..]);
    assert_eq!(game.outbox.iter().filter(|m| m.kind == AddInventoryItemToContainer
        && m.target == Target::Player(1)).count(), 1);
    assert!(game.outbox.iter().any(|m| m.kind == RemoveInventoryItemFromContainer
        && m.target == Target::Player(2)));
    let mut by_type = vec![0, 2, 0, 0, 1];
    put_utf(&mut by_type, "Base.Item0");
    game.staff_inventory(1, InventoryRequestItem, &by_type);
    let after = game.inventory.items_in(&dst).unwrap();
    assert_eq!(after.len(), 2);
    assert!(original.iter().all(|i| i.id() != after[1].id()));
    assert!(game.inventory.items_in(&src).unwrap().is_empty());
    assert!(game.outbox.iter().any(|m| m.kind == SyncItemDelete && m.target == Target::Near));
}

#[test]
fn inspector_replacing_a_held_instance_detaches_only_matching_hands_atomically() {
    use nec_proto::{health::SavedProfile, item::ItemRecord, PacketType::*};
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let root = ContainerId::PlayerInventory { player: 2 };
    let original = ItemRecord::plain(0, 501);
    let other = ItemRecord::plain(0, 502);
    game.inventory.insert_item(&root, original.clone()).unwrap();
    game.inventory.insert_item(&root, other.clone()).unwrap();
    let packet = |item: &ItemRecord| {
        let mut bytes = 2i16.to_be_bytes().to_vec();
        put_i32(&mut bytes, item.as_bytes().len() as i32);
        bytes.extend(item.as_bytes());
        bytes
    };
    let edited = original.with_uses(3).unwrap();
    let update = packet(&edited);
    let key = game.inventory.loaded_player_profile_key(2).unwrap();
    let saved = |g: &Game| SavedProfile::decode(&g.inventory.store().get(&key).unwrap()).unwrap().hands;
    game.hands.insert(2, (501, 501));
    game.save_profile(2);
    game.outbox.clear();
    game.staff_inventory(2, InventoryUpdateItem, &update);
    game.staff_inventory(1, InventoryUpdateItem, &packet(&ItemRecord::plain(1, 501)));
    game.staff_inventory(1, InventoryUpdateItem, &update[..update.len() - 1]);
    game.services.accounts.users.get_mut("dana").unwrap().role = "user".into();
    game.staff_inventory(1, InventoryUpdateItem, &update);
    game.services.accounts.users.get_mut("dana").unwrap().role = "admin".into();
    backing.fail_next_store_commit();
    game.staff_inventory(1, InventoryUpdateItem, &update);
    assert!(game.outbox.is_empty());
    assert_eq!(game.hands[&2], (501, 501));
    assert_eq!(saved(&game), (501, 501));
    assert_eq!(game.inventory.items_in(&root).unwrap(), [original, other.clone()]);
    for (before, after) in [
        ((501, 501), (-1, -1)),
        ((501, 502), (-1, 502)),
        ((502, 501), (502, -1)),
        ((502, -1), (502, -1)),
    ] {
        game.outbox.clear();
        game.hands.insert(2, before);
        game.staff_inventory(1, InventoryUpdateItem, &update);
        assert_eq!(game.hands[&2], after);
        assert_eq!(saved(&game), after);
        let items = game.inventory.items_in(&root).unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.contains(&edited) && items.contains(&other));
        assert_eq!(game.outbox[0].kind, ReplaceInventoryItemInContainer);
        let equip: Vec<_> = game.outbox.iter().filter(|p| p.kind == Equip).collect();
        assert_eq!(equip.len(), usize::from(before != after));
        if let Some(msg) = equip.first() {
            assert_eq!(msg.target, Target::Near);
            if after == (-1, -1) {
                assert_eq!(msg.payload, [0, 2, 0, 0]);
            }
        }
    }
}

#[test]
fn inspector_pack_edit_preserves_authoritative_contents_after_moves() {
    use nec_proto::{inventory, item::ItemRecord, PacketType::*};
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    let root = ContainerId::PlayerInventory { player: 1 };
    let mut bag = nec_game::fixtures::bag_item(1, 10);
    bag.set_id(501);
    let mut stale = bag.bag().unwrap();
    let moved = ItemRecord::plain(0, 502);
    stale.contents.items.push(moved.clone());
    let edit = bag.with_uses(3).unwrap();
    let update = edit.with_bag(&stale).unwrap();
    // The original child has moved out and another has moved in since opening the form.
    let mut current = bag.bag().unwrap();
    current.contents.items.push(ItemRecord::plain(0, 503));
    game.inventory.insert_item(&root, bag.with_bag(&current).unwrap()).unwrap();
    game.inventory.insert_item(&root, moved.clone()).unwrap();
    let mut bytes = 1i16.to_be_bytes().to_vec();
    put_i32(&mut bytes, update.as_bytes().len() as i32);
    bytes.extend(update.as_bytes());
    game.staff_inventory(1, InventoryUpdateItem, &bytes);
    game.staff_inventory(1, InventoryUpdateItem, &bytes);
    let expected = edit.with_bag(&current).unwrap();
    let items = game.inventory.items_in(&root).unwrap();
    assert_eq!(items, [expected.clone(), moved]);
    let replacements: Vec<_> = game.outbox.iter()
        .filter(|m| m.kind == ReplaceInventoryItemInContainer).collect();
    assert_eq!(replacements.len(), 2);
    assert!(replacements.iter().all(|m| m.payload == inventory::replace_item(&root, 501, &expected)));
}

#[test]
fn inspector_replacing_worn_item_preserves_the_live_slot_but_drops_the_save_link() {
    use nec_proto::{item::ItemRecord, PacketType::*};
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Dana", "admin");
    let root = ContainerId::PlayerInventory { player: 1 };
    let shirt = ItemRecord::plain(5, 501);
    let shoes = ItemRecord::plain(5, 502);
    for item in [&shirt, &shoes] {
        game.inventory.insert_item(&root, item.clone()).unwrap();
    }
    let fresh = crate::game::worn_garment(&shirt, "Base.Item5", "base:shirt");
    let other = crate::game::worn_garment(&shoes, "Base.Item5", "base:shoes");
    let items = game.inventory.items_in(&root).unwrap();
    game.save_and_sync_worn(1, &items, vec![fresh.clone(), other.clone()]).unwrap();
    game.outbox.clear();
    let edited = shirt.with_uses(3).unwrap();
    let mut update = 1i16.to_be_bytes().to_vec();
    put_i32(&mut update, edited.as_bytes().len() as i32);
    update.extend(edited.as_bytes());
    backing.fail_next_store_commit();
    game.staff_inventory(1, InventoryUpdateItem, &update);
    assert!(game.outbox.is_empty());
    assert_eq!(game.inventory.items_in(&root).unwrap(), items);
    assert!(!game.worn_garments[&1][0].detached);
    let stored = |g: &Game| g.inventory.stored_worn("Dana", 0).unwrap();
    assert_eq!(stored(&game).len(), 2);
    game.staff_inventory(1, InventoryUpdateItem, &update);
    assert!(game.outbox.iter().all(|m| m.kind != SyncClothing));
    let live = game.worn_garments[&1].clone();
    assert!(live[0].detached && !live[1].detached);
    let inventory = game.inventory.items_in(&root).unwrap();
    assert_eq!(inventory, [edited, shoes]);
    assert_eq!(stored(&game), [("base:shoes".to_string(), 1)]);
    game.save_and_sync_worn(1, &inventory, live).unwrap();
    assert_eq!(stored(&game).len(), 1);
    game.save_and_sync_worn(1, &inventory, vec![fresh, other]).unwrap();
    assert_eq!(stored(&game).len(), 2);
}

#[test]
fn inspector_edits_nested_items_and_clears_hands_on_removal() {
    use nec_proto::{inventory, item::ItemRecord, PacketType::*};
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let root = ContainerId::PlayerInventory { player: 2 };
    let bag = ContainerId::InventoryContainer { player: 2, world_item_id: 501 };
    let mut record = nec_game::fixtures::bag_item(1, 10);
    record.set_id(501);
    game.inventory.insert_item(&root, record).unwrap();
    let original = ItemRecord::plain(0, 502);
    game.inventory.insert_item(&bag, original.clone()).unwrap();
    let edited = original.with_uses(3).unwrap();
    let mut update = 2i16.to_be_bytes().to_vec();
    put_i32(&mut update, edited.as_bytes().len() as i32);
    update.extend(edited.as_bytes());
    game.staff_inventory(2, InventoryUpdateItem, &update);
    assert_eq!(game.inventory.items_in(&bag).unwrap(), [original]);
    game.staff_inventory(1, InventoryUpdateItem, &update);
    assert_eq!(game.inventory.items_in(&bag).unwrap(), [edited.clone()]);
    assert!(game.outbox.iter().any(|m| m.kind == ReplaceInventoryItemInContainer
        && m.payload == inventory::replace_item(&bag, 502, &edited)));
    let mut remove = 2i16.to_be_bytes().to_vec();
    put_i32(&mut remove, 502);
    game.staff_inventory(1, InventoryRemoveItem, &remove);
    assert!(game.inventory.items_in(&bag).unwrap().is_empty());
    assert!(game.outbox.iter().any(|m| m.kind == RemoveInventoryItemFromContainer
        && m.payload == inventory::encode_remove_items(&bag, &[502])));
    game.inventory.insert_item(&root, ItemRecord::plain(0, 503)).unwrap();
    game.hands.insert(2, (503, 503));
    game.staff_inventory(1, InventoryRemoveItem, &[0, 2, 0, 0, 1, 247]);
    assert_eq!(game.hands[&2], (-1, -1));
    assert_eq!(game.inventory.items_in(&root).unwrap().len(), 1);
}

#[test]
fn ground_editor_removes_live_slots_once_and_commits_the_whole_rectangle() {
    use nec_proto::{inventory, item::ItemRecord, table::{Command, Value}};
    use PacketType::*;

    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let floor = |x| ContainerId::Floor { x, y: 10, z: 0, squares: vec![] };
    for (x, id) in [(10, 11), (10, 12), (10, 13), (11, 14), (12, 15)] {
        game.inventory.insert_item(&floor(x), ItemRecord::plain(0, id)).unwrap();
    }
    let cmd = |verb: &str, fields: &[(&str, i32)]| Command {
        slot: 0,
        module: "object".into(),
        verb: verb.into(),
        args: fields.iter().map(|(k, v)| (Value::Text(k.to_string()), Value::Number((*v).into()))).collect(),
    };
    let single = cmd("removeWorldItem", &[("x", 10), ("y", 10), ("z", 0), ("id", 12)]);
    let area = cmd("removeWorldItemsInArea", &[("x1", 10), ("y1", 10), ("x2", 11), ("y2", 10), ("z", 0)]);
    let bytes = inventory::encode_remove_items(&floor(10), &[12]);
    game.staff_inventory(2, DebugRemoveItem, &bytes);
    assert!(game.remove_world_items(2, &single).is_none());
    assert!(game.remove_world_items(2, &area).is_none());
    let far = cmd("removeWorldItemsInArea", &[("x1", 10), ("y1", 10), ("x2", 58), ("y2", 10), ("z", 0)]);
    assert!(game.remove_world_items(1, &far).is_none());
    assert!(game.outbox.is_empty());
    assert_eq!(game.inventory.floor_items_at((10, 10, 0)).len(), 3);
    let relays = |game: &Game, actor| game.outbox.iter()
        .filter(|m| m.kind == RemoveItemFromSquare && m.target == Target::Player(actor))
        .map(|m| m.payload.clone()).collect::<Vec<_>>();
    let remove = |x, i| inventory::encode_remove_item_from_square(x, 10, 0, i);
    game.staff_inventory(1, DebugRemoveItem, &bytes);
    game.remove_world_items(1, &single).unwrap();
    assert_eq!(game.outbox[0].kind, RemoveInventoryItemFromContainer);
    for actor in [1, 2] {
        assert_eq!(relays(&game, actor), [remove(10, 3)]);
    }
    game.outbox.clear();
    backing.fail_next_store_commit();
    assert!(game.remove_world_items(1, &area).is_none());
    assert!(game.outbox.is_empty());
    assert_eq!(game.inventory.floor_items_at((10, 10, 0)).len(), 2);
    assert_eq!(game.inventory.floor_items_at((11, 10, 0)).len(), 1);
    game.remove_world_items(1, &area).unwrap();
    for actor in [1, 2] {
        assert_eq!(relays(&game, actor), [remove(10, 3), remove(10, 2), remove(11, 2)]);
    }
    assert!(game.inventory.floor_items_at((10, 10, 0)).is_empty());
    assert!(game.inventory.floor_items_at((11, 10, 0)).is_empty());
    assert_eq!(game.inventory.floor_items_at((12, 10, 0))[0].record.id(), 15);
    let last = cmd("removeWorldItem", &[("x", 12), ("y", 10), ("z", 0), ("id", 15)]);
    game.remove_world_items(1, &last).unwrap();
    assert!(game.inventory.floor_items_at((12, 10, 0)).is_empty());
}

#[test]
fn inspector_removal_checks_direction_and_returns_contested_ids_without_echo() {
    use nec_proto::PacketType::*;
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Peer", "user");
    game.console_command("additem Dana Base.Item0 2");
    let src = ContainerId::PlayerInventory { player: 1 };
    // Both 126 and 305 use the same stock container and signed count.
    // 128 inherits their writer, but is server-to-client only in 42.23.
    for kind in [RemoveInventoryItemFromContainer, DebugRemoveItem] {
        let before = game.inventory.items_in(&src).unwrap();
        let id = before[0].id();
        let bytes = nec_proto::inventory::encode_remove_items(&src, &[id, id, 42]);
        game.outbox.clear();
        game.staff_inventory(2, kind, &bytes);
        game.staff_inventory(1, SyncItemDelete, &bytes);
        game.staff_inventory(1, kind, &bytes[..bytes.len() - 1]);
        assert!(game.outbox.is_empty());
        assert_eq!(game.inventory.items_in(&src).unwrap(), before);
        game.staff_inventory(1, kind, &bytes);
        assert_eq!(game.inventory.items_in(&src).unwrap(), before[1..]);
        assert_eq!(game.outbox.len(), 2);
        let relay = &game.outbox[0];
        assert_eq!(relay.target, Target::Player(2));
        assert_eq!(relay.kind, RemoveInventoryItemFromContainer);
        assert_eq!(relay.payload, bytes);
        let contested = &game.outbox[1];
        assert_eq!(contested.target, Target::Player(1));
        assert_eq!(contested.kind, RemoveContestedItemsFromInventory);
        assert_eq!(contested.payload, [&[0, 2][..], &id.to_be_bytes(), &42i32.to_be_bytes()].concat());
    }
    assert!(game.inventory.items_in(&src).unwrap().is_empty());
}

#[test]
fn additem_commits_before_private_delivery_and_checks_authority() {
    use nec_proto::inventory::ContainerId;
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    let dir = std::env::temp_dir().join(format!("necrod-grant-log-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    game.setup_m7_options("", Some(&dir.join("options.ini")), None).unwrap();
    let notice = |game: &mut Game, id, reply: &str| {
        let msg = game.outbox.pop().expect("private grant result");
        assert_eq!(msg.kind, PacketType::ChatMessageToPlayer);
        assert_eq!(msg.target, Target::Player(id));
        let mut expected = nec_proto::command::encode_chat_message(5, "Server", reply);
        expected.extend([0, 1]);
        assert_eq!(msg.payload, expected);
    };
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let inv = ContainerId::PlayerInventory { player: 2 };
    let cmd = strings(&["/additem \"Bob\" Base.Item0 2"]);
    game.on_receive_command(2, &cmd);
    notice(&mut game, 2, r#"Player "Bob" has not right to execute "additem "Bob" Base.Item0 2" command"#);
    game.services.accounts.users.get_mut("dana").unwrap().role = "user".into();
    game.on_receive_command(1, &cmd);
    notice(&mut game, 1, r#"Player "Dana" has not right to execute "additem "Bob" Base.Item0 2" command"#);
    game.services.accounts.users.get_mut("dana").unwrap().role = "admin".into();
    assert_eq!(game.console_command("additem Base.Item0"), "Pass username");
    assert_eq!(game.console_command("additem missing Base.Item0"), "No such user");
    assert_eq!(game.console_command("additem Bob Base.Unknown"), "Item Base.Unknown doesn't exist.");
    assert!(game.console_command("additem Bob Base.Item0 -1").starts_with("Usage"));
    backing.fail_next_store_commit();
    game.on_receive_command(1, &cmd);
    notice(&mut game, 1, "Could not save inventory.");
    assert!(!dir.join("admin.log").exists());
    assert!(game.outbox.is_empty());
    assert!(game.inventory.items_in(&inv).unwrap().is_empty());
    game.on_receive_command(1, &cmd);
    notice(&mut game, 1, "Item Base.Item0 Added in Bob's inventory.");
    let items = game.inventory.items_in(&inv).unwrap();
    assert_eq!(items.len(), 2);
    assert_ne!(items[0].id(), items[1].id());
    assert_eq!(game.outbox.len(), 1);
    let msg = &game.outbox[0];
    assert_eq!(msg.kind, PacketType::AddItemInInventory);
    assert_eq!(msg.target, Target::Player(2));
    let mut expected = vec![0, 2, 0, 2];
    for item in &items {
        expected.extend_from_slice(item.as_bytes());
    }
    assert_eq!(msg.payload, expected);
    game.on_receive_command(1, &strings(&["/additem Base.Item0 3"]));
    notice(&mut game, 1, "Item Base.Item0 Added in Dana's inventory.");
    assert_eq!(game.inventory.items_in(&ContainerId::PlayerInventory { player: 1 }).unwrap().len(), 3);
    assert_eq!(game.console_command("additem bob Base.Item0 101"), "Item Base.Item0 Added in Bob's inventory.");
    assert_eq!(game.inventory.items_in(&inv).unwrap().len(), 102);
    game.dead.insert(2);
    assert_eq!(game.console_command("additem Bob Base.Item0"), "User Bob not found.");
    let log = std::fs::read_to_string(dir.join("admin.log")).unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(lines.len(), 3);
    let remove = "removeitem Base.Item0 2";
    assert!(game.remove_item_command(Some(2), remove).unwrap().contains("not right"));
    backing.fail_next_store_commit();
    assert_eq!(game.remove_item_command(Some(1), remove).unwrap(), "Could not save inventory.");
    assert_eq!(std::fs::read_to_string(dir.join("admin.log")).unwrap(), log);
    let removed = game.remove_item_command(Some(1), remove).unwrap();
    assert_eq!(removed, "Dana removed 2 items Base.Item0 from inventory");
    let after = std::fs::read_to_string(dir.join("admin.log")).unwrap();
    assert_eq!(after.lines().count(), 4);
    assert!(after.lines().last().unwrap().ends_with(&removed));
    assert!(lines[0].ends_with("Dana added item Base.Item0 in Bob's inventory"));
    assert!(lines[1].ends_with("Dana added item Base.Item0 in Dana's inventory"));
    assert!(lines[2].ends_with("admin added item Base.Item0 in Bob's inventory"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn custom_role_ranks_follow_stock_anchors_and_moves_only_send_the_roster() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let edit = |g: &mut Game, op: &[u8]| {
        let mut bytes = op.to_vec();
        bytes.extend(strings(&["PackCheck"]));
        if op == [2] {
            bytes.extend(strings(&["Pack examiner"]));
            for value in [0.25f32, 0.75, 0.5, 1.0] {
                bytes.extend(value.to_be_bytes());
            }
            bytes.extend(2i16.to_be_bytes());
            bytes.extend(strings(&["LoginOnServer", "InspectPlayerInventory"]));
        }
        g.outbox.clear();
        g.on_role_packet(1, PacketType::RolesEdit, &bytes);
        g.services.accounts.role("PackCheck").unwrap().position
    };
    assert_eq!(edit(&mut game, &[0]), 999);
    assert_eq!(game.services.accounts.role("PackCheck").unwrap().colour, [1.0; 4]);
    assert_eq!(edit(&mut game, &[2]), 255);
    assert_eq!(edit(&mut game, &[4, 1]), 1001);
    assert_eq!(edit(&mut game, &[4, 1]), 2001);
    game.console_command("setaccesslevel Bob PackCheck");
    assert!(game.has_capability(2, "InspectPlayerInventory"));
    fail();
    assert_eq!(edit(&mut game, &[4, 1]), 2001);
    assert!(game.outbox.is_empty());
    assert_eq!(edit(&mut game, &[4, 1]), 3001);
    assert_eq!(game.outbox.len(), 2);
    assert!(game.outbox.iter().all(|m| m.kind == PacketType::Roles));
    assert_eq!(game.effective_role(2).position, 3001);
    assert_eq!(edit(&mut game, &[4, 255]), 2001);
    assert_eq!(edit(&mut game, &[4, 255]), 1001);
    assert_eq!(edit(&mut game, &[4, 255]), 255);
    assert_eq!(edit(&mut game, &[4, 255]), 1001);
    let mut reopened = Game::new(game.inventory);
    reopened.load_services().unwrap();
    let role = reopened.services.accounts.role_for("Bob");
    assert_eq!(role.position, 1001);
    assert_eq!(role.colour, [0.25, 0.75, 0.5, 1.0]);
    assert!(role.has("InspectPlayerInventory"));
}

#[test]
fn delegated_role_setup_only_refreshes_members_and_grants_new_automatic_powers() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.remote_players.insert((1, 2));
    let edit = |game: &mut Game, id, name, caps: &[&str]| {
        let mut bytes = vec![if caps.is_empty() { 0 } else { 2 }];
        bytes.extend(strings(&[name]));
        if !caps.is_empty() {
            bytes.extend(strings(&["Test"]));
            for value in [1.0f32; 4] {
                bytes.extend(value.to_be_bytes());
            }
            bytes.extend((caps.len() as i16).to_be_bytes());
            bytes.extend(strings(caps));
        }
        game.outbox.clear();
        game.on_role_packet(id, PacketType::RolesEdit, &bytes);
    };
    let clerk = ["LoginOnServer", "RolesRead", "RolesWrite", "CanSeePlayersStats"];
    edit(&mut game, 1, "Clerk", &[]);
    edit(&mut game, 1, "Clerk", &clerk);
    game.console_command("setaccesslevel Bob Clerk");
    edit(&mut game, 2, "Junior", &[]);
    edit(&mut game, 2, "Junior", &["LoginOnServer", "CanSeePlayersStats"]);
    assert_eq!(game.effective_role(2).position, 256);
    assert_eq!(game.outbox.len(), 2);
    assert!(game.outbox.iter().all(|m| m.kind == PacketType::Roles));
    edit(&mut game, 1, "Clerk", &clerk);
    assert_eq!(game.outbox.iter().filter(|m| m.kind == PacketType::PlayerRole).count(), 2);
    let modes = ["LoginOnServer", "ToggleInvisibleHimself", "ToggleNoclipHimself", "ToggleGodModHimself"];
    fail();
    edit(&mut game, 1, "Clerk", &modes);
    assert!(game.outbox.is_empty());
    assert!(!game.player_invisible(2));
    edit(&mut game, 1, "Clerk", &modes);
    assert!(game.player_invisible(2) && game.player_god_mode(2));
    assert_eq!(game.services.online[&2].extra[17], 1);
    game.services.online.get_mut(&2).unwrap().extra[4] = 0;
    edit(&mut game, 1, "Clerk", &modes);
    assert!(!game.player_invisible(2));
    edit(&mut game, 2, "Stale", &[]);
    assert!(game.outbox.is_empty());
    assert!(game.services.accounts.role("Stale").is_none());
    edit(&mut game, 1, "Clerk", &clerk);
    assert!(!game.player_god_mode(2));
    assert_eq!(game.services.online[&2].extra[17], 0);
}

#[test]
fn lesser_role_editor_cannot_publish_or_store_an_excess_grant() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "user");
    let add = |name| {
        let mut body = vec![0];
        body.extend(strings(&[name]));
        body
    };
    let setup = |name, capability| {
        let mut body = vec![2];
        body.extend(strings(&[name, "editor test"]));
        for _ in 0..4 {
            body.extend(1f32.to_be_bytes());
        }
        body.extend(2i16.to_be_bytes());
        body.extend(strings(&["LoginOnServer", capability]));
        body
    };
    game.on_role_packet(1, PacketType::RolesEdit, &add("Editor"));
    game.on_role_packet(1, PacketType::RolesEdit, &setup("Editor", "RolesWrite"));
    game.console_command("setaccesslevel Bob Editor");
    assert!(game.has_capability(2, "RolesWrite"));
    assert!(!game.has_capability(2, "AdminChat"));
    game.on_role_packet(2, PacketType::RolesEdit, &add("Helper"));
    assert!(game.services.accounts.role("Helper").is_some());
    game.console_command("setaccesslevel Cara Helper");
    assert_eq!(game.effective_role(3).name, "Helper");
    let original = game.services.accounts.snapshot();
    let saved = game.inventory.store().meta(ACCOUNTS_KEY).unwrap().to_vec();
    game.outbox.clear();
    let grant = setup("Helper", "AdminChat");
    game.on_role_packet(2, PacketType::RolesEdit, &grant);
    assert_eq!(game.inventory.store().meta(ACCOUNTS_KEY).unwrap(), saved);
    assert!(game.outbox.is_empty());
    fail();
    game.on_role_packet(1, PacketType::RolesEdit, &grant);
    assert_eq!(game.services.accounts.snapshot(), original);
    assert!(!game.has_capability(3, "AdminChat"));
    assert!(game.outbox.is_empty());
    let mut reopened = Game::new(game.inventory);
    reopened.load_services().unwrap();
    assert_eq!(reopened.services.accounts.snapshot(), original);
    assert_eq!(reopened.services.accounts.role_for("Cara").name, "Helper");
    assert!(!reopened.services.accounts.role_for("Cara").has("AdminChat"));
}

#[test]
fn failed_commit_does_not_publish_group_or_role_edits() {
    let mut backing = nec_game::fixtures::World::new();
    let mut game = game();
    std::mem::swap(&mut backing.inventory, &mut game.inventory);
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let create = strings(&["Oak", "Bob"]);
    backing.fail_next_store_commit();
    game.on_group_packet(2, PacketType::FactionCreate, &create);
    assert!(!game.group_chat_member(2, 4, "oak"));
    assert!(game.outbox.is_empty());
    game.on_group_packet(2, PacketType::FactionCreate, &create);
    assert!(game.group_chat_member(2, 4, "oak"));

    let mut promote = vec![5];
    promote.extend(strings(&["Bob", "observer"]));
    game.outbox.clear();
    backing.fail_next_store_commit();
    game.on_admin_packet(1, PacketType::NetworkUserAction, &promote);
    assert_eq!(game.effective_role(2).name, "user");
    assert!(game.outbox.is_empty());
}

#[test]
fn world_ids_persist_and_reload_keeps_the_startup_cache_id_until_restart() {
    let path = std::env::temp_dir().join(format!(
        "necrod-world-ids-{}-{}.db", std::process::id(), super::accounts::timestamp()
    ));
    let ini = path.with_extension("ini");
    std::fs::write(&ini, "").unwrap();
    let open = || {
        let mut game = new_game(Box::new(nec_persist::SqliteStore::open(&path).unwrap()));
        game.setup_m7_options(&std::fs::read_to_string(&ini).unwrap(), Some(&ini), None).unwrap();
        game
    };
    let ids = |game: &Game| (game.reset_id(), game.services.options.value("ServerPlayerID").to_owned());
    let original = ids(&open());
    assert!((1..100_000_000).contains(&original.0));
    assert!(original.1.parse::<i32>().unwrap() > 0);
    {
        let mut game = open();
        assert_eq!(ids(&game), original);
        game.console_command("changeoption ResetID 17017");
        game.console_command("changeoption ServerPlayerID 73173");
        game.reload_m7_options().unwrap();
        assert_eq!(game.reset_id(), original.0);
        assert!(game.public_options().contains(&("ResetID", "17017")));
        assert!(game.public_options().contains(&("ServerPlayerID", "73173")));
        std::fs::write(&ini, "ResetID=-1").unwrap();
        assert!(game.reload_m7_options().is_err());
        assert_eq!(game.reset_id(), original.0);
        assert!(game.public_options().contains(&("ResetID", "17017")));
    }
    std::fs::write(&ini, "ResetID=17017\nServerPlayerID=73173").unwrap();
    assert_eq!(ids(&open()), (17017, "73173".into()));
    std::fs::write(&ini, "").unwrap();
    assert_eq!(ids(&open()), (17017, "73173".into()));
    std::fs::remove_file(ini).unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn backup_options_follow_live_changes_and_reject_invalid_bounds() {
    let mut game = game();
    game.setup_m7_options("", None, None).unwrap();
    assert_eq!(game.backup_schedule(), (0, 5));
    for (name, value) in [("BackupsCount", "0"), ("BackupsCount", "301"),
        ("BackupsPeriod", "-1"), ("BackupsPeriod", "1501"), ("BackupsOnStart", "invalid")] {
        assert!(game.setup_m7_options(&format!("{name}={value}"), None, None).is_err());
        assert_eq!(game.backup_schedule(), (0, 5));
    }
    game.setup_m7_options("BackupsCount=300\nBackupsPeriod=1500", None, None).unwrap();
    assert_eq!(game.backup_schedule(), (1500, 300));
}

#[test]
fn failed_world_setup_leaves_neither_seed_nor_ids() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    fail();
    assert!(game.setup_m7_options("", None, None).is_err());
    for key in ["terrain:seed", "world:reset_id", "world:player_id"] {
        assert!(game.inventory.store().meta(key).is_none());
    }
}

#[test]
fn legacy_world_preserves_client_cache_and_empty_player_id() {
    let mut game = game();
    game.inventory.store_mut().set_meta("terrain:seed", b"existing").unwrap();
    game.setup_m7_options("", None, None).unwrap();
    assert_eq!(game.reset_id(), 0);
    assert!(game.public_options().contains(&("ServerPlayerID", "")));
    game.publish_loaded_map("Rosewood;Muldraugh, KY");
    assert!(game.public_options().contains(&("Map", "Rosewood;Muldraugh, KY")));
}

#[test]
fn terrain_seed_is_public_and_survives_empty_options() {
    let mut game = game();
    game.setup_m7_options("", None, None).unwrap();
    let generated = game.map_seed().to_owned();
    assert_eq!(generated.len(), 16);
    game.setup_m7_options("Seed=", None, None).unwrap();
    assert_eq!(game.map_seed(), generated);
    game.setup_m7_options("Seed=mapChoice", None, None).unwrap();
    assert!(game.public_options().contains(&("Seed", "mapChoice")));
    game.setup_m7_options("", None, None).unwrap();
    assert_eq!(game.map_seed(), "mapChoice");
}

#[test]
fn roster_lists_connected_logins_and_keeps_replies_private() {
    let mut game = game();
    assert_eq!(game.console_command("players"), "Players connected (0): \n");
    bind(&mut game, 1, "Zoe", "observer");
    bind(&mut game, 2, "Bob", "user");
    game.services.accounts.users.get_mut("bob").unwrap().display_name = Some("Cloud".into());
    assert_eq!(game.console_command("players"), "Players connected (2): \n-Zoe\n-Bob\n");
    game.on_receive_command(1, &strings(&["/players"]));
    assert_eq!(game.outbox.len(), 1);
    let reply = game.outbox.pop().unwrap();
    assert_eq!(reply.target, Target::Player(1));
    assert!(reply.payload.ends_with(b"Players connected (2):  <LINE> -Zoe <LINE> -Bob <LINE> \0\x01"));
    for (actor, line) in [(2, "/players"), (2, "/servermsg nope"), (1, "/servermsg nope")] {
        game.on_receive_command(actor, &strings(&[line]));
        assert_eq!(game.outbox.len(), 1);
        let refusal = game.outbox.pop().unwrap();
        assert_eq!(refusal.target, Target::Player(actor));
        assert!(refusal.payload.ends_with(b"command\0\x01"));
    }
    let oversized = format!("/servermsg {}", "a".repeat(32750));
    game.on_receive_command(2, &strings(&[&oversized]));
    let refusal = game.outbox.pop().unwrap();
    assert_eq!(refusal.target, Target::Player(2));
    assert!(refusal.payload.ends_with(b"\"servermsg\" command\0\x01"));
    game.session_gone(2);
    assert_eq!(game.console_command("players"), "Players connected (1): \n-Zoe\n");
}

#[test]
fn announcements_are_server_alerts_even_without_global_chat() {
    let mut game = game();
    assert!(game.services.options.value("ServerWelcomeMessage").starts_with("Welcome to Project Zomboid"));
    game.setup_m7_options("GlobalChat=false\nServerWelcomeMessage=", None, None).unwrap();
    assert_eq!(game.services.options.value("ServerWelcomeMessage"), "");
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    for invalid in ["/servermsg", "/servermsg a b", "/servermsg \"a", "/servermsg \"\""] {
        game.on_receive_command(1, &strings(&[invalid]));
        assert_eq!(game.outbox.len(), 1);
        assert_eq!(game.outbox.pop().unwrap().target, Target::Player(1));
    }
    for (actor, author, flag) in [(None, "Server", 1), (Some(1), "Alice", 0)] {
        let line = "servermsg \"Welcome back\"";
        if let Some(id) = actor {
            game.on_receive_command(id, &strings(&[&format!("/{line}")]));
            let reply = game.outbox.pop().unwrap();
            assert_eq!(reply.target, Target::Player(id));
            assert!(reply.payload.ends_with(b"Message sent.\0\x01"));
        } else {
            assert_eq!(game.console_command(line), "Message sent.");
        }
        let mut expected = nec_proto::command::encode_chat_message(5, author, "Welcome back");
        expected.extend([1, flag]);
        assert_eq!(game.outbox.len(), 2);
        for id in [1, 2] {
            assert!(game.outbox.iter().any(|m| m.kind == PacketType::ChatMessageToPlayer
                && m.target == Target::Player(id) && m.payload == expected));
        }
        game.outbox.clear();
    }
}

#[test]
fn option_reload_resets_points_and_motion_timeout_only_after_success() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    let path = std::env::temp_dir().join(format!("necrod-counter-reload-{}.ini", std::process::id()));
    let source = "AntiCheatPacketException=3\nAntiCheatPlayer=3\n";
    game.setup_m7_options(source, Some(&path), None).unwrap();
    game.packet_failure(1, "PacketException", "error");
    let counters = |game: &Game| game.services.online[&1].validation.user_log_counters();
    std::fs::write(&path, "AntiCheatPlayer=8").unwrap();
    assert!(game.reload_m7_options().is_err());
    assert_eq!(counters(&game), [("PacketException", 1)]);
    std::fs::write(&path, source).unwrap();
    game.skew_ms += 25_000;
    game.reload_m7_options().unwrap();
    std::fs::remove_file(path).unwrap();
    let now = game.now_ms();
    assert_eq!(counters(&game), [("PacketException", 0)]);
    assert_eq!(game.services.accounts.logs["alice"][0].amount, 1);
    game.tick_validation(now + 15_000);
    assert_eq!(counters(&game), [("PacketException", 0)]);
    game.tick_validation(now + 30_001);
    assert_eq!(counters(&game), [("PacketException", 0), ("PlayerUpdate", 1)]);
}

#[test]
fn configured_port_and_public_reload_do_not_expose_transport_credentials() {
    let mut game = game();
    let dir = std::env::temp_dir().join(format!("necrod-ports-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("ServerOptions.ini");
    let ini = "Password=secret-a\nRCONPassword=secret-b\nDiscordToken=secret-c\nWebhookAddress=secret-d\n";
    std::fs::write(&path, ini).unwrap();
    let port = |ini| Game::startup_settings(ini, &path, &dir).map(|p| p.0);
    assert_eq!(port(ini).unwrap(), 16261);
    assert_eq!(port("DefaultPort=0").unwrap(), 0);
    assert_eq!(port("DefaultPort=65535").unwrap(), 65535);
    for bad in ["DefaultPort=65536", "UDPPort=-1", "UDPPort=bad"] {
        assert!(port(bad).is_err());
    }
    game.setup_m7_options(ini, Some(&path), None).unwrap();
    game.publish_bound_port(27152);
    game.reload_m7_options().unwrap();
    let values = game.client_options();
    assert_eq!(values.len(), 138);
    for pair in [
        ("DefaultPort", "27152"), ("UDPPort", "16262"), ("DiscordEnable", "false"),
        ("server_browser_announced_ip", ""), ("WebhookAddress", ""),
    ] {
        assert!(values.contains(&pair), "{pair:?}");
    }
    assert!(!game.console_command("showoptions").contains("secret-"));
    game.console_command("changeoption WebhookAddress secret-e");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), ini);
    game.console_command("changeoption DefaultPort 27153");
    game.console_command("changeoption UDPPort 27154");
    game.console_command("changeoption server_browser_announced_ip 192.0.2.17");
    game.reload_m7_options().unwrap();
    let values = game.client_options();
    assert!(values.contains(&("DefaultPort", "27153")));
    assert!(values.contains(&("UDPPort", "27154")));
    assert!(values.contains(&("server_browser_announced_ip", "192.0.2.17")));
    assert_eq!(port(&std::fs::read_to_string(&path).unwrap()).unwrap(), 27153);
    for packet in game.outbox.iter().filter(|p| p.kind == PacketType::ReloadOptions) {
        assert!(!String::from_utf8_lossy(&packet.payload).contains("secret-"));
    }
    let audit = std::fs::read_to_string(dir.join("admin.log")).unwrap();
    assert!(!audit.contains("secret-"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn option_commands_keep_private_values_local_and_commit_one_setting_before_publish() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Cara", "observer");
    let dir = std::env::temp_dir().join(format!("necrod-options-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("ServerOptions.ini");
    let source = "# retain\r\nRCONPassword=never-publish\r\nOpen=true\r\nOpen = true\r\n";
    std::fs::write(&path, source).unwrap();
    game.setup_m7_options(source, Some(&path), None).unwrap();
    for line in ["/changeoption Open false", "/showoptions", "/reloadoptions"] {
        game.on_receive_command(2, &strings(&[line]));
        assert_eq!(game.outbox.len(), 1);
        let reply = game.outbox.pop().unwrap();
        assert_eq!(reply.target, Target::Player(2));
        assert!(reply.payload.ends_with(b"Permission denied.\0\x01"));
    }
    game.on_receive_command(3, &strings(&["/changeoption Open false"]));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    game.outbox.clear();
    game.on_receive_command(3, &strings(&["/showoptions"]));
    let reply = game.outbox.pop().unwrap();
    assert_eq!(reply.target, Target::Player(3));
    let list = String::from_utf8_lossy(&reply.payload);
    assert!(list.contains(" <LINE> * Open=true"));
    assert!(!list.contains("RCON") && !list.contains("never-publish"));
    for invalid in [
        "changeoption RCONPassword nope",
        "changeoption Seed other",
        "changeoption Open bogus",
        "changeoption ServerWelcomeMessage \"injected\nOpen=false\"",
        "changeoption ServerWelcomeMessage \"unfinished",
        "changeoption MapRemotePlayerVisibility 8",
    ] {
        game.console_command(invalid);
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    std::fs::write(&path, format!("{source}SleepAllowed=true")).unwrap();
    game.on_receive_command(1, &strings(&["/changeoption Open 0"]));
    assert_eq!(game.outbox.len(), 1);
    assert_eq!(game.outbox[0].kind, PacketType::ChatMessageToPlayer);
    assert_eq!(game.outbox[0].target, Target::Player(1));
    assert!(!game.services.options.flag("Open"));
    assert!(!game.health_rules.sleep_allowed);
    game.console_command("changeoption ServerWelcomeMessage \"Hello there\"");
    let expected = "# retain\r\nRCONPassword=never-publish\r\nOpen=false\r\nSleepAllowed=true\r\nServerWelcomeMessage=Hello there\r\n";
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    let list = game.console_command("showoptions");
    assert!(list.ends_with("\n* ServerWelcomeMessage=Hello there"));
    assert!(!list.contains("never-publish"));
    game.services.online.get_mut(&2).unwrap().joined = false;
    game.on_receive_command(1, &strings(&["/reloadoptions"]));
    assert!(game.health_rules.sleep_allowed);
    let updates: Vec<_> = game.outbox.iter().filter(|m| m.kind == PacketType::ReloadOptions).collect();
    assert_eq!(updates.len(), 2);
    assert!(updates.iter().any(|m| m.target == Target::Connection(2)));
    assert!(updates.iter().any(|m| m.target == Target::Near));
    assert_eq!(updates[0].payload, updates[1].payload);
    assert!(!String::from_utf8_lossy(&updates[0].payload).contains("never-publish"));
    let temp = path.with_extension(format!("ini.{}.tmp", std::process::id()));
    std::fs::write(&temp, "busy").unwrap();
    assert_eq!(game.console_command("changeoption Open 1"), "Unable to save option.");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    assert!(!game.services.options.flag("Open"));
    std::fs::remove_file(temp).unwrap();
    game.console_command("changeoption MaxPlayers 1000");
    assert_eq!(game.max_players(), 1000);
    game.console_command("changeoption MaxPlayers 1001");
    game.console_command("reloadoptions");
    assert_eq!(game.max_players(), 1000);
    assert!(std::fs::read_to_string(&path).unwrap().contains("MaxPlayers=1000"));
    assert!(game.console_command("showoptions").contains("MaxPlayers=1000"));
    let update = game.outbox.iter().rev().find(|m| m.kind == PacketType::ReloadOptions).unwrap();
    let pair = b"\0\x0aMaxPlayers\0\x03254";
    assert!(update.payload.windows(pair.len()).any(|window| window == pair));
    let audit = std::fs::read_to_string(dir.join("admin.log")).unwrap();
    assert!(audit.contains("Alice changed option Open=false"));
    assert!(audit.contains("Alice reloaded options"));
    assert!(audit.contains("Server changed option MaxPlayers=1000"));
    for rejected in ["Bob ", "Cara ", "Open=true", "MaxPlayers=1001", "never-publish", "RCONPassword"] {
        assert!(!audit.contains(rejected), "{rejected}");
    }
    std::fs::remove_file(dir.join("admin.log")).unwrap();
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn option_snapshots_do_not_publish_private_values_and_sandbox_requires_valid_payload_and_role() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.setup_m7_options("PVP=false\nSafetySystem=false\nRCONPort=27015\nRCONPassword=local-test-only\nPassword=private", None, None).unwrap();
    assert!(!game.health_rules.pvp);
    assert!(!game.health_rules.safety);
    assert!(game
        .public_options()
        .iter()
        .all(|(name, _)| !name.contains("Password") && !name.starts_with("RCON")));

    let mut body = b"SAND".to_vec();
    for field in [253, 6, 1] {
        put_i32(&mut body, field);
    }
    let prefix = body.clone();
    body.extend(strings(&["DayLength", "8", ""]));
    let mut previous = body.clone();
    previous[4..8].copy_from_slice(&251_i32.to_be_bytes());
    assert_eq!(super::options::decode_saved_sandbox(&previous), super::options::decode_sandbox(&body));
    assert!(game.on_sandbox_options(1, &previous).is_none());
    assert!(game.on_sandbox_options(2, &body).is_none());
    assert!(game
        .on_sandbox_options(1, &body[..body.len() - 1])
        .is_none());
    assert!(game.on_sandbox_options(1, &body).is_some());
    assert_eq!(game.sandbox.day_length, 8);
    let mut invalid = prefix;
    invalid.extend(strings(&["DayLength", "900", ""]));
    assert!(game.on_sandbox_options(1, &invalid).is_none());
    assert_eq!(game.sandbox.day_length, 8);
    assert_eq!(game.inventory.store().meta("m7:sandbox:v1"), Some(body));
}

#[test]
fn sandbox_file_preserves_group_names_and_applies_only_persisted_edits_on_reopen() {
    let lua = r#"SandboxVars = {
        VERSION = 6, StarterKit = true, MultiHitZombies = true,
        MultiplierConfig = { Strength = 3.25 }, ZombieLore = { Strength = 4 },
        LootItemRemovalList = "A,B", Unknown = 7, GeneratorTileRange = 24,
    }"#;
    let mut game = game();
    game.load_sandbox_fields(lua);
    game.set_sandbox(nec_game::population::Sandbox::parse(lua));
    assert_eq!(game.sandbox_setting("ZombieLore.Strength"), Some("4"));
    assert_eq!(game.sandbox_setting("MultiplierConfig.Strength"), Some("3.25"));
    assert_eq!(game.sandbox_setting("StarterKit"), Some("true"));
    assert_eq!(game.sandbox_setting("LootItemRemovalList"), Some("A,B"));
    assert_eq!(game.sandbox_setting("Unknown"), None);
    assert_eq!(game.sandbox_file_fields().count(), 6);
    assert_eq!(game.sandbox.strength, 4);
    bind(&mut game, 1, "Alice", "admin");
    let mut body = Vec::new();
    nec_proto::connection::write_sandbox_options(
        &mut body, &[("StarterKit", "false"), ("GeneratorTileRange", "27")], "",
    );
    game.on_sandbox_options(1, &body).unwrap();
    assert_eq!(game.sandbox_setting("StarterKit"), Some("false"));
    assert_eq!(game.sandbox.generator.radius, 27);
    let mut reopened = Game::new(game.inventory);
    let changed = lua.replace("MultiHitZombies = true", "MultiHitZombies = false");
    reopened.load_sandbox_fields(&changed);
    reopened.set_sandbox(nec_game::population::Sandbox::parse(&changed));
    reopened.load_services().unwrap();
    assert_eq!(reopened.sandbox_setting("StarterKit"), Some("false"));
    assert_eq!(reopened.sandbox_setting("MultiHitZombies"), Some("false"));
    assert_eq!(reopened.sandbox.strength, 4);
    assert_eq!(reopened.sandbox.generator.radius, 27);
}

#[test]
fn sandbox_rejects_bad_fields_atomically_and_rechecks_live_permissions() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    let snapshot = |key: &str, value: &str| {
        let mut bytes = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut bytes, &[("GeneratorTileRange", "32"), (key, value)], "",
        );
        bytes
    };
    for (key, value) in [
        ("StarterKit", "1"), ("RearVulnerability", "4"), ("WaterShutModifier", "-2"),
        ("ZombieLore.PlayerSpawnZombieRemoval", "5"), ("ZombieLore.Strength", "5"),
        ("GeneratorVerticalPowerRange", "16"), ("ZombieConfig.RallyGroupSize", "1001"),
        ("MultiplierConfig.Strength", "NaN"), ("MultiplierConfig.Global", "1000.01"),
        ("Zombies", "0"), ("Zombies", "999"), ("DayLength", "31"), ("Unregistered", "1"),
    ] {
        assert!(game.on_sandbox_options(1, &snapshot(key, value)).is_none(), "{key}");
        assert_eq!(game.sandbox.generator.radius, 20);
        assert!(game.inventory.store().meta("m7:sandbox:v1").is_none());
    }
    assert!(game.outbox.iter().all(|m| m.kind != PacketType::SandboxOptions));
    for (index, minutes) in [("28", 1.0), ("29", 2.0), ("30", 5.0)] {
        game.on_sandbox_options(1, &snapshot("DayLength", index)).unwrap();
        assert_eq!(game.sandbox.minutes_per_day(), minutes);
    }
    let previous = game.inventory.store().meta("m7:sandbox:v1").unwrap();
    game.console_command("setaccesslevel Dana user");
    game.outbox.clear();
    assert!(game.on_sandbox_options(1, &snapshot("DayLength", "4")).is_none());
    assert_eq!(game.sandbox.minutes_per_day(), 5.0);
    assert_eq!(game.inventory.store().meta("m7:sandbox:v1"), Some(previous));
    assert!(game.outbox.is_empty());
}

#[test]
fn loot_respawn_policy_preserves_stock_defaults_boundaries_and_admin_edits() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    assert!(game.public_options().contains(&("SafehousePreventsLootRespawn", "true")));
    let defaults = game.sandbox.loot_respawn;
    assert_eq!(defaults.marker(1000.), None);
    assert_eq!(defaults.max_items, 5);
    assert!(!defaults.eligible_zone("TownZone", true, 10.));
    assert!(defaults.eligible_zone("TownZones", false, 0.));
    assert!(!defaults.eligible_zone("Forest", false, 100.));
    let snapshot = |values: &[(&str, &str)]| {
        let mut bytes = Vec::new();
        nec_proto::connection::write_sandbox_options(&mut bytes, values, "");
        bytes
    };
    game.on_sandbox_options(1, &snapshot(&[
        ("HoursForLootRespawn", "24"), ("SeenHoursPreventLootRespawn", "2"),
        ("ConstructionPreventsLootRespawn", "false"), ("MaxItemsForLootRespawn", "9"),
    ])).unwrap();
    let rules = game.sandbox.loot_respawn;
    assert_eq!(rules.max_items, 9);
    assert_eq!(rules.marker(23.99), None);
    assert_eq!(rules.marker(24.), Some(31));
    assert_eq!(rules.marker(47.99), Some(31));
    assert_eq!(rules.marker(48.), Some(55));
    assert!(!rules.eligible_zone("TrailerPark", false, 2.));
    assert!(rules.eligible_zone("TrailerPark", true, 2.01));
    for (name, value) in [
        ("HoursForLootRespawn", "-1"), ("SeenHoursPreventLootRespawn", "2.5"),
        ("ConstructionPreventsLootRespawn", "yes"), ("MaxItemsForLootRespawn", "2147483648"),
    ] {
        assert!(game.on_sandbox_options(1, &snapshot(&[(name, value)])).is_none());
        assert_eq!(game.sandbox.loot_respawn, rules);
    }
    let mut reopened = Game::new(game.inventory);
    reopened.load_services().unwrap();
    assert_eq!(reopened.sandbox.loot_respawn, rules);
}

#[test]
fn rolls_multiplier_loads_edits_and_reopens_without_accepting_invalid_values() {
    let mut game = game();
    game.set_sandbox(nec_game::population::Sandbox::parse("RollsMultiplier = 1.75,"));
    assert_eq!(game.sandbox.rolls_multiplier, 1.75);
    bind(&mut game, 1, "Alice", "admin");
    let send = |game: &mut Game, value| {
        let mut bytes = Vec::new();
        nec_proto::connection::write_sandbox_options(&mut bytes, &[("RollsMultiplier", value)], "");
        game.on_sandbox_options(1, &bytes).is_some()
    };
    for value in ["0.1", "100", "2.5"] {
        assert!(send(&mut game, value));
        assert_eq!(game.sandbox.rolls_multiplier, value.parse::<f64>().unwrap());
    }
    for value in ["0", "0.099", "NaN", "inf", "100.001"] {
        assert!(!send(&mut game, value));
        assert_eq!(game.sandbox.rolls_multiplier, 2.5);
    }
    let mut reopened = Game::new(game.inventory);
    reopened.load_services().unwrap();
    assert_eq!(reopened.sandbox.rolls_multiplier, 2.5);
}

#[test]
fn loot_rate_edits_are_atomic_and_reopen_with_the_saved_categories() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    let send = |game: &mut Game, food, tool, rare| {
        let mut bytes = Vec::new();
        nec_proto::connection::write_sandbox_options(&mut bytes, &[
            ("FoodLootNew", food), ("ToolLootNew", tool), ("RareLootFactor", rare),
        ], "");
        game.on_sandbox_options(1, &bytes).is_some()
    };
    assert!(send(&mut game, "4", "0", "0.8"));
    let saved = game.sandbox.loot_rates.clone();
    for invalid in ["4.001", "-0.1", "inf", "NaN"] {
        assert!(!send(&mut game, "1", invalid, "0.9"));
        assert_eq!(game.sandbox.loot_rates, saved);
    }
    assert!(!send(&mut game, "2", "2", "0.1"));
    let mut reopened = Game::new(game.inventory);
    reopened.load_services().unwrap();
    assert_eq!(reopened.sandbox.loot_rates, saved);
}

#[test]
fn first_visit_settings_keep_the_last_valid_admin_snapshot_across_restart() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let packet = |locks, maps, rooms| {
        let mut bytes = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut bytes,
            &[
                ("LockedHouses", locks),
                ("AnnotatedMapChance", maps),
                ("MaximumLootedBuildingRooms", rooms),
            ],
            "",
        );
        bytes
    };
    let initial = packet("1", "1", "0");
    assert!(game.on_sandbox_options(2, &initial).is_none());
    game.on_sandbox_options(1, &initial).unwrap();
    let first = game.sandbox.clone();
    assert_eq!(first.locked_houses, 1);
    assert_eq!(first.annotated_map_chance, 1);
    assert_eq!(first.maximum_looted_building_rooms, 0);
    for invalid in [
        packet("0", "6", "200"),
        packet("7", "6", "200"),
        packet("6", "0", "200"),
        packet("6", "7", "200"),
        packet("6", "6", "-1"),
        packet("6", "6", "201"),
    ] {
        assert!(game.on_sandbox_options(1, &invalid).is_none());
        assert_eq!(game.sandbox, first);
    }
    game.on_sandbox_options(1, &packet("6", "6", "200")).unwrap();
    let check = |server: &Game| {
        assert_eq!(server.sandbox.locked_houses, 6);
        assert_eq!(server.sandbox.annotated_map_chance, 6);
        assert_eq!(server.sandbox.maximum_looted_building_rooms, 200);
        let wire = server.sandbox_wire().unwrap();
        assert!(wire.contains(&("LockedHouses", "6")));
        assert!(wire.contains(&("AnnotatedMapChance", "6")));
        assert!(wire.contains(&("MaximumLootedBuildingRooms", "200")));
    };
    check(&game);
    let mut reopened = Game::new(game.inventory);
    reopened.load_services().unwrap();
    check(&reopened);
}

#[test]
fn story_loot_admin_edits_preserve_csv_and_reject_invalid_snapshots_atomically() {
    let mut game = game();
    game.set_sandbox(nec_game::population::Sandbox::parse("CannedFoodLootNew = 0,"));
    bind(&mut game, 1, "Alice", "admin");
    let snapshot = |values: &[(&str, &str)]| {
        let mut bytes = Vec::new();
        nec_proto::connection::write_sandbox_options(&mut bytes, values, "");
        bytes
    };
    let list = "Other, Base.Dung_Rat, Third";
    let body = snapshot(&[
        ("CannedFoodLootNew", "0.5"), ("RemoveStoryLoot", "true"),
        ("LootItemRemovalList", list), ("MaximumRatIndex", "50"),
        ("DaysUntilMaximumRatIndex", "0"), ("ZombieLore.DisableFakeDead", "3"),
    ]);
    game.on_sandbox_options(1, &body).unwrap();
    let before = game.sandbox.clone();
    assert_eq!(game.canned_food_modifier, 0.);
    assert!(!before.story_loot_allowed("Base.Unlisted", game.canned_food_modifier));
    assert!(!before.story_loot_allowed("Base.Dung_Rat", before.loot_rates.canned_food()));
    for (key, value) in [
        ("CannedFoodLootNew", "NaN"), ("CannedFoodLootNew", "4.01"),
        ("RemoveStoryLoot", "no"), ("MaximumRatIndex", "51"),
        ("DaysUntilMaximumRatIndex", "366"), ("ZombieLore.DisableFakeDead", "0"),
        ("ZombieLore.Speed", "5"), ("ZombieLore.ActiveOnly", "4"),
        ("ZombieLore.SprinterPercentage", "101"),
    ] {
        let bad = snapshot(&[("LootItemRemovalList", ""), (key, value)]);
        assert!(game.on_sandbox_options(1, &bad).is_none());
        assert_eq!(game.sandbox, before);
    }
    let mut reopened = Game::new(game.inventory);
    reopened.load_services().unwrap();
    assert_eq!(reopened.sandbox.loot_item_removal_list, list);
    assert_eq!(reopened.sandbox.current_rat_index(0.), 50);
    assert_eq!(reopened.sandbox.disable_fake_dead, 3);
    assert_eq!(reopened.sandbox.loot_rates.canned_food(), 0.5);
    assert_eq!(reopened.canned_food_modifier, 0.5);
    assert!(reopened.sandbox.story_loot_allowed("Base.Unlisted", reopened.canned_food_modifier));
    assert!(!reopened.sandbox.story_loot_allowed("Base.Dung_Rat", 0.5));
}

#[test]
fn selector_only_edit_keeps_custom_multiplier_on_relay_and_restart() {
    let preset = nec_game::population::Sandbox::parse(
        "VERSION = 6,\nZombies = 4,\nZombieConfig = {\nPopulationMultiplier = 0.65,\n},",
    );
    let mut game = game();
    game.set_sandbox(preset.clone());
    bind(&mut game, 1, "Alice", "admin");
    for (key, value) in [("ZombieConfig.PopulationMultiplier", "2.0"), ("Zombies", "6")] {
        let mut payload = Vec::new();
        nec_proto::connection::write_sandbox_options(&mut payload, &[(key, value)], "");
        game.on_sandbox_options(1, &payload).unwrap();
    }
    let message = game.outbox.iter().rev().find(|m| m.kind == PacketType::SandboxOptions).unwrap();
    let (values, _) = super::options::decode_sandbox(&message.payload).unwrap();
    assert_eq!(values["Zombies"], "6");
    assert_eq!(values["ZombieConfig.PopulationMultiplier"], "2.0");
    assert_eq!(game.sandbox.zombies.multiplier(), 0.0);
    let mut reopened = Game::new(game.inventory);
    reopened.set_sandbox(preset);
    reopened.load_services().unwrap();
    assert_eq!(reopened.public_population_options(), ("6".into(), "2.0".into()));
    assert_eq!(reopened.sandbox.zombies.multiplier(), 0.0);
}

#[test]
fn an_unrelated_stock_option_edit_preserves_an_out_of_range_legacy_multiplier() {
    use nec_game::population::{Sandbox, ZombiePopulation};

    let legacy = Sandbox::parse("Zombies = 8,");
    let mut game = game();
    game.set_sandbox(legacy.clone());
    bind(&mut game, 1, "Dana", "admin");
    let mut payload = Vec::new();
    nec_proto::connection::write_sandbox_options(
        &mut payload,
        &[
            ("Zombies", "4"),
            ("ZombieConfig.PopulationMultiplier", "4.0"),
            ("DayLength", "8"),
        ],
        "",
    );
    assert!(game.on_sandbox_options(1, &payload).is_some());
    assert_eq!(game.sandbox.zombies, ZombiePopulation::Legacy(8));
    assert_eq!(game.sandbox.day_length, 8);

    let saved = game.inventory.store().meta("m7:sandbox:v1").unwrap();
    let mut store = MemoryStore::new();
    store.set_meta("m7:sandbox:v1", &saved).unwrap();
    let mut restarted = new_game(Box::new(store));
    restarted.set_sandbox(legacy);
    restarted.load_services().unwrap();
    assert_eq!(restarted.sandbox.zombies, ZombiePopulation::Legacy(8));
    assert_eq!(restarted.sandbox.day_length, 8);
}

#[test]
fn safety_timers_share_stock_ini_command_and_reload_bounds() {
    let mut game = game();
    let path = std::env::temp_dir().join(format!("necrod-safety-bounds-{}.ini", std::process::id()));
    let initial = "SafetyToggleTimer=1000\nSafetyCooldownTimer=1000\nSafetyDisconnectDelay=60\n";
    std::fs::write(&path, initial).unwrap();
    game.setup_m7_options(initial, Some(&path), None).unwrap();
    bind(&mut game, 1, "Alice", "user");
    let request = nec_proto::lifecycle::SafetyState::default().encode_update(0);
    game.on_change_safety(1, &request);
    assert!((999.0..=1000.0).contains(&game.safety_state(1).toggle));
    bind(&mut game, 2, "Bob", "user");
    game.record_safety_contact(1, 2, 1);
    assert_eq!(game.safety_state(1).cooldown, 1000.0);
    for (key, max) in [("SafetyToggleTimer", 1000), ("SafetyCooldownTimer", 1000), ("SafetyDisconnectDelay", 60)] {
        for invalid in [-1, max + 1] {
            std::fs::write(&path, format!("{key}={invalid}")).unwrap();
            assert!(game.reload_m7_options().is_err());
            assert_eq!(game.services.options.int(key), max);
            std::fs::write(&path, initial).unwrap();
            game.console_command(&format!("changeoption {key} {invalid}"));
            assert_eq!(game.services.options.int(key), max);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), initial);
        }
    }
    for key in ["SafetyToggleTimer", "SafetyCooldownTimer", "SafetyDisconnectDelay"] {
        game.console_command(&format!("changeoption {key} 0"));
        assert_eq!(game.services.options.int(key), 0);
    }
    game.reload_m7_options().unwrap();
    assert_eq!(game.services.safety_toggle_ms(), 0);
    assert_eq!(game.services.safety_cooldown_ms(), 0);
    assert_eq!(game.services.options.int("SafetyDisconnectDelay"), 0);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn client_gameplay_defaults_and_invalid_policy_reload_are_atomic() {
    let mut game = game();
    let path = std::env::temp_dir().join(format!("necrod-client-policy-{}.ini", std::process::id()));
    game.setup_m7_options("", Some(&path), None).unwrap();
    let defaults = game.public_options();
    for pair in [
        ("AntiCheatHit", "2"),
        ("AntiCheatNoClip", "4"),
        ("AntiCheatPacketException", "4"),
        ("AntiCheatPlayer", "2"),
        ("AntiCheatSafeHouse", "2"),
        ("AntiCheatSafety", "2"),
        ("AntiCheatSpeed", "2"),
        ("AntiCheatXP", "2"),
        ("SteamScoreboard", "false"),
        ("SteamVAC", "true"),
        ("UPnP", "true"),
        ("War", "false"),
        ("WarDuration", "3600"),
        ("WarSafehouseHitPoints", "3"),
        ("WarStartDelay", "600"),
        ("NoFire", "false"),
        ("SafehouseAllowFire", "true"),
        ("SafehouseDisableDisguises", "true"),
        ("KnockedDownAllowed", "false"),
        ("PlayerBumpPlayer", "false"),
        ("PVPMeleeWhileHitReaction", "false"),
        ("SpeedLimit", "70.0"),
        ("FastForwardMultiplier", "40.0"),
        ("UsePhysicsHitReaction", "false"),
        ("BloodSplatLifespanDays", "0"),
        ("PVPMeleeDamageModifier", "30.0"),
        ("PVPFirearmDamageModifier", "50.0"),
    ] {
        assert!(defaults.contains(&pair), "{pair:?}");
    }
    for speed in ["10", "42.5", "150"] {
        std::fs::write(&path, format!("NoFire=true\nSpeedLimit={speed}")).unwrap();
        game.reload_m7_options().unwrap();
        assert!(!game.fire_policy_allows(0, 0));
        assert_eq!(game.services.options.value("SpeedLimit").parse::<f64>().unwrap(),
                   speed.parse::<f64>().unwrap());
    }
    for invalid in ["SpeedLimit=9.9", "SpeedLimit=150.1", "SpeedLimit=NaN", "PlayerBumpPlayer=bad",
        "AntiCheatXP=0", "AntiCheatNoClip=5", "WarDuration=59", "WarSafehouseHitPoints=-1",
        "WarStartDelay=0", "War=2", "SteamVAC=invalid", "UPnP=invalid"] {
        std::fs::write(&path, format!("NoFire=false\n{invalid}")).unwrap();
        assert!(game.reload_m7_options().is_err());
        assert!(!game.fire_policy_allows(0, 0));
        assert_eq!(game.services.options.value("SpeedLimit"), "150.0");
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn effect_options_keep_sandbox_expiry_independent_and_preserve_valid_rules_on_error() {
    let mut game = game();
    let path = std::env::temp_dir().join(format!("necrod-effects-{}.ini", std::process::id()));
    let ini = "UsePhysicsHitReaction=true\nBloodSplatLifespanDays=7\nPVPMeleeDamageModifier=12\nPVPFirearmDamageModifier=0.0001";
    std::fs::write(&path, ini).unwrap();
    game.setup_m7_options(ini, Some(&path), None).unwrap();
    bind(&mut game, 1, "Alice", "admin");
    let mut payload = Vec::new();
    nec_proto::connection::write_sandbox_options(
        &mut payload, &[("BloodSplatLifespanDays", "3")], "",
    );
    game.on_sandbox_options(1, &payload).unwrap();
    game.reload_m7_options().unwrap();
    assert_eq!(game.services.options.value("PVPMeleeDamageModifier"), "12.0");
    assert_eq!(game.services.options.value("PVPFirearmDamageModifier"), "1.0E-4");
    assert_eq!(game.health_rules.pvp_melee, 12.0);
    assert_eq!(game.health_rules.pvp_firearm, 0.0001);
    assert_eq!(game.services.options.int("BloodSplatLifespanDays"), 7);
    assert_eq!(game.sandbox.blood_splat_lifespan_days, 3);
    for bad in ["-1", "366", "NaN"] {
        let mut invalid = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut invalid, &[("BloodSplatLifespanDays", bad)], "",
        );
        assert!(game.on_sandbox_options(1, &invalid).is_none());
        assert_eq!(game.sandbox.blood_splat_lifespan_days, 3);
        assert_eq!(game.services.options.int("BloodSplatLifespanDays"), 7);
    }
    for bad in ["UsePhysicsHitReaction=invalid", "BloodSplatLifespanDays=366",
                "BloodSplatLifespanDays=-1", "PVPMeleeDamageModifier=500.001",
                "PVPFirearmDamageModifier=-1", "PVPMeleeDamageModifier=NaN"] {
        std::fs::write(&path, bad).unwrap();
        assert!(game.reload_m7_options().is_err(), "{bad}");
        assert!(game.services.options.flag("UsePhysicsHitReaction"));
        assert_eq!(game.health_rules.pvp_melee, 12.0);
        assert_eq!(game.health_rules.pvp_firearm, 0.0001);
    }
    std::fs::write(&path, "").unwrap();
    game.reload_m7_options().unwrap();
    assert_eq!(game.health_rules.pvp_melee, 30.0);
    assert_eq!(game.health_rules.pvp_firearm, 50.0);
    assert_eq!(game.services.options.int("BloodSplatLifespanDays"), 0);
    assert_eq!(game.sandbox.blood_splat_lifespan_days, 3);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn population_timing_options_validate_and_survive_reload() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    let build_payload = |value| {
        let mut payload = Vec::new();
        nec_proto::connection::write_sandbox_options(
            &mut payload,
            &[
                ("ZombieConfig.PopulationStartMultiplier", "0.5"),
                ("ZombieConfig.PopulationPeakDay", "18"),
                ("ZombieConfig.RespawnHours", value),
                ("ZombieConfig.RespawnUnseenHours", "2.5"),
                ("ZombieConfig.RespawnMultiplier", "0.15"),
                ("ZombieConfig.RedistributeHours", "6"),
                ("ZombieConfig.ZombiesCountBeforeDelete", "29"),
            ],
            "",
        );
        payload
    };
    assert!(game.on_sandbox_options(1, &build_payload("NaN")).is_none());
    assert!(game.inventory.store().meta("m7:sandbox:v1").is_none());
    assert!(game.on_sandbox_options(1, &build_payload("12.5")).is_some());
    let timing = &game.sandbox.population_timing;
    assert_eq!(timing.start_multiplier, 0.5);
    assert_eq!(timing.peak_day, 18);
    assert_eq!(timing.respawn_hours, 12.5);
    assert_eq!(timing.respawn_unseen_hours, 2.5);
    assert_eq!(timing.respawn_multiplier, 0.15);
    assert_eq!(timing.redistribute_hours, 6.0);
    assert_eq!(timing.trim_threshold, 29);
    let mut reloaded = new_game(Box::new(MemoryStore::new()));
    let saved = game.inventory.store().meta("m7:sandbox:v1").unwrap();
    reloaded.inventory.store_mut().set_meta("m7:sandbox:v1", &saved).unwrap();
    reloaded.load_services().unwrap();
    assert_eq!(reloaded.sandbox.population_timing, *timing);
}

#[test]
fn user_log_preserves_stock_row_order_after_repeat_reports() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.setup_m7_options("AntiCheatNoClip=3", None, None).unwrap();
    for reason in ["Basement", "Unreachable", "Basement"] {
        game.validation_failure(2, "Bob", "AntiCheatNoClip", "NoClip", reason);
        game.skew_ms += 1_001;
    }
    game.outbox.clear();
    game.on_admin_packet(1, PacketType::RequestUserLog, &strings(&["Bob"]));
    let mut r = Reader::new(&game.outbox[0].payload);
    assert_eq!(r.utf().unwrap(), "Bob");
    assert_eq!(r.i32().unwrap(), 2);
    for (reason, count) in [("Basement", 2), ("Unreachable", 1)] {
        for field in ["Bob", "SuspiciousActivity", reason, "AntiCheatNoClip"] {
            assert_eq!(r.utf().unwrap(), field);
        }
        assert!(!r.utf().unwrap().is_empty());
        assert_eq!(r.i32().unwrap(), count);
    }
    assert_eq!(r.i32().unwrap(), 1);
    assert_eq!(r.utf().unwrap(), "NoClip");
    assert_eq!(r.i32().unwrap(), 3);
    assert!(r.finish().is_ok());
}

#[test]
fn user_log_reports_the_selected_online_players_counters_only_to_staff() {
    let mut game = game();
    game.setup_m7_options("AntiCheatPacketException=3\nAntiCheatPlayer=4", None, None).unwrap();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.start_validation(2, 0);
    game.packet_failure(2, "PacketType", "unknown");
    game.packet_failure(2, "PacketType", "unknown");
    game.packet_failure(2, "PacketException", "error");
    game.outbox.clear();
    let request = strings(&["Bob"]);
    game.on_admin_packet(2, PacketType::RequestUserLog, &request);
    assert!(game.outbox.is_empty());
    let check = |game: &mut Game, expected: &[(&str, i32)]| {
        game.outbox.clear();
        game.on_admin_packet(1, PacketType::RequestUserLog, &request);
        assert_eq!(game.outbox.len(), 1);
        let reply = &game.outbox[0];
        assert_eq!((reply.target, reply.kind), (Target::Player(1), PacketType::RequestUserLog));
        let mut r = Reader::new(&reply.payload);
        assert_eq!(r.utf().unwrap(), "Bob");
        assert_eq!(r.i32().unwrap(), 1);
        for v in ["Bob", "SuspiciousActivity", "unknown", "AntiCheatPacketException"] {
            assert_eq!(r.utf().unwrap(), v);
        }
        assert!(!r.utf().unwrap().is_empty());
        assert_eq!(r.i32().unwrap(), 1);
        assert_eq!(r.i32().unwrap(), expected.len() as i32);
        for &(name, count) in expected {
            assert_eq!(r.utf().unwrap(), name);
            assert_eq!(r.i32().unwrap(), count);
        }
        assert!(r.finish().is_ok());
    };
    check(&mut game, &[("PacketException", 1), ("PacketType", 2)]);
    game.tick_validation(150_001);
    check(&mut game, &[("PacketException", 0), ("PacketType", 1)]);
    game.session_gone(2);
    check(&mut game, &[]);
}

#[test]
fn roster_counters_follow_log_amounts_through_removal_failure_and_restart() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let mut logs = game.services.accounts.clone();
    for _ in 0..2 {
        logs.log("bob", "SuspiciousActivity", "First", "server", 1);
        logs.log("bob", "Kicked", "Reason", "server", 1);
        logs.log("bob", "WarningPoint", "Note", "Alice", 3);
    }
    logs.log("bob", "SuspiciousActivity", "Second", "server", 1);
    logs.log("bob", "UnauthorizedPacket", "Not suspicion", "server", 1);
    logs.log("alice", "Kicked", "Unrelated", "server", 1);
    game.commit_accounts(logs).unwrap();
    let totals = |g: &Game| g.services.accounts.user_counters("bob");
    assert_eq!(totals(&game), [6, 3, 2]);
    let remove = PacketType::RemoveUserlog;
    let warning = strings(&["Bob", "WarningPoint", "Note"]);
    game.on_admin_packet(2, remove, &warning);
    fail();
    game.on_admin_packet(1, remove, &warning);
    assert_eq!(totals(&game), [6, 3, 2]);
    game.on_admin_packet(1, remove, &warning);
    game.on_admin_packet(1, remove, &strings(&["Bob", "SuspiciousActivity", "First"]));
    assert_eq!(totals(&game), [0, 1, 2]);
    game.load_services().unwrap();
    assert_eq!(totals(&game), [0, 1, 2]);
    assert_eq!(game.services.accounts.user_counters("alice"), [0, 0, 1]);
    assert_eq!(game.services.accounts.users["bob"].warnings, 0);
}

#[test]
fn warning_point_reply_has_a_bound_actor_and_updates_the_same_durable_record() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let mut warning = strings(&["Bob", "Test warning"]);
    put_i32(&mut warning, 3);
    game.on_admin_packet(2, PacketType::AddWarningPoint, &warning);
    assert!(game.outbox.is_empty());
    game.on_admin_packet(1, PacketType::AddWarningPoint, &warning);
    assert_eq!(game.services.accounts.users["bob"].warnings, 3);
    assert_eq!(game.outbox.len(), 1);
    let message = game.outbox.pop().unwrap();
    assert_eq!((message.target, message.kind), (Target::Player(2), PacketType::WorldMessage));
    assert_eq!(message.payload, strings(&["Dana", " gave you 3 warning point(s), reason: Test warning "]));
    game.load_services().unwrap();
    assert_eq!(game.services.accounts.users["bob"].warnings, 3);
    game.on_admin_packet(1, PacketType::RequestUserLog, &strings(&["Bob"]));
    let reply = game.outbox.last().unwrap();
    assert_eq!(
        (reply.target, reply.kind),
        (Target::Player(1), PacketType::RequestUserLog)
    );
    let mut read = Reader::new(&reply.payload);
    assert_eq!(
        (read.utf().unwrap(), read.i32().unwrap()),
        ("Bob".to_owned(), 1)
    );
    for field in ["Bob", "WarningPoint", "Test warning", "Dana"] {
        assert_eq!(read.utf().unwrap(), field);
    }
    assert!(!read.utf().unwrap().is_empty());
    assert_eq!(read.i32().unwrap(), 3);
    assert_eq!(read.i32().unwrap(), 0);
    assert!(read.finish().is_ok());
}

#[test]
fn nutrition_edits_gate_server_metabolism_without_resetting_the_body() {
    let mut game = game();
    game.load_services().unwrap();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.bodies.get_mut(&2).unwrap().condition.nutrition = [0., 1., 1., 1., 80.];
    let mut now = game.now_ms();
    game.last_condition_ms = now;
    for enabled in [false, true, false, true] {
        let mut packet = vec![];
        let changes = [
            ("Nutrition", if enabled { "true" } else { "false" }),
            ("DayLength", "4"),
        ];
        nec_proto::connection::write_sandbox_options(&mut packet, &changes, "");
        let before = game.bodies[&2].condition.nutrition;
        assert!(game.on_sandbox_options(2, &packet).is_none());
        game.on_sandbox_options(1, &packet).unwrap();
        assert_eq!(game.bodies[&2].condition.nutrition, before);
        now += 1000;
        game.advance_condition(now);
        let after = game.bodies[&2].condition.nutrition;
        if enabled {
            assert!(after[0] < before[0]);
            for i in 1..=3 {
                let rate = [0., 0.00086, 0.00113, 0.0035][i];
                assert!((before[i] - after[i] - rate * 16.).abs() < 0.000001);
            }
        } else {
            assert_eq!(after, before);
        }
    }
}

#[test]
fn body_weight_command_requires_current_permission_and_survives_nutrition_updates() {
    use nec_proto::table::{Command, Value};
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    game.sandbox.nutrition = true;
    let change = |game: &mut Game, actor, id, weight| {
        let mut bytes = vec![0];
        bytes.extend(Command {
            slot: 0,
            module: "player".into(),
            verb: "setWeight".into(),
            args: vec![
                (Value::Text("id".into()), Value::Number(id)),
                (Value::Text("weight".into()), Value::Number(weight)),
            ],
        }.encode_server());
        game.on_client_command(actor, &bytes);
    };
    change(&mut game, 2, 1.0, 92.0);
    change(&mut game, 2, 2.0, 92.0);
    change(&mut game, 1, 65538.0, 92.0);
    for value in [29.9, 130.1, f64::NAN, f64::INFINITY] {
        change(&mut game, 1, 2.0, value);
    }
    assert!(game.outbox.is_empty());
    assert_eq!(game.bodies[&1].condition.nutrition[4], 80.0);
    assert_eq!(game.bodies[&2].condition.nutrition[4], 80.0);
    change(&mut game, 1, 2.0, 92.5);
    assert_eq!(game.outbox.len(), 1);
    let update = game.outbox.pop().unwrap();
    assert_eq!(update.target, Target::Player(2));
    assert_eq!(update.kind, PacketType::PlayerStats);
    assert_eq!(update.payload, game.bodies[&2].condition.player_stats(2));
    let now = game.now_ms();
    game.last_condition_ms = now;
    game.advance_condition(now + 100);
    assert!((game.bodies[&2].condition.nutrition[4] - 92.5).abs() < 0.01);
    let hp = game.bodies[&2].overall();
    change(&mut game, 1, 2.0, 30.0);
    assert_eq!(game.bodies[&2].condition.nutrition[4], 35.0);
    assert!(game.bodies[&2].overall() < hp);
    game.console_command("setaccesslevel Dana user");
    change(&mut game, 1, 2.0, 78.0);
    assert_eq!(game.bodies[&2].condition.nutrition[4], 35.0);
}

#[test]
fn checksum_policy_respects_role_configuration_and_sanctions() {
    for policy in 1..=4 {
        let mut game = game();
        bind(&mut game, 1, "Alice", "user");
        bind(&mut game, 2, "Bob", "admin");
        assert!(!game.bypass_checksum(1));
        assert!(game.bypass_checksum(2));
        game.setup_m7_options("DoLuaChecksum=false", None, None).unwrap();
        assert!(game.bypass_checksum(1));
        game.setup_m7_options(&format!("AntiCheatChecksum={policy}"), None, None).unwrap();
        assert_eq!(game.checksum_policy_enabled(), policy != 4);
        game.record_checksum_difference(1, &[0, 1, 0]);
        game.checksum_timeout(1);
        assert_eq!(game.services.accounts.banned_users.contains_key("alice"), policy == 1);
        assert_eq!(game.services.accounts.users["alice"].kicks, i32::from(policy == 2));
        assert_eq!(game.has_login(1), policy >= 3);
        assert!(game.has_login(2));
    }
}

#[test]
fn coordinate_teleport_checks_exact_self_before_case_insensitive_lookup() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    bind(&mut game, 3, "Jen", "observer");
    for (caller, line, expected) in [
        (2, "/tpto 3,4,0", "not right"),
        (3, "/tpto Bob 3,4,0", "An Observer can only teleport himself"),
        (3, "/teleportto JEN 3,4,0", "An Observer can only teleport himself"),
        (1, "/tpto missing 3,4,0", "Can't find player missing"),
        (1, "/tpto 3,4", "Teleport to coordinates"),
        (2, "/clear", &format!("{}Console cleared", "<LINE>".repeat(50))),
        (2, "/list", "UI_ServerOptionDesc_List"),
        (2, "/list invalid", "Subsystem error: invalid"),
    ] {
        game.on_receive_command(caller, &strings(&[line]));
        assert_eq!(game.outbox.len(), 1, "{line}");
        let msg = game.outbox.pop().unwrap();
        assert_eq!(msg.kind, PacketType::ChatMessageToPlayer);
        assert_eq!(msg.target, Target::Player(caller));
        assert!(String::from_utf8_lossy(&msg.payload).contains(expected), "{line}");
    }
    game.on_receive_command(3, &strings(&["/teleportto Jen 3.75,4.25,0"]));
    assert_eq!(game.positions[&3], (3.75, 4.25, 0.0));
    game.outbox.clear();
    game.on_receive_command(1, &strings(&["/tpto bOB 3.75,-1.25,0"]));
    let tp = game.outbox.iter().find(|m| m.kind == PacketType::Teleport).unwrap();
    assert_eq!(tp.target, Target::Player(2));
    assert_eq!(game.positions[&2], (3.75, -1.25, 0.0));
    let reply = game.outbox.iter().find(|m| m.kind == PacketType::ChatMessageToPlayer).unwrap();
    assert_eq!(reply.target, Target::Player(1));
    let mut reader = nec_proto::Reader::new(&reply.payload);
    reader.i32().unwrap();
    assert_eq!(reader.utf().unwrap(), "Server");
    assert_eq!(reader.utf().unwrap(), "bOB teleported to 3,-2,0");
    assert_eq!(game.console_command("tpto 3,4,0"), "Error");
}

#[test]
fn long_command_notice_keeps_utf_rows_and_private_recipients() {
    let mut game = game();
    bind(&mut game, 1, "Dana", "admin");
    bind(&mut game, 2, "Bob", "user");
    let text = "abcé\n".repeat(6000);
    game.service_chat_notice(1, &text);
    assert_eq!(game.outbox.len(), 2);
    let mut combined = String::new();
    for message in game.outbox {
        assert_eq!(message.target, Target::Player(1));
        let mut reader = nec_proto::Reader::new(&message.payload);
        reader.i32().unwrap();
        assert_eq!(reader.utf().unwrap(), "Server");
        let body = reader.utf().unwrap();
        assert!(body.ends_with('\n'));
        combined.push_str(&body);
    }
    assert_eq!(combined, text);
}

#[test]
fn local_ip_exception_preserves_account_bans_and_other_addresses() {
    let mut game = game();
    game.console_command("banip 127.0.0.1");
    game.console_command("banip 127.0.0.2");
    game.console_command("banuser Bob");
    game.load_services().unwrap();
    assert_eq!(game.login_account(4, LOCAL, &login("Bob")).unwrap_err(), "Banned");
    let other = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
    assert_eq!(game.login_account(4, other, &login("Other")).unwrap_err(), "Banned");
    assert!(game.login_account(4, LOCAL, &login("Other")).is_ok());
}

#[test]
fn ip_viewer_releases_only_the_address_and_audits_only_after_commit() {
    let dir = std::env::temp_dir().join(format!("necrod-ip-log-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    game.setup_m7_options("", Some(&dir.join("options.ini")), None).unwrap();
    bind(&mut game, 1, "Dana", "admin");
    let name = "192.0.2.42";
    bind(&mut game, 2, name, "user");
    let path = dir.join("admin.log");
    let mut bytes = vec![5];
    bytes.extend(strings(&[name, ""]));
    let release = PacketType::BanUnbanUserAction;
    fail();
    assert_eq!(game.console_command("banip 192.0.2.42"), "Could not save ban state.");
    assert!(!path.exists());
    game.console_command("banip 192.0.2.42");
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(before.contains("System banned IP 192.0.2.42"));
    game.on_admin_packet(2, PacketType::ViewBannedIPs, &[]);
    game.on_admin_packet(2, release, &bytes);
    fail();
    game.on_admin_packet(1, release, &bytes);
    assert!(game.outbox.is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert_eq!(game.services.accounts.banned_ips.len(), 1);
    game.on_admin_packet(1, release, &bytes);
    assert!(game.outbox.iter().all(|m| m.target == Target::Player(1)));
    assert!(game.outbox.iter().any(|m| m.kind == PacketType::ViewBannedIPs && m.payload == [0; 4]));
    game.load_services().unwrap();
    assert!(game.services.accounts.banned_ips.is_empty());
    assert!(!game.services.accounts.logs.contains_key(name));
    assert_eq!(game.services.accounts.role_for(name).name, "user");
    let audit = std::fs::read_to_string(&path).unwrap();
    assert!(audit.contains("Dana unbanned IP 192.0.2.42"));
    assert_eq!(audit.lines().count(), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn standalone_ip_bans_only_change_future_admission_and_survive_reload() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let address = game.services.online[&2].address;
    let cmd = format!("banip {address}");
    game.on_receive_command(2, &strings(&[&cmd]));
    assert_eq!(game.outbox.pop().unwrap().target, Target::Player(2));
    assert!(game.services.accounts.banned_ips.is_empty());
    fail();
    assert_eq!(game.console_command(&cmd), "Could not save ban state.");
    assert!(game.services.accounts.banned_ips.is_empty());
    assert_eq!(game.console_command(&cmd), format!("System banned IP {address} (connection-type=UDPRakNet)"));
    assert!(game.has_login(2));
    assert!(game.outbox.is_empty());
    game.load_services().unwrap();
    assert_eq!(game.login_account(4, address, &login("Other")).unwrap_err(), "Banned");
    let undo = format!("unbanip {address}");
    fail();
    assert_eq!(game.console_command(&undo), "Could not save ban state.");
    assert!(game.services.accounts.banned_ips.contains_key(&address));
    game.console_command(&undo);
    game.load_services().unwrap();
    assert!(game.login_account(4, address, &login("Other")).is_ok());
    assert!(game.console_command("banip invalid").contains("Use /banip"));
}

#[test]
fn direct_ip_steam_list_is_durable_and_independent_of_admission() {
    let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut game = new_game(store);
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    for line in ["banid example", "unbanid example"] {
        assert_eq!(game.console_command(line), "Server is not in Steam mode");
    }
    for id in ["a", "admin1", "bad.id", "bad@id"] {
        assert!(game.console_command(&format!("addsteamid {id}")).contains("Invalid steamID"));
    }
    game.on_receive_command(2, &strings(&["/addsteamid FixtureP19"]));
    assert!(game.services.accounts.allowed_steam_ids.is_empty());
    fail();
    assert!(game.console_command("addsteamid FixtureP19").contains("Could not save"));
    assert!(game.services.accounts.allowed_steam_ids.is_empty());
    assert!(game.console_command("addsteamid FixtureP19").contains("added to"));
    game.load_services().unwrap();
    assert!(game.console_command("addsteamid FixtureP19").contains("already exists"));
    assert!(game.console_command("removesteamid fixturep19").contains("doesn't exists"));
    assert!(game.console_command("removesteamid FixtureP19").contains("removed from"));
    game.load_services().unwrap();
    assert!(game.services.accounts.allowed_steam_ids.is_empty());
}

#[test]
fn thunder_tool_authorizes_native_selection_and_all_online_players() {
    use nec_proto::table::{Command, Value};
    let mut game = game();
    bind(&mut game, 1, "Alice", "moderator");
    bind(&mut game, 2, "Bob", "user");
    game.slots.extend([(1,0), (2,0)]);
    let packet = |square: Option<i32>| {
        let mut args = vec![(Value::Text("isAll".into()), Value::Bool(square.is_none()))];
        if let Some(x) = square {
            args.push((Value::Text("x".into()), Value::Number(x.into())));
            args.push((Value::Text("y".into()), Value::Number(0.)));
        }
        let mut bytes = vec![0];
        bytes.extend(Command {slot: 0, module: "event".into(), verb: "thunder".into(), args}.encode_server());
        bytes
    };
    game.on_client_command(2, &packet(None));
    game.on_client_command(2, &packet(Some(1)));
    game.on_client_command(1, &packet(Some(999)));
    assert!(game.outbox.is_empty());
    game.on_client_command(1, &packet(Some(2)));
    assert_eq!(game.outbox.len(), 1);
    assert_eq!(game.outbox.pop().unwrap().payload, [2,0,0,0,2,0,0,0,0,1,1,1]);
    game.on_client_command(1, &packet(None));
    assert_eq!(game.outbox.len(), 2);
    game.outbox.sort_by_key(|event| event.payload[4]);
    for (x, event) in (1..=2).zip(&game.outbox) {
        assert_eq!(event.kind, PacketType::ClimateManagerPacket);
        assert_eq!(event.target, Target::Near);
        assert_eq!(event.payload, [2,0,0,0,x,0,0,0,0,1,1,1]);
    }
}

#[test]
fn weather_commands_emit_one_private_notice_and_only_authorized_thunder_events() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    for line in ["/alarm", "/lightning", "/thunder", "/startrain 60"] {
        game.on_receive_command(2, &strings(&[line]));
        assert_eq!(game.outbox.len(), 1);
        let reply = game.outbox.pop().unwrap();
        assert_eq!(reply.target, Target::Player(2));
        assert!(String::from_utf8_lossy(&reply.payload).contains("not right"));
    }
    for (line, x, flash) in [("/lightning", 1, 1), ("/lightning bOB", 2, 1), ("/thunder Bob", 2, 0)] {
        game.on_receive_command(1, &strings(&[line]));
        assert_eq!(game.outbox.len(), 2);
        let reply = game.outbox.pop().unwrap();
        assert_eq!(reply.kind, PacketType::ChatMessageToPlayer);
        assert_eq!(reply.target, Target::Player(1));
        let event = game.outbox.pop().unwrap();
        assert_eq!(event.kind, PacketType::ClimateManagerPacket);
        assert_eq!(event.payload, [2,0,0,0,x,0,0,0,0,0,flash,1]);
    }
    assert_eq!(game.console_command("lightning"), "Pass a username");
    assert_eq!(game.console_command("alarm"), "Not in a room");
}

#[test]
fn vehicle_sandbox_wire_only_applies_after_commit_and_survives_restart() {
    let path = std::env::temp_dir().join(format!("necrod-parking-sandbox-{}.db", crate::server_nanos()));
    let db = || Box::new(nec_persist::SqliteStore::open(&path).unwrap());
    let (store, fail) = nec_game::fixtures::store_with_commit_failure_on(
        db(), nec_persist::Key::Meta("m7:sandbox:v1".into()),
    );
    let mut game = new_game(store);
    game.load_services().unwrap();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let before = game.vehicle_sandbox_options();
    let changes = [
        ("EnableVehicles", "false"), ("VehicleEasyUse", "true"), ("CarSpawnRate", "5"),
        ("InitialGas", "1"), ("ChanceHasGas", "3"), ("CarAlarm", "6"),
        ("VehicleStoryChance", "1"), ("CarGeneralCondition", "2"), ("LockedCar", "6"),
        ("RecentlySurvivorVehicles", "2"), ("TrafficJam", "false"), ("ZombieAttractionMultiplier", "2.5"),
        ("CarGasConsumption", "17.5"), ("SirenShutoffHours", "0.25"), ("SirenEffectsZombies", "false"),
    ];
    let mut packet = vec![];
    nec_proto::connection::write_sandbox_options(&mut packet, &changes, "Apocalypse");
    assert!(game.on_sandbox_options(2, &packet).is_none());
    fail();
    assert!(game.on_sandbox_options(1, &packet).is_none());
    assert_eq!(game.vehicle_sandbox_options(), before);
    game.on_sandbox_options(1, &packet).unwrap();
    let after = changes.map(|(key, value)| (key, value.to_string()));
    assert_eq!(game.vehicle_sandbox_options(), after);
    drop(game);
    let mut restored = new_game(db());
    restored.load_services().unwrap();
    assert_eq!(restored.vehicle_sandbox_options(), after);
    drop(restored);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn night_length_is_a_stored_enum_without_changing_the_climate_clock() {
    let mut game = game();
    game.load_services().unwrap();
    bind(&mut game, 1, "Alice", "admin");
    let mut snapshot = None;
    let original = game.clock();
    for value in ["1", "2", "3", "4", "5", "0", "6"] {
        let mut packet = vec![];
        nec_proto::connection::write_sandbox_options(&mut packet, &[("NightLength", value)], "");
        let valid = !matches!(value, "0" | "6");
        assert_eq!(game.on_sandbox_options(1, &packet).is_some(), valid);
        if valid {
            snapshot = Some(packet);
        }
        assert_eq!(game.sandbox_setting("NightLength"), Some(if valid { value } else { "5" }));
        assert_eq!(game.inventory.store().meta("m7:sandbox:v1"), snapshot);
        assert_eq!(game.clock().time_of_day, original.time_of_day);
        assert_eq!(game.clock().multiplier, original.multiplier);
    }
}

#[test]
fn erosion_edits_keep_the_world_unit_and_only_change_subsequent_ticks() {
    // Stock111 starts at noon with a fast 28-tick unit and a month of prior growth.
    let start = nec_game::population::Sandbox::parse(
        "StartTime = 3,\nTimeSinceApo = 2,\nErosionSpeed = 1,\nErosionDays = 0,",
    );
    let (store, fail) = nec_game::fixtures::store_with_commit_failure_on(
        Box::new(MemoryStore::new()), nec_persist::Key::Meta("m7:sandbox:v1".into()),
    );
    let mut game = new_game(store);
    game.load_world_start(&start).unwrap();
    game.set_sandbox(start);
    game.load_services().unwrap();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let edit = |game: &mut Game, id, fields: &[(&str, &str)]| {
        let mut packet = vec![];
        nec_proto::connection::write_sandbox_options(&mut packet, fields, "");
        game.on_sandbox_options(id, &packet)
    };
    assert_eq!(game.erosion_time(), [28, 1, 100, 0]);
    game.world_age = 5.75;
    edit(&mut game, 1, &[("ErosionSpeed", "5"), ("Temperature", "5")]).unwrap();
    assert_eq!(game.erosion_time(), [28, 5, 100, 0]);
    game.world_age = 6.25;
    let custom = [("ErosionDays", "1")];
    assert!(edit(&mut game, 2, &custom).is_none());
    fail();
    assert!(edit(&mut game, 1, &custom).is_none());
    assert_eq!(game.sandbox().erosion_days, 0);
    assert_eq!(game.erosion_time(), [28, 8, 100, 0]);
    edit(&mut game, 1, &custom).unwrap();
    assert_eq!(game.erosion_time(), [28, 8, 100, 0]);
    game.world_age = 7.0;
    assert_eq!(game.erosion_time(), [28, 13, 9, 0]);
    edit(&mut game, 1, &[("ErosionDays", "-1")]).unwrap();
    assert_eq!(game.erosion_time(), [28, 13, 9, 0]);
    game.world_age = 7.4;
    assert_eq!(game.erosion_time(), [28, 13, 0, 0]);
    edit(&mut game, 1, &[("ErosionDays", "0")]).unwrap();
    game.world_age = 7.75;
    assert_eq!(game.erosion_time(), [28, 15, 0, 0]);
    edit(&mut game, 1, &[("ErosionDays", "2")]).unwrap();
    game.world_age = 10.1;
    assert_eq!(game.erosion_time(), [28, 29, 10, 0]);
    edit(&mut game, 1, &[("ErosionDays", "0"), ("TimeSinceApo", "1")]).unwrap();
    assert_eq!(game.erosion_time(), [28, 29, 10, 0]);
    game.world_age = 10.25;
    assert_eq!(game.erosion_time(), [28, 0, 11, 0]);
    game.world_age = 17.0;
    assert_eq!(game.erosion_time(), [28, 13, 12, 1]);
}

#[test]
fn erosion_reopens_from_the_mode_boundary_and_saved_age() {
    let path = std::env::temp_dir().join(format!("necrod-erosion-{}.db", crate::server_nanos()));
    let db = || Box::new(nec_persist::SqliteStore::open(&path).unwrap());
    let initial = nec_game::population::Sandbox::parse(
        "StartTime = 3,\nTimeSinceApo = 2,\nErosionSpeed = 1,\nErosionDays = 0,",
    );
    let mut game = new_game(db());
    game.load_world_start(&initial).unwrap();
    game.set_sandbox(initial.clone());
    game.load_services().unwrap();
    bind(&mut game, 1, "Alice", "admin");
    let edit = |game: &mut Game, days: &str| {
        let changes = [("ErosionSpeed", "5"), ("ErosionDays", days)];
        let mut packet = vec![];
        nec_proto::connection::write_sandbox_options(&mut packet, &changes, "");
        game.on_sandbox_options(1, &packet).unwrap();
    };
    game.world_age = 6.25;
    edit(&mut game, "1");
    game.world_age = 7.0;
    edit(&mut game, "-1");
    game.world_age = 7.4;
    edit(&mut game, "0");
    game.world_age = 7.75;
    edit(&mut game, "2");
    game.world_age = 10.1;
    edit(&mut game, "0");
    game.world_age = 17.0;
    assert_eq!(game.erosion_time(), [28, 13, 12, 1]);
    let sample = game.world_age_write();
    game.inventory.store_mut().commit(&[sample]).unwrap();
    drop(game);
    let mut game = new_game(db());
    game.load_world_start(&initial).unwrap();
    game.set_sandbox(initial);
    game.load_services().unwrap();
    assert_eq!(game.world_age, 17.0);
    assert_eq!(game.sandbox().erosion_speed, 5);
    assert_eq!(game.erosion_time(), [28, 14, 12, 0]);
    game.load_services().unwrap();
    assert_eq!(game.erosion_time(), [28, 14, 12, 0]);
    game.world_age += 14.0 / 6.0;
    assert_eq!(game.erosion_time(), [28, 0, 13, 0]);
    drop(game);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn climate_cycle_sandbox_rejects_failed_edits_and_reopens() {
    let path = std::env::temp_dir().join(format!("necrod-cycles-{}.db", crate::server_nanos()));
    let db = || Box::new(nec_persist::SqliteStore::open(&path).unwrap());
    let (store, fail) = nec_game::fixtures::store_with_commit_failure_on(
        db(), nec_persist::Key::Meta("m7:sandbox:v1".into()),
    );
    let mut game = new_game(store);
    game.load_services().unwrap();
    bind(&mut game, 1, "Alice", "admin");
    bind(&mut game, 2, "Bob", "user");
    let changes = [("ClimateCycle", "6"), ("DayNightCycle", "3"), ("FogCycle", "2")];
    let mut packet = vec![];
    nec_proto::connection::write_sandbox_options(&mut packet, &changes, "Apocalypse");
    assert!(game.on_sandbox_options(2, &packet).is_none());
    fail();
    assert!(game.on_sandbox_options(1, &packet).is_none());
    assert_eq!(game.sandbox().climate_cycle, 1);
    game.on_sandbox_options(1, &packet).unwrap();
    let check = |game: &mut Game| {
        game.world_age = 4.5;
        assert_eq!(game.sandbox().day_night_cycle, 3);
        assert!(game.drying_snow());
        assert!(game.precipitation() >= 0.5);
        let (values, _, _) = game.queue_weather();
        assert!(values[0] < 0.);
        assert_eq!((values[2], values[5]), (0., 0.));
    };
    check(&mut game);
    drop(game);
    let mut restored = new_game(db());
    restored.load_services().unwrap();
    check(&mut restored);
    drop(restored);
    std::fs::remove_file(path).unwrap();
}
