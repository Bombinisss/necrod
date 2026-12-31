//! Scheduled replenishment of saved, authored map containers.
use super::*;
use nec_world::BuildingId;

// RoomDef's list counts are session state. Stage them alongside the
// inventory so a failed materialization does not spend the room quota.
pub(super) type RoomRolls = HashMap<((i32, i32), usize), HashMap<String, u32>>;

pub(super) struct LootBatch {
    pub(super) room_rolls: RoomRolls,
    pub(super) stats: LootStats,
    pub(super) rng: Rng,
    pub(super) minted: Vec<i32>,
    pub(super) keys: KeyBatch,
    pub(super) maps: Vec<StoreWrite>,
    pub(super) media: Vec<StoreWrite>,
    pub(super) car_writes: Vec<StoreWrite>,
    pub(super) gloves: Vec<(TopKey, TopVal)>,
}

#[derive(Default)]
pub(super) struct KeyBatch {
    pub(super) counts: HashMap<BuildingId, usize>,
    locks: HashMap<BuildingId, i32>,
    hours: HashMap<BuildingId, i32>,
    pub(super) writes: Vec<StoreWrite>,
}

impl KeyBatch {
    fn visit(
        &mut self,
        store: &dyn Store,
        building: BuildingId,
        age: i32,
        marker: i32,
    ) -> Result<(), Reject> {
        let name = format!(
            "loot:building:{}:{}:{}",
            building.cell.0, building.cell.1, building.index
        );
        let previous = match self.hours.entry(building) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let saved = store
                    .try_meta(&name)
                    .map_err(|e| Reject::Storage(e.to_string()))?;
                let hour = match saved {
                    Some(bytes) => i32::from_be_bytes(
                        bytes
                            .try_into()
                            .map_err(|_| Reject::Storage(name.clone()))?,
                    ),
                    None => -1,
                };
                e.insert(hour)
            }
        };
        // LootRespawn clamps the previous marker to world age at each eligible
        // ground square, even when no container in the column needs filling.
        if (*previous).min(age) < marker {
            self.counts.insert(building, 0);
            if *previous != marker {
                self.writes.push(StoreWrite::put(
                    Key::Meta(name),
                    marker.to_be_bytes().to_vec(),
                ));
                *previous = marker;
            }
        }
        Ok(())
    }

    pub(super) fn roll(
        &mut self,
        inv: &Inventory,
        pos: (i32, i32, i32),
        items: &[ItemRecord],
        registry: i16,
        id: i32,
        room: Option<&str>,
    ) -> Result<Option<ItemRecord>, Reject> {
        if Self::has_house_key(inv, items) {
            return Ok(None);
        }
        self.issue(inv, pos, registry, id, room, false)
    }

    pub(super) fn has_house_key(inv: &Inventory, items: &[ItemRecord]) -> bool {
        items.iter().any(|item| {
            inv.catalog
                .info(item.registry_id())
                .is_some_and(|info| info.script.tags.iter().any(|t| t == "base:buildingkey"))
                || (inv.catalog.is_bag(item)
                    && item.bag().is_some_and(|bag| Self::has_house_key(inv, &bag.contents.items)))
        })
    }

    pub(super) fn issue(
        &mut self,
        inv: &Inventory,
        pos: (i32, i32, i32),
        registry: i16,
        id: i32,
        room: Option<&str>,
        in_bag: bool,
    ) -> Result<Option<ItemRecord>, Reject> {
        let Some(map) = inv.world.authored_map() else {
            return Ok(None);
        };
        let Some(building) = map.building_id_at(pos.0, pos.1, pos.2) else {
            return Ok(None);
        };
        let rooms = map.building_rooms(building);
        let names: Vec<_> = rooms
            .iter()
            .map(|(_, r)| r.name.as_str())
            .filter(|r| !r.eq_ignore_ascii_case("emptyoutside"))
            .collect();
        let count = self
            .counts
            .entry(building)
            .or_insert_with(|| inv.spawned_keys.get(&building).copied().unwrap_or_default());
        // ItemPickerJava admits the roll at equality, then increments.
        let divisor = if in_bag { 5 } else { 10 };
        if *count > (names.len() / divisor + 1).max(2) {
            return Ok(None);
        }
        let lock = match self.locks.entry(building) {
            std::collections::hash_map::Entry::Occupied(e) => *e.get(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let (lock, write) =
                    crate::building_keys::plan_lock(inv.store.as_ref(), building, inv.seed)
                        .map_err(|e| Reject::Storage(e.to_string()))?;
                self.writes.extend(write);
                *e.insert(lock)
            }
        };
        *count += 1;
        let tail = nec_proto::tails::KeyTail {
            key_id: lock,
            number_of_key: 0,
        };
        Ok(Some(
            match inv.key_names.for_room(&names, room.unwrap_or_default()) {
                Some(name) => ItemRecord::fresh_named_key(registry, id, tail, &name),
                None => ItemRecord::fresh_key(registry, id, tail),
            },
        ))
    }
}

