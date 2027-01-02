//! A small fake world for the inventory tests: a row of squares, each with a floor
//! and a crate, except the first, which has a fridge with a freezer.

use std::cell::Cell;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

use nec_persist::{Key, MemoryStore, SqliteStore, Store, StoreWrite};
use nec_proto::inventory::ContainerId;
use nec_proto::item::{BagTail, ItemContainerData, ItemRecord};
use nec_world::TileContainers;

use crate::content::{ItemContent, RadioChannel};
use crate::inventory::{Inventory, ItemCatalog, SquareView, WorldView};
use crate::loot::LootTables;
use crate::scripts::{FoodScript, ItemScript, ScriptCatalog, ScriptName};

pub const FLOOR: i32 = 1000;
pub const CRATE: i32 = 2000;
pub const FRIDGE: i32 = 2001;
/// A door sprite: square 19 has [floor, door].
pub const DOOR: i32 = 3000;
/// A window sprite: square 19 is [floor, door, window].
pub const WINDOW: i32 = 3001;

/// The fixture catalog, by registry id: 1 and 2 are bags; 4 is a plain item the
/// server must not build (its script is complex); 5 is clothing; 6 is a 300-page
/// writable book; 8 weighs 40; 9, 10 and 11 are food; 12 is a weapon with no stats;
/// 13 is clothing with a clothing definition; 14 a plain item with a component;
/// 15 an animal (never built); the rest weigh 1. From 16 on, one script per class
/// of `M4-PERSISTENCE.md` 6d and 6e (see the `match` below, and [`FURNITURE`]).
pub fn catalog() -> ItemCatalog {
    let mut scripts = ScriptCatalog::default();
    for index in 0..NAMED_CLASSES {
        scripts.items.push(ScriptName {
            module: "Base".into(),
            // One script is a digital alarm garment, one a `Classic` (analogue) one.
            name: if index == CLASSIC_GARMENT {
                "AlarmClockClothing_Classic".to_owned()
            } else {
                format!("Item{index}")
            },
        });
        let mut script = ItemScript::default();
        match index {
            1 | 2 => {
                script.kind = "container".into();
                script.weight = 0.5;
                script.capacity = 10;
            }
            4 => {
                script.complex = true;
                script.complex_reason = Some("recorded media".into());
            }
            5 => script.kind = "clothing".into(),
            6 => {
                script.kind = "literature".into();
                script.number_of_pages = 300;
                script.can_be_write = true;
            }
            8 => script.weight = 40.0,
            9 => {
                script.kind = "food".into();
                script.food = FoodScript {
                    hunger_change: -10.0,
                    thirst_change: -20.0,
                    endurance_change: 5.0,
                    calories: 170.0,
                    proteins: 7.0,
                    lipids: 1.0,
                    carbohydrates: 33.0,
                    days_fresh: Some(5),
                    days_totally_rotten: Some(10),
                    unhappy_change: -15.0,
                    boredom_change: -20.0,
                    stress_change: -20.0,
                    fatigue_change: 40.0,
                    ..Default::default()
                };
            }
            // Raw food: its flag bits are not in the spec, so it cannot be built.
            10 => {
                script.kind = "food".into();
                script.food.is_cookable = true;
            }
            // Food that never rots and has no nutrition entries.
            11 => {
                script.kind = "food".into();
                script.food.hunger_change = -5.0;
                script.food.cant_be_frozen = true;
            }
            12 => script.kind = "weapon".into(),
            13 => {
                script.kind = "clothing".into();
                script.clothing_item = Some("Belt".into());
                script.components = vec!["FluidContainer".into(), "Durability".into()];
            }
            // A plain item with an entity component.
            14 => script.components = vec!["FluidContainer".into()],
            15 => script.kind = "animal".into(),
            // A drainable with a quarter use per tick: four uses.
            16 => {
                script.kind = "drainable".into();
                script.use_delta = Some(0.25);
            }
            // A weapon part with no `UseDelta`: the class default, 1/32.
            17 => script.kind = "weaponpart".into(),
            18 => {
                script.kind = "key".into();
                script.padlock = true;
            }
            19 => script.kind = "key".into(),
            20 => script.kind = "alarmclock".into(),
            DIGITAL_GARMENT | CLASSIC_GARMENT => script.kind = "alarmclockclothing".into(),
            22 => {
                script.kind = "map".into();
                script.map = Some("Rosewood".into());
            }
            // A map with no `Map` key: the constructor picks one.
            23 => script.kind = "map".into(),
            24 => {
                script.kind = "weapon".into();
                script.weapon.min_damage = Some(0.9);
                script.weapon.max_damage = Some(1.5); // the class default, stated
                script.weapon.clip_size = Some(15);
                script.weapon.recoil_delay = Some(10);
                script.weapon.fire_mode = Some("Auto".into());
            }
            // A bag: 20 slots, 40 % weight reduction.
            25 => {
                script.kind = "container".into();
                script.weight = 0.7;
                script.capacity = 20;
                script.weight_reduction = 40;
            }
            // A lamp (light), a sofa that is another item (never a light), and a
            // sprite that has no moveable tile and uses the stock fallback.
            26..=28 => {
                script.kind = "moveable".into();
                script.world_object_sprite = Some(
                    match index {
                        26 => FURNITURE[0].0,
                        27 => FURNITURE[1].0,
                        _ => "not_a_tile_0",
                    }
                    .into(),
                );
            }
            // A walkie-talkie: a radio with no world sprite at all.
            31 => script.kind = "radio".into(),
            29 => {
                script.kind = "radio".into();
                script.world_object_sprite = Some(FURNITURE[2].0.into());
                script.use_delta = Some(0.002);
                script.device.display_name = Some("Wall Radio".into());
                script.device.is_portable = true;
                script.device.uses_battery = true;
            }
            _ => {}
        }
        scripts.item_scripts.push(script);
    }
    ItemCatalog::from_scripts(&scripts).with_content(content())
}

