//! ItemPickerJava.addVehicleKeyAsLoot. Only keys minted by this roll may
//! change. A key placed earlier by a parked vehicle is already bound.
use super::*;

pub struct LootCar {
    pub lock: i32,
    pub model: String,
    pub tint: [u8; 3],
    pub record: StoreWrite,
    // Optional reciprocal house key, with the chosen ring type if any.
    pub glove: Option<(i32, Option<String>)>,
}

pub type CarPicker<'a> = dyn FnMut(&mut Rng, bool) -> Result<Option<LootCar>, Reject> + 'a;

impl Inventory {
    pub(super) fn is_car_key(&self, item: &ItemRecord) -> bool {
        self.catalog.info(item.registry_id()).is_some_and(|info| {
            info.script.kind == "key"
                && (info.full_type == "Base.CarKey"
                    || info.script.tags.iter().any(|tag| tag == "base:carkey"))
        })
    }

    pub(super) fn contains_car_key(&self, items: &[ItemRecord]) -> bool {
        items.iter().any(|item| {
            self.is_car_key(item)
                || (self.catalog.is_bag(item)
                    && item
                        .bag()
                        .is_some_and(|b| self.contains_car_key(&b.contents.items)))
        })
    }

    pub(super) fn label_loot_key(
        &self,
        item: ItemRecord,
        car: &LootCar,
    ) -> Result<ItemRecord, Reject> {
        let label = self
            .catalog
            .info(item.registry_id())
            .and_then(|i| self.catalog.display_name(&i.full_type))
            .unwrap_or("Vehicle Key");
        item.with_key_id(car.lock)
            .and_then(|k| k.with_display_name(&format!("{label} - {}", car.model)))
            .and_then(|k| k.with_packed_rgb(car.tint))
            .ok_or(Reject::Unsupported("loot vehicle key"))
    }