fn marker_key(wx: i32, wy: i32) -> String {
    format!("loot:hour:{wx}:{wy}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_pool_counts_follow_successful_first_exploration_only() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = crate::fixtures::store_with_failure_injection(
            Box::new(nec_persist::MemoryStore::new()),
        );
        let mut inv = data.inventory(store, 4242);
        let sites = [(10639, 10267, 0, 1), (10639, 10267, 0, 2)];
        let room = data.world.room_id_at(10639, 10267, 0).unwrap();
        fail_next();
        assert!(inv.explore_map_storage(&sites).is_err());
        assert!(inv.room_rolls.is_empty());
        inv.explore_map_storage(&sites).unwrap();
        assert_eq!(inv.room_rolls[&room].values().sum::<u32>(), 2);
        let before = inv.room_rolls.clone();
        inv.explore_map_storage(&sites).unwrap();
        assert_eq!(inv.room_rolls, before);

        // A refill may be materialized by chunk streaming before the
        // requester's explicit open. Neither retry should spend extra rolls.
        let id = ContainerId::ObjectContainer {
            x: 10639, y: 10267, z: 0, index: 1, container_index: 0,
        };
        for item in inv.items_in(&id).unwrap() {
            inv.remove_item(&id, item.id()).unwrap();
        }
        fail_next();
        assert!(inv.clear_container_explore(&id).is_err());
        assert_eq!(inv.room_rolls, before);
        assert!(inv.refill_pending.is_empty());
        assert!(inv.clear_container_explore(&id).unwrap());
        assert!(!inv.room_rolls.contains_key(&room));
        fail_next();
        assert!(inv.explore_map_storage(&sites).is_err());
        assert_eq!(inv.refill_pending.len(), 1);
        assert!(!inv.room_rolls.contains_key(&room));
        inv.explore_map_storage(&sites).unwrap();
        assert!(inv.refill_pending.is_empty());
        let contents = inv.items_in(&id).unwrap();
        assert_eq!(inv.open_container(&id).unwrap(), contents);
        assert_eq!(inv.room_rolls[&room].values().sum::<u32>(), 1);
    }

    #[test]
    fn building_keys_follow_stock_closet_quota_and_construction_control() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mut data = crate::GameData::load(&assets, "Muldraugh, KY").unwrap();
        data.loot = LootTables::parse(
            "local distributionTable = { all = { all = { rolls = 3, items = { 'Key1', 100 } } } }",
            "",
        );
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 4242);
        let building = data.world.building_id_at(10779, 9423, 0).unwrap();
        assert_eq!((building.cell, building.index), ((42, 36), 0));
        let shelf = data
            .world
            .square(10779, 9423, 0)
            .unwrap()
            .sprites
            .iter()
            .position(|&sprite| sprite == 30751)
            .unwrap() as i16;
        let mut sites = vec![(10779, 9423, 0, shelf)];
        'outer: for (x, y) in data.world.room_tiles_in([10768, 9400, 10792, 9456], 0) {
            if data.world.building_id_at(x, y, 0) != Some(building) {
                continue;
            }
            for index in 0..data.world.square(x, y, 0).unwrap().sprites.len() as i16 {
                let at = (x, y, 0, index);
                if !sites.contains(&at)
                    && inv
                        .container_specs(x, y, 0, index)
                        .is_ok_and(|s| !s.is_empty())
                {
                    sites.push(at);
                    if sites.len() == 5 {
                        break 'outer;
                    }
                }
            }
        }
        assert_eq!(sites.len(), 5);
        let lock = crate::building_keys::lock_id(inv.store_mut(), building, 99).unwrap();
        let fills = inv.explore_map_storage(&sites[..4]).unwrap();
        assert_eq!(
            fills
                .iter()
                .map(|(_, slots)| slots[0].items.len())
                .collect::<Vec<_>>(),
            [1, 1, 1, 0]
        );
        for (_, slots) in &fills[..3] {
            let key = &slots[0].items[0];
            assert_eq!(key.key().unwrap().key_id, lock);
            assert!(key.saved_display_name().unwrap().starts_with("Key - "));
        }
        assert_eq!(inv.spawned_keys[&building], 3);
        let room = [(10779, 9423)];
        for (age, eligible, expected) in [(3, true, 0), (4, false, 3), (5, true, 0)] {
            inv.spawned_keys.insert(building, 3);
            let changes = inv
                .replenish_chunk(1347, 1177, age + 7, 50, (age, &room), |_, _| eligible)
                .unwrap();
            assert!(changes.is_empty());
            assert_eq!(inv.spawned_keys[&building], expected);
            assert_eq!(
                crate::building_keys::lock_id(inv.store_mut(), building, 100).unwrap(),
                lock
            );
        }
        let more = inv.explore_map_storage(&sites[4..]).unwrap();
        assert_eq!(more[0].1[0].items[0].key().unwrap().key_id, lock);
        assert_eq!(inv.spawned_keys[&building], 1);
        let ring = inv.mint_building_key(lock, true, None).unwrap();
        let mut batch = inv.loot_batch();
        let registry = inv.catalog.lookup("Base.Key1").unwrap();
        assert!(batch
            .keys
            .roll(
                &inv,
                (10779, 9423, 0),
                &[ring],
                registry,
                11,
                Some("closet")
            )
            .unwrap()
            .is_none());
        assert!(batch
            .keys
            .roll(&inv, (10765, 9424, 0), &[], registry, 12, None)
            .unwrap()
            .is_none());
        assert!(batch.keys.counts.is_empty());
        // Same marker beyond the seven-hour offset leaves the count alone.
        batch
            .keys
            .visit(inv.store.as_ref(), building, 13, 12)
            .unwrap();
        assert!(batch.keys.counts.is_empty());
        batch
            .keys
            .visit(inv.store.as_ref(), building, 5, 12)
            .unwrap();
        assert_eq!(batch.keys.counts[&building], 0);
    }
}

