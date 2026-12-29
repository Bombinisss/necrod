//! Vehicle cargo and ItemSpawner bag draws. A single pending write set covers
//! all parts and cars in a scene, so a stash point can only be claimed once.
use super::*;
use crate::loot::Distribution;

struct SpawnRoll<'a> {
    inventory: &'a Inventory,
    ids: Rng,
    minted: Vec<i32>,
    writes: Option<&'a mut Vec<StoreWrite>>,
    position: [f32; 3],
}

#[derive(Clone, Copy, PartialEq)]
enum Draw {
    Vehicle,
    NamedBag,
    MainOnly,
}

impl Inventory {
    fn with_bag_roll<T>(
        &self,
        position: [f32; 3],
        batch: &mut replenishment::LootBatch,
        f: impl FnOnce(&mut SpawnRoll<'_>) -> Result<T, Reject>,
    ) -> Result<T, Reject> {
        let mut spawn = SpawnRoll {
            inventory: self,
            ids: batch.rng.clone(),
            minted: std::mem::take(&mut batch.minted),
            writes: Some(&mut batch.maps),
            position,
        };
        let result = f(&mut spawn);
        batch.rng = spawn.ids;
        batch.minted = spawn.minted;
        result
    }

    pub(super) fn fill_corpse_bags(
        &self,
        data: &mut ItemContainerData,
        outfit: Option<&str>,
        position: [f32; 3],
        batch: &mut replenishment::LootBatch,
    ) -> Result<(), Reject> {
        let bags = self
            .loot
            .outfit_distribution(outfit)
            .and_then(|d| d.bags.as_deref());
        self.with_bag_roll(position, batch, |roll| {
            for item in &mut data.items {
                if self.catalog.is_bag(item) {
                    *item = roll.fill_bag(item.clone(), f32::INFINITY, false, true, bags)?;
                }
            }
            Ok(())
        })
    }

    pub(super) fn fill_loot_bag(
        &self,
        item: ItemRecord,
        position: [f32; 3],
        free: f32,
        allow_repeat: bool,
        bags: Option<&Distribution>,
        batch: &mut replenishment::LootBatch,
    ) -> Result<ItemRecord, Reject> {
        self.with_bag_roll(position, batch, |roll| {
            roll.fill_bag(item, free, true, allow_repeat, bags)
        })
    }

    pub fn fill_vehicle_loot(
        &mut self,
        dist: &Distribution,
        position: [f32; 3],
        rng: &mut Rng,
        data: &mut ItemContainerData,
        writes: &mut Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        self.fill_spawned_container(dist, position, rng, data, Some(writes))
    }

    pub(super) fn fill_spawned_container(
        &mut self,
        dist: &Distribution,
        position: [f32; 3],
        rng: &mut Rng,
        data: &mut ItemContainerData,
        writes: Option<&mut Vec<StoreWrite>>,
    ) -> Result<(), Reject> {
        let vehicle = writes.is_some();
        let mut roll = SpawnRoll {
            inventory: self,
            ids: self.id_rng.clone(),
            minted: Vec::new(),
            writes,
            position,
        };
        roll.fill(
            dist,
            rng,
            data,
            if vehicle {
                Draw::Vehicle
            } else {
                Draw::NamedBag
            },
            data.capacity as f32,
        )?;
        let SpawnRoll { ids, minted, .. } = roll;
        self.id_rng = ids;
        self.known_ids.extend(minted);
        Ok(())
    }
}

impl SpawnRoll<'_> {
    // ItemSpawner fills on insertion. ItemPickerJava may also roll a second
    // time. Both passes share the remaining parent and bag capacity.
    fn fill_bag(
        &mut self,
        item: ItemRecord,
        free: f32,
        inserted: bool,
        allow_repeat: bool,
        bags: Option<&Distribution>,
    ) -> Result<ItemRecord, Reject> {
        let inv = self.inventory;
        let Some(info) = inv.catalog.info(item.registry_id()) else {
            return Ok(item);
        };
        let name = info.full_type.rsplit('.').next().unwrap();
        let named = inv.loot.story_bags.get(name);
        let special = bags.filter(|_| {
            !info
                .script
                .tags
                .iter()
                .any(|tag| tag == "base:bagsfillexception")
        });
        let Some(mut bag) = item.bag() else {
            return Ok(item);
        };
        let cap = free.min(bag.contents.capacity as f32);
        let mut nested = Rng::new(inv.seed ^ (item.id() as u64).rotate_left(11));
        let extra = if !allow_repeat {
            None
        } else if let Some(list) = special {
            Some((list, Draw::MainOnly))
        } else {
            named
                .filter(|list| nested.below(list.fill_rand.max(1)) == 0)
                .map(|list| {
                    (
                        list,
                        if inserted {
                            Draw::NamedBag
                        } else {
                            Draw::MainOnly
                        },
                    )
                })
        };
        // A bag already on the body skipped ItemSpawner. Only the main
        // list runs on first inspection, even for the named fallback.
        let initial = named.filter(|_| inserted);
        if initial.is_none() && extra.is_none() {
            return Ok(item);
        }
        if let Some(list) = initial {
            self.fill(list, &mut nested, &mut bag.contents, Draw::NamedBag, cap)?;
        }
        if let Some((list, draw)) = extra {
            self.fill(list, &mut nested, &mut bag.contents, draw, cap)?;
        }
        item.with_bag(&bag)
            .ok_or(Reject::Unsupported("spawned bag contents"))
    }

