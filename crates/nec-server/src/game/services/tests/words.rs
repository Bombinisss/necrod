use super::*;
use std::fs;

fn fixture(g: &mut Game, id: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("necrod-words-{}-{id}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let ini = "GoodWordListFile=good.txt\nBadWordListFile=bad.txt\nBadWordReplacement=[MASK]\n";
    let path = dir.join("ServerOptions.ini");
    fs::write(&path, ini).unwrap();
    fs::write(dir.join("good.txt"), "CobaltBlue\nmarmottrail").unwrap();
    fs::write(dir.join("bad.txt"), " cobalt \r\nmarmot\nadmin\n").unwrap();
    g.setup_m7_options(ini, Some(&path), None).unwrap();
    dir
}

fn general(author: &str, text: &str) -> Vec<u8> {
    let mut body = 0i32.to_be_bytes().to_vec();
    body.extend(strings(&[author, text]));
    body.push(0);
    body
}

#[test]
fn live_chat_settings_gate_messages_without_dropping_memberships() {
    let mut g = game();
    let dir = fixture(&mut g, "streams");
    g.console_command("changeoption GlobalChat false");
    bind(&mut g, 1, "Alice", "admin");
    bind(&mut g, 2, "Bob", "user");
    let send = |g: &mut Game, text: &str, delivered: bool| {
        let payload = general("Bob", text);
        g.on_chat(2, PacketType::ChatMessageFromPlayer, &payload);
        if delivered {
            let message = g.outbox.pop().unwrap();
            assert_eq!(message.target, Target::Player(1));
            assert_eq!(message.kind, PacketType::ChatMessageToPlayer);
            assert_eq!(message.payload, payload);
        }
        assert!(
            g.outbox.is_empty(),
            "unexpected relay or chat membership change"
        );
    };
    send(&mut g, "disabled", false);
    g.console_command("changeoption GlobalChat true");
    g.console_command("changeoption ChatMessageCharacterLimit 64");
    assert_eq!(g.services.options.int("ChatMessageCharacterLimit"), 64);
    send(&mut g, &"a".repeat(90), true);
    g.console_command(r#"changeoption ChatStreams "s,r, all""#);
    send(&mut g, "whitespace is significant", false);
    g.reload_m7_options().unwrap();
    assert_eq!(g.outbox.len(), 1);
    assert_eq!(g.outbox.pop().unwrap().kind, PacketType::ReloadOptions);
    send(&mut g, "still disabled", false);
    g.console_command("changeoption ChatStreams s,unknown,all");
    send(&mut g, "restored", true);
    send(&mut g, &"😀".repeat(512), true);
    send(&mut g, &"😀".repeat(513), false);
    g.services.options.set("ChatStreams", "s,\"all\"".into());
    send(&mut g, "quoted", true);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn list_exceptions_and_wildcards_mask_whole_tokens_in_java_units() {
    let mut g = game();
    let dir = fixture(&mut g, "mask");
    let words = &g.services.options.words;
    for rejected in ["cobalt", "BlueCOBALTlake", "cob!lt", "c***lt"] {
        assert!(words.detect(rejected), "{rejected}");
    }
    for allowed in ["CobaltBlue", "marmottrail", "c****t", "cobal!", "cob.lt"] {
        assert!(!words.detect(allowed), "{allowed}");
    }
    assert_eq!(
        words
            .filter(
                "bright bluecobaltcoat plain cobaltblue cob!lt marmottrail",
                "[MASK]"
            )
            .unwrap(),
        "bright [MASK] plain cobaltblue [MASK] marmottrail"
    );
    assert_eq!(
        words
            .filter("preCOBALTpost marmot! here  there", "*")
            .unwrap(),
        "************* ******* here  there"
    );
    assert_eq!(words.filter("😀cobalt", "*").unwrap(), "********");
    assert!(g.valid_account_name("admin"));
    assert_eq!(
        g.login_account(1, LOCAL, &login("BlueCobaltLake"))
            .unwrap_err(),
        "InvalidUsername"
    );
    assert!(g
        .console_command("adduser cob!lt")
        .contains("Invalid username"));
    assert!(g
        .console_command("adduser CobaltBlue")
        .contains("created without password"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn list_path_publishes_on_reload_but_dictionary_changes_on_restart() {
    let mut g = game();
    let dir = fixture(&mut g, "reload");
    let file = dir.join("ServerOptions.ini");
    fs::write(dir.join("next.txt"), "porcelain").unwrap();
    bind(&mut g, 1, "Alice", "user");
    let before = fs::read(&file).unwrap();
    assert_eq!(
        g.service_command(Some(1), "changeoption BadWordListFile next.txt")
            .unwrap(),
        "Permission denied."
    );
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(g.services.options.value("BadWordListFile"), "bad.txt");
    g.console_command("changeoption BadWordPolicy 4");
    assert_eq!(g.services.options.int("BadWordPolicy"), 3);
    g.console_command("changeoption BadWordListFile next.txt");
    g.console_command("changeoption BadWordReplacement *");
    fs::remove_file(dir.join("bad.txt")).unwrap();
    g.reload_m7_options().unwrap();
    assert!(g
        .client_options()
        .contains(&("BadWordListFile", "next.txt")));
    assert_eq!(
        g.services
            .options
            .words
            .filter(
                "cobalt porcelain",
                g.services.options.value("BadWordReplacement")
            )
            .unwrap(),
        "****** porcelain"
    );
    let mut cold = game();
    cold.setup_m7_options(&fs::read_to_string(&file).unwrap(), Some(&file), None)
        .unwrap();
    assert!(cold.valid_account_name("cobalt"));
    assert!(!cold.valid_account_name("porcelain"));
    assert!(cold
        .setup_m7_options("BadWordListFile=../outside", Some(&file), None)
        .is_err());
    let outside = std::env::current_exe().unwrap();
    assert!(cold
        .setup_m7_options(
            &format!("BadWordListFile={}", outside.display()),
            Some(&file),
            None
        )
        .is_err());
    cold.setup_m7_options(
        &format!("BadWordListFile={}", dir.join("next.txt").display()),
        Some(&file),
        None,
    )
    .unwrap();
    assert!(!cold.valid_account_name("porcelain"));
    assert!(cold
        .setup_m7_options("BadWordListFile=missing", Some(&file), None)
        .is_ok());
    assert!(cold.valid_account_name("porcelain"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn authenticated_chat_masks_for_peers_and_preserves_audit_and_ban_across_restart() {
    let (store, fail) =
        nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
    let mut g = new_game(store);
    let dir = fixture(&mut g, "ban");
    bind(&mut g, 1, "Alice", "admin");
    bind(&mut g, 2, "Bob", "user");
    let send = |g: &mut Game, id, author, text| {
        g.outbox.clear();
        g.on_chat(
            id,
            PacketType::ChatMessageFromPlayer,
            &general(author, text),
        );
    };
    let masked = |g: &Game, peer, author| {
        g.outbox.iter().any(|p| {
            p.target == Target::Player(peer)
                && p.kind == PacketType::ChatMessageToPlayer
                && p.payload == general(author, "[MASK] test")
        })
    };
    send(&mut g, 2, "Alice", "cobalt test");
    assert!(g.outbox.is_empty() && g.services.accounts.logs.is_empty());
    for _ in 0..2 {
        send(&mut g, 2, "Bob", "cobalt test");
        assert!(masked(&g, 1, "Bob"));
    }
    let rows = &g.services.accounts.logs["bob"];
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "SuspiciousActivity");
    assert_eq!(rows[0].amount, 1);
    for policy in ["1", "2"] {
        g.services.options.set("BadWordPolicy", policy.into());
        send(&mut g, 1, "Alice", "cobalt test");
        assert!(masked(&g, 2, "Alice"));
        assert!(!g.services.accounts.logs.contains_key("alice"));
    }
    send(&mut g, 2, "Bob", "cobalt test");
    assert!(masked(&g, 1, "Bob"));
    assert!(!g.services.online.contains_key(&2));
    assert_eq!(g.services.accounts.users["bob"].kicks, 1);
    bind(&mut g, 2, "Bob", "user");
    g.services.options.set("BadWordPolicy", "1".into());
    fail();
    send(&mut g, 2, "Bob", "cobalt test");
    assert!(g.outbox.is_empty() && g.services.online.contains_key(&2));
    assert!(!g.services.accounts.banned_users.contains_key("bob"));
    send(&mut g, 2, "Bob", "cobalt test");
    assert!(masked(&g, 1, "Bob"));
    assert!(!g.services.online.contains_key(&2));
    let mut cold = Game::new(g.inventory);
    cold.load_services().unwrap();
    assert_eq!(
        cold.login_account(2, LOCAL, &login("Bob")).unwrap_err(),
        "Banned"
    );
    let rows = &cold.services.accounts.logs["bob"];
    assert_eq!(rows.len(), 4);
    for (row, kind) in rows.iter().zip(["SuspiciousActivity", "Kicked", "Banned"]) {
        assert_eq!(row.kind, kind);
        assert_eq!(row.actor, "BadWordPolicy");
        assert_eq!(row.text, "cobalt test");
    }
    assert_eq!(rows[3].actor, "System");
    assert_eq!(rows[3].text, "BadWordPolicy");
    fs::remove_dir_all(dir).unwrap();
}
