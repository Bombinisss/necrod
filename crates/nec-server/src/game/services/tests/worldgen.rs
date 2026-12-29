use super::*;
#[test]
fn worldgen_requires_saveworld_and_matches_command_grammar() {
    let mut game = game();
    bind(&mut game, 1, "Alice", "user");
    bind(&mut game, 2, "Bob", "admin");
    let run = |game: &mut Game, id, line: &str| game.worldgen_command(Some(id), line).unwrap();
    for op in ["start", "recheck", "stop", "status"] {
        assert!(run(&mut game, 1, &format!("/worldgen {op}")).contains("has not right"));
    }
    assert_eq!(
        run(&mut game, 2, "/worldgen status slow"),
        "Generating map: 0/0 using 1 threads"
    );
    let help = game.services.help.description("Worldgen");
    for command in [
        "worldgen",
        "worldgen STATUS",
        "worldgen test",
        "worldgen start slow slow",
    ] {
        assert_eq!(game.console_command(command), help);
    }
    assert_eq!(game.console_command("worldgen stop"), "Stopped");
    assert!(game.has_login(1) && game.has_login(2));
}

#[test]
fn worldgen_cell_is_durable_recheckable_and_subordinate_to_saved_edits() {
    use nec_proto::chunk::ChunkRequest;
    use nec_world::{ChunkLookup, WorldMap};
    use std::{
        fs,
        sync::Arc,
        time::{Duration, Instant},
    };
    let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let root = std::env::temp_dir().join(format!("necrod-worldgen-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let map = root.join("bounded");
    fs::create_dir(&map).unwrap();
    for name in [
        "41_36.lotheader",
        "world_41_36.lotpack",
        "chunkdata_41_36.bin",
    ] {
        fs::copy(media.join("maps/Muldraugh, KY").join(name), map.join(name)).unwrap();
    }
    let options = root.join("ServerOptions.ini");
    let world = Arc::new(WorldMap::open(&media, map.to_str().unwrap()).unwrap());
    assert_eq!(world.authored_maps(), [map]);
    let request = || ChunkRequest {
        request_number: 1,
        wx: 1330,
        wy: 1182,
        crc: 0,
    };
    let read = |terrain| match terrain {
        ChunkLookup::Chunk(chunk) => chunk,
        _ => panic!("terrain missing"),
    };
    let pristine = read(world.lookup_chunk(1330, 1182));
    let wait = |game: &mut Game| {
        let start = Instant::now();
        while game.services.generator.running() {
            assert!(start.elapsed() < Duration::from_secs(90));
            std::thread::sleep(Duration::from_millis(10));
            game.poll_worldgen(false);
        }
    };
    {
        let mut game = game();
        game.set_world(world.clone());
        let reader = game.terrain_reader(world.clone(), Some(&options), Some(&media), 99);
        bind(&mut game, 1, "Alice", "user");
        assert_eq!(read(reader(request())), pristine);
        assert!(game
            .console_command("worldgen start slow")
            .contains("/1024 using 1 threads"));
        assert!(!game.has_login(1));
        assert_eq!(
            game.login_account(2, LOCAL, &login("Bob")).unwrap_err(),
            "server-closed"
        );
        assert_eq!(game.console_command("worldgen stop"), "Stopped");
        assert!(!game.services.generator.running());
        assert!(game.login_account(2, LOCAL, &login("Bob")).is_ok());
        assert!(game
            .console_command("worldgen start slow")
            .contains("/1024 using 1 threads"));
        wait(&mut game);
        assert_eq!(
            game.console_command("worldgen status slow"),
            "Generating map: 1024/1024 using 1 threads"
        );
        assert_eq!(read(reader(request())), pristine);
        for (command, total) in [
            ("worldgen start slow", 2048),
            ("worldgen recheck slow", 3072),
        ] {
            game.console_command(command);
            wait(&mut game);
            assert_eq!(
                game.console_command("worldgen status slow"),
                format!("Generating map: {total}/1024 using 1 threads")
            );
        }
    }
    let db = rusqlite::Connection::open(root.join("worldgen.db")).unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM terrain", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(count(), 1024);
    let mut game = game();
    game.set_world(world.clone());
    let reader = game.terrain_reader(world.clone(), Some(&options), Some(&media), 99);
    assert_eq!(read(reader(request())), pristine);
    let saved = || {
        db.query_row(
            "SELECT data FROM terrain WHERE x=1330 AND y=1182",
            [],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .unwrap()
    };
    let original = saved();
    // Prove the reopened reader actually uses the sidecar, not fallback.
    db.execute("UPDATE terrain SET data=(SELECT data FROM terrain WHERE x=1330 AND y=1183) WHERE x=1330 AND y=1182",[]).unwrap();
    let alternate = read(world.lookup_chunk(1330, 1183));
    assert_ne!(alternate, pristine);
    assert_eq!(read(reader(request())), alternate);
    fs::create_dir(root.join("metagrid")).unwrap();
    fs::write(root.join("metagrid/metacell_41_36.bin"), []).unwrap();
    db.execute("DELETE FROM terrain WHERE x=1330 AND y=1183", [])
        .unwrap();
    db.execute("UPDATE terrain SET data=x'ff' WHERE x=1330 AND y=1182", [])
        .unwrap();
    assert_eq!(read(reader(request())), pristine);
    assert!(game.console_command("worldgen start").contains("0/0 using"));
    wait(&mut game);
    assert_eq!(count(), 1023);
    assert!(game
        .console_command("worldgen recheck slow")
        .contains("/1024 using"));
    wait(&mut game);
    assert_eq!(count(), 1024);
    assert_eq!(saved(), original);
    // A changed source square always wins over a previously generated chunk.
    let sq = pristine
        .squares
        .iter()
        .find(|q| !q.sprites.is_empty())
        .unwrap();
    world.record_removed_object(nec_world::RemovedMapObject {
        square: (1330 * 8 + i32::from(sq.x), 1182 * 8 + i32::from(sq.y), sq.z),
        authored_index: 0,
        sprite: sq.sprites[0],
    });
    let updated = read(world.lookup_chunk(1330, 1182));
    assert_ne!(updated, pristine);
    assert_eq!(read(reader(request())), updated);
    drop(reader);
    drop(game);
    let mut other = super::game();
    let _reader = other.terrain_reader(world, Some(&options), Some(&media), 100);
    assert_eq!(count(), 0);
}