/// How many fixture scripts there are.
pub const NAMED_CLASSES: i16 = 32;
/// The two alarm garments: one digital, one whose type contains `Classic`.
pub const DIGITAL_GARMENT: i16 = 21;
pub const CLASSIC_GARMENT: i16 = 30;

/// The moveable tiles the fixture scripts name: `(sprite, properties)`.
pub const FURNITURE: [(&str, &[(&str, &str)]); 3] = [
    (
        "furn_lamp_0",
        &[
            ("IsMoveAble", ""),
            ("PickUpWeight", "25"),
            ("lightR", "200"),
        ],
    ),
    (
        "furn_sofa_0",
        &[
            ("IsMoveAble", ""),
            ("PickUpWeight", "90"),
            ("lightR", "200"),
            ("CustomItem", "Base.Sofa"),
        ],
    ),
    (
        "furn_radio_0",
        &[("IsMoveAble", ""), ("PickUpWeight", "15")],
    ),
];

/// The install content the fixture items read.
pub fn content() -> ItemContent {
    let tile = |properties: &[(&str, &str)]| nec_world::MoveableTile {
        grid: None,
        grid_size: None,
        properties: properties
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
    };
    ItemContent {
        moveables: FURNITURE
            .iter()
            .map(|(sprite, properties)| ((*sprite).to_owned(), tile(properties)))
            .collect(),
        scarecrow_sprite: None,
        map_ids: vec!["Rosewood".into(), "Riverside".into(), "Muldraugh".into()],
        channels: (0..6)
            .map(|n| RadioChannel {
                name: format!("Station {n}"),
                category: "Radio".into(),
                frequency: 90_000 + n * 1_000,
            })
            .collect(),
        body_locations: Default::default(),
        item_names: Default::default(),
        makeup: Default::default(),
        evolved_names: Default::default(),
        recipe_names: Default::default(),
        stash_text: Default::default(),
        context_menu: Default::default(),
        tooltips: Default::default(),
        literature_title_format: None,
        reading_feedback: Default::default(),
        skill_labels: Default::default(),
        subject_books: Default::default(),
        magazine_labels: Default::default(),
    }
}