    pub(super) fn stage_reciprocal_key(
        &mut self,
        batch: &mut replenishment::LootBatch,
        durable: i32,
        ring: Option<String>,
        building: nec_world::BuildingId,
        (x, y, z): (i32, i32, i32),
    ) -> Result<(), Reject> {
        let top = TopKey::Vehicle {
            durable,
            part: "GloveBox".into(),
        };
        let TopVal::Container(mut glove) = self.load_top(&top)? else {
            unreachable!()
        };
        let Some(reg) = self.catalog.lookup("Base.Key1") else {
            return Ok(());
        };
        let (lock, write) =
            crate::building_keys::plan_lock(self.store.as_ref(), building, self.seed)
                .map_err(|e| Reject::Storage(e.to_string()))?;
        if let Some(write) = write {
            if !batch.keys.writes.iter().any(|w| w.key == write.key) {
                batch.keys.writes.push(write);
            }
        }
        let mut next = || {
            let id = fresh_id(&mut batch.rng, &self.known_ids, &batch.minted, &[]);
            batch.minted.push(id);
            id
        };
        let rooms = self.world.authored_map().unwrap().building_rooms(building);
        let names = rooms
            .iter()
            .map(|(_, r)| r.name.as_str())
            .collect::<Vec<_>>();
        let name = self
            .world
            .square(x, y, z)
            .and_then(|sq| sq.room)
            .and_then(|room| self.key_names.for_room(&names, &room));
        let tail = nec_proto::tails::KeyTail {
            key_id: lock,
            number_of_key: 0,
        };
        let key = match name {
            Some(name) => ItemRecord::fresh_named_key(reg, next(), tail, &name),
            None => ItemRecord::fresh_key(reg, next(), tail),
        };
        let wrapped = ring.and_then(|name| {
            let ring = self.build_item(self.catalog.lookup(&name)?, next())?;
            let mut bag = ring.bag()?;
            bag.container_id = next();
            bag.contents.explored = true;
            bag.contents.items.push(key.clone());
            ring.with_bag(&bag)
        });
        glove.items.push(wrapped.unwrap_or(key));
        batch.gloves.push((top, TopVal::Container(glove)));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(lock: i32) -> LootCar {
        LootCar {
            lock,
            model: "Sample".into(),
            tint: [7, 45, 193],
            record: StoreWrite::put(Key::Meta("test:car".into()), lock.to_be_bytes().to_vec()),
            glove: None,
        }
    }

    #[test]
    fn loot_vehicle_key_rejection_frees_outer_and_bag_space_before_next_draw() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        data.loot = LootTables::parse(
            "local distributionTable = {
            all = { counter = { rolls = 1, items = { 'CarKey', 10000, 'BaseballBat', 10000 } } },
            Bag_ALICEpack = { rolls = 1, items = { 'CarKey', 10000, 'BaseballBat', 10000 } }
        }",
            "",
        );
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 4242);
        let at = (12837, 3597, 0, 2, 0);
        let bat = inv.catalog.lookup("Base.BaseballBat").unwrap();
        let reg = inv.catalog.lookup("Base.Bag_ALICEpack").unwrap();
        let mut batch = inv.loot_batch();
        let mut row = ItemContainerData::new("counter", 2);
        let mut draws = 0;
        let mut pick = |_: &mut Rng, _: bool| {
            draws += 1;
            Ok(None)
        };
        inv.fill_from(&mut row, at, 0, &mut batch, None, &mut pick)
            .unwrap();
        let bag = inv.build_item(reg, 90).unwrap();
        let bag = inv
            .fill_loot_bag(
                bag,
                [12837., 3597., 0.],
                2.,
                false,
                None,
                &[],
                &mut batch,
                &mut pick,
            )
            .unwrap();
        let inner = bag.bag().unwrap().contents;
        assert_eq!(draws, 2);
        assert_eq!((row.items.len(), inner.items.len()), (1, 1));
        assert_eq!(row.items[0].registry_id(), bat);
        assert_eq!(inner.items[0].registry_id(), bat);
    }

    #[test]
    fn loot_vehicle_key_nested_rings_get_independent_keys_and_drop_empty_rings() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let pack = "Bag_FannyPackFront";
        assert!(data.loot.story_bags[pack]
            .items
            .iter()
            .any(|(name, _)| name == "KeyRing"));
        assert!(data.loot.story_bags["KeyRing"]
            .items
            .iter()
            .any(|(name, _)| name == "CarKey"));
        data.loot = LootTables::parse(
            "local distributionTable = {
            Bag_FannyPackFront = { rolls = 1, items = { 'KeyRing', 10000, 'KeyRing', 10000 } },
            KeyRing = { rolls = 2, items = { 'CarKey', 10000 } }
        }",
            "",
        );
        let inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 4242);
        let reg = inv.catalog.lookup("Base.Bag_FannyPackFront").unwrap();
        let mut calls = 0;
        for available in [true, false] {
            let mut batch = inv.loot_batch();
            let bag = inv
                .fill_loot_bag(
                    inv.build_item(reg, 90).unwrap(),
                    [12837., 3597., 0.],
                    2.,
                    false,
                    None,
                    &[],
                    &mut batch,
                    &mut |_, _| {
                        calls += 1;
                        Ok(available.then(|| selected(500 + calls)))
                    },
                )
                .unwrap();
            let rings = bag.bag().unwrap().contents.items;
            if !available {
                assert!(rings.is_empty());
                continue;
            }
            assert_eq!(calls, 2);
            assert_eq!(rings.len(), 2);
            let mut ids = std::collections::HashSet::new();
            for (index, ring) in rings.iter().enumerate() {
                let keys = ring.bag().unwrap().contents.items;
                assert_eq!(keys.len(), 1);
                assert_eq!(keys[0].key().unwrap().key_id, 501 + index as i32);
                assert!(ids.insert(ring.id()) && ids.insert(keys[0].id()));
            }
        }
    }

    #[test]
    fn loot_vehicle_key_limit_counts_bag_contents_preserving_existing_keys() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        data.loot = LootTables::parse(
            "local distributionTable = {
            all = { counter = { rolls = 1, items = { 'KeyRing', 10000, 'CarKey', 10000 } },
                    cashregister = { rolls = 1, items = { 'CarKey', 10000 } } },
            KeyRing = { rolls = 4, fillRand = 1, items = { 'CarKey', 10000 } }
        }",
            "",
        );
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 4242);
        let mut batch = inv.loot_batch();
        let mut contents = ItemContainerData::new("counter", 10);
        let mut calls = 0;
        let at = (10639, 10267, 0, 1, 0);
        inv.fill_from(&mut contents, at, 0, &mut batch, None, &mut |_, indoors| {
            assert!(!indoors);
            calls += 1;
            Ok(Some(selected(658)))
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(contents.items.len(), 1);
        let inner = contents.items[0].bag().unwrap().contents.items;
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].key().unwrap().key_id, 658);
        assert_eq!(inner[0].packed_rgb(), Some([7, 45, 193]));
        let original = contents.items.clone();
        let mut refill = inv.loot_batch();
        contents.kind = "cashregister".into();
        inv.fill_from(&mut contents, at, 1, &mut refill, None, &mut |_, _| {
            panic!("rerolled existing ring")
        })
        .unwrap();
        assert_eq!(contents.items, original);
        let mut empty = ItemContainerData::new("cashregister", 10);
        inv.fill_from(&mut empty, at, 1, &mut refill, None, &mut |_, _| Ok(None))
            .unwrap();
        assert!(empty.items.is_empty());
    }

    #[test]
    fn loot_vehicle_key_cache_and_reciprocal_glove_are_atomic() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        data.loot = LootTables::parse(
            "local distributionTable = { SurvivorCacheBigBuilding = {
            counter = { rolls = 2, items = { 'CarKey', 10000 } } } }",
            "",
        );
        let (store, fail) = crate::fixtures::store_with_commit_failure_on(
            Box::new(nec_persist::MemoryStore::new()),
            Key::Meta("test:car".into()),
        );
        let mut inv = data.inventory(store, 4242);
        inv.register_vehicle(
            1,
            VehicleInventory {
                durable: 1,
                square: [12836, 3597, 0],
                parts: vec![("GloveBox".into(), Some(("glovebox".into(), 5)))],
            },
        );
        let building = data.world.building_id_at(12837, 3597, 0).unwrap();
        let (lock, write) = crate::building_keys::plan_lock(inv.store(), building, 4242).unwrap();
        let row = write.unwrap().key;
        let commit = |inv: &mut Inventory| {
            inv.commit_stash_storage(
                &[(12837, 3597, 0, 2)],
                &["SurvivorCacheBigBuilding"],
                &[],
                vec![],
                vec![],
                &HashMap::new(),
                &mut |_, indoors| {
                    assert!(indoors);
                    Ok(Some(LootCar {
                        glove: Some((1, None)),
                        ..selected(671)
                    }))
                },
            )
        };
        fail();
        assert!(commit(&mut inv).is_err());
        assert!(inv.store().get(&row).is_none());
        assert!(inv.vehicle_contents(1, 0).unwrap().items.is_empty());
        let edits = commit(&mut inv).unwrap();
        let keys: Vec<_> = edits.iter().filter_map(|e| e.insert.as_ref()).collect();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key().unwrap().key_id, 671);
        let glove = inv.vehicle_contents(1, 0).unwrap();
        assert_eq!(glove.items.len(), 1);
        assert_eq!(glove.items[0].key().unwrap().key_id, lock);
        assert_eq!(inv.store().get(&row).unwrap(), lock.to_be_bytes());
    }

    #[test]
    fn loot_vehicle_key_glove_and_lock_commit_together() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        data.loot = LootTables::parse(
            "local distributionTable = { all = { all = { rolls = 4, items = { 'CarKey', 10000 } } } }", "");
        let (db, fail) = crate::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut inv = data.inventory(db, 4242);
        inv.register_vehicle(
            1,
            VehicleInventory {
                durable: 1,
                square: [10640, 10268, 0],
                parts: vec![("GloveBox".into(), Some(("glovebox".into(), 5)))],
            },
        );
        let building = data.world.building_id_at(10639, 10267, 0).unwrap();
        let (lock, write) = crate::building_keys::plan_lock(inv.store(), building, 4242).unwrap();
        let row = write.unwrap().key;
        let id = ContainerId::ObjectContainer {
            x: 10639,
            y: 10267,
            z: 0,
            index: 1,
            container_index: 0,
        };
        let open = |inv: &mut Inventory| {
            inv.begin_open_with_cars(&id, None, true, &mut |_, indoors| {
                assert!(indoors);
                let mut car = selected(67);
                car.glove = Some((1, Some("Base.KeyRing".into())));
                Ok(Some(car))
            })
        };
        fail();
        assert!(open(&mut inv).is_err());
        assert!(inv.vehicle_contents(1, 0).unwrap().items.is_empty());
        assert!(inv.store().get(&row).is_none());
        assert!(inv.store().meta("test:car").is_none());
        let ContainerOpen::Ready(items) = open(&mut inv).unwrap() else {
            panic!()
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].key().unwrap().key_id, 67);
        let glove = inv.vehicle_contents(1, 0).unwrap();
        assert_eq!(glove.items.len(), 1);
        let house = glove.items[0].bag().unwrap().contents.items;
        assert_eq!(house[0].key().unwrap().key_id, lock);
        assert_ne!(house[0].id(), items[0].id());
        assert_eq!(inv.store().get(&row).unwrap(), lock.to_be_bytes());
        assert_eq!(inv.store().meta("test:car").unwrap(), 67i32.to_be_bytes());
        inv.player_joined(1, "shopper", 0);
        inv.apply(
            &[Move {
                item_id: items[0].id(),
                source: id,
                destination: ContainerId::PlayerInventory { player: 1 },
                offset: None,
            }],
            &[],
            true,
        )
        .unwrap();
        let added = inv
            .replenish_with_cars(
                10639 / 8,
                10267 / 8,
                10,
                50,
                (3, &[]),
                |_, _| true,
                &mut |_, _| Ok(Some(selected(68))),
            )
            .unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].1.len(), 1);
        assert_eq!(added[0].1[0].key().unwrap().key_id, 68);
        assert_eq!(inv.store().meta("test:car").unwrap(), 68i32.to_be_bytes());
    }
}
