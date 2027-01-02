//! IsoCompost.update for the saved contents of loaded composters.
use super::{At, Bin, ContainerId, Game, ItemEdit, PacketType, StoreWrite};
use nec_game::inventory::{food_rot_multiplier, sample_ambient_freezing, ItemInfo};
use nec_proto::{classes::FoodTail, inventory, item::ItemRecord};

fn compost_hours(setting: u8) -> f32 {
    match setting {
        1 => 168.,
        3 => 504.,
        4 => 672.,
        5 => 1008.,
        6 => 1344.,
        7 => 1680.,
        8 => 2016.,
        _ => 336.,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const AT: At = (10758, 9407, 0);
    const SLOT: ContainerId = ContainerId::ObjectContainer {
        x: 10758,
        y: 9407,
        z: 0,
        index: 1,
        container_index: 0,
    };

    fn setup(data: &nec_game::GameData, store: Box<dyn nec_persist::Store>) -> Game {
        let mut game = Game::new(data.inventory(store, 4242));
        game.set_world(data.world.clone());
        game.positions.insert(1, (10757., 9407., 0.));
        game.sandbox.compost_time = 1;
        game
    }

    fn put(game: &mut Game, name: &str, age: f32, id: i32) {
        let reg = game.inventory.catalog().lookup(name).unwrap();
        let item = game.inventory.build_item(reg, id).unwrap();
        let mut food = item.food().unwrap();
        food.age = age;
        food.last_aged = game.world_age as f32;
        game.inventory
            .insert_item(&SLOT, item.with_food(&food).unwrap())
            .unwrap();
    }

    fn visit(game: &mut Game, hour: f64, loaded: bool) {
        game.world_age = hour;
        game.inventory.set_food_clock(hour, 3);
        let chunks = if loaded {
            [(AT.0 / 8, AT.1 / 8)].into()
        } else {
            Default::default()
        };
        game.inventory.process_appliance_food(6000, chunks).unwrap();
        game.tick_composters();
    }

    #[test]
    fn stock_compost_sandbox_and_food_boundaries() {
        use nec_game::population::Sandbox;
        assert_eq!(Sandbox::default().compost_time, 2);
        for (i, hours) in [168, 336, 504, 672, 1008, 1344, 1680, 2016]
            .into_iter()
            .enumerate()
        {
            let s = Sandbox::parse(&format!("SandboxVars = {{ CompostTime = {}, }}", i + 1));
            assert_eq!(compost_hours(s.compost_time), hours as f32);
        }
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let game = setup(&data, Box::new(nec_persist::MemoryStore::new()));
        let catalog = game.inventory.catalog();
        let apple = catalog.info(catalog.lookup("Base.Apple").unwrap()).unwrap();
        let mut f = FoodTail {
            off_age_max: Some(5),
            age: 4.,
            last_aged: 0.,
            hunger_change: Some(-0.2),
            ..Default::default()
        };
        let mut amount = 100.;
        assert!(!advance(apple, &mut f, 12., 12., 1., 168., &mut amount));
        assert_eq!(f.age, 4.5);
        assert_eq!(f.compost_time, None);
        assert!(!advance(apple, &mut f, 24., 12., 1., 168., &mut amount));
        assert_eq!(f.compost_time, None);
        amount = 99.9;
        assert!(!advance(apple, &mut f, 191., 167., 1., 168., &mut amount));
        assert!(advance(apple, &mut f, 192., 1., 1., 168., &mut amount));
        assert_eq!(amount, 100.);
        let worm = catalog.info(catalog.lookup("Base.Worm").unwrap()).unwrap();
        f.off_age = Some(1);
        assert!(!advance(worm, &mut f, 360., 168., 1., 168., &mut amount));
        let dung = catalog
            .info(catalog.lookup("Base.Dung_Turkey").unwrap())
            .unwrap();
        amount = 0.;
        assert!(advance(
            dung,
            &mut FoodTail::default(),
            168.,
            168.,
            1.,
            168.,
            &mut amount
        ));
        assert!((amount - 0.1).abs() < 0.00001);
        let mut frozen = FoodTail {
            age: 4.99,
            off_age_max: Some(5),
            last_aged: 1.,
            last_frozen_update: Some(1.),
            freezing_time: Some(100.),
            is_frozen: true,
            ..Default::default()
        };
        assert!(!advance(apple, &mut frozen, 2., 1., 1., 168., &mut amount));
        assert!(frozen.is_frozen);
        assert_eq!((frozen.age, frozen.compost_time), (4.99, None));
        assert!(!advance(apple, &mut frozen, 3., 1., 1., 168., &mut amount));
        assert!(!frozen.is_frozen);
        assert_eq!(frozen.compost_time, Some(1.));
    }

    #[test]
    fn outdoor_winter_compost_converts_without_new_worms() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let mut game = setup(&data, Box::new(nec_persist::MemoryStore::new()));
        game.start.month = 1;
        game.world_age = 1.;
        assert_eq!(game.plant_season(), 5);
        assert!(game.site(AT).unwrap().room.is_none());
        assert!(!game.thermal_enclosure([AT.0, AT.1, AT.2]).roof);
        put(&mut game, "Base.Worm", 1., 534);
        put(&mut game, "Base.Worm", 2., 535);
        put(&mut game, "Base.Dung_Turkey", 0., 536);
        game.advance_composter(AT, 1).unwrap();
        game.world_age = 169.;
        game.advance_composter(AT, 1).unwrap();
        let items = game.inventory.items_in(&SLOT).unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| matches!(i.id(), 534 | 535)));
    }

    #[test]
    fn failed_conversion_retries_without_losing_food_or_broadcasting_progress() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let (store, fail) = nec_game::fixtures::store_with_failure_injection(Box::new(
            nec_persist::MemoryStore::new(),
        ));
        let mut game = setup(&data, store);
        game.world_age = 100.;
        let initial = game.nearby_bin(1, AT).unwrap().amount;
        put(&mut game, "Base.Apple", 55., 531);
        put(&mut game, "Base.Worm", 1., 532);
        game.advance_composter(AT, 1).unwrap();
        game.world_age += 168.;
        game.outbox.clear();
        fail();
        assert!(game.advance_composter(AT, 1).is_err());
        assert_eq!(game.nearby_bin(1, AT).unwrap().amount, initial);
        assert_eq!(game.inventory.items_in(&SLOT).unwrap().len(), 2);
        assert!(game.outbox.is_empty());
        game.advance_composter(AT, 1).unwrap();
        let after = game.nearby_bin(1, AT).unwrap().amount;
        assert!((after - initial - 0.32).abs() < 0.00001);
        assert_eq!(game.inventory.items_in(&SLOT).unwrap().len(), 1);
        game.outbox.clear();
        game.advance_composter(AT, 1).unwrap();
        assert!(game.outbox.is_empty());
    }

    #[test]
    fn compost_clock_and_contents_catch_up_after_sqlite_reopen() {
        let data = nec_game::GameData::load(&nec_game::find_media_dir().unwrap(), "Muldraugh, KY")
            .unwrap();
        let path = std::env::temp_dir().join(format!(
            "necrod-bin-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let open = || {
            setup(
                &data,
                Box::new(nec_persist::SqliteStore::open(&path).unwrap()),
            )
        };
        let mut game = open();
        game.world_age = 100.;
        let mut bin = game.nearby_bin(1, AT).unwrap();
        bin.amount = 9.95;
        game.apply_compost_sync(1, &bin.sync("carpentry_02_116"));
        put(&mut game, "Base.Dung_Turkey", 0., 531);
        put(&mut game, "Base.Worm", 1., 532);
        put(&mut game, "Base.Worm", 2., 533);
        visit(&mut game, 100., true);
        visit(&mut game, 267., true);
        visit(&mut game, 268., false);
        let items = game.inventory.items_in(&SLOT).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(
            items
                .iter()
                .find(|i| i.id() == 531)
                .unwrap()
                .food()
                .unwrap()
                .compost_time,
            Some(167.)
        );
        drop(game);
        let mut game = open();
        let sprite = data.world.tiles().sprite_id("carpentry_02_116").unwrap();
        let (_, super::super::ObjectBody::Custom { body, .. }) =
            game.compost_chunk(AT, 1, sprite).unwrap()
        else {
            panic!("missing bin")
        };
        let end = body.len() - 16;
        let baseline = nec_proto::item::ItemContainerData::decode(&body[3..end]).unwrap();
        assert!(baseline.explored);
        assert_eq!(baseline.items.len(), 3);
        assert_eq!(&body[end + 4..end + 8], &267f32.to_be_bytes());
        visit(&mut game, 268., true);
        let amount = game.nearby_bin(1, AT).unwrap().amount;
        assert!((amount - 10.05).abs() < 0.00001);
        for kind in [
            PacketType::SyncCompost,
            PacketType::RemoveInventoryItemFromContainer,
            PacketType::AddInventoryItemToContainer,
            PacketType::UpdateItemSprite,
        ] {
            assert!(game.outbox.iter().any(|e| e.kind == kind), "{kind:?}");
        }
        drop(game);
        let mut game = open();
        visit(&mut game, 269., true);
        assert_eq!(game.nearby_bin(1, AT).unwrap().amount, amount);
        let items = game.inventory.items_in(&SLOT).unwrap();
        assert_eq!(items.len(), 3);
        assert!(items
            .iter()
            .all(|i| i.id() != 531 && i.food().unwrap().age == 0.));
        drop(game);
        std::fs::remove_file(path).unwrap();
    }
}

