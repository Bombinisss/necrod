use super::{At, Game, ItemEdit, ItemRef};
use crate::game::{ground_add_packet, topology::position_square};
use nec_game::inventory::{ItemCatalog, ItemInfo};
use nec_persist::{Key, StoreWrite};
use nec_proto::inventory::{encode_remove_item_from_square, ContainerId};
use nec_proto::item::{ItemContainerData, ItemRecord};
use nec_proto::map_object::{BarbecueSave, FireplaceSave, ObjectBody};
use nec_proto::timed_action::{Argument, Arguments, ObjectRef};
use nec_proto::PacketType;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;

const FIREPLACE_PREFIX: &str = "m8:fireplace:";
const BARBECUE_PREFIX: &str = "m8:barbecue:";
const SMOULDER_MINUTES: i32 = 10;
const MAX_PROPANE_MINUTES: u32 = 1200;
const MINUTES_PER_PROPANE_USE: f32 = 0.24;
const PROPANE_TANK: &str = "Base.PropaneTank";
const DROP_OFFSET: (f32, f32, f32) = (0.5, 0.5, 0.0);

/// Keep the fuel bound to the authored identity when other objects are removed.
type Fixture = (At, usize, i32);

#[derive(Default)]
pub(super) struct AuthoredFires {
    fixtures: BTreeMap<Fixture, State>,
}

#[derive(Clone, Copy)]
enum Kind {
    Fireplace {
        container: &'static str,
        capacity: i32,
    },
    Charcoal,
    Propane {
        normal: i32,
        no_tank: i32,
    },
}

impl Kind {
    fn is_propane(self) -> bool {
        matches!(self, Self::Propane { .. })
    }

