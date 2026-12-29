use super::super::plumbing::{CollectorDraw, CollectorSource};
use super::{consumption, refused, Game, ItemEdit, ItemRef, Job, ObjectRef, Reject, Target};
use nec_persist::{Key, StoreWrite};
use nec_proto::{inventory::ContainerId, item::ItemRecord, PacketType};

pub(in crate::game) enum Water {
    Dry,
    Infinite,
    Reserve {
        key: Key,
        available: f32,
    },
    Ground {
        source: ItemRef,
        item: ItemRecord,
        fluid: nec_proto::fluid::FluidContainer,
    },
    Collector(CollectorSource),
}

impl Water {
    pub(in crate::game) fn amount(&self) -> f32 {
        match self {
            Self::Dry => 0.0,
            Self::Infinite => f32::INFINITY,
            Self::Reserve { available, .. } => *available,
            Self::Ground { fluid, .. } => fluid.amount(),
            Self::Collector(source) => source.water,
        }
    }
}

#[derive(Default)]
pub(in crate::game) struct WaterChange {
    edit: Option<ItemEdit>,
    write: Option<StoreWrite>,
    update: Option<(PacketType, Vec<u8>)>,
    collector: Option<CollectorDraw>,
}

impl Game {
    pub(super) fn check_cleaning(&mut self, job: &Job) -> Result<(), &'static str> {
        let item = job
            .item
            .as_ref()
            .ok_or("cleaning requires a dirty bandage")?;
        if item.container
            != (ContainerId::PlayerInventory {
                player: job.patient,
            })
        {
            return Err("the dirty bandage must be in the main inventory");
        }
        let item_record = self
            .lookup_medical_item(item)
            .ok_or("the dirty bandage is missing")?;
        let result = self
            .inventory
            .catalog()
            .info(item_record.registry_id())
            .and_then(|info| info.script.item_after_cleaning.as_deref())
            .ok_or("this item has no cleaning recipe")?;
        let recipe = job.recipe.as_deref().ok_or("missing cleaning recipe")?;
        let recipe = recipe.rsplit('.').next().unwrap_or_default();
        let expected = match result {
            "Base.Bandage" => "Clean Bandage",
            "Base.DenimStrips" => "Clean Denim Strips",
            "Base.LeatherStrips" => "Clean Leather Strips",
            "Base.RippedSheets" => "Clean Rag",
            _ => return Err("unsupported cleaning recipe"),
        };
        if recipe != expected && recipe != "CleanBandage" {
            return Err("the recipe does not match the dirty bandage");
        }
        let object = job.water.ok_or("missing water source")?;
        self.available_water(job.patient, object)
            .ok_or("no reachable water source")?;
        Ok(())
    }

    pub(super) fn finish_cleaning(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        let (reference, info) = self.treatment_item(&job)?;
        let result = info
            .script
            .item_after_cleaning
            .ok_or_else(|| refused("no clean bandage type"))?;
        let object = job.water.ok_or_else(|| refused("no water source"))?;
        let water = self
            .available_water(actor, object)
            .ok_or_else(|| refused("no reachable water source"))?;
        let new = self
            .give_medical_item(actor, &result)?
            .insert
            .expect("new clean bandage");
        let edits = vec![consumption::edited(reference, new)];
        let hands = self.hands_after_edits(actor, &edits);
        let writes: Vec<_> = self
            .profile_write_with_hands(actor, &self.bodies[&actor], hands)
            .into_iter()
            .collect();
        let water = self.prepare_water_change(object, water, 1.0)?;
        self.commit_water_change(object, water, edits.clone(), writes)?;
        self.send_medical_edits(actor, edits);
        self.publish_edited_hands(actor, hands);
        Ok(())
    }

    pub(in crate::game) fn prepare_water_change(
        &self,
        object: ObjectRef,
        water: Water,
        amount: f32,
    ) -> Result<WaterChange, Reject> {
        let mut change = WaterChange::default();
        if amount <= 0.0 {
            return Ok(change);
        }
        match water {
            Water::Dry | Water::Infinite => {}
            Water::Collector(source) => {
                change.collector = Some(CollectorDraw {
                    at: source.at,
                    id: source.id,
                    water: amount,
                });
            }
            Water::Reserve { key, available } => {
                let amount = (available - amount).max(0.0);
                let mut record = b"WATR".to_vec();
                record.extend(amount.to_be_bytes());
                change.write = Some(StoreWrite::put(key, record));
                change.update = Some((PacketType::ObjectModData, water_mod_data(object, amount)));
            }
            Water::Ground {
                source,
                item,
                mut fluid,
            } => {
                fluid
                    .consume(fluid.amount().min(amount))
                    .ok_or_else(|| refused("water source is empty"))?;
                let next = fluid
                    .write_item(&item)
                    .ok_or_else(|| refused("could not update source fluid"))?;
                let info = self
                    .inventory
                    .catalog()
                    .info(next.registry_id())
                    .ok_or_else(|| refused("unknown water source item"))?;
                change.update = Some((
                    PacketType::ItemStats,
                    consumption::item_stats(
                        &source.container,
                        &next,
                        &info.script,
                    ),
                ));
                change.edit = Some(ItemEdit {
                    container: source.container,
                    remove: Some(source.id),
                    insert: Some(next),
                });
            }
        }
        Ok(change)
    }

    pub(in crate::game) fn commit_water_change(
        &mut self,
        object: ObjectRef,
        change: WaterChange,
        mut edits: Vec<ItemEdit>,
        mut writes: Vec<StoreWrite>,
    ) -> Result<(), Reject> {
        edits.extend(change.edit);
        writes.extend(change.write);
        if let Some(draw) = change.collector {
            self.commit_collector_draw(draw, &edits, writes)?;
        } else {
            self.inventory.apply_item_edits(&edits, writes)?;
        }
        if let Some((packet, payload)) = change.update {
            self.push_water_change(object, packet, payload);
        }
        Ok(())
    }

    pub(super) fn available_water(&mut self, actor: i16, target: ObjectRef) -> Option<Water> {
        self.wash_water_source(actor, target)
            .filter(|water| water.amount() > 0.0)
    }

    pub(super) fn wash_water_source(&mut self, actor: i16, target: ObjectRef) -> Option<Water> {
        let &(x, y, z) = self.positions.get(&actor)?;
        if (x - target.x as f32 - 0.5).abs() > 2.0
            || (y - target.y as f32 - 0.5).abs() > 2.0
            || z.floor() != f32::from(target.z)
        {
            return None;
        }
        self.fixture_water_source(target)
    }

    pub(in crate::game) fn fixture_water_source(&mut self, target: ObjectRef) -> Option<Water> {
        let index = usize::try_from(target.index).ok()?;
        let chunk = (target.x.div_euclid(8), target.y.div_euclid(8));
        let local = (
            target.x.rem_euclid(8) as u8,
            target.y.rem_euclid(8) as u8,
            i32::from(target.z),
        );
        let terrain = self.map.as_ref()?.chunk(chunk.0, chunk.1)?;
        let square = terrain
            .squares
            .iter()
            .find(|sq| (sq.x, sq.y, sq.z) == local);
        let base = square.map_or(0, |sq| sq.sprites.len());
        if index < base {
            let at = (target.x, target.y, i32::from(target.z));
            if let Some(source) = self.collector_at(at, index) {
                return Some(if self.collector_fluid(at, source.id).is_some_and(|fluid| fluid.water_source()) {
                    Water::Collector(source)
                } else {
                    Water::Dry
                });
            }
            let square = square?;
            let sprite = square.sprites[index];
            let source = self.map.as_ref()?.tiles().water_source(sprite)?;
            if source.piped && self.fixture_plumbed(target, sprite) {
                return Some(
                    self.plumbed_collector(target)
                        .filter(|source| {
                            self.collector_fluid(source.at, source.id)
                                .is_some_and(|fluid| fluid.water_source())
                        })
                        .map_or(Water::Dry, Water::Collector),
                );
            }
            // IsoObject.isWaterInfinite compares the unshifted GameTime world-age
            // days with WaterShutModifier. Piped metadata alone cannot prove a room.
            let starting_days =
                f64::from(self.sandbox.time_since_apocalypse.saturating_sub(1)) * 30.0;
            let age_days = starting_days + self.world_age / 24.0;
            if source.infinite {
                return Some(Water::Infinite);
            }
            // IsoObject.getReserveWaterAmount checks isNoWater before saved or tile amounts.
            if square.room.as_ref().is_some_and(|room| room.to_ascii_lowercase().contains("derelict"))
                || self.mains_water_excluded(target.x, target.y)
            {
                return Some(Water::Dry);
            }
            if source.piped && square.room.is_some() && age_days < f64::from(self.sandbox.water_shut)
            {
                return Some(Water::Infinite);
            }
            let key = Key::ObjectState {
                wx: chunk.0,
                wy: chunk.1,
                xyz: i16::from(local.0) + i16::from(local.1) * 8 + i16::from(target.z) * 64,
                object: target.index,
            };
            let available = self
                .inventory
                .store()
                .get(&key)
                .as_deref()
                .and_then(saved_water_amount)
                .unwrap_or(source.amount);
            return Some(Water::Reserve { key, available });
        }
        let at = (target.x, target.y, i32::from(target.z));
        if let Some((_, object)) = self.dynamic_object(at, i32::from(target.index)) {
            use super::super::topology::Form;
            // RZSWaterPump adds a normal IsoObject after the authored map objects.
            let tiles = self.map.as_ref()?.tiles();
            if object.name == "Trash"
                && matches!(tiles.sheet_of(object.sprite), Some(("camping_01", 64..=67)))
                && tiles.water_source(object.sprite).is_some_and(|source| source.infinite)
            {
                return Some(Water::Infinite);
            }
            let connected = match object.form {
                Form::MovedPipedFixture { connected, .. } => Some(connected),
                Form::MovedLaundry {
                    kind, connected, ..
                } => kind.plumbing(connected),
                _ => None,
            };
            if let Some(connected) = connected {
                let collector = connected
                    .then(|| self.plumbed_collector(target))
                    .flatten()
                    .filter(|source| {
                        self.collector_fluid(source.at, source.id)
                            .is_some_and(|fluid| fluid.water_source())
                    });
                return Some(collector.map_or(Water::Dry, Water::Collector));
            }
        }
        if let Some(collector) = self.collector_at(at, index) {
            return Some(
                if self
                    .collector_fluid(collector.at, collector.id)
                    .is_some_and(|fluid| fluid.water_source())
                {
                    Water::Collector(collector)
                } else {
                    Water::Dry
                },
            );
        }
        let floor_index = index.checked_sub(base + self.object_rows(at).len())?;
        let floor = self.inventory.floor_items_in_chunk(chunk.0, chunk.1);
        let item = floor
            .into_iter()
            .find(|(at, _)| *at == local)?
            .1
            .get(floor_index)?
            .record
            .clone();
        let script = &self.inventory.catalog().info(item.registry_id())?.script;
        let fluid = consumption::item_fluid(&item, script)?;
        if fluid.amount() == 0.0 {
            return Some(Water::Dry);
        }
        if !fluid.water_source() {
            return None;
        }
        let source = ItemRef {
            container: ContainerId::WorldObject {
                x: target.x,
                y: target.y,
                z: target.z,
                world_item_id: item.id(),
            },
            id: item.id(),
        };
        Some(Water::Ground {
            source,
            item,
            fluid,
        })
    }

    pub(super) fn push_water_change(
        &mut self,
        object: ObjectRef,
        packet: PacketType,
        bytes: Vec<u8>,
    ) {
        let recipients: Vec<_> = self
            .zombie_connections()
            .into_iter()
            .filter(|connection| connection.in_range_of(object.x as f32, object.y as f32))
            .map(|connection| connection.id)
            .collect();
        for receiver in recipients {
            self.push(Target::Player(receiver), packet, bytes.clone());
        }
    }
}

fn saved_water_amount(bytes: &[u8]) -> Option<f32> {
    let amount = bytes.strip_prefix(b"WATR")?;
    Some(f32::from_be_bytes(amount.try_into().ok()?))
}

fn water_mod_data(object: ObjectRef, amount: f32) -> Vec<u8> {
    let mut bytes = vec![1];
    bytes.extend(object.index.to_be_bytes());
    bytes.extend(object.x.to_be_bytes());
    bytes.extend(object.y.to_be_bytes());
    bytes.extend([object.z as u8, 1]); // z and hasData
    nec_proto::map_object::write_water_amount(&mut bytes, f64::from(amount));
    bytes
}