impl Inventory {
    /// LoadGridsquare checks the primary slot before the chunk goes on
    /// the wire. Fill all newly visited containers in one store commit.
    pub fn explore_map_storage(
        &mut self,
        sites: &[ObjectAt],
    ) -> Result<Vec<(ObjectAt, Vec<ItemContainerData>)>, Reject> {
        self.explore_with_cars(sites, &mut |_, _| Ok(None))
    }

    pub fn explore_with_cars(
        &mut self,
        sites: &[ObjectAt],
        pick: &mut CarPicker<'_>,
    ) -> Result<Vec<(ObjectAt, Vec<ItemContainerData>)>, Reject> {
        if sites.is_empty() {
            return Ok(Vec::new());
        }
        let mut batch = self.loot_batch();
        let mut rows = Vec::new();
        let mut fills = HashSet::new();
        let mut groups = Vec::new();
        for &(x, y, z, object) in sites {
            if self.built_at(x, y, z, object).is_some() {
                continue;
            }
            let specs = match self.container_specs(x, y, z, object) {
                Ok(s) => s,
                Err(Reject::NoSuchContainer(_)) => continue,
                Err(e) => return Err(e),
            };
            if specs.is_empty() {
                continue;
            }
            groups.push(((x, y, z, object), specs.len()));
            for container in 0..specs.len() as i16 {
                let key = TopKey::Object {
                    x,
                    y,
                    z,
                    object,
                    container,
                };
                let mut value = self.load_top(&key)?;
                let TopVal::Container(data) = &mut value else {
                    unreachable!()
                };
                if container == 0 && !data.explored {
                    data.explored = true;
                    let marker = self.refill_marker(&key, &mut batch);
                    self.fill_from(data, (x, y, z, object, container), marker, &mut batch, None, pick)?;
                    fills.insert(key.clone());
                }
                rows.push((key, value));
            }
        }
        let (mut changed, mut writes) = self.stage_static_food_snapshot(&mut rows)?;
        writes.extend(batch.maps);
        writes.extend(batch.media);
        writes.extend(batch.keys.writes);
        for (key, _) in &changed {
            fills.remove(key);
        }
        changed.extend(rows.iter().filter(|(key, _)| fills.contains(key)).cloned());
        changed.extend(batch.gloves);
        writes.extend(batch.car_writes);
        let previous = std::mem::replace(&mut self.id_rng, batch.rng);
        if let Err(e) = self.write_tops_with(changed, writes) {
            self.id_rng = previous;
            return Err(e);
        }
        self.room_rolls.extend(batch.room_rolls);
        self.spawned_keys.extend(batch.keys.counts);
        self.stats = batch.stats;
        let mut rows = rows.into_iter().map(|(_, value)| {
            let TopVal::Container(data) = value else {
                unreachable!()
            };
            data
        });
        Ok(groups
            .into_iter()
            .map(|(site, count)| (site, rows.by_ref().take(count).collect()))
            .collect())
    }