    fn next_id(&mut self) -> i32 {
        let id = fresh_id(&mut self.ids, &self.inventory.known_ids, &self.minted, &[]);
        self.minted.push(id);
        id
    }

    fn fill(
        &mut self,
        dist: &Distribution,
        rng: &mut Rng,
        data: &mut ItemContainerData,
        draw: Draw,
        limit: f32,
    ) -> Result<(), Reject> {
        let inv = self.inventory;
        let catalog = &inv.catalog;
        let scale = crate::loot::Roll {
            scale: inv.rolls_multiplier,
            intensity: inv.loot_intensity(
                self.position[0].floor() as i32,
                self.position[1].floor() as i32,
            ),
            location: None,
            policy: Some((&inv.loot_policy, catalog)),
        };
        let vehicle = draw == Draw::Vehicle;
        let mut weight = catalog.contents_weight(&data.items);
        let mut failure = None;
        let mut add = |name: &str, list: &Distribution| {
            if failure.is_some() {
                return Spawn::NoRoom;
            }
            let Some(reg) = catalog
                .lookup(name)
                .or_else(|| catalog.lookup(&format!("Base.{name}")))
            else {
                return Spawn::Unsupported;
            };
            let Some(info) = catalog.info(reg) else {
                return Spawn::Unsupported;
            };
            if info.script.obsolete || catalog.can_build(reg).is_err() {
                return Spawn::Unsupported;
            }
            if weight + info.script.weight > limit {
                return Spawn::NoRoom;
            }
            let Some(item) = catalog.build(reg, self.next_id(), inv.seed) else {
                return Spawn::Unsupported;
            };
            let mut item = catalog.recorded_loot(item, inv.seed, None);
            if info.script.kind == "map" && (!vehicle || inv.loot.allows_stash(None, list, false)) {
                if let Some(writes) = self.writes.as_deref_mut() {
                    item = match inv.annotate_loot(
                        item,
                        &info.full_type,
                        list.stash_chance,
                        false,
                        writes,
                    ) {
                        Ok(item) => item,
                        Err(err) => {
                            failure = Some(err);
                            return Spawn::NoRoom;
                        }
                    };
                }
            }
            // Stock checks the stash even for an over-limit map it removes.
            if list.max_map > 0
                && info.script.kind == "map"
                && item.map_id().is_some_and(|id| !id.is_empty())
                && data
                    .items
                    .iter()
                    .filter(|i| {
                        catalog
                            .info(i.registry_id())
                            .is_some_and(|info| info.script.kind == "map")
                    })
                    .filter_map(ItemRecord::map_id)
                    .filter(|id| !id.is_empty())
                    .count()
                    >= list.max_map
            {
                return Spawn::Added;
            }
            item = inv
                .loot
                .populate_children(catalog, item, list, inv.seed, || self.next_id());
            if vehicle && catalog.is_bag(&item) {
                let free = limit - weight - catalog.weight(&item);
                item = match self.fill_bag(item, free, true, !list.is_shop, list.bags.as_deref()) {
                    Ok(item) => item,
                    Err(err) => {
                        failure = Some(err);
                        return Spawn::NoRoom;
                    }
                };
            }
            item = info.prepare_loot_food(item, list, inv.seed);
            weight += catalog.weight(&item);
            data.items.push(item);
            Spawn::Added
        };
        if vehicle {
            crate::loot::vehicles::VehicleLoot::fill(dist, rng, scale, add);
        } else {
            crate::loot::roll(dist, rng, scale, &mut add, false);
            if let Some(junk) = dist.junk.as_deref().filter(|_| draw == Draw::NamedBag) {
                crate::loot::roll(junk, rng, scale, &mut add, true);
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn procedural_stove_flags_advance_cooking_time_and_preserve_raw_draws() {
        let data = crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 4242);
        let tables = LootTables::parse("local distributionTable = { all = {
            stove = { canBurn = true, rolls = 1, items = { 'Chicken', 1 } },
            counter = { cookFood = true, rolls = 1, items = { 'Chicken', 1 } }
        } }", "");
        let stove = tables.distributions_for(None, "stove")[0];
        let counter = tables.distributions_for(None, "counter")[0];
        assert!(stove.can_burn && counter.cook_food);
        let reg = inv.catalog.lookup("Base.Chicken").unwrap();
        let info = inv.catalog.info(reg).unwrap();
        let mut burns = 0;
        for id in 1..=512 {
            let item = inv.build_item(reg, id).unwrap();
            assert_eq!(info.prepare_loot_food(item.clone(), &Distribution::default(), 0), item);
            let cooked = info.prepare_loot_food(item.clone(), counter, 0).food().unwrap();
            assert!(cooked.cooked && !cooked.burnt);
            assert_eq!(cooked.cooking_time, info.script.food.minutes_to_cook);
            let food = info.prepare_loot_food(item, stove, 0).food().unwrap();
            if food.burnt {
                burns += 1;
                assert_eq!(food.cooking_time, info.script.food.minutes_to_burn);
            } else {
                assert!(food.cooked);
                assert_eq!(food.cooking_time, cooked.cooking_time);
            }
        }
        assert!((80..180).contains(&burns));
    }

    fn forced(name: &str) -> Distribution {
        Distribution {
            rolls: 1.,
            stash_chance: 10,
            items: vec![(name.into(), 10000.)],
            ..Default::default()
        }
    }

    #[test]
    fn existing_bags_count_prior_maps_and_exceptions_take_named_main_only() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        data.loot = LootTables::parse("local distributionTable = {
            all = { Outfit_Survivalist = { bags = { maxMap = 2, stashChance = 10, rolls = 4,
              items = { 'WestpointMap', 10000 }, junk = { rolls = 1, items = { 'Pencil', 10000 } } } } },
            FirstAidKit = { rolls = 1, fillRand = 1, items = { 'Bandaid', 10000 },
              junk = { rolls = 1, items = { 'Pen', 10000 } } }
        }", "");
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 4242);
        inv.configure_loot(
            &crate::population::Sandbox::parse("AnnotatedMapChance = 6,"),
            true,
        );
        let build = |name, id| {
            inv.catalog
                .build(inv.catalog.lookup(name).unwrap(), id, inv.seed)
                .unwrap()
        };
        let mut body = ItemContainerData::new("inventorymale", 12);
        let pack = build("Base.Bag_ALICEpack", 90);
        let mut bag = pack.bag().unwrap();
        bag.contents.items.push(build("Base.RosewoodMap", 91));
        body.items.push(pack.with_bag(&bag).unwrap());
        body.items.push(build("Base.FirstAidKit", 92));
        let mut batch = inv.loot_batch();
        inv.fill_corpse_bags(
            &mut body,
            Some("Survivalist"),
            [10744., 9410., 0.],
            &mut batch,
        )
        .unwrap();
        let maps = body.items[0].bag().unwrap().contents.items;
        assert_eq!(maps.len(), 2);
        assert!(maps.iter().any(|i| i.id() == 91));
        let marked = maps.iter().find_map(|i| i.stash_map()).unwrap();
        assert!(!data.world.stashes()[&marked].corpse_only);
        assert!(batch.maps.len() > 1);
        let kit = body.items[1].bag().unwrap().contents.items;
        assert_eq!(kit.len(), 1);
        assert_eq!(
            kit[0].registry_id(),
            inv.catalog.lookup("Base.Bandaid").unwrap()
        );
    }

    #[test]
    fn installed_breakdown_bag_can_roll_an_annotated_map_in_vehicle_storage() {
        let data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 232);
        inv.configure_loot(
            &crate::population::Sandbox::parse("AnnotatedMapChance = 6,\n LiteratureLootNew = 4,"),
            true,
        );
        let mut rng = Rng::new(145);
        let mut writes = Vec::new();
        for _ in 0..512 {
            let mut cargo = ItemContainerData::new("TruckBed", 60);
            inv.fill_vehicle_loot(
                &forced("Bag_BreakdownBag"),
                [13500., 1452., 0.],
                &mut rng,
                &mut cargo,
                &mut writes,
            )
            .unwrap();
            let saved = ItemContainerData::decode(&cargo.encode()).unwrap();
            let bag = saved.items[0].bag().unwrap();
            if let Some(name) = bag.contents.items.iter().find_map(|i| i.stash_map()) {
                assert!(!data.world.stashes()[&name].corpse_only);
                assert!(!writes.is_empty());
                return;
            }
        }
        panic!("no nested map in installed breakdown distributions");
    }

    #[test]
    fn nested_and_direct_maps_share_claims_across_vehicle_parts() {
        let mut data =
            crate::GameData::load(&crate::find_media_dir().unwrap(), "Muldraugh, KY").unwrap();
        let bag = "Bag_BreakdownBag";
        assert!(data.loot.story_bags[bag]
            .items
            .iter()
            .any(|(name, _)| name == "WestpointMap"));
        let map = forced("WestpointMap");
        data.loot.story_bags.insert(bag.into(), map.clone());
        let mut inv = data.inventory(Box::new(nec_persist::MemoryStore::new()), 232);
        inv.configure_loot(
            &crate::population::Sandbox::parse("AnnotatedMapChance = 6,"),
            true,
        );
        let mut pending = Vec::new();
        let mut rng = Rng::new(145);
        let mut cargo = ItemContainerData::new("TruckBed", 60);
        let pos = [13500., 1452., 0.];
        inv.fill_vehicle_loot(&forced(bag), pos, &mut rng, &mut cargo, &mut pending)
            .unwrap();
        let saved = ItemContainerData::decode(&cargo.encode()).unwrap();
        let nested = saved.items[0].bag().unwrap().contents;
        assert_eq!(nested.items.len(), 2);
        let mut glove = ItemContainerData::new("GloveBox", 10);
        let junk = Distribution {
            junk: Some(Box::new(map.clone())),
            ..Default::default()
        };
        inv.fill_vehicle_loot(&junk, pos, &mut rng, &mut glove, &mut pending)
            .unwrap();
        assert_eq!(glove.items.len(), 1);
        let mut targets = std::collections::HashSet::new();
        for item in nested.items.iter().chain(&glove.items) {
            let name = item.stash_map().expect("forced annotated map");
            let stash = &data.world.stashes()[&name];
            assert!(!stash.corpse_only);
            assert!(targets.insert(stash.target));
        }
        assert_eq!(pending.len(), 3);
        assert!(inv
            .store
            .meta_entries("stash:assigned:")
            .unwrap()
            .is_empty());
        inv.store_mut().commit(&pending).unwrap();
        assert_eq!(inv.store.meta_entries("stash:assigned:").unwrap().len(), 3);
        let mut tight = ItemContainerData::new("TruckBed", 1);
        inv.fill_vehicle_loot(&forced(bag), pos, &mut rng, &mut tight, &mut pending)
            .unwrap();
        assert!(tight.items[0].bag().unwrap().contents.items.is_empty());
        assert_eq!(pending.len(), 3);
    }
}