pub struct FakeMap;

impl WorldView for FakeMap {
    fn square(&self, x: i32, y: i32, z: i32) -> Option<SquareView> {
        if z != 0 || y != 10 || !(10..20).contains(&x) {
            return None;
        }
        let sprites = match x {
            10 => vec![FLOOR, FRIDGE],
            19 => vec![FLOOR, DOOR, WINDOW],
            _ => vec![FLOOR, CRATE],
        };
        Some(SquareView {
            sprites,
            room: Some("kitchen".into()),
        })
    }

    fn object_class(&self, sprite: i32) -> Option<nec_world::ObjectClass> {
        match sprite {
            DOOR => Some(nec_world::ObjectClass::Door(nec_world::DoorTile {
                north: true,
                open: false,
                closed_sprite: DOOR,
                open_sprite: DOOR + 2,
                health: 500,
                force_locked: false,
                kind: nec_world::DoorKind::Plain,
            })),
            WINDOW => Some(nec_world::ObjectClass::Window(nec_world::WindowTile {
                north: false,
                perma_locked: false,
                closed_sprite: WINDOW,
                open_sprite: Some(WINDOW + 2),
                smashed_sprite: Some(WINDOW + 4),
                glass_removed_sprite: Some(WINDOW + 6),
            })),
            _ => None,
        }
    }

    fn tile_containers(&self, sprite: i32) -> Option<TileContainers> {
        match sprite {
            CRATE => Some(TileContainers {
                primary: Some("crate".into()),
                primary_capacity: Some(50),
                ..Default::default()
            }),
            FRIDGE => Some(TileContainers {
                is_fridge: true,
                is_trash_can: false,
                primary: Some("fridge".into()),
                primary_capacity: Some(25),
                freezer: true,
                freezer_capacity: Some(15),
            }),
            _ => None,
        }
    }
}

/// The container of the object on square `10 + n`: container 0 (`n = 0` is the
/// fridge; its freezer is container 1).
pub fn crate_id(n: i32) -> ContainerId {
    ContainerId::ObjectContainer {
        x: 10 + n,
        y: 10,
        z: 0,
        index: 1,
        container_index: 0,
    }
}

pub fn plain(registry: i16, id: i32) -> ItemRecord {
    ItemRecord::plain(registry, id)
}

/// A bag (registry 1 or 2) holding nothing, with the given capacity.
pub fn bag_item(registry: i16, capacity: i32) -> ItemRecord {
    let base = ItemRecord::plain(registry, 0);
    let tail = BagTail {
        container_id: 5,
        weight_reduction: 0,
        contents: ItemContainerData::new("bag", capacity),
    };
    base.with_bag(&tail).unwrap()
}

