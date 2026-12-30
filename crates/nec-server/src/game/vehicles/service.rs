use super::*;
use nec_game::loot::Rng;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Engine,
    Salvage,
    Lightbar,
}

impl Kind {
    pub(super) fn accepts(self, name: &str, condition: i32) -> bool {
        match self {
            Self::Engine => name == "Engine" && condition < 100,
            Self::Salvage => name == "Engine" && condition > 10,
            Self::Lightbar => name == "lightbar" && condition < 100,
        }
    }
}

fn salvage_count(condition: i32, surplus: u8, rng: &mut Rng) -> usize {
    // ISTakeEngineParts.complete draws one cost for the whole engine.
    let upper = (20 - u32::from(surplus)).max(5);
    let lower = upper / 3;
    (condition as u32 / (lower + rng.below(upper - lower))) as usize
}

impl Game {
    fn service_item(&self, item: &ItemRecord, tag: &str) -> bool {
        item.condition() != Some(0)
            && self
                .inventory
                .catalog()
                .info(item.registry_id())
                .is_some_and(|info| info.script.tags.iter().any(|t| t == tag))
    }

    fn has_screwdriver(&mut self, actor: i16) -> Result<bool, &'static str> {
        // ISVehicleMechanics:getScrewdriver checks unbroken tools recursively.
        let mut open = vec![ContainerId::PlayerInventory { player: actor }];
        let mut seen = HashSet::new();
        while let Some(container) = open.pop() {
            for item in self
                .inventory
                .items_in(&container)
                .map_err(|_| "mechanic inventory unavailable")?
            {
                if self.service_item(&item, "base:screwdriver") {
                    return Ok(true);
                }
                if item.bag().is_some() && seen.insert(item.id()) {
                    open.push(ContainerId::InventoryContainer {
                        player: actor,
                        world_item_id: item.id(),
                    });
                }
            }
        }
        Ok(false)
    }

    pub(super) fn plan_service(
        &mut self,
        actor: i16,
        kind: Kind,
        tool: &(ContainerId, i32),
        level: u8,
        part: &mut PartState,
        edits: &mut Vec<ItemEdit>,
    ) -> Result<i16, &'static str> {
        let body = self
            .bodies
            .get(&actor)
            .ok_or("mechanic profile unavailable")?;
        let skill = nec_proto::health::perk_level(body.condition.mechanics_xp, false);
        let surplus = skill.checked_sub(level).ok_or("mechanic skill too low")?;
        let item = self
            .own_inventory_item(actor, &tool.0, tool.1)
            .ok_or("service item no longer owned")?;
        match kind {
            Kind::Lightbar => {
                if self.seated_position(actor).is_some()
                    || !matches!(tool.0, ContainerId::PlayerInventory { .. })
                    || !self.service_item(&item, "base:lightbar")
                    || !self.has_screwdriver(actor)?
                {
                    return Err("lightbar repair requires a spare and screwdriver");
                }
                edits.push(ItemEdit {
                    container: tool.0.clone(),
                    remove: Some(tool.1),
                    insert: None,
                });
                part.condition = (part.condition + 15 + i32::from(surplus)).min(100);
            }
            Kind::Salvage | Kind::Engine => {
                if !self.service_item(&item, "base:wrench") {
                    return Err("engine service requires a wrench");
                }
                if kind == Kind::Salvage {
                    self.inventory
                        .catalog()
                        .lookup("Base.EngineParts")
                        .ok_or("missing engine parts registry")?;
                    part.condition = 0;
                } else {
                    let per_part = i32::from(1 + surplus / 2).min(5);
                    let needed = (100 - part.condition + per_part - 1) / per_part;
                    let used = self.engine_repair_parts(actor, needed as usize)?;
                    part.condition = (part.condition + per_part * used.len() as i32).min(100);
                    edits.extend(used);
                }
            }
        }
        let mut mask = vehicle::PART_CONDITION;
        if let Some(mut item) = installed_item(part) {
            item.set_condition(part.condition as u8)
                .ok_or("cannot encode serviced part")?;
            part.item = Some(item.into_bytes());
            mask |= vehicle::PART_ITEM;
        }
        Ok(mask)
    }

    // Only the completion pass rolls salvage and allocates new inventory IDs.
    // The part, all inventory edits, the XP ledger and profile commit together.
    pub(super) fn complete_service(
        &mut self,
        actor: i16,
        kind: Kind,
        tool: i32,
        condition: i32,
        result: &mut VehicleActionResult,
        rng: &mut Rng,
    ) -> Result<mechanics::Outcome, &'static str> {
        let mut body = self
            .bodies
            .get(&actor)
            .ok_or("mechanic profile unavailable")?
            .clone();
        let script = &self.vehicles.content.scripts[&result.saved.script];
        let name = if kind == Kind::Lightbar {
            "lightbar"
        } else {
            "Engine"
        };
        let script_skill = script
            .parts
            .iter()
            .find(|p| p.name == name)
            .and_then(|part| part.uninstall.as_ref()?.skill);
        let done = match kind {
            Kind::Engine => result.edits.len() as f32,
            Kind::Lightbar => 5.0,
            Kind::Salvage => {
                let level = nec_proto::health::perk_level(body.condition.mechanics_xp, false);
                let count = salvage_count(condition, level - script.engine_repair_level, rng);
                let registry = self
                    .inventory
                    .catalog()
                    .lookup("Base.EngineParts")
                    .ok_or("missing engine parts registry")?;
                for _ in 0..count {
                    let id = self.inventory.allocate_container_id();
                    let item = self
                        .inventory
                        .build_item(registry, id)
                        .ok_or("invalid engine part")?;
                    result.edits.push(ItemEdit {
                        container: ContainerId::PlayerInventory { player: actor },
                        remove: None,
                        insert: Some(item),
                    });
                }
                count as f32 / 2.0
            }
        };
        let vehicle = result.saved.durable;
        let Some(Key::Meta(profile)) = self.inventory.loaded_player_profile_key(actor) else {
            return Err("mechanic profile unavailable");
        };
        let key = Key::Meta(format!("m8:mechanics-xp:{profile}"));
        let mut stamps: BTreeMap<String, f64> = match self.inventory.store().get(&key) {
            Some(bytes) => {
                serde_json::from_slice(&bytes).map_err(|_| "invalid saved mechanic stamps")?
            }
            None => BTreeMap::new(),
        };
        let now = self.world_age;
        stamps.retain(|_, age| now - *age <= 24.0);

        // Lua suffix 2 is shared by lightbar and engine repair. Suffix 3
        // belongs to extraction. Suffix 1 follows the tool across both jobs.
        let vehicle_stamp = if kind == Kind::Salvage {
            format!("salvage:{vehicle}")
        } else {
            format!("vehicle:{vehicle}")
        };
        let tool_stamp = format!("tool:{vehicle}:{tool}");
        let mut bonus = || mechanics::bonus(script_skill, rng) as f32;
        // The zero-yield branch grants 1 XP twice and skips the tool stamp.
        let mut xp = if done == 0.0 { 2.0 } else { 0.0 };
        if done > 0.0 && stamps.insert(tool_stamp, now).is_none() {
            xp += bonus();
        }
        if stamps.insert(vehicle_stamp, now).is_none() {
            xp += done + bonus();
        }
        let bytes = serde_json::to_vec(&stamps).map_err(|_| "invalid mechanic stamp time")?;
        result.writes.push(StoreWrite::put(key, bytes));
        self.award_xp(actor, &mut body.condition, "Mechanics", xp);
        result.writes.push(
            self.profile_write(actor, &body)
                .ok_or("mechanic profile unavailable")?,
        );
        result.body = Some(body);
        Ok(if done > 0.0 {
            mechanics::Outcome::Success
        } else {
            mechanics::Outcome::Failure(0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::stock_vehicle_game_with_store;
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;

    const PACK: ContainerId = ContainerId::PlayerInventory { player: 1 };

    fn give(game: &mut Game, name: &str, id: i32) {
        let reg = game.inventory.catalog().lookup(name).unwrap();
        let item = game.inventory.build_item(reg, id).unwrap();
        game.inventory.insert_item(&PACK, item).unwrap();
    }

    fn task(game: &Game, kind: Kind, id: i32, condition: i32) -> Job {
        let name = if kind == Kind::Lightbar {
            "lightbar"
        } else {
            "Engine"
        };
        let index = game.vehicles.content.scripts["Base.CarNormal"]
            .parts
            .iter()
            .position(|p| p.name == name)
            .unwrap();
        Job {
            id: 1,
            part: Some(index),
            operation: Operation::Repair {
                kind,
                tool: (PACK, id),
                condition,
            },
            duration: 6000,
        }
    }

    #[test]
    fn salvage_checked_at_commit_does_not_duplicate_parts_or_xp() {
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_vehicle_game_with_store(store);
        let [x, z, _, _] = game.vehicles.content.scripts["Base.CarNormal"].areas["Engine"];
        game.positions.insert(1, (11.5 + x, 10.5 + z, 0.0));
        give(&mut game, "Base.Wrench", 61001);
        let job = task(&game, Kind::Salvage, 61001, 100);
        assert!(game.finish_vehicle_action(1, job.clone()).is_err());
        game.bodies.get_mut(&1).unwrap().condition.mechanics_xp = 6000.5;
        assert!(game.finish_vehicle_action(1, job.clone()).is_err());
        game.vehicles
            .live
            .get_mut(&1)
            .unwrap()
            .saved
            .parts
            .get_mut("EngineDoor")
            .unwrap()
            .door_open = true;
        assert!(game.vehicle_action_result(1, &job, 1.0).is_ok());
        game.outbox.clear();
        fail();
        assert!(game.finish_vehicle_action(1, job.clone()).is_err());
        assert_eq!(game.bodies[&1].condition.mechanics_xp, 6000.5);
        assert_eq!(game.inventory.items_in(&PACK).unwrap().len(), 1);
        assert_eq!(game.vehicles.live[&1].saved.parts["Engine"].condition, 100);
        assert!(game.outbox.is_empty());
        game.finish_vehicle_action(1, job.clone()).unwrap();
        let items = game.inventory.items_in(&PACK).unwrap();
        let count = items.len() - 1;
        assert!((5..=16).contains(&count));
        assert_eq!(
            items.iter().map(|i| i.id()).collect::<HashSet<_>>().len(),
            items.len()
        );
        assert_eq!(
            game.bodies[&1].condition.mechanics_xp,
            6000.5 + (2.0 + count as f32 / 2.0) * 0.25
        );
        assert!(game.finish_vehicle_action(1, job).is_err());
        game.set_vehicle_content(game.vehicles.content.clone(), game.vehicles.rules)
            .unwrap();
        assert_eq!(game.vehicles.live[&1].saved.parts["Engine"].condition, 0);
        assert_eq!(game.inventory.items_in(&PACK).unwrap(), items);
    }

    #[test]
    fn lightbar_requires_spare_and_working_tool_rechecks_and_caps() {
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = stock_vehicle_game_with_store(store);
        let light = game.vehicles.content.scripts["Base.VanAmbulance"]
            .parts
            .iter()
            .find(|p| p.name == "lightbar")
            .unwrap()
            .clone();
        Arc::get_mut(&mut game.vehicles.content)
            .unwrap()
            .scripts
            .get_mut("Base.CarNormal")
            .unwrap()
            .parts
            .push(light);
        game.vehicles.live.get_mut(&1).unwrap().saved.parts.insert(
            "lightbar".into(),
            PartState {
                condition: 76,
                ..Default::default()
            },
        );
        let job = task(&game, Kind::Lightbar, 61001, 76);
        give(&mut game, "Base.LightbarBlue", 61001);
        game.bodies.get_mut(&1).unwrap().condition.mechanics_xp = 6000.5;
        assert!(game.finish_vehicle_action(1, job.clone()).is_err());
        give(&mut game, "Base.Screwdriver", 61002);
        assert!(game.vehicle_action_result(1, &job, 1.0).is_ok());
        assert!(
            game.finish_vehicle_action(1, task(&game, Kind::Lightbar, 61002, 76))
                .is_err()
        );
        game.inventory.remove_item(&PACK, 61002).unwrap();
        assert!(game.finish_vehicle_action(1, job.clone()).is_err());
        give(&mut game, "Base.Screwdriver", 61002);
        fail();
        assert!(game.finish_vehicle_action(1, job.clone()).is_err());
        assert_eq!(game.inventory.items_in(&PACK).unwrap().len(), 2);
        game.finish_vehicle_action(1, job.clone()).unwrap();
        assert_eq!(game.vehicles.live[&1].saved.parts["lightbar"].condition, 93);
        assert_eq!(game.bodies[&1].condition.mechanics_xp, 6002.25);
        give(&mut game, "Base.LightbarRed", 61003);
        assert!(game.finish_vehicle_action(1, job).is_err());
        game.finish_vehicle_action(1, task(&game, Kind::Lightbar, 61003, 93))
            .unwrap();
        assert_eq!(
            game.vehicles.live[&1].saved.parts["lightbar"].condition,
            100
        );
        assert_eq!(game.bodies[&1].condition.mechanics_xp, 6002.5);
        let items = game.inventory.items_in(&PACK).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id(), 61002);
    }

    #[test]
    fn salvage_uses_one_inclusive_lower_exclusive_upper_cost() {
        let mut rng = Rng::new(44);
        let counts: HashSet<_> = (0..256).map(|_| salvage_count(100, 2, &mut rng)).collect();
        assert_eq!(counts, (6..18).map(|cost| 100 / cost).collect());
        assert!((0..256).any(|_| salvage_count(11, 0, &mut rng) == 0));
        assert!(!Kind::Salvage.accepts("Engine", 10));
        assert!(!Kind::Salvage.accepts("lightbar", 100));
        assert!(!Kind::Lightbar.accepts("lightbar", 100));
    }
}
