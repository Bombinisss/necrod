//! StashSystem.doBuildingStash applies the named table only to matching
//! primary containers. The stash read and resulting changes commit together.
use super::*;

pub struct StashFixture {
    pub durable: i32,
    pub site: (i32, i32, i32, i16),
    pub kind: String,
    pub capacity: i32,
    pub fill_on_open: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum FillMode {
    Stash,
    Safehouse,
    Replace,
}

impl Inventory {
    pub fn stash_matches(&self, tables: &[&str], kind: &str) -> bool {
        tables
            .iter()
            .any(|t| self.loot.has_exact_container(t, kind))
    }
    pub fn commit_stash_storage(
        &mut self,
        sites: &[ObjectAt],
        tables: &[&str],
        fixtures: &[StashFixture],
        edits: Vec<ItemEdit>,
        records: Vec<StoreWrite>,
        offsets: &HashMap<i32, (f32, f32, f32)>,
        pick: &mut CarPicker<'_>,
    ) -> Result<Vec<ItemEdit>, Reject> {
        self.commit_cache_storage(
            sites,
            tables,
            fixtures,
            edits,
            records,
            offsets,
            FillMode::Stash,
            pick,
        )
    }

    pub fn commit_safehouse_storage(
        &mut self,
        sites: &[ObjectAt],
        table: &str,
        records: Vec<StoreWrite>,
        pick: &mut CarPicker<'_>,
    ) -> Result<Vec<ItemEdit>, Reject> {
        self.commit_cache_storage(
            sites,
            &[table],
            &[],
            Vec::new(),
            records,
            &HashMap::new(),
            FillMode::Safehouse,
            pick,
        )
    }

    /// RandomizedBuildingBase.spawnItemsInContainers clears matching map
    /// containers before filling them. A new plank stash stays independent.
    pub fn commit_household_storage(
        &mut self,
        sites: &[ObjectAt],
        table: Option<&str>,
        fixtures: &[StashFixture],
        edits: Vec<ItemEdit>,
        records: Vec<StoreWrite>,
        offsets: &HashMap<i32, (f32, f32, f32)>,
        pick: &mut CarPicker<'_>,
    ) -> Result<Vec<ItemEdit>, Reject> {
        self.commit_cache_storage(
            sites,
            table.as_slice(),
            fixtures,
            edits,
            records,
            offsets,
            FillMode::Replace,
            pick,
        )
    }