/// Counts committed batches and standalone metadata writes.
struct Counting {
    inner: Box<dyn Store>,
    writes: Rc<Cell<usize>>,
    #[cfg(test)]
    scheduled: Rc<Cell<usize>>,
    fail_next_commit: Rc<Cell<bool>>,
    failure_key: Option<Key>,
    meta_read_failure: Option<(&'static str, Rc<Cell<bool>>)>,
}

pub fn store_with_failure_injection(store: Box<dyn Store>) -> (Box<dyn Store>, impl Fn()) {
    failure_store(store, None)
}

/// Arm the next commit touching this key. An unrelated world tick or
/// background snapshot must not consume a gameplay test's injected fault.
pub fn store_with_commit_failure_on(store: Box<dyn Store>, key: Key) -> (Box<dyn Store>, impl Fn()) {
    failure_store(store, Some(key))
}

fn failure_store(store: Box<dyn Store>, failure_key: Option<Key>) -> (Box<dyn Store>, impl Fn()) {
    let fail_next_commit = Rc::new(Cell::new(false));
    let counting = Counting {
        inner: store,
        writes: Rc::new(Cell::new(0)),
        #[cfg(test)]
        scheduled: Rc::default(),
        fail_next_commit: fail_next_commit.clone(),
        failure_key,
        meta_read_failure: None,
    };
    (Box::new(counting), move || fail_next_commit.set(true))
}

pub fn store_with_meta_read_failure(
    store: Box<dyn Store>,
    name: &'static str,
) -> (Box<dyn Store>, impl Fn(bool)) {
    let fail_read = Rc::new(Cell::new(false));
    let counting = Counting {
        inner: store,
        writes: Rc::new(Cell::new(0)),
        #[cfg(test)]
        scheduled: Rc::default(),
        fail_next_commit: Rc::new(Cell::new(false)),
        failure_key: None,
        meta_read_failure: Some((name, fail_read.clone())),
    };
    (Box::new(counting), move |fail| fail_read.set(fail))
}

impl Counting {
    fn fails_meta_read(&self, name: &str) -> bool {
        self.meta_read_failure
            .as_ref()
            .is_some_and(|(key, failed)| *key == name && failed.get())
    }
}

#[test]
fn keyed_commit_fault_ignores_other_writes_then_rejects_one_whole_batch() {
    let square = Key::Meta("square".into());
    let other = Key::Meta("other".into());
    let (mut store, fail) = store_with_commit_failure_on(Box::new(MemoryStore::new()), square.clone());
    fail();
    store.schedule_snapshot(vec![StoreWrite::put(other.clone(), vec![1])]).unwrap();
    store.commit(&[StoreWrite::put(other.clone(), vec![2])]).unwrap();
    let linked = [StoreWrite::put(other.clone(), vec![3]), StoreWrite::put(square.clone(), vec![4])];
    assert!(store.commit(&linked).is_err());
    assert_eq!(store.get(&other), Some(vec![2]));
    assert_eq!(store.get(&square), None);
    store.commit(&linked).unwrap();
    assert_eq!(store.get(&other), Some(vec![3]));
    assert_eq!(store.get(&square), Some(vec![4]));
}

#[test]
fn live_inventory_forwards_periodic_snapshots_without_converting_them_to_commits() {
    let data = crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
    let scheduled = Rc::new(Cell::new(0));
    let store = Counting {
        inner: Box::new(MemoryStore::new()),
        writes: Rc::default(),
        scheduled: scheduled.clone(),
        fail_next_commit: Rc::default(),
        failure_key: None,
        meta_read_failure: None,
    };
    let mut inventory = data.inventory(Box::new(store), 42);
    let profile = Key::Meta("profile:0:peer".into());
    let zombie = Key::Meta("zombie:ordinary:17".into());
    for key in [&profile, &zombie] {
        inventory.store_mut().schedule_snapshot(vec![StoreWrite::put(key.clone(), vec![1])]).unwrap();
        assert_eq!(inventory.store().get(key), Some(vec![1]));
    }
    inventory.store_mut().commit(&[StoreWrite::delete(zombie)]).unwrap();
    assert_eq!(scheduled.get(), 2);
}

impl Store for Counting {
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }

    fn periodic_write_busy(&self) -> bool {
        self.inner.periodic_write_busy()
    }

    fn snapshots_pending(&self) -> bool {
        self.inner.snapshots_pending()
    }

    fn schedule_snapshot(&mut self, writes: Vec<StoreWrite>) -> io::Result<()> {
        if self.failure_key.is_none() && self.fail_next_commit.replace(false) {
            return Err(io::Error::other("test store commit failed"));
        }
        self.inner.schedule_snapshot(writes)?;
        #[cfg(test)]
        self.scheduled.set(self.scheduled.get() + 1);
        self.writes.set(self.writes.get() + 1);
        Ok(())
    }

