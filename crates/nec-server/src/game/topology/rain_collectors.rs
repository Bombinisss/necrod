use super::{At, Form, Game, HashMap, ItemRecord, Object};
use nec_game::build_content::Collector;
use nec_proto::fluid::FluidContainer;
use nec_proto::inventory::SyncIsoObject;
use nec_proto::map_object::ObjectBody;
use nec_proto::services::{put_i16, put_i32, put_utf};
use nec_proto::PacketType;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CollectorState {
    capacity: f32,
    rain_factor: f32,
    pub(crate) water: f32,
    pub(in crate::game) tainted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contents: Option<Vec<u8>>,
}

impl CollectorState {
    pub(in crate::game) fn new(spec: Collector) -> Self {
        Self {
            capacity: spec.capacity,
            rain_factor: spec.rain_factor,
            water: 0.0,
            tainted: false,
            contents: None,
        }
    }

    pub(in crate::game) fn fluid(&self) -> FluidContainer {
        self.contents
            .as_deref()
            .and_then(FluidContainer::from_encoded)
            .unwrap_or_else(|| {
                FluidContainer::rain_collector(
                    self.capacity,
                    self.water,
                    self.tainted,
                    self.rain_factor,
                )
                .expect("a rain collector has a validated capacity")
            })
    }

    pub(in crate::game) fn set_fluid(&mut self, fluid: &FluidContainer) {
        self.water = fluid.amount();
        self.tainted = fluid
            .ingredients()
            .any(|(name, amount)| name == Some("TaintedWater") && amount > 0.0);
        self.contents = Some(fluid.encode());
    }

    pub(in crate::game) fn set_amphora_rain_factor(&mut self, factor: f32) {
        let fluid = self.fluid().with_collector_settings("Amphora", factor);
        self.rain_factor = factor;
        self.set_fluid(&fluid);
    }

    pub(super) fn body(&self, object: &Object) -> ObjectBody {
        vessel_body(object, Some(&self.fluid()))
    }
}

pub(super) fn vessel_body(object: &Object, fluid: Option<&FluidContainer>) -> ObjectBody {
    // Authored dispensers are ordinary IsoObjects. Only the replacement
    // created by addWorkstationEntity is a special IsoThumpable. Neither
    // has a literal object name (the server uses the name internally).
    let dispenser = matches!(object.name.as_str(), "WaterDispenser" | "WaterDispenserNoBottle");
    let mut body = Vec::new();
    if !dispenser {
        body.push(8);
        put_utf(&mut body, &object.name);
    }
    put_i16(&mut body, if fluid.is_some() { 4096 } else { 0 });
    if let Some(fluid) = fluid {
        let fluid = fluid.encode();
        body.push(1);
        put_i32(&mut body, (2 + fluid.len()) as i32);
        put_i16(&mut body, 2); // FluidContainer component.
        body.extend(fluid);
    }
    if dispenser && object.id < 0 {
        return if fluid.is_some() {
            ObjectBody::Custom {
                class: nec_proto::map_object::CLASS_OBJECT,
                special: false,
                header: 0x40,
                body,
            }
        } else {
            ObjectBody::Plain
        };
    }
    let flags = 8_u64 | 16 | 32 | 131_072 | 8_388_608 | 16_777_216;
    body.extend(flags.to_be_bytes());
    put_i32(&mut body, object.max_health);
    put_i32(&mut body, object.health);
    put_i32(&mut body, object.sprite);
    ObjectBody::Custom {
        class: 18,
        special: true,
        header: if dispenser { 0x40 } else { 0x44 },
        body,
    }
}