    fn barbecue_save(self, state: State) -> BarbecueSave {
        BarbecueSave {
            fire: state.save(),
            has_tank: state.has_tank,
            propane_sprites: match self {
                Self::Propane { normal, no_tank } => Some((normal, no_tank)),
                _ => None,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct State {
    fuel: i32,
    lit: bool,
    last_update: f64,
    minutes_since_extinguished: i32,
    #[serde(default)]
    has_tank: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            fuel: 0,
            lit: false,
            last_update: -1.0,
            minutes_since_extinguished: -1,
            has_tank: false,
        }
    }
}

impl State {
    fn radius(self) -> u8 {
        (1 + 7 * self.fuel.min(60) / 60) as u8
    }

    fn burning(self) -> bool {
        self.lit && self.fuel > 0
    }

    fn smouldering(self) -> bool {
        !self.lit && self.minutes_since_extinguished > 0
    }

    fn advance(&mut self, age: f64) {
        if self.last_update < 0.0 || self.last_update > age {
            self.last_update = age;
        }
        let minutes = (((age - self.last_update) * 60.0) + 1e-8).floor() as i32;
        if minutes == 0 {
            return;
        }
        self.last_update += f64::from(minutes) / 60.0;
        if self.lit {
            self.fuel = (self.fuel - minutes).max(0);
            self.lit = self.fuel > 0;
        } else if self.minutes_since_extinguished >= 0 {
            let smoulder = minutes.min(SMOULDER_MINUTES - self.minutes_since_extinguished);
            self.fuel = (self.fuel - smoulder).max(0);
            self.minutes_since_extinguished += smoulder;
            if self.fuel == 0 || self.minutes_since_extinguished == SMOULDER_MINUTES {
                self.minutes_since_extinguished = -1;
            }
        }
    }

    fn save(self) -> FireplaceSave {
        FireplaceSave {
            fuel_minutes: self.fuel,
            lit: self.lit,
            last_update: self.last_update as f32,
            minutes_since_extinguished: self.minutes_since_extinguished,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Operation {
    Add(ItemRef),
    Light { tinder: ItemRef, starter: ItemRef },
    LightPetrol { petrol: ItemRef, starter: ItemRef },
    Kindle(super::Kindling),
    Extinguish,
    Toggle,
    InsertTank(ItemRef),
    RemoveTank,
}

impl Operation {
    fn requires_propane(&self) -> bool {
        matches!(self, Self::Toggle | Self::InsertTank(_) | Self::RemoveTank)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Job {
    object: ObjectRef,
    fixture: Fixture,
    operation: Operation,
}

impl Job {
    pub(super) fn kindling(&self) -> Option<&super::Kindling> {
        if let Operation::Kindle(kit) = &self.operation { Some(kit) } else { None }
    }

    pub(super) fn kindling_mut(&mut self) -> Option<(&mut super::Kindling, At)> {
        if let Operation::Kindle(kit) = &mut self.operation {
            Some((kit, self.fixture.0))
        } else {
            None
        }
    }
}

fn write_state(fixture: Fixture, kind: Kind, state: State) -> StoreWrite {
    let ((x, y, z), index, sprite) = fixture;
    let prefix = match kind {
        Kind::Fireplace { .. } => FIREPLACE_PREFIX,
        _ => BARBECUE_PREFIX,
    };
    StoreWrite::put(
        Key::Meta(format!("{prefix}{x}:{y}:{z}:{index}:{sprite}")),
        serde_json::to_vec(&(fixture, state)).expect("authored fire state serializes"),
    )
}

impl Game {
    pub(super) fn authored_kindling_ready(&self, actor: i16, job: &Job) -> bool {
        self.authored_fire_target(actor, job.object) == Some(job.fixture)
            && self.fire_allowed(job.fixture.0)
            && self.authored_fire_kind(job.fixture.2).is_some_and(|kind| {
                let state = self.authored_fire_state(job.fixture, kind);
                !kind.is_propane() && !state.lit && state.fuel > 0
            })
    }

    pub(super) fn authored_fireplace(&self, sprite: i32) -> bool {
        matches!(self.authored_fire_kind(sprite), Some(Kind::Fireplace { .. }))
    }

    fn authored_fire_kind(&self, sprite: i32) -> Option<Kind> {
        let tiles = self.map.as_ref()?.tiles();
        if matches!(tiles.sheet_of(sprite), Some(("crafted_02", 48..=51))) {
            return Some(Kind::Charcoal);
        }
        let properties = tiles.containers_of(sprite)?;
        let container = properties.primary.as_deref()?;
        match container {
            "campfire" if matches!(tiles.sheet_of(sprite), Some(("camping_03", 16 | 19))) => {
                Some(Kind::Fireplace {
                    container: "campfire",
                    capacity: properties.primary_capacity?,
                })
            }
            "fireplace" => Some(Kind::Fireplace {
                container: "fireplace",
                capacity: properties.primary_capacity?,
            }),
            "woodstove" => Some(Kind::Fireplace {
                container: "woodstove",
                capacity: properties.primary_capacity?,
            }),
            "barbecue" => {
                (tiles.sprite_id("appliances_cooking_01_35")? == sprite).then_some(Kind::Charcoal)
            }
            "barbecuepropane" => {
                let first = tiles.sprite_id("appliances_cooking_01_36")?;
                let normal = match sprite.checked_sub(first)? {
                    0..=3 => sprite,
                    8..=11 => sprite - 8,
                    _ => return None,
                };
                Some(Kind::Propane {
                    normal,
                    no_tank: normal + 8,
                })
            }
            _ => None,
        }
    }

    pub(in crate::game) fn authored_fire_chunk(
        &self,
        at: At,
        authored_index: usize,
        sprite: i32,
    ) -> Option<(i32, ObjectBody)> {
        let kind = self.authored_fire_kind(sprite)?;
        let mut state = self.authored_fire_state((at, authored_index, sprite), kind);
        if state.lit || state.minutes_since_extinguished >= 0 {
            state.advance(self.world_age);
        }
        let body = match kind {
            Kind::Fireplace {
                container,
                capacity,
            } => (
                sprite,
                state
                    .save()
                    .body(&ItemContainerData::new(container, capacity)),
            ),
            Kind::Charcoal => (sprite, kind.barbecue_save(state).body()),
            Kind::Propane { normal, no_tank } => {
                let visible = if state.has_tank { normal } else { no_tank };
                (visible, kind.barbecue_save(state).body())
            }
        };
        Some(body)
    }

    fn authored_fire_state(&self, fixture: Fixture, kind: Kind) -> State {
        if let Some(state) = self.fires.authored.fixtures.get(&fixture) {
            return *state;
        }
        if matches!(kind, Kind::Propane { normal, .. } if normal == fixture.2) {
            let ((x, y, z), index, _) = fixture;
            // Stock rolls once for each authored grill with a mounted tank. A
            // per-world, per-fixture roll stays stable before the first action.
            let seed = self.inventory.world_seed()
                ^ (x as u64).wrapping_mul(0x9e37_79b1)
                ^ (y as u64).wrapping_mul(0x85eb_ca6b)
                ^ (z as u64).wrapping_mul(0xc2b2_ae35)
                ^ (index as u64).wrapping_mul(0x27d4_eb2f);
            let fuel = nec_game::loot::Rng::new(seed).below(MAX_PROPANE_MINUTES + 1) as i32;
            return State {
                fuel,
                has_tank: true,
                ..State::default()
            };
        }
        State::default()
    }

    pub(super) fn load_authored_fires(&mut self) -> io::Result<()> {
        for prefix in [FIREPLACE_PREFIX, BARBECUE_PREFIX] {
            for (_, bytes) in self.inventory.store().meta_entries(prefix)? {
                let (fixture, state) = serde_json::from_slice(&bytes)?;
                self.fires.authored.fixtures.insert(fixture, state);
            }
        }
        Ok(())
    }

    // Keep generated fires separate from terrain ordinals. The persistent
    // object ID survives removal of an earlier dynamic object on the square.
    pub(in crate::game) fn scene_fire_body(
        &self, at: At, id: i32, sprite: i32, inventory: Option<&ItemContainerData>,
    ) -> Option<ObjectBody> {
        let kind = self.authored_fire_kind(sprite)?;
        let mut state = self.authored_fire_state((at, Self::scene_fire_key(id), sprite), kind);
        if state.lit || state.minutes_since_extinguished >= 0 {
            state.advance(self.world_age);
        }
        match kind {
            Kind::Fireplace { container, capacity } => Some(state.save().body(
                inventory.unwrap_or(&ItemContainerData::new(container, capacity)),
            )),
            Kind::Charcoal => Some(kind.barbecue_save(state).body()),
            Kind::Propane { .. } => None,
        }
    }

    fn scene_fire_key(id: i32) -> usize {
        (1usize << (usize::BITS - 1)) | id as u32 as usize
    }

    fn authored_fire_target(&self, actor: i16, object: ObjectRef) -> Option<Fixture> {
        let at = (object.x, object.y, i32::from(object.z));
        if self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
            || !self.near_site(actor, at, 1.75)
            || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return None;
        }
        let square = self.site(at)?;
        let live = usize::try_from(object.index).ok()?;
        let (fixture, kind) = self.fire_fixture_at(at, &square, live)?;
        if !matches!(kind, Kind::Fireplace { .. }) {
            let actor_at = self.fire_actor_square(actor)?;
            if actor_at.2 != at.2 || !self.heat_line_clear(actor_at, at) {
                return None;
            }
        }
        Some(fixture)
    }

    fn fire_fixture_at(
        &self, at: At, square: &nec_world::ChunkSquare, live: usize,
    ) -> Option<(Fixture, Kind)> {
        let (index, sprite) = if let Some(local) = square.dynamic_slot(live) {
            let row = self.object_rows(at).get(local)?;
            if (row.name != "Trash" && !row.is_built_fireplace()) || self.authored_fire_kind(row.sprite)?.is_propane() {
                return None;
            }
            (Self::scene_fire_key(row.id), row.sprite)
        } else {
            (square.legacy_object_index(live), *square.sprites.get(live)?)
        };
        Some(((at, index, sprite), self.authored_fire_kind(sprite)?))
    }

    pub(super) fn set_editor_fixture_fuel(
        &mut self, at: At, fireplace: bool, fuel: i32,
    ) -> Option<()> {
        // ClientCommands.lua addresses the first object of the specified class,
        // not an arbitrary index supplied by the editor.
        let square = self.site(at)?;
        let count = square.authored_len() + self.object_rows(at).len();
        let (index, fixture, kind) = (0..count).find_map(|live| {
            let (fixture, kind) = self.fire_fixture_at(at, &square, live)?;
            (matches!(kind, Kind::Fireplace { .. }) == fireplace)
                .then_some((i16::try_from(live).ok()?, fixture, kind))
        })?;
        let mut state = self.authored_fire_state(fixture, kind);
        state.fuel = fuel;
        self.inventory.commit_item_edits(&[], vec![write_state(fixture, kind, state)]).ok()?;
        self.fires.authored.fixtures.insert(fixture, state);
        self.announce_authored_fire(at, index, kind, state);
        Some(())
    }

    fn authored_fire_live_index(&self, (at, authored_index, sprite): Fixture) -> Option<i16> {
        let square = self.site(at)?;
        if authored_index >= Self::scene_fire_key(0) {
            let local = self.object_rows(at).iter().position(|row| {
                (row.name == "Trash" || row.is_built_fireplace()) && row.sprite == sprite && Self::scene_fire_key(row.id) == authored_index
            })?;
            return i16::try_from(square.dynamic_index(local)).ok();
        }
        let index = square.live_object_index(authored_index)?;
        (*square.sprites.get(index)? == sprite)
            .then(|| i16::try_from(index).ok())
            .flatten()
    }

    fn fire_actor_square(&self, actor: i16) -> Option<At> {
        let &(x, y, z) = self.positions.get(&actor)?;
        position_square([x, y, z])
    }

    fn reaches_floor_tank(&self, actor: i16, grill: At, floor: At) -> bool {
        floor.2 == grill.2
            && floor.0.abs_diff(grill.0) <= 1
            && floor.1.abs_diff(grill.1) <= 1
            && self.near_site(actor, floor, 1.75)
            && self.house_interaction_allowed(actor, floor.0, floor.1)
            && self.heat_line_clear(floor, grill)
            && self
                .fire_actor_square(actor)
                .is_some_and(|at| self.heat_line_clear(at, floor))
    }

    pub(super) fn prepare_authored_fire_action(
        &self,
        actor: i16,
        kind: &str,
        args: &Arguments,
    ) -> Result<(Job, i64), &'static str> {
        let named = |name| Argument::named(args, name);
        if !matches!(named("character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong fire actor");
        }
        let tool = |name| {
            let Some(Argument::Item(container, id)) = named(name) else {
                return Err("missing fire item");
            };
            let mut container = container.clone();
            self.resolve_container_player(actor, &mut container);
            Ok(ItemRef(container, *id))
        };
        let target = if kind == "ISBBQAddFuel" {
            "fireplace"
        } else {
            "bbq"
        };
        let Some(Argument::Object(object)) = named(target) else {
            return Err("missing authored fire object");
        };
        let fixture = self
            .authored_fire_target(actor, *object)
            .ok_or("fire object is unavailable")?;
        let (operation, duration) = match kind {
            "ISBBQAddFuel" => (Operation::Add(tool("item")?), 100),
            "ISBBQLightFromLiterature" => (
                Operation::Light {
                    tinder: tool("item")?,
                    starter: tool("lighter")?,
                },
                100,
            ),
            "ISBBQLightFromPetrol" => (
                Operation::LightPetrol {
                    petrol: tool("petrol")?,
                    starter: tool("lighter")?,
                },
                20,
            ),
            "ISBBQLightFromKindle" => (
                Operation::Kindle(super::Kindling::new(tool("plank")?, tool("item")?)),
                super::KINDLING_DURATION,
            ),
            "ISBBQExtinguish" => (Operation::Extinguish, 60),
            "ISBBQToggle" => (Operation::Toggle, 50),
            "ISBBQRemovePropaneTank" => (Operation::RemoveTank, 100),
            "ISBBQInsertPropaneTank" => {
                let tank = if let Some(Argument::Object(tank)) = named("tank") {
                    let at = (tank.x, tank.y, i32::from(tank.z));
                    if !self.reaches_floor_tank(actor, fixture.0, at) {
                        return Err("floor tank is out of reach");
                    }
                    let offset = self
                        .floor_item_offset(at, tank.index)
                        .ok_or("invalid floor tank index")?;
                    let id = self
                        .inventory
                        .floor_items_at(at)
                        .get(offset)
                        .ok_or("floor tank is missing")?
                        .record
                        .id();
                    ItemRef(
                        ContainerId::WorldObject {
                            x: tank.x,
                            y: tank.y,
                            z: tank.z,
                            world_item_id: id,
                        },
                        id,
                    )
                } else {
                    tool("tank")?
                };
                (Operation::InsertTank(tank), 100)
            }
            _ => return Err("unknown authored fire action"),
        };
        let fire = self
            .authored_fire_kind(fixture.2)
            .ok_or("fire object is unavailable")?;
        if fire.is_propane() != operation.requires_propane() {
            return Err("fire object does not support this action");
        }
        Ok((
            Job {
                object: *object,
                fixture,
                operation,
            },
            duration,
        ))
    }

    pub(super) fn finish_authored_fire_action(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), &'static str> {
        if self.authored_fire_target(actor, job.object) != Some(job.fixture) {
            return Err("fire object is unavailable");
        }
        let kind = self
            .authored_fire_kind(job.fixture.2)
            .ok_or("fire object is unavailable")?;
        let age = self.world_age;
        let mut state = self.authored_fire_state(job.fixture, kind);
        let active = state.lit || state.minutes_since_extinguished >= 0;
        if active {
            state.advance(age);
        } else {
            state.last_update = age;
        }
        let edits = match job.operation {
            Operation::Add(item) => {
                let record = self
                    .own_inventory_item(actor, &item.0, item.1)
                    .ok_or("missing fire fuel")?;
                let fuel = self.camping_fuel_minutes(actor, &record, false)?;
                let maximum = i32::from(self.sandbox.maximum_fire_fuel_hours) * 60;
                if f64::from(state.fuel) + fuel > f64::from(maximum) {
                    return Err("fire fuel capacity exceeded");
                }
                state.fuel += fuel as i32;
                vec![self.camping_add_fuel_edit(item, record)?]
            }
            Operation::Light { tinder, starter } => {
                if state.lit || tinder.1 == starter.1 {
                    return Err("fire object cannot be lit");
                }
                let fuel = self
                    .own_inventory_item(actor, &tinder.0, tinder.1)
                    .ok_or("missing tinder")?;
                let extra = self.camping_fuel_minutes(actor, &fuel, true)?;
                let starter = self.camping_starter_edit(actor, starter)?;
                state.fuel += extra as i32;
                state.lit = state.fuel > 0;
                if state.lit {
                    state.minutes_since_extinguished = -1;
                }
                vec![starter, consume(tinder)]
            }
            Operation::Extinguish => {
                if !state.lit {
                    return Err("fire is already out");
                }
                state.lit = false;
                state.minutes_since_extinguished = if state.fuel > 0 { 0 } else { -1 };
                Vec::new()
            }
            Operation::LightPetrol { petrol, starter } => {
                if state.lit || state.fuel <= 0 || petrol.1 == starter.1 {
                    return Err("fire object cannot be lit with petrol");
                }
                let edits = vec![
                    self.camping_starter_edit(actor, starter)?,
                    self.camping_petrol_edit(actor, petrol)?,
                ];
                state.lit = true;
                state.minutes_since_extinguished = -1;
                edits
            }
            Operation::Kindle(kit) => {
                if state.lit || state.fuel <= 0 {
                    return Err("fire object cannot be kindled");
                }
                self.validate_kindling(actor, &kit)?;
                state.lit = true;
                state.minutes_since_extinguished = -1;
                Vec::new()
            }
            Operation::Toggle => {
                if !state.has_tank || state.fuel <= 0 {
                    return Err("barbecue needs propane");
                }
                state.lit = !state.lit;
                Vec::new()
            }
            Operation::InsertTank(tank) => {
                let uses = self.propane_tank_uses(actor, job.fixture.0, &tank)?;
                let mut edits = vec![consume(tank)];
                if state.has_tank {
                    edits.push(self.drop_propane_tank(actor, state.fuel)?);
                }
                state.has_tank = true;
                state.lit = false;
                state.fuel = (uses as f32 * MINUTES_PER_PROPANE_USE).round() as i32;
                state.minutes_since_extinguished = -1;
                edits
            }
            Operation::RemoveTank => {
                if !state.has_tank {
                    return Err("barbecue has no tank");
                }
                let drop = self.drop_propane_tank(actor, state.fuel)?;
                state.has_tank = false;
                state.lit = false;
                state.fuel = 0;
                state.minutes_since_extinguished = -1;
                vec![drop]
            }
        };
        let floor = self.propane_floor_packets(&edits)?;
        let committed = self
            .inventory
            .commit_item_edits(&edits, vec![write_state(job.fixture, kind, state)])
            .map_err(|_| "could not save authored fire action")?;
        self.fires.authored.fixtures.insert(job.fixture, state);
        if !committed.is_empty() {
            self.publish_item_edits(
                actor,
                committed
                    .into_iter()
                    .filter(|edit| {
                        !matches!(
                            edit.container,
                            ContainerId::Floor { .. } | ContainerId::WorldObject { .. }
                        )
                    })
                    .collect(),
            );
        }
        for (at, packet, bytes) in floor {
            self.announce_m8_square(at, packet, bytes);
        }
        self.announce_authored_fire(job.fixture.0, job.object.index, kind, state);
        Ok(())
    }

    pub(super) fn camping_fuel_minutes(
        &self,
        actor: i16,
        item: &ItemRecord,
        as_tinder: bool,
    ) -> Result<f64, &'static str> {
        let info = self
            .inventory
            .catalog()
            .info(item.registry_id())
            .ok_or("unknown fire fuel")?;
        if item.favorite()
            || self.craft_item_is_worn_or_equipped(actor, item.id())
            || item.bag().is_some_and(|bag| !bag.contents.items.is_empty())
            || self
                .inventory_fluid(item)
                .is_some_and(|fluid| fluid.amount() > 0.0)
            || (info.script.kind == "clothing"
                && (info
                    .script
                    .fabric_type
                    .as_deref()
                    .is_none_or(|fabric| fabric.eq_ignore_ascii_case("Leather"))
                    || item
                        .clothing()
                        .and_then(|tail| tail.wetness)
                        .unwrap_or_default()
                        > 0.0))
        {
            return Err("item cannot be burned");
        }
        fuel_minutes(info, item, as_tinder).ok_or("item is not eligible fire fuel")
    }

    pub(super) fn camping_add_fuel_edit(
        &self,
        item: ItemRef,
        record: ItemRecord,
    ) -> Result<ItemEdit, &'static str> {
        let info = self
            .inventory
            .catalog()
            .info(record.registry_id())
            .ok_or("unknown fuel")?;
        if info.script.kind == "drainable" && !has_tag(info, "base:isfirefuelsingleuse") {
            spend_use(self.inventory.catalog(), item, record, info)
        } else {
            Ok(consume(item))
        }
    }

    pub(super) fn camping_starter_edit(
        &mut self,
        actor: i16,
        starter: ItemRef,
    ) -> Result<ItemEdit, &'static str> {
        let record = self
            .own_inventory_item(actor, &starter.0, starter.1)
            .ok_or("missing fire starter")?;
        let info = self
            .inventory
            .catalog()
            .info(record.registry_id())
            .ok_or("unknown fire starter")?;
        if !has_tag(info, "base:startfire")
            && !matches!(info.full_type.as_str(), "Base.Lighter" | "Base.Matches")
        {
            return Err("item cannot start a fire");
        }
        spend_use(self.inventory.catalog(), starter, record, info)
    }

    pub(super) fn camping_petrol_edit(
        &mut self,
        actor: i16,
        petrol: ItemRef,
    ) -> Result<ItemEdit, &'static str> {
        const IGNITION_AMOUNT: f32 = 0.1;
        let record = self
            .own_inventory_item(actor, &petrol.0, petrol.1)
            .ok_or("missing petrol container")?;
        let mut fluid = self.inventory_fluid(&record).ok_or("missing petrol fluid")?;
        let amount = fluid.reported_amount();
        if amount < IGNITION_AMOUNT || !fluid.ingredients().any(|(name, _)| name == Some("Petrol")) {
            return Err("not enough petrol to light the fire");
        }
        fluid.adjust_amount(amount - IGNITION_AMOUNT).ok_or("could not reduce petrol volume")?;
        Ok(ItemEdit {
            container: petrol.0,
            remove: Some(petrol.1),
            insert: Some(fluid.write_item(&record).ok_or("could not save petrol container")?),
        })
    }