    fn get(&self, key: &Key) -> Option<Vec<u8>> {
        if matches!(key, Key::Meta(name) if self.fails_meta_read(name)) {
            return None;
        }
        self.inner.get(key)
    }

    fn commit(&mut self, batch: &[StoreWrite]) -> io::Result<()> {
        if self.fail_next_commit.get()
            && self.failure_key.as_ref().is_none_or(|key| batch.iter().any(|write| &write.key == key))
        {
            self.fail_next_commit.set(false);
            return Err(io::Error::other("test store commit failed"));
        }
        self.inner.commit(batch)?;
        self.writes.set(self.writes.get() + 1);
        Ok(())
    }

    fn object_states(&self, wx: i32, wy: i32) -> Vec<(i16, i16, Vec<u8>)> {
        self.inner.object_states(wx, wy)
    }

    fn ground_object_state_chunks(&self, name_hash: i32) -> io::Result<Vec<(i32, i32)>> {
        self.inner.ground_object_state_chunks(name_hash)
    }

    fn object_container_slots(&self, wx: i32, wy: i32) -> io::Result<Vec<Key>> {
        self.inner.object_container_slots(wx, wy)
    }

    fn floor_squares(&self, wx: i32, wy: i32) -> Vec<(i32, i32, i32, Vec<u8>)> {
        self.inner.floor_squares(wx, wy)
    }

    fn corpses_in_chunk(&self, wx: i32, wy: i32) -> Vec<nec_persist::CorpseRecord> {
        self.inner.corpses_in_chunk(wx, wy)
    }

    fn corpse_count(&self, x: i32, y: i32, z: i32) -> usize {
        self.inner.corpse_count(x, y, z)
    }

    fn sprite_id(&self, key: &Key) -> Option<i32> {
        self.inner.sprite_id(key)
    }

    fn quarantine(&mut self, key: &Key, reason: &str) -> io::Result<()> {
        self.inner.quarantine(key, reason)
    }

    fn quarantined(&self) -> Vec<(Key, String)> {
        self.inner.quarantined()
    }

    fn meta(&self, name: &str) -> Option<Vec<u8>> {
        if self.fails_meta_read(name) {
            return None;
        }
        self.inner.meta(name)
    }

    fn try_meta(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        if self.fails_meta_read(name) {
            return Err(io::Error::other("test metadata read failed"));
        }
        self.inner.try_meta(name)
    }

    fn meta_entries(&self, prefix: &str) -> io::Result<Vec<(String, Vec<u8>)>> {
        self.inner.meta_entries(prefix)
    }

    fn set_meta(&mut self, name: &str, value: &[u8]) -> io::Result<()> {
        self.inner.set_meta(name, value)?;
        self.writes.set(self.writes.get() + 1);
        Ok(())
    }
}