fn accumulate_rain(
    fluid: &mut FluidContainer,
    factor: f32,
    precipitation: f32,
    simulation_seconds: f32,
) -> bool {
    let amount = 0.005 * precipitation * factor * simulation_seconds;
    let amount = amount.min(fluid.capacity());
    if amount <= 0.0 {
        return false;
    }
    if fluid.capacity() - fluid.amount() < amount {
        fluid
            .adjust_amount((fluid.capacity() - amount).max(0.0))
            .expect("valid collector amount");
    }
    // Stock's reported volume snaps near-full mixtures to capacity.
    // Use the actual free volume after adjusting to avoid baking the
    // adjustment's rounding error into each subsequent rain sample.
    let amount = amount.min((fluid.capacity() - fluid.amount()).max(0.0));
    if amount <= 0.0 {
        return false;
    }
    let mut rain = FluidContainer::filled(amount.max(1.0), "", "TaintedWater", amount)
        .expect("valid rain");
    if rain.transfer_mixture(fluid, amount).is_none() {
        return false;
    }
    true
}

impl CollectorState {
    fn collect(&mut self, precipitation: f32, simulation_seconds: f32) -> bool {
        let mut fluid = self.fluid();
        if !accumulate_rain(&mut fluid, self.rain_factor, precipitation, simulation_seconds) {
            return false;
        }
        self.set_fluid(&fluid);
        true
    }

    fn evaporate(&mut self, minutes: i64) -> bool {
        let mut fluid = self.fluid();
        let primary = fluid
            .ingredients()
            .fold(None, |best, candidate| match best {
                Some((_, amount)) if amount >= candidate.1 => best,
                _ => Some(candidate),
            });
        if !matches!(primary, Some((Some("Petrol"), _))) {
            return false;
        }
        let amount = (0.0001 * self.rain_factor * minutes as f32).min(fluid.amount());
        if amount <= 0.0 {
            return false;
        }
        fluid
            .adjust_amount((fluid.amount() - amount).max(0.0))
            .expect("valid evaporation");
        self.set_fluid(&fluid);
        true
    }
}

impl Game {
    pub(in crate::game) fn tick_rain_collectors(&mut self) {
        let minute = (self.world_age * 60.0).floor() as i64;
        let previous = self.topology.collector_sample_minute.unwrap_or(minute);
        // FluidContainerUpdateSystem samples every 2.4 simulation seconds.
        // Integrate intensity before batching updates for the one-second sync.
        let tick = (self.drying_clock / 2.4).floor() as i64;
        let last = self.topology.collector_tick;
        if tick == last && previous == minute && self.topology.collector_sample_minute.is_some() {
            return;
        }
        let precipitation = self.collector_precipitation();
        self.topology.collector_tick = tick;
        if self.topology.collector_sample_minute.is_none() || tick < last || minute < previous {
            self.topology.collector_sample_minute = Some(minute);
            self.topology.pending_rain_seconds = 0.0;
            return;
        }
        self.topology.pending_rain_seconds += (tick - last) as f64 * 2.4 * f64::from(precipitation);
        let elapsed_minutes = minute - previous;
        let rain_seconds = self.topology.pending_rain_seconds as f32;
        let sync_due = tick / 10 != last / 10 || precipitation == 0.0;
        if elapsed_minutes == 0 && (rain_seconds == 0.0 || !sync_due) {
            return;
        }
        let mut changes = Vec::new();
        let mut sync = Vec::new();
        {
            for (&at, objects) in &self.topology.squares {
                if !objects
                    .iter()
                    .any(|object| matches!(object.form, Form::RainCollector(_)))
                {
                    continue;
                }
                let Some(base) = self.site(at).map(|square| square.sprites.len()) else {
                    continue;
                };
                let exposed = rain_seconds > 0.0 && self.exposed_collector_square(at).is_some();
                let mut next = objects.clone();
                let count = sync.len();
                for (index, object) in next.iter_mut().enumerate() {
                    if let Form::RainCollector(collector) = &mut object.form {
                        let mut changed = elapsed_minutes > 0 && collector.evaporate(elapsed_minutes);
                        let rain = FluidContainer::filled(1.0, "", "TaintedWater", 1.0)
                            .expect("valid rain fluid");
                        if exposed && self.fluid_blend_allowed(&rain, &collector.fluid()) {
                            changed |= collector.collect(1.0, rain_seconds);
                        }
                        if changed {
                            sync.push((at, base + index, object.health, collector.clone()));
                        }
                    }
                }
                if sync.len() != count {
                    changes.push((at, next));
                }
            }
        }
        if !changes.is_empty() && self.commit_topologies(changes, &[], vec![]).is_err() {
            return;
        }
        if rain_seconds > 0.0 {
            self.fill_ground_vessels(1.0, rain_seconds);
        }
        self.topology.pending_rain_seconds = 0.0;
        self.topology.collector_sample_minute = Some(minute);
        for (at, index, health, collector) in sync {
            self.sync_rain_collector(at, index, health, collector);
        }
    }

