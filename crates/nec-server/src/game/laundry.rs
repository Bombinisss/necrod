use super::{
    topology::{Form, Object},
    Game, ObjectRef, Reject,
};
use nec_game::{
    body_damage::coverage,
    inventory::{ItemEdit, DEFAULT_CAPACITY},
    scripts::ItemScript,
};
use nec_persist::{Key, StoreWrite};
use nec_proto::inventory::{encode_add_items, encode_remove_items, ContainerId};
use nec_proto::item::{ItemContainerData, ItemRecord};
use nec_proto::map_object::{LaundryKind, LaundrySave, ObjectBody};
use nec_proto::timed_action::{self, Argument, TimedRequest};
use nec_proto::PacketType;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

mod floor;

const PREFIX: &str = "m6:laundry_appliance:";
const CYCLE_MINUTES: u32 = 90;
type At = (i32, i32, i32);
// Authored records retain their saved (square, index, sprite) layout. Built
// appliances use -1 in the index slot and their durable object ID in the last slot.
pub(super) type Machine = (At, i16, i32);
const MOVED: i16 = -1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct State {
    wash: Option<Cycle>,
    dry: Option<Cycle>,
    dryer_mode: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Cycle {
    start: f32,
    last_update: f32,
}

pub(super) type Machines = HashMap<Machine, State>;

enum CycleUpdate {
    Fields(Vec<u8>),
    Replace,
    Cooldown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Wash,
    Dry,
    ToggleCombo,
    Mode(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Job {
    object: ObjectRef,
    machine: Machine,
    operation: Operation,
}

impl Job {
    pub(super) fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISToggleClothingWasher"
                | "ISToggleClothingDryer"
                | "ISToggleComboWasherDryer"
                | "ISSetComboWasherDryerMode"
        )
    }
}

impl State {
    fn cycle(&mut self, dryer: bool) -> &mut Option<Cycle> {
        if dryer {
            &mut self.dry
        } else {
            &mut self.wash
        }
    }

    fn save(self) -> LaundrySave {
        LaundrySave {
            washing: self.wash.is_some(),
            drying: self.dry.is_some(),
            wash_last_update: self.wash.map_or(-1.0, |cycle| cycle.last_update),
            dryer_mode: self.dryer_mode,
        }
    }
}

pub(super) fn state_write(
    machine @ ((x, y, z), index, sprite): Machine,
    state: State,
) -> StoreWrite {
    let key = Key::Meta(format!("{PREFIX}{x}:{y}:{z}:{index}:{sprite}"));
    if state == State::default() {
        StoreWrite::delete(key)
    } else {
        StoreWrite::put(
            key,
            serde_json::to_vec(&(machine, state)).expect("laundry state serializes"),
        )
    }
}

// IsoStackedWasherDryer still skips super.addToWorld in 42.23.
pub(super) fn registers_generator(kind: LaundryKind) -> bool {
    !matches!(kind, LaundryKind::Stacked)
}

fn state_change(at: At, index: i16, change: u8, value: bool) -> Vec<u8> {
    let mut out = vec![0];
    for coord in [at.0, at.1, at.2] {
        out.extend((coord as f32).to_be_bytes());
    }
    out.extend(i32::from(index).to_be_bytes());
    out.extend([change, u8::from(value)]);
    out
}

const WASHER_STATE: u8 = 11;
const DRYER_STATE: u8 = 12;
const MODE: u8 = 13;

impl Game {
    pub(crate) fn load_laundry_appliances(&mut self) -> std::io::Result<()> {
        for (_, bytes) in self.inventory.store().meta_entries(PREFIX)? {
            let (machine, state) = serde_json::from_slice(&bytes)?;
            self.set_laundry_state(machine, state);
        }
        Ok(())
    }

    pub(super) fn laundry_kind(&self, sprite: i32) -> Option<LaundryKind> {
        let tiles = self.map.as_ref()?.tiles();
        match tiles
            .moveable_by_id(sprite)
            .and_then(|tile| tile.get("IsoType"))
        {
            Some("IsoCombinationWasherDryer") => return Some(LaundryKind::Combination),
            Some("IsoStackedWasherDryer") => return Some(LaundryKind::Stacked),
            _ => {}
        }
        match tiles.containers_of(sprite)?.primary.as_deref()? {
            "clothingdryer" => Some(LaundryKind::Dryer),
            "clothingwasher" => Some(LaundryKind::Washer),
            _ => None,
        }
    }

    pub(super) fn laundry_chunk_body(
        &self,
        at: (i32, i32, i32),
        index: usize,
        sprite: i32,
    ) -> Option<ObjectBody> {
        self.laundry_snapshot(at, index, sprite, None)
    }

    pub(super) fn laundry_snapshot(
        &self,
        at: (i32, i32, i32),
        index: usize,
        sprite: i32,
        saved: Option<&[ItemContainerData]>,
    ) -> Option<ObjectBody> {
        let kind = self.laundry_kind(sprite)?;
        let plumbed = self.plumbed_fixture_body(at, index, sprite).is_some();
        let capacity = self
            .map
            .as_ref()?
            .tiles()
            .containers_of(sprite)
            .and_then(|tile| tile.primary_capacity)
            .unwrap_or(DEFAULT_CAPACITY);
        let state = self
            .laundry_appliances
            .get(&(at, index as i16, sprite))
            .copied()
            .unwrap_or_default();
        if let Some(slots) = saved {
            if kind == LaundryKind::Combination && state.dryer_mode {
                let mut dryer = slots.first()?.clone();
                dryer.kind = "clothingdryer".into();
                return Some(state.save().body(kind, &[dryer], plumbed));
            }
            return Some(state.save().body(kind, slots, plumbed));
        }
        let container_types: &[&str] = match kind {
            LaundryKind::Dryer => &["clothingdryer"],
            LaundryKind::Combination if state.dryer_mode => &["clothingdryer"],
            LaundryKind::Washer | LaundryKind::Combination => &["clothingwasher"],
            LaundryKind::Stacked => &["clothingwasher", "clothingdryer"],
        };
        let containers: Vec<_> = container_types
            .iter()
            .map(|name| ItemContainerData::new(name, capacity))
            .collect();
        Some(state.save().body(kind, &containers, plumbed))
    }

    fn laundry_target(&self, object: ObjectRef) -> Option<(Machine, LaundryKind)> {
        let at = (object.x, object.y, i32::from(object.z));
        let index = usize::try_from(object.index).ok()?;
        let site = self.site(at)?;
        if let Some(&sprite) = site.sprites.get(index) {
            return Some(((at, object.index, sprite), self.laundry_kind(sprite)?));
        }
        let row = self.object_rows(at).get(index - site.sprites.len())?;
        let Form::MovedLaundry { kind, .. } = row.form else {
            return None;
        };
        Some(((at, MOVED, row.id), kind.kind()))
    }

    pub(super) fn moved_laundry_body(
        &self,
        at: At,
        row: &Object,
        container: Option<&ItemContainerData>,
    ) -> Option<ObjectBody> {
        let Form::MovedLaundry {
            kind, connected, ..
        } = row.form
        else {
            return None;
        };
        let state = self
            .laundry_appliances
            .get(&(at, MOVED, row.id))
            .copied()
            .unwrap_or_default();
        Some(kind.body(state.save(), container?.clone(), connected))
    }

    fn laundry_reference(&self, (at, index, id): Machine) -> Option<ObjectRef> {
        let (x, y, z) = at;
        let index = if index == MOVED {
            let local = self.object_rows(at).iter().position(|row| row.id == id)?;
            i16::try_from(self.site(at)?.sprites.len() + local).ok()?
        } else {
            index
        };
        Some(ObjectRef {
            x,
            y,
            z: z as i8,
            index,
        })
    }

    pub(super) fn prepare_laundry_appliance(
        &self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args = timed_action::arguments(&request.arguments)
            .map_err(|_| "invalid appliance arguments")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong laundry actor");
        }
        let Some(Argument::Object(object)) = Argument::named(&args, "object") else {
            return Err("missing laundry appliance");
        };
        let operation = match request.kind.as_str() {
            "ISToggleClothingWasher" => Operation::Wash,
            "ISToggleClothingDryer" => Operation::Dry,
            "ISToggleComboWasherDryer" => Operation::ToggleCombo,
            "ISSetComboWasherDryerMode" => match Argument::named(&args, "mode") {
                Some(Argument::Text(mode)) if mode == "washer" => Operation::Mode(false),
                Some(Argument::Text(mode)) if mode == "dryer" => Operation::Mode(true),
                _ => return Err("unknown laundry mode"),
            },
            _ => return Err("unknown laundry appliance action"),
        };
        let (machine, _) = self
            .laundry_target(*object)
            .ok_or("object is not a laundry appliance")?;
        let job = Job {
            object: *object,
            machine,
            operation,
        };
        self.checked_laundry_target(actor, job)?;
        Ok(job)
    }

    fn checked_laundry_target(&self, actor: i16, job: Job) -> Result<Machine, &'static str> {
        let (machine @ (at, _, _), kind) = self
            .laundry_target(job.object)
            .ok_or("laundry appliance is unavailable")?;
        if machine != job.machine || self.dead.contains(&actor) || !self.near_site(actor, at, 3.0) {
            return Err("laundry appliance is out of reach");
        }
        let valid = match job.operation {
            Operation::Wash => matches!(kind, LaundryKind::Washer | LaundryKind::Stacked),
            Operation::Dry => matches!(kind, LaundryKind::Dryer | LaundryKind::Stacked),
            Operation::ToggleCombo | Operation::Mode(_) => kind == LaundryKind::Combination,
        };
        if !valid {
            return Err("action does not match the laundry appliance");
        }
        Ok(machine)
    }

    pub(super) fn finish_laundry_appliance(&mut self, actor: i16, job: Job) -> Result<(), Reject> {
        let machine @ (at, _, _) = self
            .checked_laundry_target(actor, job)
            .map_err(Reject::Unsupported)?;
        let index = job.object.index;
        let mut state = self
            .laundry_appliances
            .get(&machine)
            .copied()
            .unwrap_or_default();
        let (change, value) = match job.operation {
            Operation::Mode(dryer) => {
                if state.dryer_mode == dryer {
                    return Ok(());
                }
                *state.cycle(state.dryer_mode) = None;
                state.dryer_mode = dryer;
                (MODE, dryer)
            }
            operation => {
                let dryer = operation == Operation::Dry
                    || (operation == Operation::ToggleCombo && state.dryer_mode);
                let cycle = state.cycle(dryer);
                let on = cycle.is_none();
                if on
                    && (!self.appliance_powered(at)
                        || (!dryer
                            && self
                                .fixture_water_source(job.object)
                                .is_none_or(|water| water.amount() <= 0.0)))
                {
                    return Err(Reject::Unsupported(
                        "laundry appliance needs power and washer water",
                    ));
                }
                let age = self.world_age as f32;
                *cycle = on.then_some(Cycle {
                    start: age,
                    last_update: age,
                });
                (if dryer { DRYER_STATE } else { WASHER_STATE }, on)
            }
        };
        self.inventory
            .store_mut()
            .commit(&[state_write(machine, state)])
            .map_err(|error| Reject::Storage(error.to_string()))?;
        self.set_laundry_state(machine, state);
        self.announce_m8_square(
            at,
            PacketType::ObjectChange,
            state_change(at, index, change, value),
        );
        Ok(())
    }

    pub(super) fn set_laundry_state(&mut self, machine: Machine, state: State) {
        let current = self
            .laundry_appliances
            .get(&machine)
            .copied()
            .unwrap_or_default();
        if (state.wash.is_some(), state.dry.is_some())
            != (current.wash.is_some(), current.dry.is_some())
        {
            self.generator_load_changes.insert(machine.0);
        }
        if state == State::default() {
            self.laundry_appliances.remove(&machine);
        } else {
            self.laundry_appliances.insert(machine, state);
        }
    }

    pub(super) fn moved_laundry_state_key(&self, at: At, row: &Object) -> Option<Machine> {
        let machine = (at, MOVED, row.id);
        self.laundry_appliances
            .contains_key(&machine)
            .then_some(machine)
    }

    pub(super) fn reindex_authored_laundry(&self, at: At, removed: i16) -> Vec<(Machine, State)> {
        let affected = self
            .laundry_appliances
            .iter()
            .filter(|((site, index, _), _)| *site == at && *index >= removed);
        affected
            .clone()
            .map(|(&machine, _)| (machine, State::default()))
            .chain(affected.filter_map(|(&(_, index, sprite), &state)| {
                (index > removed).then_some(((at, index - 1, sprite), state))
            }))
            .collect()
    }

    pub(super) fn laundry_generator_draw(
        &self,
        at: At,
        index: usize,
        sprite: i32,
        kind: LaundryKind,
    ) -> f32 {
        let Ok(index) = i16::try_from(index) else {
            return 0.0;
        };
        self.laundry_draw((at, index, sprite), Some(kind))
    }

    pub(super) fn moved_laundry_generator_draw(&self, at: At, row: &Object) -> f32 {
        let Form::MovedLaundry { kind, .. } = row.form else {
            return 0.0;
        };
        self.laundry_draw((at, MOVED, row.id), Some(kind.kind()))
    }

    fn laundry_draw(&self, machine: Machine, kind: Option<LaundryKind>) -> f32 {
        let Some(state) = self.laundry_appliances.get(&machine) else {
            return 0.0;
        };
        match kind {
            Some(LaundryKind::Stacked) => {
                0.9 * f32::from(u8::from(state.wash.is_some()) + u8::from(state.dry.is_some()))
            }
            Some(_) if state.wash.is_some() || state.dry.is_some() => 0.09,
            _ => 0.0,
        }
    }

    pub(super) fn laundry_container_allowed(&self, container: &ContainerId) -> bool {
        let ContainerId::ObjectContainer {
            x,
            y,
            z,
            index,
            container_index,
        } = *container
        else {
            return true;
        };
        if self.laundry_appliances.is_empty() {
            return true;
        }
        self.laundry_target(ObjectRef { x, y, z, index })
            .is_none_or(|(machine, kind)| {
                let Some(state) = self.laundry_appliances.get(&machine) else {
                    return true;
                };
                if kind == LaundryKind::Stacked {
                    match container_index {
                        0 => state.wash.is_none(),
                        1 => state.dry.is_none(),
                        _ => false,
                    }
                } else {
                    state.wash.is_none() && state.dry.is_none()
                }
            })
    }

    pub(super) fn tick_laundry_appliances(&mut self, now: u64) {
        if self.laundry_appliances.is_empty() || now < self.laundry_next_check {
            return;
        }
        self.laundry_next_check = now + 100;
        let active: Vec<_> = self
            .laundry_appliances
            .iter()
            .filter_map(|(&machine, state)| {
                (state.wash.is_some() || state.dry.is_some()).then_some(machine)
            })
            .collect();
        for machine in active {
            if let Err(error) = self.advance_laundry_appliance(machine) {
                eprintln!("laundry appliance {machine:?}: {error:?}");
            }
        }
    }

    fn advance_laundry_appliance(&mut self, machine @ (at, _, _): Machine) -> Result<(), Reject> {
        let mut state = self.laundry_appliances[&machine];
        let (x, y, _) = at;
        let target = self.laundry_reference(machine).and_then(|object| {
            let (current, kind) = self.laundry_target(object)?;
            (current == machine).then_some((object, kind))
        });
        let Some((object, kind)) = target else {
            self.inventory
                .store_mut()
                .commit(&[state_write(machine, State::default())])
                .map_err(|error| Reject::Storage(error.to_string()))?;
            self.set_laundry_state(machine, State::default());
            return Ok(());
        };
        let index = object.index;
        let power = self.appliance_powered(at);
        let age = self.world_age as f32;
        let mut water = None;
        let mut edits = Vec::new();
        let mut signals = Vec::new();
        for dryer in [false, true] {
            let Some(cycle) = *state.cycle(dryer) else {
                continue;
            };
            let elapsed = ((age - cycle.last_update) * 60.0) as u32;
            let finished = ((age - cycle.start) * 60.0) as u32 >= CYCLE_MINUTES;
            if !power || finished {
                *state.cycle(dryer) = None;
                signals.push((
                    PacketType::ObjectChange,
                    state_change(
                        at,
                        index,
                        if dryer { DRYER_STATE } else { WASHER_STATE },
                        false,
                    ),
                ));
                continue;
            }
            if !dryer {
                let source = self.fixture_water_source(object);
                let Some(source) = source.filter(|source| source.amount() > 0.0) else {
                    state.wash = None;
                    signals.push((
                        PacketType::ObjectChange,
                        state_change(at, index, WASHER_STATE, false),
                    ));
                    continue;
                };
                if elapsed == 0 {
                    continue;
                }
                let amount = (elapsed as f32).min(source.amount());
                water = Some(self.prepare_water_change(object, source, amount)?);
            } else if elapsed == 0 {
                continue;
            }
            let container_index = i16::from(dryer && kind == LaundryKind::Stacked);
            let container = ContainerId::ObjectContainer {
                x,
                y,
                z: object.z,
                index,
                container_index,
            };
            let items = self.inventory.items_in(&container)?;
            for item in &items {
                let Some((updated, update)) =
                    self.cycle_laundry_item(item, &container, dryer, elapsed, age)?
                else {
                    continue;
                };
                match update {
                    CycleUpdate::Fields(fields) => {
                        signals.push((PacketType::SyncItemFields, fields))
                    }
                    CycleUpdate::Replace => {
                        signals.push((
                            PacketType::RemoveInventoryItemFromContainer,
                            encode_remove_items(&container, &[item.id()]),
                        ));
                        signals.push((
                            PacketType::AddInventoryItemToContainer,
                            encode_add_items(&container, std::slice::from_ref(&updated)),
                        ));
                    }
                    // Stock only sends the replacement when a wet towel dries.
                    CycleUpdate::Cooldown => {}
                }
                edits.push(ItemEdit {
                    container: container.clone(),
                    remove: Some(item.id()),
                    insert: Some(updated),
                });
            }
            *state.cycle(dryer) = Some(Cycle {
                last_update: age,
                ..cycle
            });
        }
        if self.laundry_appliances[&machine] == state {
            return Ok(());
        }
        let writes = vec![state_write(machine, state)];
        if let Some(water) = water {
            self.commit_water_change(object, water, edits, writes)?;
        } else {
            self.inventory.apply_item_edits(&edits, writes)?;
        }
        self.set_laundry_state(machine, state);
        for (packet, payload) in signals {
            self.announce_m8_square(at, packet, payload);
        }
        Ok(())
    }

    fn cycle_laundry_item(
        &mut self,
        item: &ItemRecord,
        container: &ContainerId,
        dryer: bool,
        minutes: u32,
        age: f32,
    ) -> Result<Option<(ItemRecord, CycleUpdate)>, Reject> {
        let Some(info) = self.inventory.catalog().info(item.registry_id()) else {
            return Ok(None);
        };
        let script = &info.script;
        if let Some(result) = script
            .item_when_dry
            .as_ref()
            .filter(|_| dryer && script.wet)
        {
            let cooldown = item
                .item_stats_fields()
                .and_then(|base| base.wet_cooldown)
                .or(script.wet_cooldown)
                .unwrap_or(-1.0)
                - minutes as f32 * 250.0;
            if cooldown <= 0.0 {
                let result = result.clone();
                return self.laundry_replacement(&result).map(Some);
            }
            return Ok(item
                .with_wet_cooldown(cooldown)
                .map(|item| (item, CycleUpdate::Cooldown)));
        }
        if matches!(script.kind.as_str(), "clothing" | "alarmclockclothing") {
            return Ok(cycle_clothing(item, script, container, dryer, minutes, age)
                .map(|(item, fields)| (item, CycleUpdate::Fields(fields))));
        }
        if dryer {
            return Ok(None);
        }
        let mut updated = None;
        if let Some(result) = &script.item_after_cleaning {
            let mut data = item.mod_data().unwrap_or_default();
            let progress = data.get_num("CleaningProgress");
            if progress.is_some_and(|value| value >= 100.0) {
                let result = result.clone();
                return self.laundry_replacement(&result).map(Some);
            }
            let progress = progress.map_or(f64::from(minutes) * 3.0, |value| {
                value + f64::from(minutes) * 2.0
            });
            data.insert_num("CleaningProgress", progress);
            updated = item.with_mod_data(&data);
        }
        if let Some(mut visual) = (script.kind == "container")
            .then(|| item.visual())
            .flatten()
        {
            let covered = stain_coverage(script);
            let blood: f32 = covered
                .iter()
                .map(|&part| f32::from(visual.arrays[0].get(part).copied().unwrap_or(0)) / 255.0)
                .sum();
            if blood > 0.0 {
                let level = ((blood - minutes as f32 * 0.02).clamp(0.0, 1.0) * 255.0) as u8;
                visual.arrays[0].resize(18, 0);
                for part in covered {
                    visual.arrays[0][part] = level;
                }
                let mut record = updated.take().unwrap_or_else(|| item.clone());
                if record.set_visual(&visual).is_some() {
                    updated = Some(record);
                }
            }
        }
        Ok(updated.and_then(|record| {
            let fields =
                record.base_field_sync(-1, container, script.condition_max, script.weight)?;
            Some((record, CycleUpdate::Fields(fields)))
        }))
    }

    fn laundry_replacement(&mut self, result: &str) -> Result<(ItemRecord, CycleUpdate), Reject> {
        let registry = self
            .inventory
            .catalog()
            .lookup(result)
            .ok_or(Reject::Unsupported("unknown laundry replacement"))?;
        let id = self.inventory.allocate_container_id();
        let item = self
            .inventory
            .build_item(registry, id)
            .ok_or(Reject::Unsupported("unsupported laundry replacement"))?;
        Ok((item, CycleUpdate::Replace))
    }
}