    fn floor_item_offset(&self, (x, y, z): At, index: i16) -> Option<usize> {
        usize::try_from(index)
            .ok()?
            .checked_sub(self.inventory.ground_objects(x, y, z)?)
    }

    fn propane_tank_uses(
        &mut self,
        actor: i16,
        grill: At,
        tank: &ItemRef,
    ) -> Result<i32, &'static str> {
        let record = match tank.0 {
            ContainerId::WorldObject { x, y, z, .. } => {
                let at = (x, y, i32::from(z));
                if !self.reaches_floor_tank(actor, grill, at) {
                    return Err("floor tank is out of reach");
                }
                self.inventory
                    .floor_items_at(at)
                    .into_iter()
                    .find(|item| item.record.id() == tank.1)
                    .map(|item| item.record)
            }
            // The context menu transfers a bagged tank first. At completion
            // ISBBQInsertPropaneTank checks the actor's direct inventory.
            ContainerId::PlayerInventory { player } if player == actor => {
                self.own_inventory_item(actor, &tank.0, tank.1)
            }
            _ => return Err("propane tank must be in the actor's main inventory or on the floor"),
        }
        .ok_or("propane tank is missing")?;
        if self.inventory.catalog().lookup(PROPANE_TANK) != Some(record.registry_id()) {
            return Err("item is not a propane tank");
        }
        let uses = record
            .base_fields()
            .and_then(|fields| fields.uses)
            .unwrap_or(1);
        if uses <= 0 {
            return Err("propane tank is empty");
        }
        Ok(uses.min(5000))
    }

    fn drop_propane_tank(&mut self, actor: i16, fuel: i32) -> Result<ItemEdit, &'static str> {
        let (x, y, z) = self
            .fire_actor_square(actor)
            .ok_or("missing actor square")?;
        let tank = self
            .inventory
            .catalog()
            .lookup(PROPANE_TANK)
            .ok_or("unknown propane tank")?;
        let id = self.inventory.allocate_container_id();
        let uses = (fuel as f32 / MINUTES_PER_PROPANE_USE).round() as i32;
        let item = self
            .inventory
            .build_item(tank, id)
            .and_then(|item| self.inventory.catalog().with_item_uses(&item, uses))
            .ok_or("could not restore propane tank")?;
        Ok(ItemEdit {
            container: ContainerId::Floor {
                x,
                y,
                z: z as i8,
                squares: Vec::new(),
            },
            remove: None,
            insert: Some(item),
        })
    }

    fn propane_floor_packets(
        &self,
        edits: &[ItemEdit],
    ) -> Result<Vec<(At, PacketType, Vec<u8>)>, &'static str> {
        let mut packets = Vec::new();
        let mut consumed_at = None;
        for edit in edits {
            match (&edit.container, edit.remove, &edit.insert) {
                (ContainerId::WorldObject { x, y, z, .. }, Some(id), None) => {
                    let at = (*x, *y, i32::from(*z));
                    let prefix = self
                        .inventory
                        .ground_objects(at.0, at.1, at.2)
                        .ok_or("missing floor tank square")?;
                    let offset = self
                        .inventory
                        .floor_items_at(at)
                        .iter()
                        .position(|item| item.record.id() == id)
                        .ok_or("floor tank is missing")?;
                    let index = i16::try_from(prefix + offset)
                        .map_err(|_| "floor tank index is too large")?;
                    let packet = encode_remove_item_from_square(*x, *y, *z, index);
                    packets.push((at, PacketType::RemoveItemFromSquare, packet));
                    consumed_at = Some(at);
                }
                (ContainerId::Floor { x, y, z, .. }, None, Some(item)) => {
                    let at = (*x, *y, i32::from(*z));
                    let prefix = self
                        .inventory
                        .ground_objects(at.0, at.1, at.2)
                        .ok_or("missing actor floor")?;
                    let count = self.inventory.floor_items_at(at).len();
                    // This batch removes the input before dropping a replaced tank.
                    let index = prefix + count - usize::from(consumed_at == Some(at));
                    let index =
                        i32::try_from(index).map_err(|_| "floor tank index is too large")?;
                    let packet =
                        ground_add_packet(self.inventory.world_hours(), at.0, at.1, at.2, index, DROP_OFFSET, item.clone());
                    packets.push((at, PacketType::AddItemToMap, packet));
                }
                _ => {}
            }
        }
        Ok(packets)
    }

    fn announce_authored_fire(&mut self, (x, y, z): At, index: i16, kind: Kind, state: State) {
        let bytes = match kind {
            Kind::Fireplace { .. } => state.save().encode_state_change(x, y, z, index),
            _ => kind
                .barbecue_save(state)
                .encode_state_change(x, y, z, index),
        };
        self.announce_m8_square((x, y, z), PacketType::ObjectChange, bytes);
    }

    pub(super) fn tick_authored_fires(&mut self, age: f64) {
        let changes: Vec<_> = self
            .fires
            .authored
            .fixtures
            .iter()
            .filter_map(|(&fixture, &previous)| {
                if !previous.lit && previous.minutes_since_extinguished < 0 {
                    return None;
                }
                let mut next = previous;
                next.advance(age);
                if previous == next {
                    return None;
                }
                Some((fixture, self.authored_fire_kind(fixture.2)?, previous, next))
            })
            .collect();
        if changes.is_empty() {
            return;
        }
        let writes: Vec<_> = changes
            .iter()
            .map(|&(fixture, kind, _, next)| write_state(fixture, kind, next))
            .collect();
        if self.inventory.store_mut().commit(&writes).is_err() {
            return;
        }
        for (fixture, kind, previous, next) in changes {
            self.fires.authored.fixtures.insert(fixture, next);
            let extra_changed = match kind {
                Kind::Fireplace { .. } => previous.radius() != next.radius(),
                _ => previous.smouldering() != next.smouldering(),
            };
            if previous.lit != next.lit || (previous.fuel > 0) != (next.fuel > 0) || extra_changed {
                if let Some(index) = self.authored_fire_live_index(fixture) {
                    self.announce_authored_fire(fixture.0, index, kind, next);
                }
            }
        }
    }

    pub(super) fn nearby_fireplace_heat(&self, at: At) -> impl Iterator<Item = (At, u8)> + '_ {
        let start = ((at.0.saturating_sub(7), i32::MIN, i32::MIN), 0, i32::MIN);
        let end = (
            (at.0.saturating_add(7), i32::MAX, i32::MAX),
            usize::MAX,
            i32::MAX,
        );
        self.fires
            .authored
            .fixtures
            .range(start..=end)
            .filter_map(move |(&fixture, state)| {
                let source = fixture.0;
                (source.2 == at.2
                    && source.1.abs_diff(at.1) < 8
                    && state.burning()
                    // Dedicated stock barbecue state does not register ambient heat.
                    && matches!(self.authored_fire_kind(fixture.2), Some(Kind::Fireplace { .. }))
                    && self.authored_fire_live_index(fixture).is_some())
                .then(|| (source, state.radius()))
            })
    }

    /// Lit cooking containers share the same target temperature regardless of
    /// fuel source. A removed fixture cannot continue heating its old contents.
    pub(in crate::game) fn lit_authored_fire_containers(
        &self,
    ) -> impl Iterator<Item = ((i32, i32, i32, i16), bool)> + '_ {
        self.fires
            .authored
            .fixtures
            .iter()
            .filter_map(|(&fixture, &state)| {
                if !state.burning() {
                    return None;
                }
                let mut observed = state;
                observed.advance(self.world_age);
                if !observed.burning() {
                    return None;
                }
                let (x, y, z) = fixture.0;
                let can_ignite = !matches!(self.authored_fire_kind(fixture.2)?, Kind::Fireplace { .. });
                Some(((x, y, z, self.authored_fire_live_index(fixture)?), can_ignite))
            })
    }

    pub(super) fn lit_authored_fire_near(&self, at: At, usable: impl Fn(At) -> bool) -> bool {
        let start = ((at.0.saturating_sub(1), i32::MIN, i32::MIN), 0, i32::MIN);
        let end = (
            (at.0.saturating_add(1), i32::MAX, i32::MAX),
            usize::MAX,
            i32::MAX,
        );
        self.fires
            .authored
            .fixtures
            .range(start..=end)
            .any(|(&fixture, state)| {
                let source = fixture.0;
                source.2 == at.2
                    && source.1.abs_diff(at.1) <= 1
                    && state.burning()
                    && self.authored_fire_live_index(fixture).is_some()
                    && usable(source)
            })
    }
}

fn has_tag(info: &ItemInfo, tag: &str) -> bool {
    info.script
        .tags
        .iter()
        .any(|value| value.eq_ignore_ascii_case(tag))
}

pub(super) fn consume(item: ItemRef) -> ItemEdit {
    ItemEdit {
        container: item.0,
        remove: Some(item.1),
        insert: None,
    }
}

fn spend_use(
    catalog: &ItemCatalog,
    item: ItemRef,
    record: ItemRecord,
    info: &ItemInfo,
) -> Result<ItemEdit, &'static str> {
    let uses = record
        .base_fields()
        .and_then(|fields| fields.uses)
        .unwrap_or(1);
    if uses <= 0 {
        return Err("fire item has no uses left");
    }
    let mut edit = consume(item);
    if uses > 1 {
        edit.insert = Some(catalog.with_item_uses(&record, uses - 1)
            .ok_or("could not update fire item uses")?);
    } else if info.script.keep_on_deplete {
        // Stock DrainableComboItem.Use returns before recalculating retained empty items.
        edit.insert = Some(record.with_uses(0).ok_or("could not update fire item uses")?);
    }
    Ok(edit)
}