    fn fill_ground_vessels(&mut self, precipitation: f32, seconds: f32) {
        let rain = FluidContainer::filled(1.0, "", "TaintedWater", 1.0).expect("valid rain");
        let dropped = std::mem::take(&mut self.topology.rain_at_drop);
        for at @ (x, y, z) in self.inventory.ground_rain_sites() {
            if self.exposed_collector_square(at).is_none() {
                continue;
            }
            let Some(base) = self.inventory.ground_objects(x, y, z) else { continue };
            let gates = self.inventory.gate_layout(at);
            let mut edits = Vec::new();
            let mut packets = Vec::new();
            for (pos, item) in self.inventory.loaded_floor_items(at).iter().enumerate() {
                let Some(mut fluid) = self.inventory_fluid(&item.record) else { continue };
                let factor = fluid.rain_factor();
                if factor <= 0.0 || !fluid.can_player_empty() || !self.fluid_blend_allowed(&rain, &fluid) {
                    continue;
                }
                let before = fluid.encode();
                let seconds = seconds - dropped.get(&(at, item.record.id())).copied().unwrap_or_default();
                if !accumulate_rain(&mut fluid, factor, precipitation, seconds) || before == fluid.encode() {
                    continue;
                }
                let panels = gates.iter().filter(|(_, _, _, ids)| !ids.contains(&item.record.id())).count();
                let Ok(index) = i8::try_from(base + pos + panels) else { continue };
                let object = nec_proto::timed_action::ObjectRef { x, y, z: z as i8, index: i16::from(index) };
                if let Ok((edit, packet)) = Self::ground_vessel_update(object, item, &fluid) {
                    edits.push(edit);
                    packets.push(packet);
                }
            }
            if !edits.is_empty() && self.inventory.apply_item_edits(&edits, Vec::new()).is_ok() {
                for packet in packets {
                    self.announce_m8_square(at, PacketType::SyncIsoObject, packet.encode());
                }
            }
        }
    }

    pub(in crate::game) fn start_ground_rain(&mut self, at: At, item: &ItemRecord) {
        let elapsed = self.topology.pending_rain_seconds as f32;
        if elapsed > 0.0 && self.inventory_fluid(item).is_some_and(|f| f.rain_factor() > 0.0) {
            self.topology.rain_at_drop.insert((at, item.id()), elapsed);
        }
    }