fn stain_coverage(script: &ItemScript) -> Vec<usize> {
    let mut parts: Vec<_> = script
        .blood_location
        .iter()
        .flat_map(|kind| {
            coverage(kind)
                .into_iter()
                .map(|part| part as usize)
                .chain((kind == "Bag").then_some(17))
        })
        .collect();
    parts.sort_unstable();
    parts.dedup();
    parts
}

fn cycle_clothing(
    item: &ItemRecord,
    script: &ItemScript,
    container: &ContainerId,
    dryer: bool,
    minutes: u32,
    age: f32,
) -> Option<(ItemRecord, Vec<u8>)> {
    let mut tail = match script.kind.as_str() {
        "clothing" => item.clothing()?,
        "alarmclockclothing" => item.alarm_clothing()?.clothing,
        _ => return None,
    };
    let mut item = item.clone();
    if dryer {
        let wetness = tail.wetness.filter(|wetness| *wetness > 0.0)?;
        tail.wetness = Some((wetness - minutes as f32).max(0.0));
    } else {
        tail.wetness = Some(100.0);
        if let Some(mut visual) = item.visual() {
            let covered = stain_coverage(script);
            for (stains, total) in [(0, &mut tail.blood_level), (1, &mut tail.dirtyness)] {
                if total.is_some_and(|value| value > 0.0) {
                    let parts = &mut visual.arrays[stains];
                    for part in parts.iter_mut() {
                        *part = ((f32::from(*part) / 255.0 - minutes as f32 * 0.02).max(0.0)
                            * 255.0) as u8;
                    }
                    let sum: f32 = covered
                        .iter()
                        .map(|&part| {
                            f32::from(parts.get(part).copied().unwrap_or(0)) / 255.0 * 100.0
                        })
                        .sum();
                    *total = Some(sum / covered.len().max(1) as f32);
                }
            }
            item.set_visual(&visual)?;
        }
    }
    // Transport applies loose-clothing drying back to this timestamp. The
    // appliance already processed the preceding interval.
    tail.last_wetness_update = Some(age);
    item.set_clothing_tail(&tail)?;
    let fields =
        item.clothing_field_sync(-1, container, &tail, script.condition_max, script.weight)?;
    Some((item, fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_stacked_laundry_still_needs_another_generator_registration() {
        assert!(!registers_generator(LaundryKind::Stacked));
        for kind in [LaundryKind::Washer, LaundryKind::Dryer, LaundryKind::Combination] {
            assert!(registers_generator(kind));
        }
    }

    #[test]
    fn laundry_replacements_use_stock_targets_and_preserve_intermediate_fields() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        let container = ContainerId::ObjectContainer {
            x: 10753,
            y: 10210,
            z: 0,
            index: 1,
            container_index: 0,
        };
        for (input, output) in [
            ("BandageDirty", "Bandage"),
            ("DenimStripsDirty", "DenimStrips"),
            ("LeatherStripsDirty", "LeatherStrips"),
            ("RippedSheetsDirty", "RippedSheets"),
        ] {
            let id = game
                .inventory
                .catalog()
                .lookup(&format!("Base.{input}"))
                .unwrap();
            let mut item = game.inventory.build_item(id, 990).unwrap();
            let mut data = nec_proto::classes::LuaTable::default();
            data.insert_num("Unrelated", 7.0);
            item = item.with_mod_data(&data).unwrap();
            for (elapsed, progress) in [(2, 6.0), (47, 100.0)] {
                let (progressed, update) = game
                    .cycle_laundry_item(&item, &container, false, elapsed, 2.0)
                    .unwrap()
                    .unwrap();
                assert!(matches!(update, CycleUpdate::Fields(_)));
                let data = progressed.mod_data().unwrap();
                assert_eq!(data.get_num("CleaningProgress"), Some(progress));
                assert_eq!(data.get_num("Unrelated"), Some(7.0));
                assert_eq!(progressed.id(), item.id());
                item = progressed;
            }
            let (changed, update) = game
                .cycle_laundry_item(&item, &container, false, 1, 2.0)
                .unwrap()
                .unwrap();
            assert!(matches!(update, CycleUpdate::Replace));
            assert_ne!(changed.id(), item.id());
            assert_eq!(
                Some(changed.registry_id()),
                game.inventory.catalog().lookup(&format!("Base.{output}"))
            );
        }
        for (input, output, total) in [
            ("BathTowelWet", "BathTowel", 10_000.0),
            ("DishClothWet", "DishCloth", 8000.0),
        ] {
            let id = game
                .inventory
                .catalog()
                .lookup(&format!("Base.{input}"))
                .unwrap();
            let item = game.inventory.build_item(id, 991).unwrap();
            assert_eq!(item.item_stats_fields().unwrap().wet_cooldown, Some(total));
            let (item, update) = game
                .cycle_laundry_item(&item, &container, true, 1, 2.0)
                .unwrap()
                .unwrap();
            assert!(matches!(update, CycleUpdate::Cooldown));
            assert_eq!(
                item.item_stats_fields().unwrap().wet_cooldown,
                Some(total - 250.0)
            );
            let (changed, update) = game
                .cycle_laundry_item(&item, &container, true, (total / 250.0) as u32 - 1, 2.0)
                .unwrap()
                .unwrap();
            assert!(matches!(update, CycleUpdate::Replace));
            assert_ne!(changed.id(), item.id());
            assert_eq!(
                Some(changed.registry_id()),
                game.inventory.catalog().lookup(&format!("Base.{output}"))
            );
        }
        let bag_id = game
            .inventory
            .catalog()
            .lookup("Base.Bag_DuffelBagTINT")
            .unwrap();
        let mut bag = game.inventory.build_item(bag_id, 992).unwrap();
        let mut visual = game.inventory.item_visual(&bag).unwrap();
        visual.arrays[0] = vec![0; 18];
        visual.arrays[0][17] = 128;
        bag.set_visual(&visual).unwrap();
        let (washed, update) = game
            .cycle_laundry_item(&bag, &container, false, 1, 2.0)
            .unwrap()
            .unwrap();
        assert!(matches!(update, CycleUpdate::Fields(_)));
        assert_eq!(washed.visual().unwrap().arrays[0][17], 122);
        assert_eq!(washed.bag(), bag.bag());
    }

    #[test]
    fn laundry_cycle_updates_the_container_and_releases_it_at_completion() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.positions.insert(0, (10776.0, 10134.0, 0.0));
        game.world_age = 2.0;
        let mut previous_shirt = None;
        // The trailer wall and window frame each carry one attached trim sprite.
        for (y, index, operation) in [(10134, 4, Operation::Wash), (10135, 3, Operation::Dry)] {
            let object = ObjectRef {
                x: 10775,
                y,
                z: 0,
                index,
            };
            let (machine, _) = game.laundry_target(object).unwrap();
            let container = ContainerId::ObjectContainer {
                x: object.x,
                y,
                z: 0,
                index,
                container_index: 0,
            };
            let shirt_type = game.inventory.catalog().lookup("Base.Shirt_Denim").unwrap();
            let mut item = game.inventory.build_item(shirt_type, 999).unwrap();
            if let Some(previous) = previous_shirt.take() {
                item = previous;
            }
            game.inventory
                .apply_item_edits(
                    &[ItemEdit {
                        container: container.clone(),
                        remove: None,
                        insert: Some(item),
                    }],
                    vec![],
                )
                .unwrap();
            let job = Job {
                object,
                operation,
                machine,
            };
            game.finish_laundry_appliance(0, job).unwrap();
            assert!(!game.laundry_container_allowed(&container));
            let start = game.world_age;
            game.world_age += 0.25;
            game.advance_laundry_appliance(machine).unwrap();
            let current = game
                .inventory
                .object_containers(10775, y, 0, index)
                .unwrap()[0]
                .items[0]
                .clone();
            assert_eq!(
                current.clothing().unwrap().wetness,
                Some(if operation == Operation::Wash {
                    100.0
                } else {
                    85.0
                })
            );
            assert_eq!(
                current.clothing().unwrap().last_wetness_update,
                Some(game.world_age as f32)
            );
            // Both stock machines check the 90-minute cutoff before
            // applying the next whole-minute update to their contents.
            game.world_age = start + 89.5 / 60.0;
            game.advance_laundry_appliance(machine).unwrap();
            assert!(!game.laundry_container_allowed(&container));
            let last_active = game.world_age as f32;
            game.world_age = start + 1.5;
            game.advance_laundry_appliance(machine).unwrap();
            assert!(game.laundry_container_allowed(&container));
            assert!(game.laundry_appliances.get(&machine).is_none());
            let finished = game
                .inventory
                .object_containers(10775, y, 0, index)
                .unwrap();
            let shirt = finished[0].items[0].clothing().unwrap();
            assert_eq!(shirt.last_wetness_update, Some(last_active));
            assert_eq!(
                shirt.wetness,
                Some(if operation == Operation::Wash {
                    100.0
                } else {
                    11.0
                })
            );
            game.inventory
                .apply_item_edits(
                    &[ItemEdit {
                        container,
                        remove: Some(current.id()),
                        insert: None,
                    }],
                    vec![],
                )
                .unwrap();
            previous_shirt = Some(current);
        }
    }
}