/// The legacy type caps from camping_fuel.lua, with tinder caps taking precedence.
fn legacy_fuel(name: &str) -> (f64, bool, bool) {
    match name {
        "RippedSheets" | "RippedSheetsDirty" | "SheetPaper2" | "ToiletPaper" | "Money"
        | "CardDeck" | "Paperbag_Spiffos" | "PaperBag" | "Paperbag_Jays" | "PaperNapkins"
        | "PaperNapkins2" | "StockCertificate" | "Paperwork" | "TongueDepressor" | "GraphPaper"
        | "Card_Birthday" | "Card_Christmas" | "Card_Christmas2" | "Card_Easter"
        | "Card_Halloween" | "Card_Hanukkah" | "Card_LunarYear" | "Card_StPatrick"
        | "Card_Sympathy" | "Card_Valentine" | "LetterHandwritten" | "Note" | "Chopsticks"
        | "IndexCard" | "RecipeClipping" | "MenuCard" => (5.0, true, true),
        "Sheet"
        | "Twigs"
        | "Wallpaper_BeigeStripe"
        | "Wallpaper_BlackFloral"
        | "Wallpaper_BlueStripe"
        | "Wallpaper_GreenDiamond"
        | "Wallpaper_GreenFloral"
        | "Wallpaper_PinkChevron"
        | "Wallpaper_PinkFloral" => (15.0, true, true),
        "Plasticbag" | "GroceryBag1" | "GroceryBag2" | "GroceryBag3" | "GroceryBag4" => {
            (1.0, true, true)
        }
        "Tissue" => (2.0, true, true),
        "IDcard" | "IDcard_Female" | "IDcard_Male" | "Photo_Old" => (2.5, true, true),
        "Photo_Secret" => (2.5, true, false),
        "Phonebook" => (30.0, true, true),
        "Paperback" => (10.0, true, true),
        "Charcoal" | "CharcoalCrafted" | "Pinecone" | "DryFirestarterBlock" => (30.0, false, true),
        "Log" => (360.0, false, true),
        "PercedWood" | "Plank" => (120.0, false, true),
        "WoodenStick" | "WoodenStick2" | "BBQStarterFluid" => (15.0, false, true),
        "TreeBranch" | "TreeBranch2" | "GuitarAcoustic" => (60.0, false, true),
        "UnusableWood" => (84.0, false, true),
        "LighterFluid" => (5.0, false, true),
        name if name
            .strip_prefix("trash_01_")
            .and_then(|index| index.parse::<u8>().ok())
            .is_some_and(|index| index < 54) =>
        {
            (15.0, true, true)
        }
        _ => (f64::INFINITY, false, false),
    }
}