    // Prepare the unsynced fraction without touching the authoritative item.
    // The transfer applies it only if the actual source square and ID match.
    pub(in crate::game) fn pickup_rain(
        &self,
        entries: &[nec_proto::inventory::TransactionEntry],
    ) -> HashMap<([i32; 3], i32), FluidContainer> {
        use nec_proto::inventory::ContainerId;
        let mut updates = HashMap::new();
        let elapsed = self.topology.pending_rain_seconds as f32;
        if elapsed <= 0.0 {
            return updates;
        }
        let rain = FluidContainer::filled(1.0, "", "TaintedWater", 1.0).expect("valid rain");
        for entry in entries {
            let mut visit = |x, y, z: i8| {
                let at = (x, y, i32::from(z));
                let id = entry.item_id;
                let Some(item) = self.inventory.loaded_floor_items(at).iter().find(|i| i.record.id() == id) else {
                    return;
                };
                let Some(mut fluid) = self.inventory_fluid(&item.record) else { return };
                let factor = fluid.rain_factor();
                let start = self.topology.rain_at_drop.get(&(at, id)).copied().unwrap_or_default();
                if factor > 0.0 && fluid.can_player_empty() && self.exposed_collector_square(at).is_some()
                    && self.fluid_blend_allowed(&rain, &fluid)
                    && accumulate_rain(&mut fluid, factor, 1.0, elapsed - start)
                {
                    updates.insert(([x, y, at.2], id), fluid);
                }
            };
            match &entry.source {
                ContainerId::Floor { squares, z, .. } if !squares.is_empty() => {
                    for &(x, y) in squares {
                        visit(x, y, *z);
                    }
                }
                ContainerId::Floor { x, y, z, .. } | ContainerId::WorldObject { x, y, z, .. } => visit(*x, *y, *z),
                _ => {}
            }
        }
        updates
    }

