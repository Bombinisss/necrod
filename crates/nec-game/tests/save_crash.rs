//! Exercise the game writes against a live SQLite writer and after a process kill.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nec_game::fixtures::{crate_id, plain, World};
use nec_game::inventory::DEFAULT_CAPACITY;
use nec_game::{object_state, transaction::Transactions};
use nec_persist::{CorpseSquare, Key, SqliteStore};
use nec_proto::inventory::{ContainerId, ItemTransaction, TransactionEntry, TransactionState};
use nec_proto::item::{ItemContainerData, ItemRecord};
use nec_proto::lifecycle::{default_visual, DeadBody, DEAD_BODY_TYPE};

const DB: &str = "save.db";
const WRITER_REQUEST: &str = "run-writer";
const ACCEPTED: &str = "accepted";
const COMMITTED: &str = "committed";
const CRATE_ITEM: i32 = 5_001_001;
const LOOTED_ITEM: i32 = 5_001_002;
const REMAINING_ITEM: i32 = 5_001_003;
const DOOR: (i32, i32, i32) = (19, 10, 0);
const BODY: CorpseSquare = CorpseSquare {
    x: 12,
    y: 10,
    z: 0,
    index: 0,
};
const CORPSE: ContainerId = ContainerId::DeadBody {
    x: BODY.x,
    y: BODY.y,
    z: 0,
    index: BODY.index,
};
const GROUND: ContainerId = ContainerId::Floor {
    x: 13,
    y: 10,
    z: 0,
    squares: Vec::new(),
};

fn open_world(path: &Path) -> World {
    let mut world = World::with_store(Box::new(SqliteStore::open(&path.join(DB)).unwrap()));
    world.inventory.set_ground_enabled(true);
    world
}

fn item_ids(world: &mut World, container: &ContainerId) -> Vec<i32> {
    world
        .inventory
        .items_in(container)
        .unwrap()
        .iter()
        .map(ItemRecord::id)
        .collect()
}

fn assert_committed(path: &Path) {
    let mut world = open_world(path);
    assert!(world.crate_ids(1).is_empty());
    assert_eq!(item_ids(&mut world, &GROUND), [CRATE_ITEM]);
    assert_eq!(world.player_ids(), [LOOTED_ITEM]);
    assert_eq!(item_ids(&mut world, &CORPSE), [REMAINING_ITEM]);
    let inventory = world
        .inventory
        .store()
        .get(&Key::CorpseInventory(BODY))
        .unwrap();
    assert_eq!(ItemContainerData::decode(&inventory).unwrap().capacity, 12);
    let corpses = world.inventory.corpses_in_chunk(1, 1);
    assert_eq!(corpses.len(), 1);
    assert_eq!(corpses[0].0, (4, 2, 0));
    assert_eq!(corpses[0].1.len(), 1);
    assert_eq!(
        object_state::door_of(world.inventory.store(), DOOR, 1),
        Some((true, false, false, -1))
    );
}

struct Writer {
    path: PathBuf,
    child: Child,
}

impl Writer {
    fn wait_for(&mut self, marker: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "writer exited before {marker}"
            );
            if self.path.join(marker).is_file() {
                break;
            }
            assert!(Instant::now() < deadline, "writer did not reach {marker}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for name in [
            DB,
            "save.db-wal",
            "save.db-shm",
            WRITER_REQUEST,
            ACCEPTED,
            COMMITTED,
        ] {
            let _ = fs::remove_file(self.path.join(name));
        }
        let _ = fs::remove_dir(&self.path);
    }
}

#[test]
fn completed_saves_are_visible_live_and_survive_killing_the_writer() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("nec-save-crash-{}-{unique}", std::process::id()));
    fs::create_dir(&path).unwrap();
    fs::File::create(path.join(WRITER_REQUEST)).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "save_crash_writer", "--ignored", "--nocapture"])
        .current_dir(&path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut writer = Writer { path, child };

    writer.wait_for(ACCEPTED);
    {
        let mut reader = open_world(&writer.path);
        assert_eq!(reader.crate_ids(1), [CRATE_ITEM]);
        assert!(item_ids(&mut reader, &GROUND).is_empty());
        assert!(reader.player_ids().is_empty());
        assert_eq!(
            item_ids(&mut reader, &CORPSE),
            [LOOTED_ITEM, REMAINING_ITEM]
        );
    }

    writer.child.stdin.take().unwrap().write_all(&[1]).unwrap();
    writer.wait_for(COMMITTED);
    assert_committed(&writer.path);
    assert!(
        writer.child.try_wait().unwrap().is_none(),
        "writer is still live"
    );

    writer.child.kill().unwrap();
    assert!(!writer.child.wait().unwrap().success());
    assert!(writer.path.join("save.db-wal").is_file());
    assert_committed(&writer.path);
}

#[test]
#[ignore = "child process of the crash durability test"]
fn save_crash_writer() {
    let directory = std::env::current_dir().unwrap();
    if !directory.join(WRITER_REQUEST).is_file() {
        return;
    }
    let mut world = open_world(&directory);
    world
        .inventory
        .insert_item(&crate_id(1), plain(7, CRATE_ITEM))
        .unwrap();

    // A corpse stored before the server used the stock human corpse capacity.
    let mut corpse_inventory = ItemContainerData::new("inventorymale", DEFAULT_CAPACITY);
    corpse_inventory.items = vec![plain(7, LOOTED_ITEM), plain(8, REMAINING_ITEM)];
    let body = DeadBody {
        position: [12.5, 10.5, 0.0],
        female: false,
        descriptor: None,
        was_zombie: true,
        persistent_outfit_id: 0,
        visual: &default_visual(),
        object_id: (world.inventory.next_corpse_id().unwrap(), DEAD_BODY_TYPE),
        container_id: 1,
        inventory: &corpse_inventory,
        worn: &[],
        attached: &[],
        fall_on_front: false,
        angle: 0.0,
        death_time: 0.0,
        reanimate_time: -1.0,
    };
    world.inventory.add_corpse(BODY, &body, None).unwrap();

    let request = ItemTransaction {
        id: 1,
        state: TransactionState::Request,
        player: 1,
        entries: vec![
            TransactionEntry {
                item_id: CRATE_ITEM,
                source: crate_id(1),
                destination: GROUND,
            },
            TransactionEntry {
                item_id: LOOTED_ITEM,
                source: CORPSE,
                destination: ContainerId::PlayerInventory { player: 1 },
            },
        ],
        extra: None,
        direction: None,
        duration: None,
        offset: Some((0.25, 0.75, 0.0)),
    };
    let mut transactions = Transactions::new();
    let reply = transactions.request(&mut world.inventory, 1, 0, request);
    assert_eq!(reply.state, TransactionState::Accept);
    fs::File::create(directory.join(ACCEPTED)).unwrap();

    io::stdin().read_exact(&mut [0]).unwrap();
    let finished = transactions.due(&mut world.inventory, reply.duration.unwrap() as u64);
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].reply.state, TransactionState::Done);
    object_state::set_door(world.inventory.store_mut(), DOOR, 1, true, false).unwrap();
    fs::File::create(directory.join(COMMITTED)).unwrap();

    // Retain the world and its open SQLite connection until the parent kills us.
    loop {
        thread::park();
    }
}
