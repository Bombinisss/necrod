use super::cleaning::Water;
use super::{consumption, refused, Effect, Game, ItemRef, ObjectRef, Reject, Target};
use nec_proto::fluid::FluidContainer;
use nec_proto::health::{POISON, THIRST};
use nec_proto::item::ItemRecord;
use nec_proto::timed_action::{
    arguments, Argument, NetTimedAction, TimedRequest, DURATION_UNIT_MS,
};
use nec_proto::PacketType;

const WATER_STEP_MS: u64 = 100;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    object: ObjectRef,
    source: Source,
    item: Option<(ItemRef, i16)>,
    goal: f32,
    transferred: f32,
    started_ms: u64,
    next_ms: u64,
    pub(in crate::game) duration: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    Authored { index: usize, sprite: i32 },
    Built(i32),
    Ground(i32),
}

impl Game {
    pub(in crate::game) fn prepare_take_water(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid take-water arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong take-water actor");
        }
        if self.timed.iter().any(|action| {
            action.online_id == actor && matches!(action.effect, Effect::TakeWater(_))
        }) {
            return Err("another take-water action is in progress");
        }
        let Some(Argument::Object(object)) = Argument::named(&args, "waterObject") else {
            return Err("missing water object");
        };
        let item = match Argument::named(&args, "item") {
            Some(Argument::Item(container, id)) => Some(ItemRef {
                container: container.clone(),
                id: *id,
            }),
            None | Some(Argument::Null) => None,
            _ => return Err("invalid destination item"),
        };
        let item = self.credentialed_item(actor, item)?;
        let water = self.take_water_source(actor, *object)?;
        let source = self
            .water_identity(*object, &water)
            .ok_or("missing water source")?;
        let (item, goal) = if let Some(item) = item {
            let (record, mut fluid) = self.fill_vessel(actor, &item)?;
            let room = self.fill_room(actor, item.id, &fluid);
            let goal = room.min(water.amount());
            let sample = self
                .water_sample(*object, &water, goal)
                .ok_or("no room for the water")?;
            fluid
                .add_water_sample(&sample)
                .ok_or("vessel cannot accept this water")?;
            (Some((item, record.registry_id())), goal)
        } else {
            let thirst = self.bodies[&actor].condition.stats[THIRST];
            (None, (thirst * 2.0).min(water.amount()))
        };
        if goal <= 0.0 {
            return Err("no water is needed");
        }
        let overhead = if item.is_some() { 30.0 } else { 15.0 };
        let started_ms = self.now_ms();
        Ok(Job {
            object: *object,
            source,
            item,
            goal,
            transferred: 0.0,
            started_ms,
            next_ms: started_ms + WATER_STEP_MS,
            duration: ((goal * 100.0 + overhead) * DURATION_UNIT_MS as f32).round() as i64,
        })
    }

    fn take_water_source(&mut self, actor: i16, object: ObjectRef) -> Result<Water, &'static str> {
        if !self.medical_range(actor, actor)
            || !self.house_interaction_allowed(actor, object.x, object.y)
        {
            return Err("water source is not accessible");
        }
        self.wash_water_source(actor, object)
            .ok_or("water source is out of reach")
    }

    fn water_identity(&self, object: ObjectRef, water: &Water) -> Option<Source> {
        if let Water::Ground { item, .. } = water {
            return Some(Source::Ground(item.id()));
        }
        let at = (object.x, object.y, i32::from(object.z));
        let index = usize::try_from(object.index).ok()?;
        let site = self.site(at)?;
        if let Some(&sprite) = site.sprites.get(index) {
            return Some(Source::Authored {
                index: site.legacy_object_index(index),
                sprite,
            });
        }
        self.dynamic_object(at, i32::from(object.index))
            .map(|(_, row)| Source::Built(row.id))
    }

    fn fill_vessel(
        &mut self,
        actor: i16,
        reference: &ItemRef,
    ) -> Result<(ItemRecord, FluidContainer), &'static str> {
        let item = self
            .own_inventory_item(actor, &reference.container, reference.id)
            .ok_or("water vessel is no longer owned")?;
        let fluid = self
            .inventory_fluid(&item)
            .ok_or("item has no fluid container")?;
        Ok((item, fluid))
    }

    pub(in crate::game) fn fill_room(&self, actor: i16, item: i32, fluid: &FluidContainer) -> f32 {
        let Some((_, _, weight)) = self.player_carry_sample(actor) else {
            return 0.0;
        };
        let Some(capacity) = self.inventory.player_inventory_capacity(actor) else {
            return 0.0;
        };
        let hand = self
            .hands
            .get(&actor)
            .is_some_and(|&(main, other)| main == item || other == item);
        let worn = self
            .worn_garments
            .get(&actor)
            .is_some_and(|garments| garments.iter().any(|garment| garment.item_id == item));
        let factor = if hand || worn {
            self.health_rules.equipped_carry_multiplier
        } else {
            1.0
        };
        // ItemContainer.getFreeCapacity rounds the inventory weight to hundredths.
        let rounded_weight = (weight * 100.0).round() / 100.0;
        (fluid.capacity() - fluid.amount())
            .min((capacity as f32 - rounded_weight) / factor)
            .max(0.0)
    }

    fn water_sample(
        &self,
        object: ObjectRef,
        water: &Water,
        amount: f32,
    ) -> Option<FluidContainer> {
        if amount <= 0.0 {
            return None;
        }
        let at = (object.x, object.y, i32::from(object.z));
        let kind = match water {
            Water::Dry => return None,
            Water::Ground { fluid, .. } => return fluid.sample_water(amount),
            Water::Collector(collector) => {
                let direct = self.collector_at(at, object.index as usize).is_some();
                if direct {
                    return self
                        .collector_fluid(collector.at, collector.id)?
                        .sample_water(amount);
                }
                "Water"
            }
            Water::Reserve { .. } => "Water",
            Water::Infinite => {
                let sprite = match self.water_identity(object, water)? {
                    Source::Authored { sprite, .. } => sprite,
                    Source::Built(_) => self.dynamic_object(at, i32::from(object.index))?.1.sprite,
                    Source::Ground(_) => return None,
                };
                let tiles = self.map.as_ref()?.tiles();
                let (name, _) = tiles.name_of(sprite)?;
                if tiles.water_source(sprite)?.piped
                    || matches!(
                        name.as_str(),
                        "camping_01_16"
                            | "camping_01_64"
                            | "camping_01_65"
                            | "camping_01_66"
                            | "camping_01_67"
                    )
                {
                    "Water"
                } else {
                    "TaintedWater"
                }
            }
        };
        FluidContainer::filled(amount, "", kind, amount)
    }

    pub(in crate::game) fn tick_take_water(&mut self, now: u64) {
        let mut index = 0;
        while index < self.timed.len() {
            let action = &self.timed[index];
            let Effect::TakeWater(job) = &action.effect else {
                index += 1;
                continue;
            };
            if now < job.next_ms || now >= action.due_ms {
                index += 1;
                continue;
            }
            let actor = action.online_id;
            let job = job.clone();
            let progress = now.saturating_sub(job.started_ms) as f32 / job.duration.max(1) as f32;
            match self.advance_take_water(actor, &job, progress.min(1.0)) {
                Ok(transferred) => {
                    let Effect::TakeWater(job) = &mut self.timed[index].effect else {
                        unreachable!()
                    };
                    job.transferred = transferred;
                    job.next_ms = now + WATER_STEP_MS;
                    index += 1;
                }
                Err(error) => {
                    let action = self.timed.remove(index);
                    eprintln!("m6: take-water action {} stopped: {error:?}", action.id);
                    self.push(
                        Target::Player(actor),
                        PacketType::NetTimedAction,
                        NetTimedAction::reject(action.id, actor).encode(),
                    );
                }
            }
        }
    }

    pub(in crate::game) fn advance_take_water(
        &mut self,
        actor: i16,
        job: &Job,
        progress: f32,
    ) -> Result<f32, Reject> {
        let water = self.take_water_source(actor, job.object).map_err(refused)?;
        if matches!(water, Water::Dry) {
            return Ok(job.transferred);
        }
        if self.water_identity(job.object, &water) != Some(job.source) {
            return Err(refused("water source was replaced"));
        }
        let wanted = (job.goal * progress - job.transferred).min(water.amount());
        if wanted <= 0.000001 {
            return Ok(job.transferred);
        }
        if let Some((reference, registry)) = &job.item {
            let (item, mut fluid) = self.fill_vessel(actor, reference).map_err(refused)?;
            if item.registry_id() != *registry {
                return Err(refused("water vessel was replaced"));
            }
            let amount = wanted.min(self.fill_room(actor, item.id(), &fluid));
            let Some(sample) = self.water_sample(job.object, &water, amount) else {
                return Ok(job.transferred);
            };
            fluid
                .add_water_sample(&sample)
                .ok_or_else(|| refused("vessel cannot accept this water"))?;
            let next = fluid
                .write_item(&item)
                .ok_or_else(|| refused("could not update vessel"))?;
            let script = &self
                .inventory
                .catalog()
                .info(*registry)
                .ok_or_else(|| refused("unknown water vessel"))?
                .script;
            let (packet, update) =
                consumption::fluid_item_update(actor, &reference.container, &next, script, &fluid);
            let change = self.prepare_water_change(job.object, water, amount)?;
            self.commit_water_change(
                job.object,
                change,
                vec![consumption::edited(reference.clone(), next)],
                Vec::new(),
            )?;
            self.push(Target::Player(actor), packet, update);
            self.sync_carry_change(actor);
            return Ok(job.transferred + amount);
        }
        let mut body = self.bodies[&actor].clone();
        let amount = wanted.min(body.condition.stats[THIRST] * 2.0);
        let Some(sample) = self.water_sample(job.object, &water, amount) else {
            return Ok(job.transferred);
        };
        let mut poison = 0.0;
        let thirst_change = sample
            .ingredients()
            .map(|(name, volume)| {
                if name == Some("TaintedWater") {
                    poison = consumption::tainted_water_poison(&body.condition, volume);
                }
                let rate = name
                    .and_then(|name| self.inventory.catalog().fluid_properties(name))
                    .map_or(-0.5, |properties| properties.food.thirst_change / 100.0);
                rate * volume
            })
            .sum::<f32>();
        body.condition.stats[THIRST] =
            (body.condition.stats[THIRST] + thirst_change).clamp(0.0, 1.0);
        body.condition.stats[POISON] = (body.condition.stats[POISON] + poison).min(100.0);
        let change = self.prepare_water_change(job.object, water, amount)?;
        let writes = self.profile_write(actor, &body).into_iter().collect();
        self.commit_water_change(job.object, change, Vec::new(), writes)?;
        let mut update = actor.to_be_bytes().to_vec();
        update.extend((1i32 << THIRST).to_be_bytes());
        update.extend(body.condition.stats[THIRST].to_be_bytes());
        self.bodies.insert(actor, body);
        self.push(Target::Player(actor), PacketType::SyncPlayerStats, update);
        Ok(job.transferred + amount)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::topology::{CollectorState, Form, Object};
    use nec_game::{build_content::Collector, fixtures::store_with_failure_injection, GameData};
    use nec_persist::{Key, MemoryStore, StoreWrite};
    use nec_proto::inventory::ContainerId;
    use nec_proto::services::put_utf;
    use std::path::Path;

    fn request(actor: i16, object: ObjectRef, bottle: Option<i32>) -> TimedRequest {
        let mut args = 3i32.to_be_bytes().to_vec();
        let name = |key: &str| {
            let mut bytes = vec![1];
            put_utf(&mut bytes, key);
            bytes
        };
        args.extend(name("character"));
        args.push(8);
        args.extend(actor.to_be_bytes());
        args.push(0);
        args.extend(name("item"));
        if let Some(id) = bottle {
            args.push(6);
            args.extend((ContainerId::PlayerInventory { player: actor }).encode());
            args.extend(id.to_be_bytes());
        } else {
            args.push(27);
        }
        args.extend(name("waterObject"));
        args.extend([7, 1]);
        args.extend(object.index.to_be_bytes());
        args.extend(object.x.to_be_bytes());
        args.extend(object.y.to_be_bytes());
        args.push(object.z as u8);
        TimedRequest {
            kind: "ISTakeWaterAction".into(),
            name: String::new(),
            object: Some(object),
            equip: None,
            wear_item: None,
            lock: None,
            health: None,
            arguments: args,
        }
    }

    #[test]
    fn derelict_sink_has_neither_mains_nor_reserve_water() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 8));
        game.set_world(data.world.clone());
        let sink = ObjectRef { x: 2921, y: 9105, z: 0, index: 2 };
        let sprite = data.world.tiles().sprite_id("fixtures_sinks_01_15").unwrap();
        assert_eq!(game.site((sink.x, sink.y, 0)).unwrap().sprites[2], sprite);
        assert!(data.world.tiles().water_source(sprite).unwrap().amount > 0.0);
        for shut in [30, 0] {
            game.sandbox.water_shut = shut;
            assert!(matches!(game.fixture_water_source(sink), Some(Water::Dry)));
        }
    }

    #[test]
    fn generated_pumps_supply_clean_water_after_the_shutoff() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 8));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.sandbox.water_shut = 0;
        game.positions.insert(1, (10213.5, 6795.5, 0.));
        game.update_loaded_server_cells();
        for n in 64..=67 {
            let at = (10213 + n - 64, 6794, 0);
            let mut scene = crate::game::outdoor::Outdoor::default();
            scene.prop(&game, at, &format!("camping_01_{n}"));
            scene.publish(&mut game, &format!("story:zone:test:pump{n}"), vec![]).unwrap();
            let index = game.site(at).unwrap().dynamic_index(0) as i16;
            let object = ObjectRef { index, x: at.0, y: at.1, z: 0 };
            assert!(matches!(game.fixture_water_source(object), Some(Water::Infinite)), "{n}");
            let sample = game.water_sample(object, &Water::Infinite, 1.0).unwrap();
            assert_eq!(sample.ingredients().collect::<Vec<_>>(), vec![(Some("Water"), 1.0)]);
        }
    }

    #[test]
    fn authored_stock_well_fills_a_pot_without_depleting_the_source() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 8));
        game.set_world(data.world.clone());
        let object = ObjectRef { x: 8568, y: 8807, z: 0, index: 1 };
        let well = data.world.tiles().sprite_id("camping_01_16").unwrap();
        assert_eq!(game.site((object.x, object.y, 0)).unwrap().sprites[1], well);
        game.prepare_character(1, "well-user", 0, &[], &[], &[]).unwrap();
        game.positions.insert(1, (8569.5, 8807.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let pot_id = 74;
        let registry = game.inventory.catalog().lookup("Base.Pot").unwrap();
        let pot = game.inventory.build_item(registry, pot_id).unwrap();
        game.inventory.insert_item(&root, pot).unwrap();

        assert!(matches!(game.fixture_water_source(object), Some(Water::Infinite)));
        let fill = game.prepare_take_water(1, &request(1, object, Some(pot_id))).unwrap();
        assert_eq!(fill.goal, 1.5);
        assert_eq!(game.advance_take_water(1, &fill, 1.0).unwrap(), 1.5);
        let pot = game.own_inventory_item(1, &root, pot_id).unwrap();
        let fluid = game.inventory_fluid(&pot).unwrap();
        assert_eq!(fluid.ingredients().collect::<Vec<_>>(), vec![(Some("Water"), 1.5)]);
        assert!(matches!(game.fixture_water_source(object), Some(Water::Infinite)));
    }

    #[test]
    fn sink_fill_uses_rounded_root_capacity_and_equipped_weight() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 8));
        game.set_world(data.world.clone());
        let (x, y) = (10740, 9456);
        let sprite = data
            .world
            .tiles()
            .sprite_id("fixtures_bathroom_01_26")
            .unwrap();
        let site = game.site((x, y, 0)).unwrap();
        let index = site.sprites.iter().position(|&id| id == sprite).unwrap() as i16;
        let object = ObjectRef { x, y, z: 0, index };
        game.prepare_character(1, "sink-user", 0, &[], &[], &[])
            .unwrap();
        game.positions
            .insert(1, (x as f32 + 1.5, y as f32 + 0.5, 0.0));

        let build = |name, id| {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            game.inventory.build_item(registry, id).unwrap()
        };
        let pot = build("Base.Pot", 74);
        let log = build("Base.Log", 75);
        let second_log = build("Base.Log", 76);
        let mut root = game.inventory.player_inventory(1).unwrap();
        assert_eq!(root.capacity, 50);
        root.items = vec![pot.clone(), log.clone(), second_log];
        game.inventory.set_player_inventory(1, root.clone()).unwrap();

        let (moodle_limit, _, weight) = game.player_carry_sample(1).unwrap();
        assert!(weight > moodle_limit as f32);
        let request = request(1, object, Some(pot.id()));
        let fill = game.prepare_take_water(1, &request).unwrap();
        assert_eq!(fill.goal, 1.5);
        assert_eq!(game.advance_take_water(1, &fill, 1.0).unwrap(), 1.5);

        root.capacity = 30;
        root.items = vec![pot.clone(), log.with_custom_weight(28.744).unwrap()];
        game.inventory.set_player_inventory(1, root.clone()).unwrap();
        let fill = game.prepare_take_water(1, &request).unwrap();
        assert_eq!(fill.goal, 30.0_f32 - 29.74_f32);
        assert_eq!(game.advance_take_water(1, &fill, 1.0).unwrap(), fill.goal);

        root.items[1] = log.with_custom_weight(28.996).unwrap();
        game.inventory.set_player_inventory(1, root.clone()).unwrap();
        assert_eq!(
            game.prepare_take_water(1, &request).unwrap_err(),
            "no room for the water"
        );

        root.items[1] = log.with_custom_weight(29.55).unwrap();
        game.inventory.set_player_inventory(1, root).unwrap();
        game.hands.insert(1, (pot.id(), -1));
        let fill = game.prepare_take_water(1, &request).unwrap();
        assert_eq!(
            fill.goal,
            (30.0_f32 - 29.85_f32) / game.health_rules.equipped_carry_multiplier
        );
    }

    #[test]
    fn filling_and_drinking_share_the_collector_and_commit_each_step_atomically() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load_default(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 8));
        game.set_world(data.world.clone());
        let (x, y) = (10740, 9456);
        let tiles = data.world.tiles();
        let sprite = tiles.sprite_id("fixtures_bathroom_01_26").unwrap();
        let site = game.site((x, y, 0)).unwrap();
        let index = site.sprites.iter().position(|&id| id == sprite).unwrap() as i16;
        let object = ObjectRef { x, y, z: 0, index };
        let mut collector = CollectorState::new(Collector {
            capacity: 400.0,
            rain_factor: 0.4,
        });
        collector.water = 1.25;
        collector.tainted = true;
        game.commit_topology(
            (x, y, 1),
            vec![Object {
                id: 1,
                name: "RainCollector".into(),
                sprite: tiles.sprite_id("carpentry_02_54").unwrap(),
                health: 100,
                max_health: 100,
                form: Form::RainCollector(collector),
            }],
            &[],
            vec![StoreWrite::put(
                Key::Meta(format!("m6:plumbing:{x}:{y}:0:{index}:{sprite}")),
                vec![1],
            )],
        )
        .unwrap();
        for (actor, user) in [(1, "owner"), (2, "drinker")] {
            game.prepare_character(actor, user, 0, &[], &[], &[])
                .unwrap();
            game.positions
                .insert(actor, (x as f32 + 1.5, y as f32 + 0.5, 0.0));
        }
        game.bodies.get_mut(&2).unwrap().condition.stats[THIRST] = 0.5;
        let registry = game.inventory.catalog().lookup("Base.WaterBottle").unwrap();
        let record = game.inventory.build_item(registry, 74).unwrap();
        let record = FluidContainer::filled(1.0, "", "Water", 0.0)
            .unwrap()
            .write_item(&record)
            .unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        game.inventory.insert_item(&root, record).unwrap();

        let mut fill = game
            .prepare_take_water(1, &request(1, object, Some(74)))
            .unwrap();
        let drink = game
            .prepare_take_water(2, &request(2, object, None))
            .unwrap();
        assert_eq!((fill.duration, drink.duration), (2600, 2300));
        fail_next();
        assert!(game.advance_take_water(1, &fill, 0.5).is_err());
        assert_eq!(game.plumbed_collector(object).unwrap().water, 1.25);
        let unchanged = game.own_inventory_item(1, &root, 74).unwrap();
        assert_eq!(game.inventory_fluid(&unchanged).unwrap().amount(), 0.0);
        fill.transferred = game.advance_take_water(1, &fill, 0.5).unwrap();
        assert_eq!(fill.transferred, 0.5);
        let bottle = game.own_inventory_item(1, &root, 74).unwrap();
        let fluid = game.inventory_fluid(&bottle).unwrap();
        assert_eq!(
            fluid.ingredients().collect::<Vec<_>>(),
            [(Some("Water"), 0.5)]
        );
        assert_eq!(game.advance_take_water(2, &drink, 1.0).unwrap(), 0.75);
        assert_eq!(game.bodies[&2].condition.stats[THIRST], 0.125);
        assert_eq!(game.bodies[&2].condition.stats[POISON], 0.0);
        assert!(game.plumbed_collector(object).is_none());
        assert_eq!(game.advance_take_water(1, &fill, 1.0).unwrap(), 0.5);
    }
}