    fn commit_cache_storage(
        &mut self,
        sites: &[ObjectAt],
        tables: &[&str],
        fixtures: &[StashFixture],
        mut edits: Vec<ItemEdit>,
        mut records: Vec<StoreWrite>,
        offsets: &HashMap<i32, (f32, f32, f32)>,
        mode: FillMode,
        pick: &mut CarPicker<'_>,
    ) -> Result<Vec<ItemEdit>, Reject> {
        if edits
            .iter()
            .filter(|e| matches!(e.container, ContainerId::Floor { .. }))
            .filter_map(|e| e.insert.as_ref())
            .any(|i| !offsets.contains_key(&i.id()))
        {
            return Err(Reject::Unsupported("missing stash offset"));
        }
        let mut batch = self.loot_batch();
        let mut explored = Vec::new();
        for &(x, y, z, object) in sites {
            let Some(square) = self.world.square(x, y, z) else {
                continue;
            };
            let Some(room) = square.room.as_deref() else {
                continue;
            };
            let specs = match self.container_specs(x, y, z, object) {
                Ok(s) => s,
                Err(Reject::NoSuchContainer(_)) => continue,
                Err(e) => return Err(e),
            };
            let Some((kind, _)) = specs.first() else {
                continue;
            };
            if !self.stash_matches(tables, kind) {
                continue;
            }
            let Some(mut data) = self.object_containers(x, y, z, object)?.into_iter().next() else {
                continue;
            };
            let container = ContainerId::ObjectContainer {
                x,
                y,
                z: z as i8,
                index: object,
                container_index: 0,
            };
            // RBSafehouse fills the current primary container and marks it
            // explored even when there is no ordinary exact room entry.
            let keep = mode == FillMode::Safehouse
                || (mode == FillMode::Stash && self.loot.has_exact_container(room, kind));
            if mode == FillMode::Safehouse {
                explored.push(container.clone());
            }
            if !keep {
                edits.extend(data.items.drain(..).map(|old| ItemEdit {
                    container: container.clone(),
                    remove: Some(old.id()),
                    insert: None,
                }));
                explored.push(container.clone());
            }
            let before = data.items.len();
            // Only the last matching replacement survives. Earlier draws
            // still advance the other loot rolls without reserving cars.
            let last = tables
                .iter()
                .rposition(|t| self.loot.has_exact_container(t, kind));
            for (index, table) in tables.iter().enumerate() {
                if !self.loot.has_exact_container(table, kind) {
                    continue;
                }
                if !keep {
                    data.items.clear();
                }
                let mut discard = |_: &mut Rng, _: bool| Ok(None);
                // Each cache draw is independent of ordinary loot and replenishment.
                self.fill_from(
                    &mut data,
                    (x, y, z, object, 0),
                    -1 - index as i32,
                    &mut batch,
                    Some(table),
                    if keep || last == Some(index) {
                        pick
                    } else {
                        &mut discard
                    },
                )?;
            }
            edits.extend(data.items.into_iter().skip(before).map(|item| ItemEdit {
                container: container.clone(),
                remove: None,
                insert: Some(item),
            }));
        }
        // New special objects do not have a live object index until topology
        // commits. Save their initial contents under the same durable key that
        // subsequent transfers and restart use.
        let tables = if mode == FillMode::Replace {
            &[][..]
        } else {
            tables
        };
        for fixture in fixtures {
            let (x, y, z, object) = fixture.site;
            let at = (x, y, z, object, 0);
            let mut data = ItemContainerData::new(&fixture.kind, fixture.capacity);
            let square = self.world.square(x, y, z);
            let room = square.as_ref().and_then(|s| s.room.as_deref());
            let keep = room.is_some_and(|room| self.loot.has_exact_container(room, &fixture.kind));
            for (index, table) in tables.iter().enumerate() {
                if !self.loot.has_exact_container(table, &fixture.kind) {
                    continue;
                }
                if !keep {
                    data.items.clear();
                    data.explored = true;
                }
                self.fill_from(
                    &mut data,
                    at,
                    -1 - index as i32,
                    &mut batch,
                    Some(table),
                    pick,
                )?;
            }
            if !data.explored && !fixture.fill_on_open {
                self.fill_from(&mut data, at, 0, &mut batch, None, pick)?;
                data.explored = true;
            }
            let key = store_key(&TopKey::Built {
                durable: fixture.durable,
            });
            records.push(StoreWrite::put(key, data.encode()));
        }
        records.extend(batch.keys.writes);
        records.extend(batch.car_writes);
        records.extend(batch.maps);
        records.extend(batch.media);
        let previous = std::mem::replace(&mut self.id_rng, batch.rng);
        let result = self.commit_storage_with_gloves(
            true,
            &edits,
            records,
            None,
            &explored,
            batch.gloves,
            |id| offsets.get(&id).copied().unwrap_or_default(),
        );
        if result.is_err() {
            self.id_rng = previous;
        } else {
            self.room_rolls.extend(batch.room_rolls);
            self.spawned_keys.extend(batch.keys.counts);
            self.stats = batch.stats;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn household_refill_replaces_exact_ordinary_contents_once() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        for kind in ["crate", "metal_shelves", "cardboardbox", "smallbox"] {
            assert!(data.loot.has_exact_container("BandPractice", kind));
        }
        let site = (12837, 3597, 0, 2);
        data.loot = LootTables::parse("local distributionTable = { kitchen = { counter = { rolls = 1, items = { 'Pencil', 10000 } } }, BandPractice = { counter = { rolls = 1, items = { 'Pen', 10000 } } } }","");
        for earlier in [true, false] {
            let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 55);
            if earlier {
                let items = inv.explore_map_storage(&[site]).unwrap();
                assert_eq!(
                    items[0].1[0].items[0].registry_id(),
                    inv.catalog.lookup("Pencil").unwrap()
                );
            }
            let edits = inv
                .commit_household_storage(
                    &[site],
                    Some("BandPractice"),
                    &[],
                    vec![],
                    vec![],
                    &HashMap::new(),
                    &mut |_, _| Ok(None),
                )
                .unwrap();
            let pen = edits.iter().find_map(|e| e.insert.clone()).unwrap();
            assert_eq!(pen.registry_id(), inv.catalog.lookup("Pen").unwrap());
            for _ in 0..2 {
                let after = inv.explore_map_storage(&[site]).unwrap();
                assert!(after[0].1[0].explored);
                assert_eq!(after[0].1[0].items, [pen.clone()]);
            }
        }
    }