fn fuel_minutes(info: &ItemInfo, item: &ItemRecord, as_tinder: bool) -> Option<f64> {
    let script = &info.script;
    let name = info.full_type.rsplit_once('.')?.1;
    let (type_cap, listed_tinder, listed_fuel) = legacy_fuel(name);
    let category = matches!(script.kind.as_str(), "clothing" | "literature" | "map");
    let valid = if as_tinder {
        category || listed_tinder || has_tag(info, "base:isfiretinder")
    } else {
        category || listed_fuel || script.fire_fuel_ratio > 0.0 || has_tag(info, "base:isfirefuel")
    };
    if !valid {
        return None;
    }
    let ratio = if script.fire_fuel_ratio > 0.0 {
        f64::from(script.fire_fuel_ratio)
    } else if category || script.kind == "container" {
        0.25
    } else {
        2.0 / 3.0
    };
    let weight = item
        .base_fields()
        .and_then(|fields| fields.weight)
        .unwrap_or(script.weight);
    let cap = if category { 15.0 } else { type_cap };
    Some((f64::from(weight) * ratio * 60.0).clamp(0.0, cap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_proto::inventory::ContainerId;
    use nec_proto::services::{put_i16, put_i32, put_utf};
    use nec_proto::PacketType;

    fn seed(game: &mut Game, bag: &ContainerId, name: &str) -> i32 {
        let registry = game.inventory.catalog().lookup(name).unwrap();
        let id = game.inventory.allocate_container_id();
        let item = game.inventory.build_item(registry, id).unwrap();
        game.inventory.insert_item(bag, item).unwrap();
        id
    }

    fn request(game: &mut Game, id: u8, kind: &str, object: ObjectRef, items: &[(&str, i32)]) {
        request_with_floor_tank(game, id, kind, object, items, None);
    }

    fn request_with_floor_tank(
        game: &mut Game,
        id: u8,
        kind: &str,
        object: ObjectRef,
        items: &[(&str, i32)],
        floor_tank: Option<ObjectRef>,
    ) {
        let mut packet = vec![id, 1, 0, 0];
        put_utf(&mut packet, kind);
        put_utf(&mut packet, "");
        put_i32(
            &mut packet,
            (items.len() + 3 + usize::from(floor_tank.is_some())) as i32,
        );
        packet.push(1);
        put_utf(&mut packet, "character");
        packet.extend([8, 0, 0, 0]);
        let target = if kind == "ISBBQAddFuel" {
            "fireplace"
        } else {
            "bbq"
        };
        let mut write_ref = |name, object: ObjectRef| {
            packet.push(1);
            put_utf(&mut packet, name);
            packet.extend([7, 1]);
            put_i16(&mut packet, object.index);
            put_i32(&mut packet, object.x);
            put_i32(&mut packet, object.y);
            packet.push(object.z as u8);
        };
        write_ref(target, object);
        if let Some(tank) = floor_tank {
            write_ref("tank", tank);
        }
        for &(name, id) in items {
            packet.push(1);
            put_utf(&mut packet, name);
            packet.extend([6, 7, 0, 0]); // item in player inventory, slot zero
            put_i32(&mut packet, id);
        }
        packet.push(1);
        put_utf(&mut packet, "fuelAmt");
        packet.push(2);
        packet.extend(999_f64.to_be_bytes()); // forged fuel value must have no effect
        game.on_net_timed_action("127.0.0.1:16261".parse().unwrap(), 1, &packet);
    }

    #[test]
    fn editor_fuel_permissions_fixture_identity_and_failure() {
        use super::super::{Campfire, CAMP_SYSTEM};
        use nec_game::fixtures::store_with_failure_injection;
        use nec_proto::table::{Command, Value};

        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 42));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_fires("").unwrap();
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        let login = nec_proto::Login {
            username: "fireuser".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(0, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.prepare_character(0, "fireuser", 0, &[], &[], &[]).unwrap();
        game.mark_services_joined(0);
        game.slots.insert(0, 0);

        // Native 42.23.0 setFuel requests from 20261229-184334-stock3-restart.
        let decode = |hex: &str| (0..hex.len()).step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i+2],16).unwrap()).collect::<Vec<_>>();
        let fp = decode("00000966697265706c61636500077365744675656c0100000004000001780140c50d8000000000000001790140c26180000000000000017a0100000000000000000000076675656c416d74014051800000000000");
        let bbq = decode("00000362627100077365744675656c0100000004000001780140c4c30000000000000001790140c40680000000000000017a0100000000000000000000076675656c416d74014051800000000000");
        let saved = |g: &Game, at: At| g.fires.authored.fixtures.iter()
            .find_map(|(&(site, _, _), s)| (site == at).then_some(s.fuel));
        let hearth = (10779, 9411, 0);
        let grill = (10630, 10253, 0);
        game.positions.insert(0, (10778., 9412., 0.));
        game.on_client_command(0, &fp);
        assert_eq!(saved(&game, hearth), None);
        game.console_command("setrole fireuser admin");
        game.on_client_command(0, &bbq);
        assert_eq!(saved(&game, grill), None);
        fail();
        game.on_client_command(0, &fp);
        assert_eq!(saved(&game, hearth), None);
        let mut invalid = Command::decode(&fp).unwrap();
        invalid.module = "bbq".into();
        assert_eq!(game.editor_fuel(0, &invalid), None);
        invalid.module = "fireplace".into();
        for bad in [101., -1., f64::NAN, f64::INFINITY] {
            invalid.args[3].1 = Value::Number(bad);
            assert_eq!(game.editor_fuel(0, &invalid), None);
        }
        game.on_client_command(0, &fp);
        assert_eq!(saved(&game, hearth), Some(70));
        game.positions.insert(0, (10630., 10252., 0.));
        game.on_client_command(0, &bbq);
        assert_eq!(saved(&game, grill), Some(70));
        game.fires.authored.fixtures.clear();
        game.load_fires("").unwrap();
        assert_eq!(saved(&game, hearth), Some(70));
        assert_eq!(saved(&game, grill), Some(70));

        let at = (10760, 9423, 0);
        game.positions.insert(0, (10760., 9424., 0.));
        let camp = Campfire {
            id: 201, fuel: 72., lit: true, update: game.world_age,
            flame: None, flame_started: None,
        };
        game.commit_camp(at, Some(camp), &[]).unwrap();
        let global = |fuel| {
            let mut request = Command::decode(&fp).unwrap();
            request.module = CAMP_SYSTEM.into();
            request.args[0].1 = Value::Number(at.0.into());
            request.args[1].1 = Value::Number(at.1.into());
            request.args[3].1 = Value::Number(fuel);
            let mut bytes = vec![0, 2];
            bytes.extend(request.encode_server());
            bytes
        };
        game.on_global_objects(0, &global(32.5));
        assert_eq!(game.fires.campfires[&at].fuel, 32.5);
        assert!(game.fires.campfires[&at].lit);
        fail();
        game.on_global_objects(0, &global(0.));
        assert!(game.fires.campfires[&at].lit);
        game.on_global_objects(0, &global(0.));
        assert!(!game.fires.campfires[&at].lit);
        game.console_command("setrole fireuser user");
        game.on_global_objects(0, &global(99.));
        assert_eq!(game.fires.campfires[&at].fuel, 0.);
    }

    fn grill_game(at: At, sprite: i32) -> (Game, ObjectRef, Fixture, Kind) {
        let media = nec_game::find_media_dir().expect("grill requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_fires("").unwrap();
        game.prepare_character(1, "grill-tester", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        game.positions
            .insert(1, (at.0 as f32 - 0.5, at.1 as f32 + 0.5, at.2 as f32));
        let square = game.site(at).unwrap();
        let live = square.sprites.iter().position(|&id| id == sprite).unwrap();
        let object = ObjectRef {
            index: live as i16,
            x: at.0,
            y: at.1,
            z: at.2 as i8,
        };
        let fixture = (at, square.legacy_object_index(live), sprite);
        let kind = game.authored_fire_kind(sprite).unwrap();
        (game, object, fixture, kind)
    }

    fn act(game: &mut Game, id: u8, kind: &str, object: ObjectRef, items: &[(&str, i32)]) {
        request(game, id, kind, object, items);
        finish_actions(game);
    }

    fn finish_actions(game: &mut Game) {
        game.skew_ms += 3000;
        game.tick();
    }

    fn streamed_grill(game: &mut Game, (x, y, z): At, index: i16) -> (i32, ObjectBody) {
        let (wx, wy) = (x.div_euclid(8), y.div_euclid(8));
        let chunk = game.map.as_ref().unwrap().chunk(wx, wy).unwrap();
        let (_, sprite, body) = game
            .dynamic_chunk_objects(wx, wy, &chunk)
            .into_iter()
            .find(|(pos, _, _)| {
                pos.index == index as usize
                    && pos.z == z
                    && i32::from(pos.x) == x.rem_euclid(8)
                    && i32::from(pos.y) == y.rem_euclid(8)
            })
            .unwrap();
        (sprite, body)
    }

    #[test]
    fn authored_petrol_ignition_requires_fuel_and_spends_one_tenth_litre() {
        let (mut game, object, fixture, kind) = grill_game((10779, 9411, 0), 166_912);
        game.positions.insert(1, (10779.5, 9412.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let starter = seed(&mut game, &bag, "Base.Lighter");
        let registry = game.inventory.catalog().lookup("Base.PetrolCan").unwrap();
        let petrol = game.inventory.allocate_container_id();
        let item = game.inventory.build_item(registry, petrol).unwrap();
        let fluid = nec_proto::fluid::FluidContainer::filled(10.0, "GasCan", "Petrol", 0.5).unwrap();
        game.inventory.insert_item(&bag, fluid.write_item(&item).unwrap()).unwrap();

        let read = |game: &mut Game| {
            let item = game.own_inventory_item(1, &bag, petrol).unwrap();
            game.inventory_fluid(&item).unwrap().amount()
        };
        let items = [("lighter", starter), ("petrol", petrol)];
        act(&mut game, 1, "ISBBQLightFromPetrol", object, &items);
        assert_eq!(read(&mut game), 0.5);
        assert!(!game.authored_fire_state(fixture, kind).lit);

        let log = seed(&mut game, &bag, "Base.Log");
        act(&mut game, 2, "ISBBQAddFuel", object, &[("item", log)]);
        let before = game.authored_fire_state(fixture, kind).fuel;
        act(&mut game, 3, "ISBBQLightFromPetrol", object, &items);
        let state = game.authored_fire_state(fixture, kind);
        assert!(state.lit);
        assert_eq!(state.fuel, before);
        assert!((read(&mut game) - 0.4).abs() < 0.00001);
    }

    #[test]
    fn instant_kindling_finishes_before_the_first_event_and_reset_restores_the_timer() {
        use crate::game::Effect;

        let (mut game, object, fixture, kind) = grill_game((10779, 9411, 0), 166_912);
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        let login = nec_proto::Login {
            username: "fireuser".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(1);
        game.positions.insert(1, (10779.5, 9412.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let log = seed(&mut game, &bag, "Base.Log");
        let plank = seed(&mut game, &bag, "Base.PercedWood");
        let stick = seed(&mut game, &bag, "Base.TreeBranch2");
        let items = [("plank", plank), ("item", stick)];
        act(&mut game, 1, "ISBBQAddFuel", object, &[("item", log)]);
        game.console_command("setrole fireuser admin");
        game.on_role_packet(1, nec_proto::PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 13]);
        assert!(game.instant_actions_enabled(1));
        let original = game.authored_fire_state(fixture, kind);
        request(&mut game, 2, "ISBBQLightFromKindle", object, &items);
        let Effect::Fire(job) = &game.timed[0].effect else { panic!() };
        assert_eq!(job.duration, 20);
        let end = game.timed[0].due_ms;
        game.finish_after_animals(end - 1);
        assert_eq!(game.timed.len(), 1);
        game.finish_after_animals(end);
        assert!(game.timed.is_empty());
        assert_eq!(game.authored_fire_state(fixture, kind), original);
        assert!(game.own_inventory_item(1, &bag, stick).is_some());
        assert!(game.own_inventory_item(1, &bag, plank).is_some());

        game.on_role_packet(1, nec_proto::PacketType::Cheats, &[0, 0, 0, 0, 0, 0]);
        assert!(!game.instant_actions_enabled(1));
        request(&mut game, 3, "ISBBQLightFromKindle", object, &items);
        let Effect::Fire(job) = &game.timed[0].effect else { panic!() };
        assert_eq!(job.duration, 30_000);
        game.finish_after_animals(game.timed[0].due_ms);
        assert_eq!(game.timed.len(), 1);
    }

    #[test]
    fn authored_kindling_waits_then_lights_or_breaks_the_native_stick() {
        use crate::game::Effect;
        use nec_game::loot::Rng;

        let (mut game, object, fixture, kind) = grill_game((10779, 9411, 0), 166_912);
        game.positions.insert(1, (10779.5, 9412.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let log = seed(&mut game, &bag, "Base.Log");
        let plank = seed(&mut game, &bag, "Base.PercedWood");
        let stick = seed(&mut game, &bag, "Base.TreeBranch2");
        let items = [("plank", plank), ("item", stick)];
        let light_seed = (0..1000).find(|&seed| Rng::new(seed).below(30) == 0).unwrap();
        let break_seed = (0..1000).find(|&seed| {
            let mut rng = Rng::new(seed);
            rng.below(30) != 0 && rng.below(30) == 0
        }).unwrap();
        let set_checks = |game: &mut Game, checks| {
            let Effect::Fire(job) = &mut game.timed.last_mut().unwrap().effect else {
                panic!("expected a timed fire job");
            };
            let super::super::Operation::Authored(job) = &mut job.operation else {
                panic!("expected an authored fire job");
            };
            job.kindling_mut().unwrap().0.checks = checks;
        };
        act(&mut game, 1, "ISBBQAddFuel", object, &[("item", log)]);
        request(&mut game, 2, "ISBBQLightFromKindle", object, &items);
        set_checks(&mut game, 58);
        game.bite_rng = Rng::new(light_seed);
        finish_actions(&mut game);
        assert!(!game.authored_fire_state(fixture, kind).lit);
        assert_eq!(game.bodies[&1].condition.stats[nec_proto::health::ENDURANCE], 1.0);
        finish_actions(&mut game);
        assert!(game.authored_fire_state(fixture, kind).lit);
        assert!(game.own_inventory_item(1, &bag, stick).is_some());

        act(&mut game, 3, "ISBBQExtinguish", object, &[]);
        request(&mut game, 4, "ISBBQLightFromKindle", object, &items);
        set_checks(&mut game, 59);
        game.bite_rng = Rng::new(break_seed);
        finish_actions(&mut game);
        assert!(!game.authored_fire_state(fixture, kind).lit);
        assert!(game.own_inventory_item(1, &bag, stick).is_none());
        assert!(game.own_inventory_item(1, &bag, plank).is_some());
    }

    #[test]
    fn hot_fireplace_empties_petrol_without_starting_square_fire() {
        let at @ (x, y, z) = (10779, 9411, 0);
        let (mut game, object, _, _) = grill_game(at, 166_912);
        game.positions.insert(1, (10779.5, 9412.5, 0.0));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let log = seed(&mut game, &bag, "Base.Log");
        let lighter = seed(&mut game, &bag, "Base.Lighter");
        let tissue = seed(&mut game, &bag, "Base.Tissue");
        act(&mut game, 1, "ISBBQAddFuel", object, &[("item", log)]);
        act(&mut game, 2, "ISBBQLightFromLiterature", object, &[("item", tissue), ("lighter", lighter)]);
        let cooker = ContainerId::ObjectContainer { x, y, z: z as i8, index: object.index, container_index: 0 };
        let id = game.inventory.allocate_container_id();
        let registry = game.inventory.catalog().lookup("Base.Pot").unwrap();
        let pot = game.inventory.build_item(registry, id).unwrap();
        let petrol = nec_proto::fluid::FluidContainer::filled(1.5, "Pot", "Petrol", 0.5).unwrap();
        game.inventory.insert_item(&cooker, petrol.write_item(&pot).unwrap()).unwrap();
        game.outbox.clear();
        game.advance_stoves(0.5);
        let vessel = game.inventory.items_in(&cooker).unwrap().into_iter().find(|item| item.id() == id).unwrap();
        assert_eq!(nec_proto::fluid::FluidContainer::from_item(&vessel).unwrap().amount(), 0.0);
        assert!(!game.outbox.iter().any(|out| out.kind == PacketType::StartFire));
        assert!(game.outbox.iter().any(|out| out.kind == PacketType::ItemStats));
    }

    #[test]
    fn authored_raw_food_uses_observed_minutes_and_persists_burns_and_replacements() {
        use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};

        let at @ (x, y, z) = (10779, 9411, 0);
        let (mut game, object, _, _) = grill_game(at, 166_912);
        game.positions.insert(1, (10779.5, 9412.5, 0.0));
        game.set_sandbox(game.sandbox.clone().overridden_by("ElecShutModifier = -1,"));
        let bag = ContainerId::PlayerInventory { player: 1 };
        let cooker = ContainerId::ObjectContainer {
            x,
            y,
            z: z as i8,
            index: object.index,
            container_index: 0,
        };
        let egg = seed(&mut game, &bag, "Base.Egg");
        let popcorn = seed(&mut game, &bag, "Base.Popcorn");
        let bread = seed(&mut game, &bag, "Base.BreadSlices");
        let transfer = |game: &mut Game,
                        id,
                        items: &[i32],
                        source: &ContainerId,
                        destination: &ContainerId| {
            game.outbox.clear();
            let request = ItemTransaction {
                id,
                state: TransactionState::Request,
                player: 0,
                entries: items
                    .iter()
                    .map(|&item_id| TransactionEntry {
                        item_id,
                        source: source.clone(),
                        destination: destination.clone(),
                    })
                    .collect(),
                extra: None,
                direction: None,
                duration: None,
                offset: None,
            };
            game.on_item_transaction("127.0.0.1:16261".parse().unwrap(), 1, &request.encode());
            let accepted = ItemTransaction::decode(&game.outbox.last().unwrap().payload).unwrap();
            assert_eq!(accepted.state, TransactionState::Accept);
            game.tick_inventory_transfers(game.now_ms() + accepted.duration.unwrap() as u64 + 20);
            assert_eq!(
                ItemTransaction::decode(&game.outbox.last().unwrap().payload)
                    .unwrap()
                    .state,
                TransactionState::Done
            );
        };
        transfer(&mut game, 1, &[egg, popcorn, bread], &bag, &cooker);
        let log = seed(&mut game, &bag, "Base.Log");
        let lighter = seed(&mut game, &bag, "Base.Lighter");
        let tissue = seed(&mut game, &bag, "Base.Tissue");
        act(&mut game, 1, "ISBBQAddFuel", object, &[("item", log)]);
        act(
            &mut game,
            2,
            "ISBBQLightFromLiterature",
            object,
            &[("item", tissue), ("lighter", lighter)],
        );
        assert!(!game.appliance_powered(at));

        let mut now = game.now_ms() + 5001;
        let mut step = |game: &mut Game, minute| {
            let heaters = game.raw_food_heaters();
            let updates = game
                .inventory
                .process_appliance_food_with_cooking(
                    now,
                    [(x.div_euclid(8), y.div_euclid(8))].into(),
                    minute,
                    &heaters,
                )
                .unwrap();
            assert!(!game.inventory.appliance_pass_due(now + 5000));
            assert!(game.inventory.appliance_pass_due(now + 5001));
            now += 5001;
            updates
        };
        let food = |game: &mut Game, container: &ContainerId, id| {
            game.inventory
                .items_in(container)
                .unwrap()
                .into_iter()
                .find(|item| item.id() == id)
                .unwrap()
                .food()
                .unwrap()
        };
        for _ in 0..5 {
            step(&mut game, 0);
        }
        let warm = food(&mut game, &cooker, egg);
        assert_eq!(warm.heat, Some(1.8));
        assert_eq!(
            warm.cooking_time, None,
            "the native minute field starts at zero"
        );

        let updates = step(&mut game, 3);
        assert!(updates
            .cooking_stats
            .iter()
            .any(|(target, item)| target == &cooker && item.id() == egg));
        let first = food(&mut game, &cooker, egg);
        assert!((first.cooking_time.unwrap() - 1.2).abs() < 1e-5);
        step(&mut game, 3);
        assert_eq!(
            food(&mut game, &cooker, egg).cooking_time,
            first.cooking_time
        );
        step(&mut game, 9);
        assert!((food(&mut game, &cooker, egg).cooking_time.unwrap() - 2.4).abs() < 1e-5);
        step(&mut game, 11);
        let replacement = step(&mut game, 12);
        let cooked = food(&mut game, &cooker, egg);
        assert!(cooked.cooked && !cooked.burnt);
        assert!((cooked.cooking_time.unwrap() - 4.8).abs() < 1e-5);
        assert!(replacement.notices.iter().any(|notice| matches!(&notice.change,
            nec_game::inventory::Change::Remove { container, ids } if container == &cooker && ids == &[bread])));
        let items = game.inventory.items_in(&cooker).unwrap();
        let toast = game.inventory.catalog().lookup("Base.Toast").unwrap();
        assert!(!items.iter().any(|item| item.id() == bread));
        assert_eq!(
            items
                .iter()
                .filter(|item| item.registry_id() == toast)
                .count(),
            1
        );
        let toast_id = items
            .iter()
            .find(|item| item.registry_id() == toast)
            .unwrap()
            .id();
        step(&mut game, 13);
        assert!(food(&mut game, &cooker, toast_id).cooked);
        let baked = food(&mut game, &cooker, popcorn);
        assert!(baked.cooked && !baked.burnt);
        assert!((baked.cooking_time.unwrap() - 6.0).abs() < 1e-5);
        for minute in 14..=25 {
            step(&mut game, minute);
            if minute == 17 {
                let burnt = food(&mut game, &cooker, popcorn);
                assert!(burnt.burnt && !burnt.cooked);
                assert!((burnt.cooking_time.unwrap() - 10.8).abs() < 1e-5);
            }
        }
        for id in [egg, popcorn] {
            let burnt = food(&mut game, &cooker, id);
            assert!(burnt.burnt && !burnt.cooked);
        }
        assert!((food(&mut game, &cooker, egg).cooking_time.unwrap() - 20.4).abs() < 1e-5);
        let key = nec_persist::Key::ObjectContainer {
            x,
            y,
            z,
            object: object.index,
            container: 0,
        };
        let saved = game.inventory.store().get(&key).unwrap();
        let stored = ItemContainerData::decode(&saved).unwrap();
        assert!(stored
            .items
            .iter()
            .any(|item| item.id() == egg && item.food().unwrap().burnt));
        assert!(stored.items.iter().any(|item| item.registry_id() == toast));

        transfer(&mut game, 2, &[egg], &cooker, &bag);
        let carried = food(&mut game, &bag, egg);
        assert_eq!(carried.heat, Some(1.8));
        let updates = step(&mut game, 26);
        for (container, item) in updates.cooking_stats {
            game.publish_cooking_stats(container, item);
        }
        assert!(game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::ItemStats
                && message.target == crate::game::Target::Player(1)));
        let cooling = food(&mut game, &bag, egg);
        assert!(cooling.heat.unwrap() < 1.8 && cooling.burnt);
    }

    #[test]
    fn authored_combustion_containers_heat_and_cool_stock_fluid_vessels() {
        use nec_proto::fluid::FluidContainer;
        use nec_proto::inventory::{ItemTransaction, TransactionEntry, TransactionState};

        let (mut game, _, _, _) = grill_game((10779, 9411, 0), 166_912);
        game.set_sandbox(game.sandbox.clone().overridden_by("ElecShutModifier = -1,"));
        let player = ContainerId::PlayerInventory { player: 1 };
        let peer = "127.0.0.1:16261".parse().unwrap();
        let transfer = |game: &mut Game,
                        id,
                        items: &[i32],
                        source: &ContainerId,
                        destination: &ContainerId| {
            game.outbox.clear();
            let request = ItemTransaction {
                id,
                state: TransactionState::Request,
                player: 0,
                entries: items
                    .iter()
                    .map(|&item_id| TransactionEntry {
                        item_id,
                        source: source.clone(),
                        destination: destination.clone(),
                    })
                    .collect(),
                extra: None,
                direction: None,
                duration: None,
                offset: None,
            };
            game.on_item_transaction(peer, 1, &request.encode());
            let accept = ItemTransaction::decode(&game.outbox.last().unwrap().payload).unwrap();
            assert_eq!(accept.state, TransactionState::Accept);
            game.skew_ms += accept.duration.unwrap() as u64 + 20;
            game.tick();
            assert_eq!(
                ItemTransaction::decode(&game.outbox.last().unwrap().payload)
                    .unwrap()
                    .state,
                TransactionState::Done
            );
        };
        let mut action_id = 1;
        for (at @ (x, y, z), sprite, stand, solid_fuel) in [
            (
                (10779, 9411, 0),
                166_912,
                (10779.5, 9412.5),
                Some("Base.Log"),
            ),
            ((10835, 9476, 0), 17, (10835.5, 9477.5), Some("Base.Log")),
            (
                (10710, 9379, 0),
                35,
                (10709.5, 9379.5),
                Some("Base.Charcoal"),
            ),
            ((10722, 9452, 0), 38, (10721.5, 9452.5), None),
        ] {
            game.positions.insert(1, (stand.0, stand.1, z as f32));
            assert!(!game.appliance_powered(at));
            let square = game.site(at).unwrap();
            let index = square.sprites.iter().position(|&id| id == sprite).unwrap() as i16;
            let object = ObjectRef {
                index,
                x,
                y,
                z: z as i8,
            };
            let container = ContainerId::ObjectContainer {
                x,
                y,
                z: z as i8,
                index,
                container_index: 0,
            };
            let build_pot = |game: &mut Game, filled| {
                let registry = game.inventory.catalog().lookup("Base.Pot").unwrap();
                let id = game.inventory.allocate_container_id();
                let mut record = game.inventory.build_item(registry, id).unwrap();
                if filled {
                    record = FluidContainer::filled(1.5, "Pot", "TaintedWater", 1.0)
                        .unwrap()
                        .write_item(&record)
                        .unwrap();
                }
                game.inventory.insert_item(&player, record).unwrap();
                id
            };
            let wet = build_pot(&mut game, true);
            let empty = build_pot(&mut game, false);
            let microwave_only = seed(&mut game, &player, "Base.HairDyeCommon");
            let dry_food = seed(&mut game, &player, "Base.Steak");
            let batch = [wet, empty, microwave_only, dry_food];
            transfer(&mut game, action_id as i8, &batch, &player, &container);
            action_id += 1;
            game.advance_stoves(2.0);
            assert_eq!((game.item_heat(wet), game.item_heat(empty)), (1.0, 1.0));

            if let Some(name) = solid_fuel {
                let fuel = seed(&mut game, &player, name);
                act(
                    &mut game,
                    action_id,
                    "ISBBQAddFuel",
                    object,
                    &[("item", fuel)],
                );
                action_id += 1;
                let lighter = seed(&mut game, &player, "Base.Lighter");
                let tissue = seed(&mut game, &player, "Base.Tissue");
                act(
                    &mut game,
                    action_id,
                    "ISBBQLightFromLiterature",
                    object,
                    &[("item", tissue), ("lighter", lighter)],
                );
            } else {
                act(&mut game, action_id, "ISBBQToggle", object, &[]);
            }
            action_id += 1;
            game.outbox.clear();
            game.advance_stoves(0.1);
            assert!((game.item_heat(wet) - 1.54).abs() < 1e-6);
            assert!(!game
                .outbox
                .iter()
                .any(|message| message.kind == PacketType::ItemStats));
            game.advance_stoves(1.0);
            assert_eq!((game.item_heat(wet), game.item_heat(empty)), (1.8, 1.8));
            assert_eq!(
                (game.item_heat(microwave_only), game.item_heat(dry_food)),
                (1.0, 1.0)
            );
            let heated: Vec<_> = game
                .outbox
                .iter()
                .filter(|message| message.kind == PacketType::ItemStats)
                .collect();
            assert!(!heated.is_empty());
            for message in heated {
                let mut reader = nec_proto::Reader::new(&message.payload);
                let expected_container = container.encode();
                assert_eq!(
                    reader.take(expected_container.len()).unwrap(),
                    expected_container
                );
                assert_eq!(reader.i32().unwrap(), wet);
                assert_eq!(
                    message.payload[message.payload.len() - 6..],
                    [1.8_f32.to_be_bytes().as_slice(), &[0, 0]].concat()
                );
            }

            transfer(&mut game, action_id as i8, &[wet], &container, &player);
            action_id += 1;
            assert_eq!(game.item_heat(wet), 1.8);
            let pot = game.own_inventory_item(1, &player, wet).unwrap();
            let fluid = FluidContainer::from_item(&pot).unwrap();
            assert_eq!(fluid.ingredients().collect::<Vec<_>>(), [(Some("Water"), 1.0)]);
            game.advance_stoves(0.1);
            assert!((game.item_heat(wet) - 1.512).abs() < 1e-6);
            game.advance_stoves(1.0);
            assert_eq!(game.item_heat(wet), 1.0);
            assert_eq!(game.item_heat(empty), 1.8);

            if sprite == 166_912 {
                transfer(&mut game, action_id as i8, &[wet], &player, &container);
                action_id += 1;
                game.advance_stoves(1.0);
                let floor = ContainerId::Floor {
                    x,
                    y: y + 1,
                    z: z as i8,
                    squares: Vec::new(),
                };
                transfer(&mut game, action_id as i8, &[wet], &container, &floor);
                action_id += 1;
                game.advance_stoves(0.1);
                assert!((game.item_heat(wet) - 1.7952).abs() < 1e-6);
                transfer(&mut game, action_id as i8, &[wet], &floor, &player);
                action_id += 1;
                let carried = game.item_heat(wet);
                assert!(carried > 1.4);
                game.advance_stoves(0.1);
                assert!((game.item_heat(wet) - (carried - 0.288)).abs() < 1e-6);
            }

            let stop = if solid_fuel.is_some() {
                "ISBBQExtinguish"
            } else {
                "ISBBQToggle"
            };
            act(&mut game, action_id, stop, object, &[]);
            action_id += 1;
            game.advance_stoves(1.0);
            assert_eq!(game.item_heat(empty), 1.0);
        }
    }

    #[test]
    fn authored_charcoal_actions_match_stock_burn_smoulder_and_recipe_gate() {
        let at = (10710, 9379, 0);
        let (mut game, object, fixture, kind) = grill_game(at, 35);
        assert_eq!(object.index, 1);
        assert_eq!(fixture.1, 2);
        assert_eq!(
            streamed_grill(&mut game, at, object.index),
            (fixture.2, kind.barbecue_save(State::default()).body())
        );
        let container = game
            .inventory
            .object_containers(at.0, at.1, at.2, object.index)
            .unwrap();
        assert_eq!(
            (container[0].kind.as_str(), container[0].capacity),
            ("barbecue", 15)
        );
        let bag = ContainerId::PlayerInventory { player: 1 };
        let charcoal = seed(&mut game, &bag, "Base.Charcoal");
        request(&mut game, 1, "ISBBQAddFuel", object, &[("item", charcoal)]);
        let stance = game.positions[&1];
        game.positions.insert(1, (stance.0, stance.1, 1.0));
        finish_actions(&mut game); // actor changed floors after the server accepted the request
        assert!(game.own_inventory_item(1, &bag, charcoal).is_some());
        assert_eq!(game.authored_fire_state(fixture, kind).fuel, 0);

        game.positions.insert(1, stance);
        act(&mut game, 2, "ISBBQAddFuel", object, &[("item", charcoal)]);
        assert_eq!(game.authored_fire_state(fixture, kind).fuel, 30);
        assert!(game.own_inventory_item(1, &bag, charcoal).is_none());
        assert!(!game.open_fire_near(1));
        act(&mut game, 3, "ISBBQAddFuel", object, &[("item", charcoal)]);
        assert_eq!(game.authored_fire_state(fixture, kind).fuel, 30);
        let lighter = seed(&mut game, &bag, "Base.Lighter");
        let tinder = seed(&mut game, &bag, "Base.Tissue");
        act(
            &mut game,
            4,
            "ISBBQLightFromLiterature",
            object,
            &[("lighter", lighter), ("item", tinder)],
        );
        let lit = game.authored_fire_state(fixture, kind);
        assert_eq!((lit.fuel, lit.lit), (31, true));
        assert!(game.open_fire_near(1));
        assert_eq!(
            game.local_fire_heat([at.0 - 1, at.1, at.2], 5.0, 4.0),
            (5.0, 4.0)
        );

        game.world_age = lit.last_update + 2.0 / 60.0;
        game.tick_authored_fires(game.world_age);
        assert_eq!(game.authored_fire_state(fixture, kind).fuel, 29);
        act(&mut game, 5, "ISBBQExtinguish", object, &[]);
        let stopped = game.authored_fire_state(fixture, kind);
        assert_eq!(
            (stopped.lit, stopped.minutes_since_extinguished),
            (false, 0)
        );
        assert!(!game.open_fire_near(1));
        let state_at = |state: State| {
            kind.barbecue_save(state)
                .encode_state_change(at.0, at.1, at.2, object.index)
        };
        assert_eq!(&state_at(stopped)[22..], &[0, 0, 0]);
        game.outbox.clear();
        game.tick_authored_fires(stopped.last_update + 1.0 / 60.0);
        let smouldering = game.authored_fire_state(fixture, kind);
        assert_eq!(
            (smouldering.fuel, smouldering.minutes_since_extinguished),
            (28, 1)
        );
        assert_eq!(&state_at(smouldering)[22..], &[0, 0, 1]);
        assert!(game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::ObjectChange
                && message.payload == state_at(smouldering)));
        game.tick_authored_fires(stopped.last_update + 21.0 / 60.0);
        let stopped = game.authored_fire_state(fixture, kind);
        assert_eq!(
            (
                stopped.fuel,
                stopped.lit,
                stopped.minutes_since_extinguished
            ),
            (19, false, -1)
        );
    }

    #[test]
    fn propane_rechecks_main_inventory_and_item_type_before_replacing_a_tank() {
        let at = (10722, 9452, 0);
        let (mut game, object, fixture, kind) = grill_game(at, 38);
        let before = game.authored_fire_state(fixture, kind);
        let bag = ContainerId::PlayerInventory { player: 1 };
        let tank = seed(&mut game, &bag, PROPANE_TANK);
        let wrong = seed(&mut game, &bag, "Base.Battery");
        let job = |container, id| Job {
            object,
            fixture,
            operation: Operation::InsertTank(ItemRef(container, id)),
        };
        let pending = job(bag.clone(), tank);
        assert!(game.finish_authored_fire_action(1, job(bag.clone(), wrong)).is_err());
        assert!(game.finish_authored_fire_action(
            1, job(ContainerId::PlayerInventory { player: 2 }, tank),
        ).is_err());
        let pack = seed(&mut game, &bag, "Base.Bag_BigHikingBag");
        let nested = ContainerId::InventoryContainer { player: 1, world_item_id: pack };
        let moved = game.inventory.remove_item(&bag, tank).unwrap();
        game.inventory.insert_item(&nested, moved).unwrap();
        assert!(game.own_inventory_item(1, &nested, tank).is_some());
        assert!(game.finish_authored_fire_action(1, job(nested.clone(), tank)).is_err());
        assert!(game.finish_authored_fire_action(1, pending).is_err());
        assert!(game.own_inventory_item(1, &nested, tank).is_some());
        let after = game.authored_fire_state(fixture, kind);
        assert_eq!((after.has_tank, after.lit, after.fuel), (before.has_tank, before.lit, before.fuel));
        assert!(game.inventory.floor_items_at((10721, 9452, 0)).is_empty());
        assert!(game.own_inventory_item(1, &bag, wrong).is_some());
    }

    #[test]
    fn installed_camping_fuel_ratios_and_tinder_tags_match_42_23() {
        let (mut game, ..) = grill_game((10722, 9452, 0), 38);
        let bag = ContainerId::PlayerInventory { player: 1 };
        for (name, minutes, fuel, tinder, remaining) in [
            ("Base.Tissue", 1.5, true, true, None),
            ("Base.TissueBox", 1.5, true, false, Some(19)),
            ("Base.ToiletPaper", 0.75, true, true, Some(31)),
            ("Base.DryerLint", 0.4, false, true, None),
            ("Base.DryFirestarterBlock", 4.0, true, true, None),
        ] {
            let id = seed(&mut game, &bag, name);
            let record = game.own_inventory_item(1, &bag, id).unwrap();
            for (as_tinder, allowed) in [(false, fuel), (true, tinder)] {
                let result = game.camping_fuel_minutes(1, &record, as_tinder);
                assert_eq!(result.is_ok(), allowed, "{name} tinder={as_tinder}");
                if allowed {
                    assert!((result.unwrap() - minutes).abs() < 0.00001, "{name}");
                }
            }
            if fuel {
                let edit = game.camping_add_fuel_edit(ItemRef(bag.clone(), id), record).unwrap();
                assert_eq!(edit.remove, Some(id));
                assert_eq!(edit.insert.map(|item| item.base_fields().unwrap().uses.unwrap()), remaining);
            }
        }
    }

    #[test]
    fn authored_propane_save_preserves_the_fractional_update_hour() {
        let fixture = ((10722, 9452, 0), 1, 38);
        let kind = Kind::Propane { normal: 38, no_tank: 46 };
        let state = State {
            fuel: 599,
            has_tank: true,
            // Observed after a tank swap. The default JSON reader rounded up.
            last_update: 2.0984444444444446,
            ..State::default()
        };
        let bytes = write_state(fixture, kind, state).value.unwrap();
        let restored: (Fixture, State) = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored, (fixture, state));
    }

    #[test]
    fn authored_propane_swaps_a_carried_tank_and_claims_a_ground_tank_once() {
        let at = (10722, 9452, 0);
        let standing = (at.0 - 1, at.1, at.2);
        let (mut game, object, fixture, kind) = grill_game(at, 38);
        assert_eq!(object.index, 1);
        let initial = game.authored_fire_state(fixture, kind);
        assert!(initial.has_tank && !initial.lit && (0..=1200).contains(&initial.fuel));
        assert_eq!(
            streamed_grill(&mut game, at, object.index),
            (fixture.2, kind.barbecue_save(initial).body())
        );
        let container = game
            .inventory
            .object_containers(at.0, at.1, at.2, object.index)
            .unwrap();
        assert_eq!(
            (container[0].kind.as_str(), container[0].capacity),
            ("barbecuepropane", 15)
        );

        let bag = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup(PROPANE_TANK).unwrap();
        let uses = |item: &ItemRecord| item.base_fields().unwrap().uses.unwrap_or(1);
        let id = game.inventory.allocate_container_id();
        game.inventory
            .insert_item(&bag, ItemRecord::fresh_drainable(registry, id, 2500))
            .unwrap();
        act(
            &mut game,
            1,
            "ISBBQInsertPropaneTank",
            object,
            &[("tank", id)],
        );
        let mounted = game.authored_fire_state(fixture, kind);
        assert_eq!(
            (mounted.fuel, mounted.has_tank, mounted.lit),
            (600, true, false)
        );
        assert!(game.own_inventory_item(1, &bag, id).is_none());
        let floor = game.inventory.floor_items_at(standing);
        assert_eq!(floor.len(), 1);
        assert_eq!(
            uses(&floor[0].record),
            (initial.fuel as f32 / 0.24).round() as i32
        );
        assert_eq!(floor[0].offset, DROP_OFFSET);

        act(&mut game, 2, "ISBBQToggle", object, &[]);
        let lit = game.authored_fire_state(fixture, kind);
        assert!(lit.lit);
        assert!(game.open_fire_near(1));
        game.world_age = lit.last_update + 1.0 / 60.0;
        game.tick_authored_fires(game.world_age);
        assert_eq!(game.authored_fire_state(fixture, kind).fuel, 599);
        act(&mut game, 3, "ISBBQRemovePropaneTank", object, &[]);
        let empty = game.authored_fire_state(fixture, kind);
        assert_eq!((empty.fuel, empty.has_tank, empty.lit), (0, false, false));
        assert_eq!(
            streamed_grill(&mut game, at, object.index),
            (46, kind.barbecue_save(empty).body())
        );
        assert!(!game.open_fire_near(1));
        act(&mut game, 4, "ISBBQToggle", object, &[]);
        act(&mut game, 5, "ISBBQRemovePropaneTank", object, &[]);
        assert_eq!(game.authored_fire_state(fixture, kind), empty);
        let floor = game.inventory.floor_items_at(standing);
        assert_eq!(floor.len(), 2);
        assert_eq!(uses(&floor[1].record), 2496);
        let tank = ObjectRef {
            index: game
                .inventory
                .ground_objects(standing.0, standing.1, standing.2)
                .unwrap() as i16
                + 1,
            x: standing.0,
            y: standing.1,
            z: standing.2 as i8,
        };
        game.outbox.clear();
        for id in [6, 7] {
            request_with_floor_tank(
                &mut game,
                id,
                "ISBBQInsertPropaneTank",
                object,
                &[],
                Some(tank),
            );
        }
        finish_actions(&mut game);
        let restored = game.authored_fire_state(fixture, kind);
        assert_eq!(
            (restored.fuel, restored.has_tank, restored.lit),
            (599, true, false)
        );
        assert_eq!(game.inventory.floor_items_at(standing).len(), 1);
        assert_eq!(
            game.outbox
                .iter()
                .filter(|message| message.kind == PacketType::RemoveItemFromSquare)
                .count(),
            1
        );
        assert!(!game
            .outbox
            .iter()
            .any(|message| message.kind == PacketType::AddItemToMap));
        assert_eq!(
            streamed_grill(&mut game, at, object.index),
            (fixture.2, kind.barbecue_save(restored).body())
        );

        game.fires.authored.fixtures.clear();
        assert_eq!(game.authored_fire_state(fixture, kind), initial);
        game.load_authored_fires().unwrap();
        assert_eq!(game.authored_fire_state(fixture, kind), restored);
    }

    #[test]
    fn generated_burners_retain_their_bench_and_barbecue_state() {
        let (mut game, _, _, _) = grill_game((10779, 9411, 0), 166_912);
        game.positions.insert(1, (10213.5, 6795.5, 0.));
        game.update_loaded_server_cells();
        for (i, variant) in ["LightGreenBarrel", "OrangeBarrel", "DarkGreenBarrel", "MetalDrum"]
            .into_iter().enumerate()
        {
            let at = (10213 + i as i32, 6794, 0);
            let mut scene = crate::game::outdoor::Outdoor::default();
            scene.prop(&game, at, &format!("crafted_02_{}", 48 + i));
            scene.publish(&mut game, &format!("story:zone:test:burner{i}"), vec![]).unwrap();
            let index = game.site(at).unwrap().dynamic_index(0);
            let row = game.object_rows(at)[0].clone();
            let ObjectBody::Custom {
                class: nec_proto::map_object::CLASS_BARBECUE, special: true, header: 0x40, body,
            } = game.scene_device_body(at, index, &row, None).unwrap() else { panic!("{variant}") };
            let name = format!("Base.Charcoal_Burner_{variant}");
            assert!(body.windows(name.len()).any(|w| w == name.as_bytes()));
            assert!(body.windows(12).any(|w| w == b"woodcharcoal"));
            let ObjectBody::Custom { body: fire, .. } =
                game.scene_fire_body(at, row.id, row.sprite, None).unwrap() else { unreachable!() };
            assert!(body.ends_with(&fire));
        }
    }

    #[test]
    fn zone_grill_heats_food_in_its_dynamic_container() {
        let at @ (x, y, z) = (10213, 6794, 0);
        let (mut game, _, _, _) = grill_game((10779, 9411, 0), 166_912);
        game.positions.insert(1, (10213.5, 6795.5, 0.));
        game.update_loaded_server_cells();
        let mut scene = crate::game::outdoor::Outdoor::default();
        scene.prop(&game, at, "appliances_cooking_01_35");
        scene.publish(&mut game, "story:zone:test:egg", vec![]).unwrap();
        let index = game.site(at).unwrap().dynamic_index(0) as i16;
        assert_eq!(index, 2);
        let object = ObjectRef { index, x, y, z: 0 };
        let cooker = ContainerId::ObjectContainer { x, y, z: 0, index, container_index: 0 };
        let bag = ContainerId::PlayerInventory { player: 1 };
        let coal = seed(&mut game, &bag, "Base.Charcoal");
        let paper = seed(&mut game, &bag, "Base.SheetPaper2");
        let lighter = seed(&mut game, &bag, "Base.Lighter");
        act(&mut game, 1, "ISBBQAddFuel", object, &[("item", coal)]);
        act(&mut game, 2, "ISBBQLightFromLiterature", object, &[("item", paper), ("lighter", lighter)]);
        let egg = seed(&mut game, &cooker, "Base.Egg");
        let heaters = game.raw_food_heaters();
        assert_eq!(heaters[&(x, y, z, index)].temperature, 1.8);
        let mut now = game.now_ms();
        for minute in 0..10 {
            now += 5001;
            game.inventory.process_appliance_food_with_cooking(
                now, [(x.div_euclid(8), y.div_euclid(8))].into(), minute, &heaters,
            ).unwrap();
        }
        let item = game.inventory.items_in(&cooker).unwrap().into_iter()
            .find(|it| it.id() == egg).unwrap();
        assert!(item.food().unwrap().cooking_time.unwrap_or_default() > 4.);
    }

    #[test]
    fn zone_fire_devices_accept_native_fuel_and_restore_state() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_fires("").unwrap();
        game.prepare_character(1, "camp", 0, &[], &[], &[]).unwrap();
        game.slots.insert(1, 0);
        let bag = ContainerId::PlayerInventory { player: 1 };
        let mut scene = crate::game::outdoor::Outdoor::default();
        let sites = [
            ((3486, 6556, 0), "camping_03_16"),
            ((3486, 6557, 0), "camping_03_19"),
            ((3487, 6555, 0), "appliances_cooking_01_35"),
        ];
        for (at, sprite) in sites {
            scene.prop(&game, at, sprite);
        }
        game.positions.insert(1, (3487., 6556., 0.));
        game.update_loaded_server_cells();
        scene.publish(&mut game, "story:zone:test:fuel", vec![]).unwrap();
        let mut expected = Vec::new();
        for (i, (at @ (x, y, _), name)) in sites.into_iter().enumerate() {
            game.positions.insert(1, (x as f32 + 0.5, y as f32 + 1.5, 0.0));
            let index = game.site(at).unwrap().dynamic_index(0) as i16;
            let object = ObjectRef { index, x, y, z: 0 };
            let row = &game.object_rows(at)[0];
            assert_eq!(row.name, "Trash");
            assert!(game.authored_fire_kind(row.sprite).is_some(), "{name} {:?}", row.container());
            let fixture = game.authored_fire_target(1, object).expect(name);
            let kind = game.authored_fire_kind(fixture.2).unwrap();
            let before = streamed_grill(&mut game, at, index);
            let item = seed(&mut game, &bag, "Base.Charcoal");
            request(&mut game, i as u8 + 1, "ISBBQAddFuel", object, &[("item", item)]);
            finish_actions(&mut game);
            assert_eq!(game.authored_fire_state(fixture, kind).fuel, 30, "{name}");
            assert!(game.own_inventory_item(1, &bag, item).is_none());
            let after = streamed_grill(&mut game, at, index);
            assert_ne!(before, after);
            expected.push((at, index, after));
        }
        let mut restored = Game::new(game.inventory);
        restored.set_world(data.world.clone());
        restored.load_topology(None).unwrap();
        restored.load_fires("").unwrap();
        for (at, index, after) in expected {
            assert_eq!(streamed_grill(&mut restored, at, index), after);
        }
    }

    #[test]
    fn stock_fireplace_and_wood_stove_fuel_ignite_warm_and_extinguish() {
        let media =
            nec_game::find_media_dir().expect("fireplace fixture requires installed assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 29));
        game.set_world(data.world.clone());
        game.load_topology(Some(&media)).unwrap();
        game.load_fires("").unwrap();
        game.prepare_character(1, "fireplace-tester", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(1, 0);
        let bag = ContainerId::PlayerInventory { player: 1 };
        let impossible_log = seed(&mut game, &bag, "Base.Log");
        let lighter = seed(&mut game, &bag, "Base.Lighter");
        let mut action_id = 1;
        for ((x, y, z), sprite, kind) in [
            ((10779, 9411, 0), 166_912, "fireplace"),
            ((10835, 9476, 0), 17, "woodstove"),
        ] {
            game.positions
                .insert(1, (x as f32 + 0.5, y as f32 + 1.5, z as f32));
            let square = game.site((x, y, z)).unwrap();
            assert_eq!(square.room.as_deref(), Some("livingroom"));
            let live_index = square.sprites.iter().position(|&id| id == sprite).unwrap();
            let authored_index = square.legacy_object_index(live_index);
            let object = ObjectRef {
                index: live_index as i16,
                x,
                y,
                z: z as i8,
            };
            let fixture = ((x, y, z), authored_index, sprite);
            let chunk = data.world.chunk(x.div_euclid(8), y.div_euclid(8)).unwrap();
            let streamed = game.dynamic_chunk_objects(x.div_euclid(8), y.div_euclid(8), &chunk);
            let (_, _, body) = streamed
                .into_iter()
                .find(|(pos, id, _)| {
                    *id == sprite
                        && pos.index == live_index
                        && i32::from(pos.x) == x.rem_euclid(8)
                        && i32::from(pos.y) == y.rem_euclid(8)
                })
                .unwrap();
            assert_eq!(
                body,
                State::default().save().body(&ItemContainerData::new(
                    kind,
                    if kind == "fireplace" { 20 } else { 15 }
                ))
            );
            assert!(!game.open_fire_near(1));
            assert_eq!(
                game.local_fire_heat([x, y + 1, z], 22.0, 22.0),
                (22.0, 22.0)
            );

            let output = |game: &Game, state: State| {
                assert!(game.outbox.iter().any(|message| {
                    message.kind == PacketType::ObjectChange
                        && message.payload
                            == state.save().encode_state_change(x, y, z, object.index)
                }));
            };
            let logs = seed(&mut game, &bag, "Base.Log");
            let default_sandbox = game.sandbox.clone();
            game.set_sandbox(
                default_sandbox
                    .clone()
                    .overridden_by("MaximumFireFuelHours = 5,"),
            );
            request(
                &mut game,
                action_id,
                "ISBBQAddFuel",
                object,
                &[("item", logs)],
            );
            game.skew_ms += 3000;
            game.tick();
            assert_eq!(
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap()),
                State::default()
            );
            assert!(game.own_inventory_item(1, &bag, logs).is_some());
            game.set_sandbox(default_sandbox);
            action_id += 1;
            request(
                &mut game,
                action_id,
                "ISBBQAddFuel",
                object,
                &[("item", logs)],
            );
            game.skew_ms += 3000;
            game.tick();
            let added =
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap());
            assert_eq!((added.fuel, added.lit), (360, false));
            output(&game, added);
            assert!(game.own_inventory_item(1, &bag, logs).is_none());
            action_id += 1;

            request(
                &mut game,
                action_id,
                "ISBBQAddFuel",
                object,
                &[("item", impossible_log)],
            );
            game.skew_ms += 3000;
            game.tick();
            assert_eq!(
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap()),
                added
            );
            assert!(game.own_inventory_item(1, &bag, impossible_log).is_some());
            action_id += 1;

            let tinder = seed(&mut game, &bag, "Base.Tissue");
            let before = game
                .own_inventory_item(1, &bag, lighter)
                .unwrap()
                .base_fields()
                .unwrap()
                .uses
                .unwrap();
            request(
                &mut game,
                action_id,
                "ISBBQLightFromLiterature",
                object,
                &[("item", tinder), ("lighter", lighter)],
            );
            game.skew_ms += 3000;
            game.tick();
            let lit =
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap());
            assert_eq!((lit.fuel, lit.lit), (361, true));
            assert!(game.own_inventory_item(1, &bag, tinder).is_none());
            assert_eq!(
                game.own_inventory_item(1, &bag, lighter)
                    .unwrap()
                    .base_fields()
                    .unwrap()
                    .uses,
                Some(before - 1)
            );
            assert!(game.open_fire_near(1));
            output(&game, lit);
            assert_eq!(
                game.local_fire_heat([x, y + 1, z], 22.0, 22.0),
                (27.25, 27.25)
            );
            if kind == "woodstove" {
                assert_eq!(
                    game.local_fire_heat([x - 1, y + 1, z], 22.0, 22.0),
                    (22.0, 22.0)
                );
            }
            assert_eq!(
                game.local_fire_heat([x, y, z + 1], 22.0, 22.0),
                (22.0, 22.0)
            );
            action_id += 1;

            let snapshot_age = lit.last_update;
            game.outbox.clear();
            game.tick_authored_fires(snapshot_age + 1.0 / 60.0);
            assert_eq!(
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap())
                    .fuel,
                360
            );
            assert!(!game
                .outbox
                .iter()
                .any(|message| message.kind == PacketType::ObjectChange));
            game.fires.authored.fixtures.clear();
            game.load_authored_fires().unwrap();
            assert_eq!(
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap())
                    .fuel,
                360
            );
            assert!(
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap())
                    .lit
            );

            request(&mut game, action_id, "ISBBQExtinguish", object, &[]);
            game.skew_ms += 3000;
            game.tick();
            let extinguished =
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap());
            assert_eq!(
                (
                    extinguished.fuel,
                    extinguished.lit,
                    extinguished.minutes_since_extinguished
                ),
                (360, false, 0)
            );
            output(&game, extinguished);
            assert!(!game.open_fire_near(1));
            assert_eq!(
                game.local_fire_heat([x, y + 1, z], 22.0, 22.0),
                (22.0, 22.0)
            );
            assert_eq!(game.fires.campfires.len(), 0);
            game.tick_authored_fires(extinguished.last_update + 20.0 / 60.0);
            let stopped =
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap());
            assert_eq!(
                (
                    stopped.fuel,
                    stopped.lit,
                    stopped.minutes_since_extinguished
                ),
                (350, false, -1)
            );

            let near_expiry = State {
                fuel: 60,
                lit: true,
                last_update: stopped.last_update,
                ..State::default()
            };
            game.fires.authored.fixtures.insert(fixture, near_expiry);
            game.tick_authored_fires(near_expiry.last_update + 1.0 / 60.0);
            let smaller =
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap());
            assert_eq!((smaller.fuel, smaller.radius()), (59, 7));
            output(&game, smaller);
            game.tick_authored_fires(near_expiry.last_update + 1.0);
            let expired =
                game.authored_fire_state(fixture, game.authored_fire_kind(fixture.2).unwrap());
            assert_eq!((expired.fuel, expired.lit), (0, false));
            output(&game, expired);
            action_id += 1;
        }
    }
}