fn remove_db(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

pub struct World {
    pub inventory: Inventory,
    writes: Rc<Cell<usize>>,
    fail_next_commit: Rc<Cell<bool>>,
    path: Option<PathBuf>,
    next_id: i32,
    loot: Option<LootTables>,
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

impl World {
    pub fn new() -> Self {
        Self::build(Box::new(MemoryStore::new()), None, 5_000_000, None)
    }

    /// A world on a store that already holds records.
    pub fn with_store(store: Box<dyn Store>) -> Self {
        Self::build(store, None, 5_000_000, None)
    }

    pub fn with_loot(loot: LootTables) -> Self {
        Self::build(Box::new(MemoryStore::new()), None, 5_000_000, Some(loot))
    }

    /// A world backed by a journal file, so [`World::restart`] is a real reopen.
    pub fn persistent(name: &str) -> Self {
        Self::persistent_with(name, None)
    }

    pub fn live_server(path: PathBuf) -> Self {
        assert!(!path.exists());
        let store = SqliteStore::open_server(&path).unwrap();
        Self::build(Box::new(store), Some(path), 5_000_000, None)
    }

    pub fn persistent_with(name: &str, loot: Option<LootTables>) -> Self {
        let path = std::env::temp_dir().join(format!("nec-game-{}-{name}.db", std::process::id()));
        remove_db(&path);
        let store = SqliteStore::open(&path).unwrap();
        Self::build(Box::new(store), Some(path), 5_000_000, loot)
    }

    fn build(
        store: Box<dyn Store>,
        path: Option<PathBuf>,
        next_id: i32,
        loot: Option<LootTables>,
    ) -> Self {
        let writes = Rc::new(Cell::new(0));
        let fail_next_commit = Rc::new(Cell::new(false));
        let counting = Counting {
            inner: store,
            writes: writes.clone(),
            #[cfg(test)]
            scheduled: Rc::default(),
            fail_next_commit: fail_next_commit.clone(),
            failure_key: None,
            meta_read_failure: None,
        };
        let mut inventory = Inventory::new(
            Box::new(FakeMap),
            Box::new(counting),
            catalog(),
            loot.clone().unwrap_or_default(),
            7,
        );
        inventory.player_joined(1, "bob", 0);
        Self {
            inventory,
            writes,
            fail_next_commit,
            path,
            next_id,
            loot,
        }
    }

    /// Close and reopen the world on the same file: a server restart.
    pub fn restart(self) -> Self {
        let path = self.path.clone().expect("a persistent world");
        let next_id = self.next_id + 1_000;
        let loot = self.loot.clone();
        drop(self);
        let store = SqliteStore::open(&path).unwrap();
        Self::build(Box::new(store), Some(path), next_id, loot)
    }

    pub fn store_writes(&self) -> usize {
        self.writes.get()
    }

    pub fn fail_next_store_commit(&self) {
        self.fail_next_commit.set(true);
    }

    fn mint(&mut self, mut record: ItemRecord) -> (i32, ItemRecord) {
        self.next_id += 1;
        record.set_id(self.next_id);
        (self.next_id, record)
    }

    pub fn put_in_crate(&mut self, n: i32, record: ItemRecord) -> i32 {
        let (id, record) = self.mint(record);
        self.inventory.insert_item(&crate_id(n), record).unwrap();
        id
    }

    pub fn remove_from_crate(&mut self, n: i32, id: i32) {
        self.inventory.remove_item(&crate_id(n), id).unwrap();
    }

    pub fn give_player(&mut self, record: ItemRecord) -> i32 {
        let (id, record) = self.mint(record);
        self.inventory
            .insert_item(&ContainerId::PlayerInventory { player: 1 }, record)
            .unwrap();
        id
    }

    pub fn put_in_player_bag(&mut self, bag: i32, record: ItemRecord) -> i32 {
        let (id, record) = self.mint(record);
        self.inventory
            .insert_item(
                &ContainerId::InventoryContainer {
                    player: 1,
                    world_item_id: bag,
                },
                record,
            )
            .unwrap();
        id
    }

    pub fn crate_ids(&mut self, n: i32) -> Vec<i32> {
        ids(self.inventory.items_in(&crate_id(n)))
    }

    pub fn player_ids(&mut self) -> Vec<i32> {
        ids(self
            .inventory
            .items_in(&ContainerId::PlayerInventory { player: 1 }))
    }

    pub fn bag_ids(&mut self, bag: i32) -> Vec<i32> {
        ids(self.inventory.items_in(&ContainerId::InventoryContainer {
            player: 1,
            world_item_id: bag,
        }))
    }
}

fn ids(items: Result<Vec<ItemRecord>, crate::inventory::Reject>) -> Vec<i32> {
    items.unwrap().iter().map(ItemRecord::id).collect()
}