    #[test]
    fn safehouse_roll_is_additive_and_ends_ordinary_fill() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let site = (12837, 3597, 0, 2);
        for table in ["SafehouseLoot", "SafehouseLoot_Mid", "SafehouseLoot_Late"] {
            assert!(data.loot.has_exact_container(table, "counter"));
        }
        data.loot = LootTables::parse("local distributionTable = { kitchen = { other = { rolls = 1, items = { 'Pencil', 10000 } } }, SafehouseLoot = { counter = { rolls = 1, items = { 'Pen', 10000 } } } }","");
        for earlier in [true, false] {
            let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 55);
            let mut expected = Vec::new();
            if earlier {
                expected = inv.explore_map_storage(&[site]).unwrap()[0].1[0]
                    .items
                    .clone();
                assert_eq!(expected.len(), 1);
            }
            let edits = inv
                .commit_safehouse_storage(&[site], "SafehouseLoot", Vec::new(), &mut |_, _| {
                    Ok(None)
                })
                .unwrap();
            assert_eq!(edits.len(), 1);
            let pen = edits[0].insert.clone().unwrap();
            assert_eq!(pen.registry_id(), inv.catalog.lookup("Pen").unwrap());
            expected.push(pen);
            for _ in 0..2 {
                let after = inv.explore_map_storage(&[site]).unwrap();
                assert!(after[0].1[0].explored);
                assert_eq!(after[0].1[0].items, expected);
            }
        }
    }

    #[test]
    fn louisville_toolbox_uses_ordinary_shed_distribution() {
        let data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 52649515);
        let stash = &data.world.stashes()["LouisvilleStashMap3"];
        let table = stash.spawn_table.as_deref().unwrap();
        let kind = stash.containers[0].kind.as_deref().unwrap();
        assert_eq!(kind, "Toolbox");
        assert!(!inv.stash_matches(&[table], kind));
        assert!(inv.stash_matches(&[table], "ToolsBox"));
        let fixture = StashFixture {
            durable: 1,
            site: (13008, 3245, 0, 1),
            kind: kind.into(),
            capacity: DEFAULT_CAPACITY,
            fill_on_open: false,
        };
        let mut ordinary = ItemContainerData::new(kind, DEFAULT_CAPACITY);
        inv.fill(
            &mut ordinary,
            (13008, 3245, 0, 1, 0),
            0,
            &mut inv.loot_batch(),
        )
        .unwrap();
        inv.commit_stash_storage(
            &[],
            &[table],
            &[fixture],
            vec![],
            vec![],
            &HashMap::new(),
            &mut |_, _| Ok(None),
        )
        .unwrap();
        let bytes = inv
            .store
            .get(&store_key(&TopKey::Built { durable: 1 }))
            .unwrap();
        let actual = ItemContainerData::decode(&bytes).unwrap();
        assert!(actual.explored);
        assert_eq!(actual.items, ordinary.items);
    }

    #[test]
    fn cache_does_not_replace_later_kitchen_rolls() {
        let data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 52649515);
        inv.configure_loot(
            &crate::population::Sandbox::parse("Zombies = 6, AnnotatedMapChance = 6,"),
            true,
        );
        let sites = [
            (12837, 3597, 0, 2),
            (12839, 3597, 0, 1),
            (12840, 3597, 0, 1),
            (12841, 3597, 0, 1),
        ];
        let mut counts = Vec::new();
        data.world.with_square_reads(|| {
            for seed in 52649515..52649515 + 64 {
                inv.seed = seed;
                let mut ordinary = 0;
                let mut cache = 0;
                let mut combined = 0;
                for (x, y, z, object) in sites {
                    let mut row = inv.object_containers(x, y, z, object).unwrap().remove(0);
                    let at = (x, y, z, object, 0);
                    let mut control = row.clone();
                    inv.fill(&mut control, at, 0, &mut inv.loot_batch())
                        .unwrap();
                    ordinary += control.items.len();
                    let mut batch = inv.loot_batch();
                    inv.fill_from(
                        &mut row,
                        at,
                        -1,
                        &mut batch,
                        Some("GunCache1"),
                        &mut |_, _| Ok(None),
                    )
                    .unwrap();
                    let before = row.items.clone();
                    cache += before.len();
                    inv.fill(&mut row, at, 0, &mut batch).unwrap();
                    assert!(row.items.starts_with(&before));
                    combined += row.items.len();
                    let regs = |items: &[ItemRecord]| {
                        items.iter().map(|i| i.registry_id()).collect::<Vec<_>>()
                    };
                    assert_eq!(regs(&row.items[before.len()..]), regs(&control.items));
                }
                counts.push((ordinary, cache, combined));
            }
        });
        let mut totals: Vec<_> = counts.iter().map(|r| r.0).collect();
        totals.sort();
        println!(
            "first {:?}, ordinary min/median/max {}/{}/{}",
            counts[0], totals[0], totals[32], totals[63]
        );
        assert!(counts
            .iter()
            .any(|&(ordinary, cache, _)| ordinary > 0 && cache > 0));
    }

    #[test]
    fn exact_original_entry_retains_contents_and_generic_entry_replaces_them() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let site = (12837, 3597, 0, 2);
        let other = (12837, 3597, 0, 3);
        for keep in [false, true] {
            let original = if keep { "counter" } else { "other" };
            data.loot=LootTables::parse(&"local distributionTable = { kitchen = { ORIGINAL = { rolls = 1, items = { 'Pencil', 10000 } } }, cache = { counter = { rolls = 1, items = { 'Pen', 10000 } }, other = { rolls = 1, items = { 'Pen', 10000 } } } }".replace("ORIGINAL",original),"");
            let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 55);
            let mut slots = inv.explore_map_storage(&[site, other]).unwrap();
            let original = slots.remove(0).1.remove(0);
            let untouched = slots.remove(0).1.remove(0);
            assert_eq!(original.kind, "counter");
            assert_eq!(original.items.len(), 1);
            let edits = inv
                .commit_stash_storage(
                    &[site, other],
                    &["cache"],
                    &[],
                    vec![],
                    vec![],
                    &HashMap::new(),
                    &mut |_, _| Ok(None),
                )
                .unwrap();
            assert_eq!(
                edits.iter().filter(|e| e.remove.is_some()).count(),
                usize::from(!keep)
            );
            let after = inv.explore_map_storage(&[site, other]).unwrap();
            let first = &after[0].1[0];
            assert_eq!(first.items.contains(&original.items[0]), keep);
            assert_eq!(first.items.len(), usize::from(keep) + 1);
            assert_eq!(
                first.items.last().unwrap().registry_id(),
                inv.catalog.lookup("Pen").unwrap()
            );
            assert!(first.explored);
            assert_eq!(after[1].1[0].items, untouched.items);
            let mut fresh = data.inventory(Box::new(nec_persist::MemoryStore::new()), 55);
            fresh
                .commit_stash_storage(
                    &[site],
                    &["cache"],
                    &[],
                    vec![],
                    vec![],
                    &HashMap::new(),
                    &mut |_, _| Ok(None),
                )
                .unwrap();
            let pre = fresh
                .object_containers(site.0, site.1, site.2, site.3)
                .unwrap();
            assert_eq!(pre[0].explored, !keep);
            let filled = fresh.explore_map_storage(&[site]).unwrap();
            assert_eq!(filled[0].1[0].items.len(), usize::from(keep) + 1);
            assert_eq!(filled[0].1[0].items[0], pre[0].items[0]);
        }
    }
}