    pub(in crate::game) fn exposed_collector_square(&self, (x, y, z): At) -> Option<usize> {
        let map = self.map.as_ref()?;
        let chunk = map.chunk(x.div_euclid(8), y.div_euclid(8))?;
        let local = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8);
        let mut base = None;
        for square in &chunk.squares {
            if (square.x, square.y) != local {
                continue;
            }
            if square.z == z && square.room.is_none() {
                base = Some(square.sprites.len());
            } else if square.z > z
                && square
                    .sprites
                    .iter()
                    .any(|&tile| map.tiles().blocks_rain(tile))
            {
                return None;
            }
        }
        base.filter(|_| !self.built_roof_above((x, y, z)))
    }

    pub(in crate::game) fn sync_rain_collector(
        &mut self,
        at: At,
        index: usize,
        health: i32,
        collector: CollectorState,
    ) {
        let Ok(index) = i8::try_from(index) else {
            return;
        };
        let mut body = vec![0, 0, 0, 0, 1]; // No reserve. Fluid component follows.
        body.extend(collector.fluid().encode());
        put_i32(&mut body, health);
        body.extend([0; 4]); // Open and lock flags.
        put_i32(&mut body, -1);
        put_i32(&mut body, health);
        put_i16(&mut body, -1);
        body.extend([0; 2]);
        let packet = SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_THUMPABLE,
            x: at.0,
            y: at.1,
            z: at.2,
            index,
            exist: 1,
            state: 0,
            body,
        };
        self.announce_m8_square(at, PacketType::SyncIsoObject, packet.encode());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::topology::BuildJob;
    use nec_persist::MemoryStore;
    use nec_proto::inventory::ContainerId;
    use std::path::Path;

    #[test]
    fn amphora_rain_settings_preserve_the_mixture_and_persist() {
        let mut collector = CollectorState::new(Collector {
            capacity: 300.0,
            rain_factor: 0.4,
        });
        collector.water = 10.0;
        assert!(collector.collect(1.0, 60.0));
        let before = collector.fluid();
        collector.set_amphora_rain_factor(0.0);
        let saved = serde_json::to_string(&collector).unwrap();
        let mut restored: CollectorState = serde_json::from_str(&saved).unwrap();
        assert!(!restored.collect(1.0, 60.0));
        let closed = restored.fluid();
        assert_eq!(before.ingredients().collect::<Vec<_>>(), closed.ingredients().collect::<Vec<_>>());
        assert_eq!(closed.encode(), before.clone().with_collector_settings("Amphora", 0.0).encode());
        restored.set_amphora_rain_factor(0.4);
        assert!(restored.collect(1.0, 60.0));
    }

    #[test]
    fn rain_replaces_some_existing_liquid_when_the_collector_is_full() {
        let mut collector = CollectorState::new(Collector {
            capacity: 1.0,
            rain_factor: 0.4,
        });
        collector.water = 1.0;
        assert!(collector.collect(1.0, 60.0));
        let fluid = collector.fluid();
        assert!((fluid.amount() - 1.0).abs() < 0.0001);
        let contents: Vec<_> = fluid.ingredients().collect();
        assert!(
            (contents
                .iter()
                .find(|(name, _)| *name == Some("Water"))
                .unwrap()
                .1
                - 0.88)
                .abs()
                < 0.0001
        );
        assert!(
            (contents
                .iter()
                .find(|(name, _)| *name == Some("TaintedWater"))
                .unwrap()
                .1
                - 0.12)
                .abs()
                < 0.0001
        );
    }

    #[test]
    fn full_collector_keeps_admitting_rain_across_repeated_samples() {
        let mut collector = CollectorState::new(Collector {
            capacity: 400.0,
            rain_factor: 0.4,
        });
        collector.water = 400.0;
        for _ in 0..20 {
            assert!(collector.collect(1.0, 90.0));
        }
        let fluid = collector.fluid();
        assert_eq!(fluid.reported_amount(), 400.0);
        let (_, rain) = fluid.ingredients().find(|&(name, _)| name == Some("TaintedWater")).unwrap();
        let expected = 400.0 * (1.0 - (1.0_f64 - 0.18 / 400.0).powi(20));
        assert!((f64::from(rain) - expected).abs() < 0.001);
    }

    #[test]
    fn petrol_evaporation_scales_with_elapsed_minutes_and_collector_factor() {
        let mut collector = CollectorState::new(Collector {
            capacity: 600.0,
            rain_factor: 0.25,
        });
        let mut contents = collector.fluid();
        let mut petrol = FluidContainer::filled(4.0, "", "Petrol", 3.25).unwrap();
        petrol.transfer_mixture(&mut contents, 3.25).unwrap();
        collector.set_fluid(&contents);
        assert!(collector.evaporate(24));
        assert!((collector.water - 3.2494).abs() < 0.00001);
        let json = serde_json::to_vec(&collector).unwrap();
        let mut restored: CollectorState = serde_json::from_slice(&json).unwrap();
        assert!(restored.evaporate(24));
        assert!((restored.water - 3.2488).abs() < 0.00001);
    }

    #[test]
    fn rain_between_drop_and_pickup_counts_only_ticks_on_the_ground() {
        use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        let desc = nec_proto::player::default_survivor_desc("Rain", "Test");
        game.prepare_character(1, "rain", 0, &[], &desc, &[]).unwrap();
        game.player_ready(1, (10760.5, 9426.5, 0.0));
        let owner = ContainerId::PlayerInventory { player: 1 };
        let floor = ContainerId::Floor { x: 10760, y: 9426, z: 0, squares: Vec::new() };
        let reg = game.inventory.catalog().lookup("Base.Pot").unwrap();
        let pot = game.inventory.build_item(reg, 201).unwrap();
        game.inventory.insert_item(&owner, pot).unwrap();
        let transfer = |game: &mut Game, id, source, destination| {
            let request = ItemTransaction {
                id, state: TransactionState::Request, player: 1,
                entries: vec![TransactionEntry { item_id: 201, source, destination }],
                extra: None, direction: None, offset: None, duration: None,
            };
            game.on_item_transaction("127.0.0.1:16262".parse().unwrap(), 1, &request.encode());
            game.tick_inventory_transfers(10_000 * id as u64);
        };
        game.world_age = 2.0;
        game.farm_weather_fixture(1.0, false, false);
        game.tick_rain_collectors();
        game.drying_clock = 7.2;
        game.tick_rain_collectors();
        transfer(&mut game, 1, owner.clone(), floor.clone());
        game.drying_clock = 12.0;
        game.tick_rain_collectors();
        transfer(&mut game, 2, floor.clone(), owner.clone());
        let pot = game.inventory.items_in(&owner).unwrap().into_iter().find(|i| i.id() == 201).unwrap();
        assert!((game.inventory_fluid(&pot).unwrap().amount() - 0.0192).abs() < 0.00001);
        game.drying_clock = 19.2;
        game.tick_rain_collectors();
        transfer(&mut game, 3, owner, floor.clone());
        game.drying_clock = 24.0;
        game.tick_rain_collectors();
        let pot = game.inventory.items_in(&floor).unwrap().remove(0);
        assert!((game.inventory_fluid(&pot).unwrap().amount() - 0.0384).abs() < 0.00001);
    }

    #[test]
    fn short_rain_and_snow_on_an_unobserved_pot_use_only_wet_ticks() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        let at = (10_760, 9_426, 0);
        let registry = game.inventory.catalog().lookup("Base.Pot").unwrap();
        let item = game.inventory.build_item(registry, 11).unwrap();
        game.inventory.drop_on_ground(at.0, at.1, at.2, item, (0.25, 0.75, 0.0)).unwrap();
        let sample = |game: &mut Game, seconds: f64, intensity, snow| {
            game.drying_clock = seconds;
            game.world_age = 2.0 + seconds / (60.0 * game.sandbox.minutes_per_day());
            game.farm_weather_fixture(intensity, snow, intensity == 0.0);
            game.tick_rain_collectors();
            let item = &game.inventory.floor_items_at(at)[0];
            game.inventory_fluid(&item.record).unwrap().amount()
        };
        assert_eq!(sample(&mut game, 0.0, 0.0, false), 0.0);
        assert!((sample(&mut game, 24.0, 1.0, false) - 0.096).abs() < 0.00001);
        sample(&mut game, 36.0, 0.5, true);
        assert!((sample(&mut game, 38.4, 0.0, false) - 0.108).abs() < 0.00001);
        assert!((sample(&mut game, 88.8, 0.0, false) - 0.108).abs() < 0.00001);
        assert!((sample(&mut game, 91.2, 1.0, false) - 0.1176).abs() < 0.00001);
    }

    #[test]
    fn loose_pot_and_mug_collect_at_script_rates_and_stop_at_capacity() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        let at = (10_760, 9_426, 0);
        for (id, name) in [(11, "Base.Pot"), (12, "Base.MugWhite")] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.drop_on_ground(at.0, at.1, at.2, item, (0.25, 0.75, 0.0)).unwrap();
        }
        let read = |game: &Game, id| {
            let items = game.inventory.floor_items_at(at);
            let item = items.iter().find(|it| it.record.id() == id).unwrap();
            assert_eq!(item.offset, (0.25, 0.75, 0.0));
            game.inventory_fluid(&item.record).unwrap()
        };
        game.fill_ground_vessels(0.0, 60.0);
        assert_eq!(read(&game, 11).amount(), 0.0);
        game.fill_ground_vessels(0.5, 60.0);
        let pot = read(&game, 11);
        assert_eq!(pot.ingredients().next().unwrap().0, Some("TaintedWater"));
        assert!((pot.amount() - 0.12).abs() < 0.00001);
        assert!((read(&game, 12).amount() - 0.03).abs() < 0.00001);
        game.fill_ground_vessels(1.0, 600.0);
        assert_eq!(read(&game, 11).amount(), 1.5);
        assert_eq!(read(&game, 12).amount(), read(&game, 12).capacity());
    }

    #[test]
    fn rain_does_not_mix_with_petrol_in_a_collector() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        let at = (10_760, 9_426, 0);
        assert!(game.exposed_collector_square(at).is_some());
        let mut collector = CollectorState::new(Collector {
            capacity: 400.0,
            rain_factor: 0.4,
        });
        collector.set_fluid(&FluidContainer::rain_collector(400.0, 0.0, false, 0.4).unwrap());
        let mut fluid = collector.fluid();
        let mut petrol = FluidContainer::filled(1.0, "", "Petrol", 1.0).unwrap();
        petrol.transfer_mixture(&mut fluid, 1.0).unwrap();
        collector.set_fluid(&fluid);
        game.commit_topology(
            at,
            vec![Object {
                id: 1,
                name: "RainCollector".into(),
                sprite: data.world.tiles().sprite_id("carpentry_02_122").unwrap(),
                health: 100,
                max_health: 100,
                form: Form::RainCollector(collector),
            }],
            &[],
            vec![],
        )
        .unwrap();
        game.world_age = 2.0;
        game.farm_weather_fixture(1.0, false, false);
        game.tick_rain_collectors();
        game.world_age += 0.5;
        game.tick_rain_collectors();
        let Form::RainCollector(collector) = &game.object_rows(at)[0].form else {
            panic!("missing collector")
        };
        let fluid = collector.fluid();
        let contents = fluid.ingredients().collect::<Vec<_>>();
        assert_eq!(contents.len(), 1);
        assert_eq!(contents[0].0, Some("Petrol"));
        assert!((contents[0].1 - 0.9988).abs() < 0.0001);
        game.farm_weather_fixture(0.0, false, true);
        game.world_age += 0.5;
        game.tick_rain_collectors();
        let Form::RainCollector(collector) = &game.object_rows(at)[0].form else {
            panic!("missing collector")
        };
        assert!((collector.water - 0.9976).abs() < 0.0001);
    }

    #[test]
    fn stock_rain_collector_build_keeps_the_tool_and_persists_rainwater() {
        let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 81));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        assert_eq!(
            game.topology.recipes["RainCollector_Tarp"]
                .collector
                .unwrap()
                .capacity,
            400.0
        );
        assert_eq!(
            game.topology.recipes["RainCollectorRound"]
                .collector
                .unwrap()
                .capacity,
            600.0
        );

        let at = (10_760, 9_426, 0);
        let base = game.exposed_collector_square(at).unwrap();
        game.prepare_character(1, "collector", 0, &[], &[], &[])
            .unwrap();
        game.positions
            .insert(1, (at.0 as f32 + 0.5, at.1 as f32 + 0.5, 0.0));
        game.bodies
            .get_mut(&1)
            .unwrap()
            .condition
            .other_skill_xp
            .insert("Woodwork".into(), 10_000.0);
        let root = ContainerId::PlayerInventory { player: 1 };
        for (name, count) in [
            ("Base.Hammer", 1),
            ("Base.Plank", 4),
            ("Base.Nails", 4),
            ("Base.Garbagebag", 4),
        ] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            for _ in 0..count {
                let id = game.inventory.allocate_container_id();
                let item = game.inventory.build_item(registry, id).unwrap();
                game.inventory.insert_item(&root, item).unwrap();
            }
        }
        let start = 2.0;
        game.world_age = start;
        game.farm_weather_fixture(1.0, false, false);
        game.tick_rain_collectors();
        let sprite = data.world.tiles().sprite_id("carpentry_02_54").unwrap();
        game.finish_build(&BuildJob {
            actor: 1,
            id: 1,
            at,
            recipe: "RainCollector".into(),
            north: false,
            sprite,
            open_sprite: None,
            due: 0,
            material_sources: vec![root.clone()],
            entity_recipe: false,
            land_trap: None,
        })
        .unwrap();
        assert_eq!(game.inventory.items_in(&root).unwrap().len(), 1);
        game.world_age = start + 0.5;
        game.drying_clock += 30.0 * game.sandbox.minutes_per_day();
        game.tick_rain_collectors();
        let [row] = game.object_rows(at) else {
            panic!("one collector")
        };
        let Form::RainCollector(ref collector) = row.form else {
            panic!("collector body")
        };
        assert_eq!(game.sandbox.minutes_per_day(), 90.0);
        assert!((collector.water - 5.4).abs() < 0.0001);
        assert!(collector.tainted);
        assert!(game.outbox.iter().any(|event| {
            event.kind == PacketType::SyncIsoObject && event.payload.get(12) == Some(&(base as u8))
        }));
        let saved = row.body(None);
        game.load_topology(Some(&media)).unwrap();
        assert_eq!(game.object_rows(at)[0].body(None), saved);
    }
}