    pub fn primary_item_count(&self, (x, y, z, object): ObjectAt) -> Option<usize> {
        let TopVal::Container(data) = self.tops.get(&TopKey::Object {
            x,
            y,
            z,
            object,
            container: 0,
        })?
        else {
            return None;
        };
        Some(data.items.len())
    }

    pub fn loot_stamp(wx: i32, wy: i32, marker: i32) -> StoreWrite {
        StoreWrite::put(Key::Meta(marker_key(wx, wy)), marker.to_be_bytes().to_vec())
    }

    pub(super) fn loot_batch(&self) -> LootBatch {
        LootBatch {
            room_rolls: RoomRolls::new(),
            stats: self.stats.clone(),
            rng: self.id_rng.clone(),
            minted: Vec::new(),
            keys: KeyBatch::default(),
            maps: Vec::new(),
            media: Vec::new(),
            car_writes: Vec::new(),
            gloves: Vec::new(),
        }
    }

    pub fn loot_respawn_hour(&self, wx: i32, wy: i32) -> Result<i32, Reject> {
        let Some(bytes) = self
            .store
            .try_meta(&marker_key(wx, wy))
            .map_err(|e| Reject::Storage(e.to_string()))?
        else {
            return Ok(-1);
        };
        Ok(i32::from_be_bytes(bytes.try_into().map_err(|_| {
            Reject::Storage(format!("invalid loot hour for {wx},{wy}"))
        })?))
    }

    /// The caller checks the ground-floor zone and safehouse for each
    /// column. Only authored containers have ObjectContainer store keys.
    /// Persist the marker, food clocks, allocator and contents together.
    pub fn replenish_chunk(
        &mut self,
        wx: i32,
        wy: i32,
        marker: i32,
        max_items: i32,
        (world_hour, rooms): (i32, &[(i32, i32)]),
        eligible: impl FnMut(i32, i32) -> bool,
    ) -> Result<Vec<(ContainerId, Vec<ItemRecord>)>, Reject> {
        self.replenish_with_cars(wx, wy, marker, max_items, (world_hour, rooms), eligible, &mut |_, _| Ok(None))
    }