fn fresh_worm(info: &ItemInfo, food: &FoodTail) -> bool {
    info.full_type == "Base.Worm"
        && (food.fertilized.is_some() || food.age < food.off_age.unwrap_or(1_000_000_000) as f32)
}

fn advance(
    info: &ItemInfo,
    food: &mut FoodTail,
    hour: f32,
    elapsed: f32,
    rot: f32,
    required: f32,
    amount: &mut f32,
) -> bool {
    if fresh_worm(info, food) {
        food.age = 0.;
        return false;
    }
    let tagged = |name| {
        info.script
            .tags
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(name))
    };
    if tagged("base:cantcompost") {
        return false;
    }
    // The composter owns the food clock. Normal rotten-food deletion
    // skips these containers even when DaysForRottenFoodRemoval is zero.
    if food.is_frozen || food.freezing_time.unwrap_or_default() > 0. {
        sample_ambient_freezing(food, hour, !info.script.food.cant_be_frozen);
    }
    if !food.is_frozen && food.last_aged >= 0. && hour > food.last_aged {
        let hours = f64::from(hour - food.last_aged);
        food.age = (f64::from(food.age) + hours * f64::from(rot) / 24.) as f32;
    }
    food.last_aged = hour;
    let rotten =
        food.fertilized.is_none() && food.age >= food.off_age_max.unwrap_or(1_000_000_000) as f32;
    if !rotten && !tagged("base:iscompostable") {
        return false;
    }
    if *amount < 100. {
        food.rotten_time = None;
        food.compost_time = Some(food.compost_time.unwrap_or_default() + elapsed);
    }
    if food.compost_time.unwrap_or_default() < required {
        return false;
    }
    let hunger = food.hunger_change.unwrap_or_default().abs();
    let value = if hunger == 0. {
        info.script.weight.abs() * 10.
    } else {
        hunger * 2.
    };
    *amount = (*amount + value).min(100.);
    true
}

