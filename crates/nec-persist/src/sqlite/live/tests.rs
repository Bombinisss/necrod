use super::*;
use crate::{tests::container, Store};
use std::path::PathBuf;

struct Save(PathBuf);

impl Save {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("necrod-live-{}-{name}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path.join("save.db"))
    }
    fn open(&self) -> SqliteStore {
        SqliteStore::open_server(&self.0).unwrap()
    }
    fn disk(&self) -> SqliteStore {
        SqliteStore::open(&self.0).unwrap()
    }
}

impl Drop for Save {
    fn drop(&mut self) {
        std::fs::remove_dir_all(self.0.parent().unwrap()).unwrap();
    }
}

fn inventory(user: &str) -> Key {
    Key::PlayerInventory {
        username: user.into(),
        slot: 0,
    }
}

fn transfer(owner: &str) -> Vec<StoreWrite> {
    ["a", "b"]
        .iter()
        .map(|&user| {
            StoreWrite::put(
                inventory(user),
                if user == owner { vec![42] } else { vec![] },
            )
        })
        .chain([StoreWrite::put(
            Key::Meta("owner".into()),
            owner.as_bytes().to_vec(),
        )])
        .collect()
}

fn check(store: &SqliteStore, owner: &str) {
    for w in transfer(owner) {
        assert_eq!(store.get(&w.key), w.value);
    }
}

#[test]
fn live_transfer_is_atomic_and_immediate_while_disk_is_locked() {
    let save = Save::new("locked");
    save.disk().commit(&transfer("a")).unwrap();
    let mut store = save.open();
    assert!(SqliteStore::open_server(&save.0).is_err());
    let disk = save.disk();
    disk.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    store.commit(&transfer("b")).unwrap();
    store
        .schedule_snapshot(vec![StoreWrite::put(Key::Meta("clock".into()), vec![1])])
        .unwrap();
    store.set_meta("clock", &[2]).unwrap();
    assert!(!store.snapshots_pending());
    check(&store, "b");
    check(&disk, "a");
    assert_eq!(store.meta("clock"), Some(vec![2]));
    assert_eq!(disk.meta("clock"), None);
    let mut invalid = transfer("a");
    invalid.push(StoreWrite::put(inventory(""), vec![99]));
    assert!(store.commit(&invalid).is_err());
    check(&store, "b");
    disk.conn.execute_batch("ROLLBACK").unwrap();
    store.flush().unwrap();
    check(&disk, "b");
    assert_eq!(disk.meta("clock"), Some(vec![2]));
    drop(store);
    check(&save.open(), "b");
}

#[test]
fn live_failed_disk_transaction_keeps_its_place_and_retries() {
    let save = Save::new("retry");
    let mut disk = save.disk();
    disk.commit(&transfer("a")).unwrap();
    disk.conn
        .execute_batch(
            "CREATE TRIGGER reject_transfer BEFORE UPDATE ON player_inventories
        WHEN new.username='b' BEGIN SELECT RAISE(ABORT,'disk fault'); END;",
        )
        .unwrap();
    let mut store = save.open();
    store.commit(&transfer("b")).unwrap();
    assert!(store.flush().is_err());
    check(&store, "b");
    check(&disk, "a");
    store.set_meta("later", &[1]).unwrap();
    assert!(store.flush().is_err());
    assert_eq!(disk.meta("later"), None);
    disk.conn
        .execute_batch("DROP TRIGGER reject_transfer")
        .unwrap();
    store.flush().unwrap();
    check(&disk, "b");
    assert_eq!(disk.meta("later"), Some(vec![1]));
    assert_eq!(
        store
            .live
            .as_ref()
            .unwrap()
            .shared
            .state
            .lock()
            .unwrap()
            .bytes,
        0
    );
}

#[test]
fn live_backpressure_refuses_before_changing_ram_then_resumes() {
    let save = Save::new("pressure");
    let mut store = save.open();
    let disk = save.disk();
    disk.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let payload = vec![5; 1024 * 1024];
    for _ in 0..31 {
        store.set_meta("large", &payload).unwrap();
    }
    let mut batch = transfer("a");
    batch.push(StoreWrite::put(Key::Meta("large".into()), payload));
    assert_eq!(
        store.commit(&batch).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(store.meta("owner"), None);
    assert_eq!(store.get(&inventory("a")), None);
    disk.conn.execute_batch("ROLLBACK").unwrap();
    store.flush().unwrap();
    store.commit(&batch).unwrap();
    drop(store);
    check(&disk, "a");
}

#[test]
fn live_quarantine_and_replacement_survive_reopen() {
    let save = Save::new("quarantine");
    let mut store = save.open();
    store
        .commit(&[StoreWrite::put_container(container(1), vec![1], 22)])
        .unwrap();
    store.quarantine(&container(1), "retired").unwrap();
    store
        .commit(&[StoreWrite::put_container(container(1), vec![2], 33)])
        .unwrap();
    drop(store);
    let store = save.open();
    assert_eq!(store.quarantined(), [(container(1), "retired".to_string())]);
    assert_eq!(store.get(&container(1)), Some(vec![2]));
    assert_eq!(store.sprite_id(&container(1)), Some(33));
}

#[test]
fn live_crash_recovers_only_whole_transfers() {
    // The parent runs this test alone in a fresh directory, without
    // introducing a process-wide configuration switch.
    let cwd = std::env::current_dir().unwrap();
    if cwd.join("crash-transfer-child").is_file() {
        let path = Path::new("save.db");
        assert!(!path.exists());
        let mut store = SqliteStore::open_server(path).unwrap();
        store.commit(&transfer("a")).unwrap();
        store.flush().unwrap();
        let lock = Connection::open(path).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        store.commit(&transfer("b")).unwrap();
        check(&store, "b");
        std::thread::sleep(Duration::from_millis(75));
        std::process::exit(73);
    }
    let save = Save::new("crash");
    let directory = save.0.parent().unwrap();
    std::fs::write(directory.join("crash-transfer-child"), []).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "sqlite::live::tests::live_crash_recovers_only_whole_transfers",
        ])
        .current_dir(directory)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    check(&save.open(), "a");
}