    pub fn replenish_with_cars(
        &mut self,
        wx: i32,
        wy: i32,
        marker: i32,
        max_items: i32,
        (world_hour, rooms): (i32, &[(i32, i32)]),
        mut eligible: impl FnMut(i32, i32) -> bool,
        pick: &mut CarPicker<'_>,
    ) -> Result<Vec<(ContainerId, Vec<ItemRecord>)>, Reject> {
        let previous = self.loot_respawn_hour(wx, wy)?;
        if marker <= 0 || previous == marker {
            return Ok(Vec::new());
        }
        let stamp = Self::loot_stamp(wx, wy, marker);
        // Stock clamps a future hour on clock rollback without filling.
        if previous > marker {
            self.commit_inventory(vec![stamp])?;
            return Ok(Vec::new());
        }
        let slots = self
            .store
            .object_container_slots(wx, wy)
            .map_err(|e| Reject::Storage(e.to_string()))?;
        let mut batch = self.loot_batch();
        let mut rows = Vec::new();
        let mut added = Vec::new();
        // Stock visits y, then x, then the floors and objects in a column.
        let mut columns = BTreeMap::<_, Vec<_>>::new();
        for &(x, y) in rooms {
            columns.entry((y, x)).or_default();
        }
        for slot in slots {
            if let Key::ObjectContainer {
                x,
                y,
                z,
                object,
                container,
            } = slot
            {
                columns
                    .entry((y, x))
                    .or_default()
                    .push((z, object, container));
            }
        }
        for ((y, x), mut column) in columns {
            if !eligible(x, y) {
                continue;
            }
            if let Some(building) = self
                .world
                .authored_map()
                .and_then(|map| map.building_id_at(x, y, 0))
            {
                batch
                    .keys
                    .visit(self.store.as_ref(), building, world_hour, marker)?;
            }
            if max_items <= 0 {
                continue;
            }
            column.sort_unstable();
            for (z, object, container) in column {
                if self.built_at(x, y, z, object).is_some() {
                    continue;
                }
                let key = TopKey::Object {
                    x,
                    y,
                    z,
                    object,
                    container,
                };
                let mut data = match self.load_top(&key) {
                    Ok(TopVal::Container(data)) => data,
                    Err(Reject::NoSuchContainer(_)) | Ok(_) => continue,
                    Err(e) => return Err(e),
                };
                let count = data.items.len();
                if !data.explored
                    || !data.has_been_looted
                    || count >= max_items as usize
                    || data.kind == "compost"
                {
                    continue;
                }
                self.fill_from(&mut data, (x, y, z, object, container), marker, &mut batch, None, pick)?;
                if data.items.len() == count {
                    continue;
                }
                data.has_been_looted = false;
                // LootRespawn resets age after ItemPicker initializes the food,
                // retaining its storage temperature and last-aged timestamp.
                for item in &mut data.items[count..] {
                    if let Some(mut food) = item.food() {
                        food.age = 0.;
                        *item = item
                            .with_food(&food)
                            .ok_or_else(|| Reject::Unsupported("respawn food".into()))?;
                    }
                }
                added.push((
                    ContainerId::ObjectContainer {
                        x,
                        y,
                        z: i8::try_from(z)
                            .map_err(|_| Reject::Storage("invalid object floor".into()))?,
                        index: object,
                        container_index: container,
                    },
                    count,
                ));
                rows.push((key, TopVal::Container(data)));
            }
        }
        let (_, mut writes) = self.stage_static_food_snapshot(&mut rows)?;
        writes.extend(batch.media);
        writes.extend(batch.keys.writes);
        writes.extend(batch.maps);
        writes.push(stamp);
        let updates = added
            .into_iter()
            .zip(&rows)
            .map(|((id, count), (_, value))| {
                let TopVal::Container(data) = value else {
                    unreachable!()
                };
                (id, data.items[count..].to_vec())
            })
            .collect();
        rows.extend(batch.gloves);
        writes.extend(batch.car_writes);
        let rng = std::mem::replace(&mut self.id_rng, batch.rng);
        if let Err(e) = self.write_tops_with(rows, writes) {
            self.id_rng = rng;
            return Err(e);
        }
        self.room_rolls.extend(batch.room_rolls);
        self.spawned_keys.extend(batch.keys.counts);
        self.stats = batch.stats;
        Ok(updates)
    }
}