impl Game {
    pub(in crate::game) fn tick_composters(&mut self) {
        for (x, y, z, index) in self.inventory.loaded_composters() {
            let at = (x, y, z);
            if let Err(error) = self.advance_composter(at, index) {
                eprintln!("composter {at:?} deferred: {error}");
            }
        }
    }

    fn advance_composter(&mut self, at: At, index: i16) -> Result<(), &'static str> {
        let (x, y, z) = at;
        let Some(site) = self.site(at) else {
            return Ok(());
        };
        let Some(sprite) = site.sprites.get(index as usize).copied().or_else(|| {
            let row = self
                .object_rows(at)
                .get(site.dynamic_slot(index as usize)?)?;
            row.is_composter().then_some(row.sprite)
        }) else {
            return Ok(());
        };
        let Some(mut bin) = self.compost_bin(at, index, sprite) else {
            return Ok(());
        };
        let clock = Bin::clock_key(at);
        let last = self
            .inventory
            .store()
            .get(&clock)
            .and_then(|b| b.try_into().ok())
            .map(f32::from_be_bytes);
        let hour = self.world_age as f32;
        let elapsed = last.map_or(0., |t| (hour - t).max(0.));
        if last == Some(hour) {
            return Ok(());
        }
        let container = ContainerId::ObjectContainer {
            x,
            y,
            z: z as i8,
            index,
            container_index: 0,
        };
        let items = self
            .inventory
            .items_in(&container)
            .map_err(|_| "read bin")?;
        if items.is_empty() {
            if last.is_some() {
                self.inventory
                    .store_mut()
                    .commit(&[StoreWrite::delete(clock)])
                    .map_err(|_| "reset clock")?;
            }
            return Ok(());
        }
        let mut writes = vec![StoreWrite::put(clock, hour.to_be_bytes().to_vec())];
        if elapsed == 0. {
            return self
                .inventory
                .store_mut()
                .commit(&writes)
                .map_err(|_| "initialize clock");
        }
        let food_info = |item: &ItemRecord| {
            let info = self.inventory.catalog().info(item.registry_id())?;
            if info.script.kind != "food" {
                return None;
            }
            Some((info, item.food()?))
        };
        let worms = items
            .iter()
            .filter_map(food_info)
            .filter(|(i, f)| fresh_worm(i, f))
            .count();
        let breed = worms >= 2
            && !(self.plant_season() == 5
                && site.room.is_none()
                && !self.thermal_enclosure([x, y, z]).roof);
        let before = bin.sprite();
        let mut edits = Vec::new();
        let mut removed = Vec::new();
        for item in &items {
            let Some((info, mut food)) = food_info(item) else {
                continue;
            };
            let consume = advance(
                info,
                &mut food,
                hour,
                elapsed,
                food_rot_multiplier(self.sandbox.food_rot_speed),
                compost_hours(self.sandbox.compost_time),
                &mut bin.amount,
            );
            let insert = if consume {
                removed.push(item.id());
                None
            } else {
                let updated = item.with_food(&food).ok_or("encode food")?;
                if updated == *item {
                    continue;
                }
                Some(updated)
            };
            edits.push(ItemEdit {
                container: container.clone(),
                remove: Some(item.id()),
                insert,
            });
        }
        if !removed.is_empty() {
            writes.push(bin.write());
            if breed {
                let reg = self
                    .inventory
                    .catalog()
                    .lookup("Base.Worm")
                    .ok_or("missing worm")?;
                for _ in &removed {
                    let id = self.inventory.allocate_container_id();
                    let worm = self.inventory.build_item(reg, id).ok_or("create worm")?;
                    edits.push(ItemEdit {
                        container: container.clone(),
                        remove: None,
                        insert: Some(worm),
                    });
                }
            }
        }
        let committed = self
            .inventory
            .commit_item_edits(&edits, writes)
            .map_err(|_| "save bin")?;
        if !removed.is_empty() {
            self.announce_m8_square(at, PacketType::SyncCompost, bin.sync(before));
            self.announce_m8_square(
                at,
                PacketType::RemoveInventoryItemFromContainer,
                inventory::encode_remove_items(&container, &removed),
            );
            let born: Vec<_> = committed
                .into_iter()
                .filter(|e| e.remove.is_none())
                .filter_map(|e| e.insert)
                .collect();
            if !born.is_empty() {
                self.announce_m8_square(
                    at,
                    PacketType::AddInventoryItemToContainer,
                    inventory::encode_add_items(&container, &born),
                );
            }
            if before != bin.sprite() {
                self.send_compost_sprite(&bin);
            }
        }
        Ok(())
    }
}
