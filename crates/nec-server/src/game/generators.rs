use super::topology::{At, Form, Object};
use super::{Game, Target};
use nec_game::condition::has_trait;
use nec_game::electricity::{self, Coverage};
use nec_game::inventory::{ItemEdit, WORLD_AGE_KEY};
use nec_game::loot::Rng;
use nec_persist::{Key, StoreWrite};
use nec_proto::classes::{LuaTable, LuaValue};
use nec_proto::inventory::{ContainerId, ItemTransaction, SyncIsoObject, TransactionState};
use nec_proto::item::ItemRecord;
use nec_proto::map_object::{GeneratorSync, ObjectBody};
use nec_proto::services::{put_i32, put_utf};
use nec_proto::timed_action::{self, Argument, ObjectRef, TimedRequest, DURATION_UNIT_MS};
use nec_proto::PacketType;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

mod rooms;
mod hazards;
mod exhaust;

const CAPACITY: f32 = 10.0;
const BASE_DRAW: f32 = 0.02;
const MANUAL: &str = "Base.ElectronicsMag4";

pub(super) struct PumpReserve {
    pub object: ObjectRef,
    pub amount: f32,
}

enum Load {
    Device(At, f32),
    Pump(ObjectRef, i32, f32),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Placed {
    variant: String,
    pub(super) fuel: f32,
    condition: u8,
    connected: bool,
    activated: bool,
    last_hour: i32,
    power_draw: f32,
}

impl Placed {
    pub(super) fn active(&self) -> bool {
        self.activated && self.connected && self.fuel > 0.0 && self.condition > 0
    }

    fn state(&self) -> GeneratorSync {
        GeneratorSync {
            fuel: self.fuel,
            condition: i32::from(self.condition),
            activated: self.active(),
            connected: self.connected,
        }
    }

    pub(super) fn body(&self) -> ObjectBody {
        self.state()
            .body(&self.variant, self.power_draw, self.last_hour)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Operation {
    Place(At, ContainerId, i32),
    ReadManual(ContainerId, i32),
    Change(At, i32, Change),
}

#[derive(Debug, Clone, PartialEq)]
enum Change {
    Connect(bool),
    Run(bool),
    Refuel(ContainerId, i32),
    Repair,
    Take,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Job {
    operation: Operation,
    pub duration: i64,
}

pub(super) struct PendingDrop {
    pub actor: i16,
    pub reply: ItemTransaction,
    due_ms: u64,
    at: At,
    source: ContainerId,
    id: i32,
}

fn fresh_generator(full_type: &str, item: &ItemRecord, condition_max: u8) -> Placed {
    let fuel = item
        .mod_data()
        .and_then(|table| {
            table
                .0
                .into_iter()
                .find_map(|(key, value)| match (key, value) {
                    (LuaValue::Str(name), LuaValue::Num(value))
                        if name == "fuel" && value.is_finite() =>
                    {
                        Some(value.clamp(0.0, f64::from(CAPACITY)) as f32)
                    }
                    _ => None,
                })
        })
        .unwrap_or(0.0);
    Placed {
        variant: full_type.to_owned(),
        fuel,
        condition: item.condition().unwrap_or(condition_max).min(100),
        connected: false,
        activated: false,
        last_hour: -1,
        power_draw: BASE_DRAW,
    }
}

pub(super) fn has_active_generator(rows: &[Object]) -> bool {
    rows.iter()
        .any(|row| matches!(&row.form, Form::Generator(generator) if generator.active()))
}

impl Game {
    // Inventory-pane Drop is an ItemTransaction. Reserve it in the normal queue
    // and finish it here so the class-22 object and removal share one commit.
    pub(super) fn request_generator_drop(
        &mut self,
        actor: i16,
        now: u64,
        request: &ItemTransaction,
    ) -> Option<ItemTransaction> {
        let (entry, at) = request.entries.iter().find_map(|entry| {
            let ContainerId::Floor { x, y, z, .. } = entry.destination else {
                return None;
            };
            let record = self.own_inventory_item(actor, &entry.source, entry.item_id)?;
            let info = self.inventory.catalog().info(record.registry_id())?;
            info.script
                .tags
                .iter()
                .any(|tag| tag == "base:generator")
                .then_some((entry, (x, y, i32::from(z))))
        })?;
        if request.entries.len() != 1
            || !self.generator_access(actor, at)
            || self.site(at).is_none()
        {
            return Some(super::reject(request.id));
        }
        let reply =
            self.transactions
                .request(&mut self.inventory, actor as u64, now, request.clone());
        if let Some(duration) = reply
            .duration
            .filter(|_| reply.state == TransactionState::Accept)
        {
            self.generator_drops.push(PendingDrop {
                actor,
                due_ms: now.saturating_add(duration.max(0) as u64),
                reply: reply.clone(),
                at,
                source: entry.source.clone(),
                id: entry.item_id,
            });
        }
        Some(reply)
    }

    pub(super) fn tick_generator_drops(&mut self, now: u64) {
        let due = self
            .generator_drops
            .extract_if(.., |drop| drop.due_ms <= now)
            .collect::<Vec<_>>();
        for drop in due {
            self.transactions.cancel(drop.actor as u64, drop.reply.id);
            let mut reply = drop.reply;
            if self
                .place_generator(drop.actor, drop.at, drop.source, drop.id)
                .is_ok()
            {
                reply.state = TransactionState::Done;
            } else {
                reply = super::reject(reply.id);
            }
            self.push(
                Target::Player(drop.actor),
                PacketType::ItemTransaction,
                reply.encode(),
            );
        }
    }

    pub(super) fn active_generator_sites(&self) -> BTreeSet<At> {
        self.topology
            .generator_sites
            .iter()
            .copied()
            .filter(|at| has_active_generator(self.object_rows(*at)))
            .collect()
    }

    // Stock refreshes the shared radius and floor limit in the IsoGenerator
    // constructors. Toggling an existing generator does not construct one.
    // The exterior and fuel options, in contrast, are read at use time.
    pub(super) fn generator_rules(&self) -> electricity::Rules {
        let mut rules = self.sandbox.generator;
        if let Some((radius, vertical)) = self.topology.loaded_generator_range {
            rules.radius = radius;
            rules.vertical_range = vertical;
        }
        rules
    }

    pub(super) fn generator_cells_arriving(&mut self, arriving: &[(i32, i32)]) {
        if self.topology.loaded_generator_range.is_none() {
            return;
        }
        if !self.topology.retry_generator_range {
            if arriving.is_empty() || !self.topology.generator_sites.iter().any(|&(x, y, _)| {
                arriving.contains(&(x.div_euclid(64), y.div_euclid(64)))
            }) {
                return;
            }
        }
        let sites = self.active_generator_sites();
        let coverage = generator_coverage(self.sandbox.generator, sites.iter().copied());
        let mut writes = Vec::new();
        ensure_clock_write(self, &mut writes);
        let reserves = self.stage_new_generator_pumps(
            sites.iter().copied(), self.sandbox.generator, &mut writes,
        );
        if self.inventory.save_food_storage_settings_with_generator_power(
            &self.sandbox, writes, &coverage,
        ).is_err() {
            self.topology.retry_generator_range = true;
            return;
        }
        self.publish_generator_range();
        for reserve in reserves {
            self.publish_pump(reserve.object, reserve.amount);
        }
        self.check_mains_devices();
    }

    pub(super) fn publish_generator_range(&mut self) {
        self.topology.loaded_generator_range = None;
        self.topology.retry_generator_range = false;
        self.generator_load_changes.extend(self.topology.generator_sites.iter().copied());
    }

    pub(super) fn generator_coverage(&self, sites: impl IntoIterator<Item = At>) -> Coverage {
        generator_coverage(self.generator_rules(), sites)
    }

    pub(crate) fn generator_chunk_sources(&self, wx: i32, wy: i32) -> Vec<(i32, i32, i8)> {
        let (min_x, min_y) = (i64::from(wx) * 8, i64::from(wy) * 8);
        let radius = i64::from(self.generator_rules().radius);
        self.topology
            .generator_sites
            .iter()
            .filter_map(|&(x, y, z)| {
                let (sx, sy) = (i64::from(x), i64::from(y));
                if sx - radius > min_x + 7
                    || sx + radius < min_x
                    || sy - radius > min_y + 7
                    || sy + radius < min_y
                {
                    return None;
                }
                has_active_generator(self.object_rows((x, y, z))).then_some((x, y, z as i8))
            })
            .collect()
    }

    pub(super) fn announce_generator_square(&mut self, at: At, kind: PacketType, body: Vec<u8>) {
        let radius = 88.0_f32.max(f32::from(self.generator_rules().radius) + 8.0);
        let recipients = self
            .positions
            .iter()
            .filter_map(|(&actor, &(x, y, _))| {
                ((x - (at.0 as f32 + 0.5)).hypot(y - (at.1 as f32 + 0.5)) <= radius)
                    .then_some(actor)
            })
            .collect::<Vec<_>>();
        for actor in recipients {
            self.push(Target::Player(actor), kind, body.clone());
        }
    }

    pub(super) fn tell_generator_removed(&mut self, at: At, index: usize) {
        let body = nec_proto::inventory::encode_remove_item_from_square(
            at.0,
            at.1,
            at.2 as i8,
            index as i16,
        );
        self.announce_generator_square(at, PacketType::RemoveItemFromSquare, body);
    }

    pub(in crate::game) fn generator_power_at(&self, at: At, exterior: bool) -> bool {
        let rules = self.generator_rules();
        self.topology.generator_sites.iter().copied().any(|source| {
            rules.covers([source.0, source.1, source.2], [at.0, at.1, at.2], exterior)
                && has_active_generator(self.object_rows(source))
        })
    }

    pub(in crate::game) fn generator_consumer_exterior(&self, at: At) -> bool {
        let Some(map) = self.map.as_ref() else {
            return true;
        };
        let Some(chunk) = map.chunk(at.0.div_euclid(8), at.1.div_euclid(8)) else {
            return true;
        };
        let x = at.0.rem_euclid(8) as u8;
        let y = at.1.rem_euclid(8) as u8;
        !chunk.squares.iter().any(|square| {
            square.x == x
                && square.y == y
                && ((square.z == at.2 && square.room.is_some())
                    || (square.z > 0
                        && square.z > at.2
                        && square
                            .sprites
                            .iter()
                            .any(|&sprite| map.tiles().blocks_rain(sprite))))
        })
    }

    fn generator_at(&self, object: ObjectRef) -> Option<(At, i32)> {
        let at = (object.x, object.y, i32::from(object.z));
        self.dynamic_object(at, i32::from(object.index))
            .and_then(|(_, row)| matches!(row.form, Form::Generator(_)).then_some((at, row.id)))
    }

    pub(super) fn generator_access(&self, actor: i16, at: At) -> bool {
        !self.dead.contains(&actor)
            && self.positions.get(&actor).is_some_and(|&(x, y, z)| {
                let dx = i64::from(x.floor() as i32) - i64::from(at.0);
                let dy = i64::from(y.floor() as i32) - i64::from(at.1);
                dx.abs() <= 1 && dy.abs() <= 1 && z.floor() == at.2 as f32
            })
            && self.house_interaction_allowed(actor, at.0, at.1)
    }

    pub(super) fn prepare_generator_action(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Option<Result<Job, &'static str>> {
        let kind = request.kind.as_str();
        let optional = matches!(kind, "ISDropWorldItemAction" | "ISReadABook");
        if !optional
            && !matches!(
                kind,
                "ISPlugGenerator"
                    | "ISActivateGenerator"
                    | "ISAddFuel"
                    | "ISTakeGenerator"
                    | "ISFixGenerator"
            )
        {
            return None;
        }
        let args = match timed_action::arguments(&request.arguments) {
            Ok(args) => args,
            Err(_) => return Some(Err("invalid generator arguments")),
        };
        let named = |name| Argument::named(&args, name);
        let mut owned_ref = |name| {
            let Some(Argument::Item(container, item)) = named(name) else {
                return None;
            };
            let mut container = container.clone();
            self.resolve_container_player(actor, &mut container);
            let record = self.own_inventory_item(actor, &container, *item)?;
            Some((container, record))
        };

        if optional {
            let (container, item) = owned_ref("item")?;
            let info = self.inventory.catalog().info(item.registry_id())?;
            if kind == "ISReadABook" && info.full_type == MANUAL {
                if self.dead.contains(&actor) || self.player_has_trait(actor, "illiterate") {
                    return Some(Err("the player cannot read the generator manual"));
                }
                return Some(Ok(Job {
                    operation: Operation::ReadManual(container, item.id()),
                    duration: self.literature_duration(actor, 5, false),
                }));
            }
            if kind != "ISDropWorldItemAction"
                || !info.script.tags.iter().any(|tag| tag == "base:generator")
            {
                return None;
            }
            let Some(Argument::Square(x, y, z)) = named("sq") else {
                return Some(Err("generator placement square is missing"));
            };
            let at = (*x, *y, i32::from(*z));
            if !self.generator_access(actor, at) || self.site(at).is_none() {
                return Some(Err("generator placement square is out of reach"));
            }
            let mut units = 5.0 * f64::from(info.script.weight.min(3.0));
            if self.player_has_trait(actor, "dextrous") {
                units *= 0.5;
            }
            if self.player_has_trait(actor, "allthumbs") {
                units *= 2.0;
            }
            return Some(Ok(Job {
                operation: Operation::Place(at, container, item.id()),
                duration: (units * DURATION_UNIT_MS as f64).round() as i64,
            }));
        }

        let change = match kind {
            "ISPlugGenerator" => named("plug")
                .and_then(Argument::boolean)
                .map(Change::Connect),
            "ISActivateGenerator" => named("activate")
                .and_then(Argument::boolean)
                .map(Change::Run),
            "ISAddFuel" => {
                owned_ref("petrol").map(|(container, item)| Change::Refuel(container, item.id()))
            }
            "ISFixGenerator" => Some(Change::Repair),
            "ISTakeGenerator" => Some(Change::Take),
            _ => None,
        };
        let Some(change) = change else {
            return Some(Err("generator operation is missing its argument"));
        };
        let Some(Argument::Object(object)) = named("generator") else {
            return Some(Err("placed generator is missing"));
        };
        let Some((at, durable)) = self.generator_at(*object) else {
            return Some(Err("object is not a placed generator"));
        };
        let result = self.generator_change_duration(actor, at, durable, &change);
        Some(result.map(|duration| Job {
            operation: Operation::Change(at, durable, change),
            duration,
        }))
    }

    fn generator_change_duration(
        &mut self,
        actor: i16,
        at: At,
        durable: i32,
        change: &Change,
    ) -> Result<i64, &'static str> {
        if !self.generator_access(actor, at) {
            return Err("placed generator is out of reach");
        }
        let generator = self
            .objects_on_site(at)
            .into_iter()
            .find_map(|row| match row.form {
                Form::Generator(generator) if row.id == durable => Some(generator),
                _ => None,
            })
            .ok_or("placed generator changed")?;
        let units = match change {
            Change::Connect(connected)
                if !generator.active()
                    && generator.connected != *connected
                    && (!connected || self.knows_generator(actor)) =>
            {
                300.0
            }
            Change::Run(activated)
                if generator.active() != *activated
                    && (!activated
                        || generator.connected
                            && generator.fuel > 0.0
                            && generator.condition > 0) =>
            {
                30.0
            }
            Change::Repair if !generator.active() && generator.condition < 100 => {
                self.generator_scrap(actor)?;
                let level = self
                    .bodies
                    .get(&actor)
                    .ok_or("repairer is missing")?
                    .condition
                    .skill_level("Electricity");
                f64::from(150 - level * 3)
            }
            Change::Take if !generator.connected && !generator.active() => 100.0,
            Change::Refuel(container, id) if !generator.active() && generator.fuel < CAPACITY => {
                let item = self.generator_fuel_item(actor, container, *id)?;
                70.0 + f64::from(
                    self.inventory_fluid(&item)
                        .ok_or("fuel is missing")?
                        .amount(),
                ) * 50.0
            }
            _ => return Err("generator state or player knowledge does not allow the operation"),
        };
        Ok((units * DURATION_UNIT_MS as f64).round() as i64)
    }

    // Stock getFirstRecurse searches this container before visiting its bags in order.
    fn generator_scrap(&mut self, actor: i16) -> Result<(ContainerId, i32), &'static str> {
        let scrap = self
            .inventory
            .catalog()
            .lookup("Base.ElectronicsScrap")
            .ok_or("missing electronics scrap script")?;
        let mut pending = vec![ContainerId::PlayerInventory { player: actor }];
        let mut visited = BTreeSet::new();
        while let Some(container) = pending.pop() {
            let items = self
                .inventory
                .items_in(&container)
                .map_err(|_| "cannot read repair inventory")?;
            if let Some(item) = items.iter().find(|item| item.registry_id() == scrap) {
                return Ok((container, item.id()));
            }
            for item in items.iter().rev() {
                if item.bag().is_some() && visited.insert(item.id()) {
                    pending.push(ContainerId::InventoryContainer {
                        player: actor,
                        world_item_id: item.id(),
                    });
                }
            }
        }
        Err("repair requires electronics scrap")
    }

    fn generator_fuel_item(
        &mut self,
        actor: i16,
        container: &ContainerId,
        id: i32,
    ) -> Result<ItemRecord, &'static str> {
        if !self
            .hands
            .get(&actor)
            .is_some_and(|&(primary, secondary)| primary == id || secondary == id)
        {
            return Err("the player must hold the petrol container");
        }
        let item = self
            .own_inventory_item(actor, container, id)
            .ok_or("petrol container is no longer owned")?;
        let fluid = self
            .inventory_fluid(&item)
            .ok_or("item has no fuel container")?;
        if fluid.amount() < 0.099 || !fluid.ingredients().any(|(name, _)| name == Some("Petrol")) {
            return Err("container has no usable petrol");
        }
        Ok(item)
    }

    pub(in crate::game) fn player_has_trait(&self, actor: i16, name: &str) -> bool {
        self.bodies
            .get(&actor)
            .is_some_and(|body| has_trait(&body.condition, name))
    }

    pub(in crate::game) fn literature_duration(&self, actor: i16, pages: i32, fast: bool) -> i64 {
        let minutes_per_page = self
            .sandbox_wire()
            .and_then(|options| {
                options.into_iter().find_map(|(name, value)| {
                    (name == "MinutesPerPage")
                        .then(|| value.parse::<f64>().ok())
                        .flatten()
                })
            })
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(self.sandbox.minutes_per_page);
        let mut units = if fast { 50.0 } else {
            2.0 * f64::from(pages) * minutes_per_page * self.sandbox.minutes_per_day()
        };
        if self.player_has_trait(actor, "fastreader") {
            units *= 0.7;
        }
        if self.player_has_trait(actor, "slowreader") {
            units *= 1.3;
        }
        if self.worn_garments.get(&actor).is_some_and(|garments| {
            garments.iter().any(|garment| {
                garment.location == "base:eyes" && garment.item_type == "Base.Glasses_Reading"
            })
        }) {
            units *= 0.9;
        }
        if self.player_seating.contains_key(&actor) {
            units *= 0.9;
        }
        // NetTimedAction.getDuration narrows the Lua result before and after
        // adjustMaxTime. Action.setTimeData truncates only after the float
        // multiplication by 20. Long skill books expose the rounding order.
        let initial = units.max(1.0) as f32;
        if initial <= 1.0 {
            return DURATION_UNIT_MS;
        }
        let scale = self.timed_action_modifier(actor, "ISReadABook");
        let adjusted = (f64::from(initial) * scale) as f32;
        (adjusted * DURATION_UNIT_MS as f32) as i64
    }

    pub(super) fn generator_manual_key(&self, actor: i16) -> Option<Key> {
        let Key::Meta(profile) = self.inventory.loaded_player_profile_key(actor)? else {
            return None;
        };
        Some(Key::Meta(format!("generator:read:{profile}")))
    }

    pub(super) fn read_generator_manual(&self, actor: i16) -> Option<i16> {
        let key = self.generator_manual_key(actor)?;
        self.inventory.store().get(&key)?;
        self.inventory.catalog().lookup(MANUAL)
    }

    fn knows_generator(&self, actor: i16) -> bool {
        self.descriptors
            .get(&actor)
            .and_then(|desc| nec_proto::survivor_desc_profession(desc))
            .is_some_and(|profession| matches!(profession.as_str(), "electrician" | "engineer"))
            || self.read_generator_manual(actor).is_some()
            || self.bodies.get(&actor).is_some_and(|body| body.condition.skill_level("Electricity") >= 3)
            || self.knows_literal_recipe(actor, "Generator")
    }

    fn sync_generator_knowledge(&mut self, actor: i16) {
        let mut body = actor.to_be_bytes().to_vec();
        body.push(1 | 4); // Recipes and already-read books.
        put_i32(&mut body, 1);
        put_utf(&mut body, "Generator");
        put_i32(&mut body, 1);
        put_utf(&mut body, MANUAL);
        self.push(Target::Player(actor), PacketType::SyncPlayerFields, body);
    }

    pub(super) fn finish_generator_action(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), &'static str> {
        match job.operation {
            Operation::Place(at, container, item) => {
                self.place_generator(actor, at, container, item)
            }
            Operation::Change(at, durable, change) => {
                self.change_generator(actor, at, durable, change)
            }
            Operation::ReadManual(container, item) => {
                if self.dead.contains(&actor) || self.player_has_trait(actor, "illiterate") {
                    return Err("the player cannot read the generator manual");
                }
                let record = self
                    .own_inventory_item(actor, &container, item)
                    .ok_or("generator manual is no longer owned")?;
                if self.inventory.catalog().lookup(MANUAL) != Some(record.registry_id()) {
                    return Err("the item is no longer the generator manual");
                }
                let key = self
                    .generator_manual_key(actor)
                    .ok_or("player character slot is missing")?;
                self.inventory
                    .store_mut()
                    .commit(&[StoreWrite::put(key, vec![1])])
                    .map_err(|_| "could not save generator knowledge")?;
                self.sync_generator_knowledge(actor);
                Ok(())
            }
        }
    }

    fn generator_from_record(&self, record: &ItemRecord, id: i32) -> Result<Object, &'static str> {
        let info = self
            .inventory
            .catalog()
            .info(record.registry_id())
            .filter(|info| info.script.tags.iter().any(|tag| tag == "base:generator"))
            .ok_or("item is not a generator")?;
        let sprite = info
            .script
            .world_object_sprite
            .as_deref()
            .and_then(|name| self.map.as_ref()?.tiles().sprite_id(name))
            .ok_or("generator tile is unavailable")?;
        let generator = fresh_generator(&info.full_type, record, info.script.condition_max);
        Ok(Object {
            id,
            name: "Generator".to_owned(),
            sprite,
            health: 100,
            max_health: 100,
            form: Form::Generator(generator),
        })
    }

    fn commit_generator_pickup(
        &mut self,
        actor: i16,
        at: At,
        rows: Vec<Object>,
        index: usize,
        edits: &mut Vec<ItemEdit>,
        mut writes: Vec<StoreWrite>,
    ) -> Result<(), &'static str> {
        let &(x, y, z) = self
            .positions
            .get(&actor)
            .ok_or("missing player position")?;
        let square = super::topology::position_square([x, y, z]).ok_or("invalid drop position")?;
        let mut squares = vec![(at, rows)];
        let mut releases = Vec::new();
        let mut drops = Vec::new();
        let mut added = Vec::new();
        for item in self.heavy_hand_items(actor) {
            edits.insert(
                0,
                ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: Some(item.id()),
                    insert: None,
                },
            );
            if let Some(release) = self.stage_caught_animal_release(actor, square, &item)? {
                writes.push(release.write.clone());
                releases.push(release);
            } else if self
                .inventory
                .catalog()
                .info(item.registry_id())
                .is_some_and(|info| info.script.tags.iter().any(|tag| tag == "base:generator"))
            {
                let durable = self
                    .next_object_id()
                    .and_then(|id| id.checked_add(added.len() as i32))
                    .ok_or("world object IDs are exhausted")?;
                let row = self.generator_from_record(&item, durable)?;
                if square != at && squares.len() == 1 {
                    squares.push((square, self.objects_on_site(square)));
                }
                let destination = &mut squares.last_mut().unwrap().1;
                let slot = self
                    .site(square)
                    .ok_or("missing generator drop square")?
                    .sprites
                    .len()
                    + destination.len();
                i8::try_from(slot).map_err(|_| "generator object index is out of range")?;
                destination.push(row.clone());
                added.push((slot, row));
            } else {
                drops.push(item);
            }
        }
        let first = if drops.is_empty() {
            0
        } else {
            let count = squares.iter().find(|(pos, _)| *pos == square).map_or_else(
                || self.object_rows(square).len(),
                |(_, objects)| objects.len(),
            );
            let base = self
                .site(square)
                .ok_or("missing heavy drop square")?
                .sprites
                .len();
            self.append_topology_drops(square, base + count, &drops, edits)?
        };
        self.commit_topologies(squares, edits, writes)?;
        self.tell_generator_removed(at, index);
        for (slot, row) in added {
            self.tell_topology_added(square, slot, &row);
        }
        for release in releases {
            self.publish_caught_animal_release(release);
        }
        edits.retain(|edit| !matches!(edit.container, ContainerId::Floor { .. }));
        self.tell_topology_drops(square, first, drops);
        Ok(())
    }

    fn place_generator(
        &mut self,
        actor: i16,
        at: At,
        container: ContainerId,
        item: i32,
    ) -> Result<(), &'static str> {
        if !self.generator_access(actor, at) {
            return Err("generator placement square is out of reach");
        }
        let site = self
            .site(at)
            .ok_or("generator placement square is missing")?;
        let record = self
            .own_inventory_item(actor, &container, item)
            .ok_or("generator item is no longer owned")?;
        let mut rows = self.objects_on_site(at);
        let index = site.sprites.len() + rows.len();
        i8::try_from(index).map_err(|_| "generator object index is out of range")?;
        let id = self.next_object_id().ok_or("world object IDs are exhausted")?;
        let row = self.generator_from_record(&record, id)?;
        rows.push(row.clone());
        let edit = ItemEdit {
            container,
            remove: Some(item),
            insert: None,
        };
        let next_hands = self.hands.get(&actor).copied().map(|(primary, secondary)| {
            (
                if primary == item { -1 } else { primary },
                if secondary == item { -1 } else { secondary },
            )
        });
        let mut writes = Vec::new();
        if let Some(hands) = next_hands {
            writes.extend(
                self.bodies
                    .get(&actor)
                    .and_then(|body| self.profile_write_with_hands(actor, body, hands)),
            );
        }
        self.commit_topology(at, rows, std::slice::from_ref(&edit), writes)?;
        self.tell_topology_added(at, index, &row);
        self.publish_item_edits(actor, vec![edit]);
        if let Some(hands) = next_hands {
            self.hands.insert(actor, hands);
            self.send_equip(actor, Target::Near);
        }
        Ok(())
    }

    fn change_generator(
        &mut self,
        actor: i16,
        at: At,
        durable: i32,
        change: Change,
    ) -> Result<(), &'static str> {
        self.generator_change_duration(actor, at, durable, &change)?;
        let base = self
            .site(at)
            .ok_or("generator square is missing")?
            .sprites
            .len();
        let mut rows = self.objects_on_site(at);
        let local = rows
            .iter()
            .position(|row| row.id == durable)
            .ok_or("placed generator changed")?;
        let index = base + local;
        let wire_index =
            i8::try_from(index).map_err(|_| "generator object index is out of range")?;
        let Form::Generator(generator) = &mut rows[local].form else {
            return Err("object is no longer a generator");
        };
        let mut edits = Vec::new();
        let mut writes = vec![self.world_age_write()];
        let mut item_update = None;
        let mut next_hands = None;
        let mut repaired = None;
        let taking = change == Change::Take;
        match change {
            Change::Connect(value) => generator.connected = value,
            Change::Run(value) => {
                if value && generator.condition <= 50 && self.bite_rng.below(2) == 0 {
                    return Ok(());
                }
                generator.activated = value;
                if value {
                    generator.last_hour = self.world_age as i32;
                    generator.power_draw = self.generator_draw(at);
                }
            }
            Change::Refuel(container, id) => {
                let item = self.generator_fuel_item(actor, &container, id)?;
                let mut fluid = self.inventory_fluid(&item).ok_or("fuel is missing")?;
                let litres = fluid.amount().min(CAPACITY - generator.fuel);
                fluid.consume(litres).ok_or("fuel amount changed")?;
                generator.fuel = (generator.fuel + litres).min(CAPACITY);
                let updated = fluid
                    .write_item(&item)
                    .ok_or("could not update the fuel container")?;
                let script = &self
                    .inventory
                    .catalog()
                    .info(updated.registry_id())
                    .ok_or("fuel container script is missing")?
                    .script;
                item_update = Some(super::medical::consumption::fluid_item_update(
                    actor, &container, &updated, script, &fluid,
                ));
                edits.push(ItemEdit {
                    container,
                    remove: Some(id),
                    insert: Some(updated),
                });
            }
            Change::Repair => {
                let (container, id) = self.generator_scrap(actor)?;
                let mut body = self
                    .bodies
                    .get(&actor)
                    .cloned()
                    .ok_or("repairer is missing")?;
                let level = body.condition.skill_level("Electricity");
                generator.condition = (generator.condition + 4 + level / 2).min(100);
                self.award_xp(actor, &mut body.condition, "Electricity", 5.0);
                let mut hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
                if hands.0 == id || hands.1 == id {
                    if hands.0 == id {
                        hands.0 = -1;
                    }
                    if hands.1 == id {
                        hands.1 = -1;
                    }
                    next_hands = Some(hands);
                }
                writes.push(
                    self.profile_write_with_hands(actor, &body, hands)
                        .ok_or("could not save generator repair XP")?,
                );
                edits.push(ItemEdit {
                    container,
                    remove: Some(id),
                    insert: None,
                });
                repaired = Some(body);
            }
            Change::Take => {
                let registry = self
                    .inventory
                    .catalog()
                    .lookup(&generator.variant)
                    .ok_or("generator script is missing")?;
                let id = self.inventory.allocate_container_id();
                let mut item = self
                    .inventory
                    .build_item(registry, id)
                    .ok_or("could not build the generator item")?;
                item.set_condition(generator.condition)
                    .ok_or("could not restore generator condition")?;
                if generator.fuel > 0.0 {
                    item = item
                        .with_mod_data(&LuaTable(vec![(
                            LuaValue::Str("fuel".to_owned()),
                            LuaValue::Num(f64::from(generator.fuel)),
                        )]))
                        .ok_or("could not restore generator fuel")?;
                }
                edits.push(ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: None,
                    insert: Some(item),
                });
                let hands = (id, id);
                writes.extend(
                    self.bodies
                        .get(&actor)
                        .and_then(|body| self.profile_write_with_hands(actor, body, hands)),
                );
                next_hands = Some(hands);
            }
        }
        let state = generator.state();
        if taking {
            rows.remove(local);
            self.commit_generator_pickup(actor, at, rows, index, &mut edits, writes)?;
            for (owner, reply) in self.transactions.object_removed(at, index) {
                self.push(
                    Target::Player(owner as i16),
                    PacketType::ItemTransaction,
                    reply.encode(),
                );
            }
        } else {
            self.commit_topology(at, rows, &edits, writes)?;
            self.broadcast_generator_state(at, wire_index, state);
        }
        if let Some((kind, payload)) = item_update {
            self.push(Target::Player(actor), kind, payload);
        } else {
            self.publish_item_edits(actor, edits);
        }
        if let Some(hands) = next_hands {
            self.hands.insert(actor, hands);
            self.send_equip(actor, Target::Near);
        }
        if let Some(body) = repaired {
            let packet = body.condition.player_xp(actor);
            self.bodies.insert(actor, body);
            self.push(Target::Player(actor), PacketType::PlayerXp, packet);
        }
        Ok(())
    }

    pub(super) fn reconcile_generator_sync(
        &mut self,
        actor: Option<i16>,
        at: At,
        sync: &SyncIsoObject,
    ) -> bool {
        let index = sync.index;
        let Some((local, row)) = self.dynamic_object(at, i32::from(index)) else {
            return false;
        };
        let Form::Generator(generator) = &row.form else {
            return false;
        };
        let state = generator.state();
        // IsoGenerator.setFuel sends the entire class-22 sync. Accept only the
        // fuel field of an authorized edit against the current saved state.
        // Stale condition, power and cable flags must never overwrite gameplay.
        if actor.is_some_and(|id| {
            self.has_capability(id, "UseDebugContextMenu")
                && !self.dead.contains(&id)
                && !self.pending_player_deaths.contains_key(&id)
                && self.near_site(id, at, 24.0)
                && self.house_interaction_allowed(id, at.0, at.1)
        }) && sync.state == 0 && sync.body.len() == 10 && sync.body[4..] == state.encode()[4..] {
            let fuel = f32::from_be_bytes(sync.body[..4].try_into().unwrap());
            if (0.0..=CAPACITY).contains(&fuel) && state.fuel != fuel {
                let mut rows = self.objects_on_site(at);
                let Form::Generator(next) = &mut rows[local].form else { return false };
                next.fuel = fuel;
                if fuel == 0.0 {
                    next.activated = false;
                }
                let updated = next.state();
                if self.commit_topology(at, rows, &[], vec![]).is_ok() {
                    self.broadcast_generator_state(at, index, updated);
                    return true;
                }
            }
        }
        if let Some(actor) = actor.filter(|actor| self.generator_access(*actor, at)) {
            self.push(
                Target::Player(actor),
                PacketType::SyncIsoObject,
                generator_sync(at, index, state),
            );
        }
        true
    }

    fn broadcast_generator_state(&mut self, at: At, index: i8, state: GeneratorSync) {
        self.announce_generator_square(
            at,
            PacketType::SyncIsoObject,
            generator_sync(at, index, state),
        );
    }

    pub(super) fn tick_generators(&mut self) {
        let hour = self.world_age as i32;
        let mut squares = Vec::new();
        let mut updates = Vec::new();
        let mut hazards = hazards::Hazards::default();
        let mut hourly_sources = Vec::new();
        for at in self.topology.generator_sites.iter().copied() {
            let rows = self.object_rows(at);
            let (x, y, z) = at;
            let load_changed = self.generator_load_changes.iter().any(|&(lx, ly, lz)| {
                self.generator_rules().covers([x, y, z], [lx, ly, lz], false)
            });
            let needs_update = rows.iter().any(|row| {
                matches!(&row.form, Form::Generator(generator)
                    if generator.active() && (generator.last_hour < hour || load_changed))
            });
            if !needs_update {
                continue;
            }
            let mut rows = rows.to_vec();
            let Some(base) = self.site(at).map(|square| square.sprites.len()) else {
                continue;
            };
            let draw = self.generator_draw(at);
            let mut changed = false;
            for (local, row) in rows.iter_mut().enumerate() {
                let Form::Generator(generator) = &mut row.form else {
                    continue;
                };
                if !generator.active() {
                    continue;
                }
                if generator.last_hour >= hour {
                    if generator.power_draw != draw {
                        generator.power_draw = draw;
                        changed = true;
                    }
                    continue;
                }
                let wear = self
                    .inventory
                    .catalog()
                    .lookup(&generator.variant)
                    .and_then(|registry| self.inventory.catalog().info(registry))
                    .map_or(30, |info| info.script.condition_lower_chance)
                    .max(1);
                let per_hour = (f64::from(draw) * self.sandbox.generator.fuel_consumption) as f32;
                let mut spent = 0.0;
                let mut condition = generator.condition;
                for elapsed_hour in generator.last_hour.max(0)..hour {
                    spent += per_hour;
                    let mut rng = Rng::new(
                        self.zombie_seed
                            ^ (row.id as u64).rotate_left(32)
                            ^ (elapsed_hour as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15),
                    );
                    if rng.below(wear) == 0 {
                        condition = condition.saturating_sub(1 + rng.below(2) as u8);
                    }
                    if spent >= generator.fuel || condition == 0 {
                        break;
                    }
                }
                generator.fuel = (generator.fuel - spent).max(0.0);
                generator.condition = condition;
                generator.activated = generator.active();
                generator.last_hour = hour;
                hourly_sources.push((at, row.id));
                hazards.apply(self.zombie_seed, at, row.sprite, row.id, generator);
                generator.power_draw = draw;
                changed = true;
                if let Ok(index) = i8::try_from(base + local) {
                    updates.push((at, index, row.id, generator.state()));
                }
            }
            if changed {
                squares.push((at, rows));
            }
        }
        if squares.is_empty() {
            self.generator_load_changes.clear();
            return;
        }
        if let Err(error) = hazards.commit(self, squares) {
            eprintln!("could not checkpoint running generators: {error}");
            return;
        }
        self.generator_load_changes.clear();
        for (at, id) in hourly_sources {
            if self.object_rows(at).iter().any(|row| row.id == id && matches!(&row.form, Form::Generator(g) if g.active())) {
                self.update_generator_exhaust(at, true);
            }
        }
        for (at, index, id, state) in updates {
            // An explosion may have removed the source during this commit.
            if self.object_rows(at).iter().any(|row| row.id == id) {
                self.broadcast_generator_state(at, index, state);
            }
        }
    }

    fn generator_draw(&self, source: At) -> f32 {
        self.generator_loads(source, self.generator_rules())
            .into_iter()
            .fold(BASE_DRAW, |draw, load| {
                draw + match load {
                    Load::Device(_, draw) => draw,
                    Load::Pump(object, sprite, capacity)
                        if self.pump_generator_load(object, sprite, capacity) =>
                    {
                        0.03
                    }
                    Load::Pump(..) => 0.0,
                }
            })
    }

    pub(super) fn stage_new_generator_pumps(
        &self,
        sources: impl IntoIterator<Item = At>,
        rules: electricity::Rules,
        writes: &mut Vec<StoreWrite>,
    ) -> Vec<PumpReserve> {
        if !self.sandbox.generator.allow_exterior || self.sandbox.pump.infinite {
            return Vec::new();
        }
        let mut pumps = Vec::new();
        let mut seen = BTreeSet::new();
        for source in sources {
            for load in self.generator_loads(source, rules) {
                let Load::Pump(object, sprite, capacity) = load else {
                    continue;
                };
                if !seen.insert((object.x, object.y, object.z, object.index)) {
                    continue;
                }
                if let Some((write, amount)) = self.stage_generator_pump(object, sprite, capacity) {
                    writes.push(write);
                    pumps.push(PumpReserve { object, amount });
                }
            }
        }
        pumps
    }

    fn generator_loads(&self, source: At, rules: electricity::Rules) -> Vec<Load> {
        let Some(map) = self.map.as_ref() else {
            return Vec::new();
        };
        let radius = i32::from(rules.radius);
        let mut rooms = HashMap::new();
        let mut roofs = HashMap::new();
        let mut consumers = Vec::new();
        let tiles = map.tiles();
        let (sx, sy, sz) = source;
        for cy in (sy - radius - 1).div_euclid(8)..=(sy + radius + 1).div_euclid(8) {
            for cx in (sx - radius - 1).div_euclid(8)..=(sx + radius + 1).div_euclid(8) {
                let Some(chunk) = map.chunk(cx, cy) else {
                    continue;
                };
                for square in chunk.squares {
                    let x = cx * 8 + i32::from(square.x);
                    let y = cy * 8 + i32::from(square.y);
                    let at = (x, y, square.z);
                    if let Some(room) = square.room.clone() {
                        rooms.insert(at, room);
                    }
                    if at.2 > 0
                        && square
                            .sprites
                            .iter()
                            .any(|&sprite| tiles.blocks_rain(sprite))
                    {
                        roofs
                            .entry((x, y))
                            .and_modify(|roof: &mut i32| *roof = (*roof).max(at.2))
                            .or_insert(at.2);
                    }
                    if rules.covers([sx, sy, sz], [x, y, at.2], false) {
                        let mut registered = false;
                        let mut laundry_draw = 0.0;
                        let authored = square.sprites.len();
                        for (index, sprite) in square.sprites.iter().copied().enumerate() {
                            let actual = self.fires.burnt_sprite(at, index).unwrap_or(sprite);
                            registered |= tiles.registers_generator_square(actual);
                            let tv_draw = self.television_generator_draw(at, index, actual);
                            if tv_draw > 0.0 {
                                consumers.push(Load::Device(at, tv_draw));
                            }
                            if tiles.is_room_light_switch(actual)
                                && map.room_id_at(x, y, at.2).is_some_and(|room| self.room_lights_active(room))
                            {
                                consumers.push(Load::Device(at, 0.002));
                            }
                            if tiles.fixture_light(actual).is_some_and(|light| !light.street)
                                && self.fixture_light_active(at, actual)
                            {
                                consumers.push(Load::Device(at, 0.002));
                            }
                            if let Some(kind) = self.laundry_kind(actual) {
                                registered |= super::laundry::registers_generator(kind);
                                laundry_draw += self.laundry_generator_draw(at, index, actual, kind);
                            }
                            if let (Some(capacity), Ok(index)) =
                                (tiles.fuel_source(actual), i16::try_from(index))
                            {
                                registered = true;
                                let object = ObjectRef {
                                    x,
                                    y,
                                    z: at.2 as i8,
                                    index,
                                };
                                consumers.push(Load::Pump(object, actual, capacity as f32));
                            }
                            if let Some(types) = tiles.containers_of(actual) {
                                if matches!(types.primary.as_deref(), Some("stove" | "microwave")) {
                                    registered = true;
                                    if self.stoves.stove_active((x, y, at.2, index as i16)) {
                                        consumers.push(Load::Device(at, 0.09));
                                    }
                                }
                                let fridge = types.primary.as_deref() == Some("fridge");
                                let freezer =
                                    types.freezer || types.primary.as_deref() == Some("freezer");
                                let draw = match (fridge, freezer) {
                                    (true, true) => 0.13,
                                    (true, false) | (false, true) => 0.08,
                                    (false, false) => continue,
                                };
                                registered = true;
                                if !self.inventory.appliance_unplugged(at.into(), square.legacy_object_index(index) as i16, actual) {
                                    consumers.push(Load::Device(at, draw));
                                }
                            }
                        }
                        let rows = self.object_rows(at);
                        for (local, row) in rows.iter().enumerate() {
                            // All movable laundry kinds register in 42.23.
                            if matches!(row.form, Form::MovedLaundry { .. }) {
                                registered = true;
                                laundry_draw += self.moved_laundry_generator_draw(at, row);
                            }
                            if let Form::Charger(charger) = &row.form {
                                registered = true;
                                if charger.active() {
                                    consumers.push(Load::Device(at, 0.05));
                                }
                            }
                            let stove = tiles.containers_of(row.sprite).is_some_and(|types| {
                                matches!(types.primary.as_deref(), Some("stove" | "microwave"))
                            });
                            if stove {
                                registered = true;
                                if self.stoves.stove_active((x, y, at.2, (authored + local) as i16)) {
                                    consumers.push(Load::Device(at, 0.09));
                                }
                            }
                        }
                        if registered && laundry_draw > 0.0 {
                            consumers.push(Load::Device(at, laundry_draw));
                        }
                    }
                }
            }
        }
        consumers.retain(|load| {
            let at = match load {
                Load::Device(at, _) => *at,
                Load::Pump(object, ..) => (object.x, object.y, i32::from(object.z)),
            };
            let (x, y, z) = at;
            let room = rooms.get(&at);
            let exterior = room.is_none() && roofs.get(&(x, y)).is_none_or(|roof| *roof <= z);
            if exterior && !rules.allow_exterior {
                return false;
            }
            if matches!(load, Load::Pump(..)) {
                return true;
            }
            let grid_candidate = room.is_some()
                || [(x + 1, y, z), (x - 1, y, z), (x, y + 1, z), (x, y - 1, z)]
                    .iter()
                    .any(|adjacent| rooms.contains_key(adjacent));
            let no_power = self.pump_grid_excluded(x, y)
                || room.is_some_and(|room| room.to_ascii_lowercase().contains("derelict"));
            !grid_candidate || !electricity::grid_available(&self.sandbox, self.world_age, no_power)
        });
        consumers
    }

    pub(crate) fn rebuild_generator_power(&mut self) -> std::io::Result<()> {
        let coverage = self.generator_coverage(self.active_generator_sites());
        self.inventory
            .rebuild_generator_food_power(&coverage)
            .map_err(|error| {
                std::io::Error::other(format!("could not rebuild generator power: {error:?}"))
            })?;
        self.tick_generators();
        Ok(())
    }
}

pub(super) fn ensure_clock_write(game: &Game, writes: &mut Vec<StoreWrite>) {
    if !writes
        .iter()
        .any(|write| matches!(&write.key, Key::Meta(key) if key == WORLD_AGE_KEY))
    {
        writes.push(game.world_age_write());
    }
}

pub(super) fn generator_coverage(
    rules: electricity::Rules,
    sites: impl IntoIterator<Item = At>,
) -> Coverage {
    Coverage::new(rules, sites.into_iter().map(|(x, y, z)| [x, y, z]))
}

fn generator_sync(at: At, index: i8, state: GeneratorSync) -> Vec<u8> {
    SyncIsoObject {
        class_id: nec_proto::map_object::CLASS_GENERATOR,
        x: at.0,
        y: at.1,
        z: at.2,
        index,
        exist: 1,
        state: 0,
        body: state.encode(),
    }
    .encode()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_proto::inventory::TransactionState;
    use nec_proto::services::put_i16;
    use nec_proto::timed_action::NetTimedAction;

    const OUTSIDE: At = (10755, 9413, 0);
    const FRIDGE: At = (10748, 9410, 0);
    const ACTOR: i16 = 7;
    const OBSERVER: i16 = 8;

    fn player_box() -> ContainerId {
        ContainerId::PlayerInventory { player: ACTOR }
    }

    fn open(data: &nec_game::GameData, store: Box<dyn nec_persist::Store>) -> Game {
        let mut game = Game::new(data.inventory(store, 417));
        game.set_world(data.world.clone());
        game.set_sandbox(nec_game::population::Sandbox::parse(
            "ElecShutModifier = 0,\nWaterShutModifier = 0,",
        ));
        game.load_topology(None).unwrap();
        game.rebuild_generator_power().unwrap();
        game.prepare_character(ACTOR, "generator-owner", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(ACTOR, (10755.5, 9413.5, 0.0));
        game.positions.insert(OBSERVER, (10748.5, 9410.5, 0.0));
        game.next_world_save_ms = u64::MAX;
        game.outbox.clear();
        game
    }

    fn grant(game: &mut Game, full_type: &str, id: i32) {
        let registry = game.inventory.catalog().lookup(full_type).unwrap();
        let item = game.inventory.build_item(registry, id).unwrap();
        game.inventory.insert_item(&player_box(), item).unwrap();
    }

    fn send_action(game: &mut Game, kind: &str, fields: &[(&str, Argument)]) -> NetTimedAction {
        let mut wire = vec![3, TransactionState::Request as u8, 0, 0];
        put_utf(&mut wire, kind);
        put_utf(&mut wire, "");
        put_i32(&mut wire, fields.len() as i32);
        for (name, arg) in fields {
            wire.push(1);
            put_utf(&mut wire, name);
            match arg {
                Argument::Item(container, id) => {
                    wire.push(6);
                    wire.extend(container.encode());
                    put_i32(&mut wire, *id);
                }
                Argument::Square(x, y, z) => {
                    wire.push(13);
                    put_i32(&mut wire, *x);
                    put_i32(&mut wire, *y);
                    wire.push(*z as u8);
                }
                Argument::Object(object) => {
                    wire.extend([7, 1]);
                    put_i16(&mut wire, object.index);
                    put_i32(&mut wire, object.x);
                    put_i32(&mut wire, object.y);
                    wire.push(object.z as u8);
                }
                Argument::Bool(value) => wire.extend([5, u8::from(*value)]),
                Argument::Player(slot, player_index) => {
                    wire.push(8);
                    put_i16(&mut wire, *slot);
                    wire.push(*player_index);
                }
                _ => panic!("unused fixture argument"),
            }
        }
        let peer = "127.0.0.1:62231".parse().unwrap();
        game.on_net_timed_action(peer, ACTOR, &wire);
        NetTimedAction::decode(&game.outbox.last().unwrap().payload).unwrap()
    }

    fn complete(game: &mut Game, accepted: NetTimedAction) -> TransactionState {
        assert_eq!(accepted.state, TransactionState::Accept);
        game.skew_ms += accepted.duration.unwrap().max(0) as u64 + 1;
        game.tick();
        let done = game
            .outbox
            .iter()
            .rev()
            .find(|packet| packet.kind == PacketType::NetTimedAction)
            .unwrap();
        NetTimedAction::decode(&done.payload).unwrap().state
    }

    fn media_data() -> nec_game::GameData {
        let media = nec_game::find_media_dir().expect("generator test requires stock map assets");
        nec_game::GameData::load(&media, "Muldraugh, KY").unwrap()
    }

    fn placed(game: &Game, at: At) -> &Placed {
        game.object_rows(at)
            .iter()
            .find_map(|row| match &row.form {
                Form::Generator(state) => Some(state),
                _ => None,
            })
            .unwrap()
    }

    pub(in crate::game) fn running_row(game: &Game, id: i32, fuel: f32, hour: i32) -> Object {
        Object {
            id,
            name: "Generator".to_owned(),
            sprite: game
                .map
                .as_ref()
                .unwrap()
                .tiles()
                .sprite_id("appliances_misc_01_0")
                .unwrap(),
            health: 100,
            max_health: 100,
            form: Form::Generator(Placed {
                variant: "Base.Generator".to_owned(),
                fuel,
                condition: 100,
                connected: true,
                activated: true,
                last_hour: hour,
                power_draw: BASE_DRAW,
            }),
        }
    }

    #[test]
    fn refrigerator_switch_updates_generator_draw_and_chunk_bit() {
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.positions.insert(ACTOR, (10749.5, 9410.5, 0.0));
        let row = running_row(&game, 1, 5.0, game.world_age as i32);
        game.commit_topology(OUTSIDE, vec![row], &[], vec![]).unwrap();
        game.generator_load_changes.insert(OUTSIDE);
        game.tick_generators();
        let initial = placed(&game, OUTSIDE).power_draw;
        assert!(initial >= 0.14999);
        let fields = [
            ("character", Argument::Player(0, 0)),
            ("object", Argument::Object(ObjectRef { x: FRIDGE.0, y: FRIDGE.1, z: 0, index: 2 })),
        ];
        for unplugged in [true, false] {
            let action = send_action(&mut game, "ISPlugUnplugAction", &fields);
            assert_eq!(complete(&mut game, action), TransactionState::Done);
            game.tick_generators();
            let delta = if unplugged { 0.13 } else { 0.0 };
            assert!((placed(&game, OUTSIDE).power_draw + delta - initial).abs() < 0.00001);
            let (wx, wy) = (FRIDGE.0 / 8, FRIDGE.1 / 8);
            let chunk = data.world.chunk(wx, wy).unwrap();
            let mut rows = game.dynamic_chunk_objects(wx, wy, &chunk);
            game.prepare_storage(ACTOR, wx, wy, &chunk, &mut rows).unwrap();
            let (_, _, storage) = rows.iter().find(|(pos, sprite, _)| {
                *sprite == 2060 && pos.index == 2 && pos.x == 4 && pos.y == 2 && pos.z == 0
            }).unwrap();
            let nec_proto::map_object::ObjectBody::Custom { body, .. } = storage else {panic!()};
            assert_eq!(u16::from_be_bytes([body[0], body[1]]) & 16384 != 0, unplugged);
        }
    }

    #[test]
    fn generator_hourly_hazards_commit_only_once_with_power_and_rollback() {
        let data = media_data();
        for (explodes, no_fire, backup) in [
            (true, false, false),
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let save = std::env::temp_dir().join(format!(
                "necrod-generator-event-{}.db",
                crate::server_nanos()
            ));
            let store = || Box::new(nec_persist::SqliteStore::open(&save).unwrap());
            let (wrapped, fail) = store_with_failure_injection(store());
            let mut game = open(&data, wrapped);
            if backup {
                let state = br#"{"factions":{},"houses":{"220":{"roster":{"title":"Home","owner":"Alice","members":{}},"rect":{"x":10756,"y":9413,"w":1,"h":1},"hit_points":0,"created":900,"visited":900,"respawn":{}}},"zones":{}}"#;
                game.inventory
                    .store_mut()
                    .set_meta("m7:groups:v1", state)
                    .unwrap();
                game.load_services().unwrap();
            }
            game.setup_m7_options(
                if no_fire {
                    "NoFire=true"
                } else {
                    "NoFire=false\nSafehouseAllowFire=false"
                },
                None,
                None,
            )
            .unwrap();
            game.load_fires("FireSpread=false").unwrap();
            let tiles = data.world.tiles();
            let mut row = running_row(&game, 1, 10.0, 6);
            row.sprite = tiles.sprite_id("appliances_misc_01_4").unwrap();
            let Form::Generator(state) = &mut row.form else {
                unreachable!()
            };
            state.condition = 20;
            state.variant = "Base.Generator_Old".into();
            let seed = (0..10000u64)
                .find(|seed| {
                    let mut rng = Rng::new(
                        *seed
                            ^ 0x68617a6172647331
                            ^ (1u64 << 32)
                            ^ 9u64.wrapping_mul(0x9e37_79b9_7f4a_7c15),
                    );
                    hazards::roll(20, |n| rng.below(n)) == (true, Some(explodes))
                })
                .unwrap();
            game.set_zombie_seed(seed);
            game.world_age = 6.5;
            game.commit_topology(OUTSIDE, vec![row], &[], vec![])
                .unwrap();
            assert!(game.generator_power_at(FRIDGE, false));
            if backup {
                let source = (10751, 9413, 0);
                let other = running_row(&game, 2, 10.0, 6);
                game.commit_topology(source, vec![other], &[], vec![])
                    .unwrap();
            }
            game.world_age = 9.0;
            game.outbox.clear();
            fail();
            game.tick_generators();
            assert_eq!(placed(&game, OUTSIDE).last_hour, 6);
            assert!(game.generator_power_at(FRIDGE, false));
            assert!(game.outbox.is_empty());
            let count =
                |game: &Game, key: &str| game.inventory.store().meta_entries(key).unwrap().len();
            assert_eq!(count(&game, "m8:flame:"), 0);
            game.tick_generators();
            assert_eq!(game.generator_power_at(FRIDGE, false), backup);
            for (key, _) in game.inventory.store().meta_entries("m8:flame:").unwrap() {
                let at: Vec<i32> = key
                    .split(':')
                    .skip(2)
                    .map(|part| part.parse().unwrap())
                    .collect();
                assert!(
                    at[0].abs_diff(OUTSIDE.0) <= 2
                        && at[1].abs_diff(OUTSIDE.1) <= 2
                        && (0..=1).contains(&at[2])
                );
            }
            if backup {
                assert_eq!(count(&game, "m8:flame:10756:9413:0"), 0);
                assert_eq!(count(&game, "m8:flame:10754:9413:0"), 1);
            }
            let sounds = game
                .outbox
                .iter()
                .filter(|p| {
                    p.kind == PacketType::PlayWorldSound
                        && p.payload
                            .windows(b"OldGeneratorBackfire".len())
                            .any(|name| name == b"OldGeneratorBackfire")
                })
                .count();
            assert_eq!(sounds, 2);
            let fire_count = count(&game, "m8:flame:");
            if no_fire {
                assert_eq!(fire_count, 0);
            } else if explodes {
                assert!((2..=50).contains(&fire_count));
            } else {
                assert_eq!(fire_count, 1);
            }
            assert_eq!(
                count(&game, "m8:burnt-square:"),
                if explodes { fire_count } else { 0 }
            );
            if !explodes || no_fire {
                assert_eq!(placed(&game, OUTSIDE).condition, 0);
            }
            game.outbox.clear();
            game.tick_generators();
            assert!(game.outbox.is_empty());
            drop(game);
            let mut restored = open(&data, store());
            restored.load_fires("FireSpread=false").unwrap();
            assert_eq!(count(&restored, "m8:flame:"), fire_count);
            assert_eq!(restored.generator_power_at(FRIDGE, false), backup);
            drop(restored);
            std::fs::remove_file(save).unwrap();
        }
    }

    #[test]
    fn generator_exhaust_tracks_committed_building_updates_separately_from_power() {
        let data = media_data();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = open(&data, store);
        let a = (10747, 9411, 0);
        let b = (10748, 9412, 0);
        game.positions.insert(OBSERVER, (10748.5, 9412.5, 0.0));
        let events = |g: &Game| {
            g.outbox
                .iter()
                .filter(|p| p.kind == PacketType::ToxicBuilding)
                .map(|p| p.payload.clone())
                .collect::<Vec<_>>()
        };
        let first = running_row(&game, 1, 10.0, 6);
        fail();
        assert!(game
            .commit_topology(a, vec![first.clone()], &[], vec![])
            .is_err());
        assert!(!game.exposed_to_generator(OBSERVER));
        game.commit_topology(OUTSIDE, vec![running_row(&game, 3, 10.0, 6)], &[], vec![])
            .unwrap();
        assert!(events(&game).is_empty());
        game.commit_topology(a, vec![first], &[], vec![]).unwrap();
        assert!(game.exposed_to_generator(OBSERVER));
        assert!(!game.exposed_to_generator(ACTOR));
        game.commit_topology(b, vec![running_row(&game, 2, 10.0, 6)], &[], vec![])
            .unwrap();
        game.commit_topology(b, vec![], &[], vec![]).unwrap();
        assert!(!game.exposed_to_generator(OBSERVER));
        game.world_age = 7.0;
        game.tick_generators();
        assert!(game.exposed_to_generator(OBSERVER));
        game.commit_topology(a, vec![], &[], vec![]).unwrap();
        assert!(!game.exposed_to_generator(OBSERVER));
        assert_eq!(
            events(&game),
            [1, 1, 0, 1, 0].map(|v| vec![0, 0, 0x29, 0xfd, 0, 0, 0x24, 0xc4, v])
        );
    }

    #[test]
    fn native_car_battery_charger_moves_items_and_adds_generator_draw() {
        use nec_persist::MemoryStore;

        let data = media_data();
        let mut game = open(&data, Box::new(MemoryStore::new()));
        let source = (10640, 10268, 0);
        let at = (10639, 10269, 0);
        game.positions.insert(ACTOR, (10639.5, 10269.5, 0.0));
        game.commit_topology(
            source,
            vec![running_row(&game, 200, 10.0, game.world_age as i32)],
            &[],
            Vec::new(),
        )
        .unwrap();
        game.generator_load_changes.insert(source);
        game.tick_generators();
        let baseline = placed(&game, source).power_draw;
        assert!(game.appliance_powered(at));
        grant(&mut game, "Base.CarBatteryCharger", 381);
        grant(&mut game, "Base.CarBattery1", 382);
        let battery = game.own_inventory_item(ACTOR, &player_box(), 382).unwrap();
        let drained = game
            .inventory
            .catalog()
            .with_item_uses(&battery, 20_000)
            .unwrap();
        game.inventory
            .commit_item_edits(
                &[ItemEdit {
                    container: player_box(),
                    remove: Some(382),
                    insert: Some(drained),
                }],
                vec![],
            )
            .unwrap();

        let accepted = send_action(
            &mut game,
            "ISPlaceCarBatteryChargerAction",
            &[("charger", Argument::Item(player_box(), 381))],
        );
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(game.own_inventory_item(ACTOR, &player_box(), 381).is_none());
        let charger = Argument::Object(ObjectRef {
            x: at.0,
            y: at.1,
            z: 0,
            index: game.site(at).unwrap().sprites.len() as i16,
        });
        let accepted = send_action(
            &mut game,
            "ISConnectCarBatteryToChargerAction",
            &[
                ("charger", charger.clone()),
                ("battery", Argument::Item(player_box(), 382)),
            ],
        );
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(game.own_inventory_item(ACTOR, &player_box(), 382).is_none());
        let accepted = send_action(
            &mut game,
            "ISActivateCarBatteryChargerAction",
            &[
                ("charger", charger.clone()),
                ("activate", Argument::Bool(true)),
            ],
        );
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        let started = game.world_age;
        game.tick_generators();
        assert!((placed(&game, source).power_draw - baseline - 0.05).abs() < 0.0001);
        game.world_age += 1.0;
        game.tick_chargers();
        let accepted = send_action(
            &mut game,
            "ISRemoveCarBatteryFromChargerAction",
            &[("charger", charger.clone())],
        );
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        let uses = game
            .own_inventory_item(ACTOR, &player_box(), 382)
            .unwrap()
            .base_fields()
            .unwrap()
            .uses
            .unwrap();
        let expected = 20_000 + ((game.world_age - started) * (100_000.0 / 6.0)) as i32;
        assert!(
            (uses - expected).abs() <= 1,
            "uses={uses}, expected={expected}"
        );
        game.tick_generators();
        assert!((placed(&game, source).power_draw - baseline).abs() < 0.0001);
        let accepted = send_action(
            &mut game,
            "ISTakeCarBatteryChargerAction",
            &[("charger", charger)],
        );
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(game.own_inventory_item(ACTOR, &player_box(), 381).is_some());
        assert!(game.object_rows(at).is_empty());
    }


    #[test]
    fn laundry_generator_load_changes_immediately_and_is_charged_at_the_hour() {
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.sandbox.water_shut = 14;
        game.world_age = 6.25;
        let source = (10754, 10210, 0);
        game.positions.insert(ACTOR, (10754.5, 10210.5, 0.0));
        let generator = running_row(&game, 1, 5.0, 6);
        game.commit_topologies(vec![(source, vec![generator])], &[], Vec::new()).unwrap();
        let baseline = game.generator_draw(source);
        let washer = ObjectRef { x: 10753, y: 10210, z: 0, index: 1 };
        let dryer = ObjectRef { x: 10753, y: 10209, z: 0, index: 1 };
        // Only the dryer shares its square with a light switch in the authored map.
        for (kind, object, increase) in [("ISToggleClothingWasher", washer, 0.09), ("ISToggleClothingDryer", dryer, 0.18)] {
            let accepted = send_action(&mut game, kind, &[("character", Argument::Player(0, 0)), ("object", Argument::Object(object))]);
            assert_eq!(complete(&mut game, accepted), TransactionState::Done);
            game.tick_generators();
            assert!((placed(&game, source).power_draw - baseline - increase).abs() < 0.00001);
            assert_eq!(placed(&game, source).fuel, 5.0);
        }
        game.world_age = 7.0;
        game.tick_generators();
        let expected = 5.0 - f64::from(baseline + 0.18) * game.sandbox.generator.fuel_consumption;
        assert!((f64::from(placed(&game, source).fuel) - expected).abs() < 0.00001);
        let accepted = send_action(&mut game, "ISToggleClothingDryer", &[("character", Argument::Player(0, 0)), ("object", Argument::Object(dryer))]);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        game.tick_generators();
        assert!((placed(&game, source).power_draw - baseline - 0.09).abs() < 0.00001);
        game.sandbox.water_shut = 0;
        game.tick_laundry_appliances(10000);
        game.tick_generators();
        assert!((placed(&game, source).power_draw - baseline).abs() < 0.00001);
    }

    #[test]
    fn combo_draw_stops_on_water_loss_before_the_first_minute() {
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.sandbox.water_shut = 14;
        game.world_age = 6.25;
        let source = (10716, 10273, 0);
        game.positions.insert(ACTOR, (10716.5, 10273.5, 0.0));
        let generator = running_row(&game, 1, 5.0, 6);
        game.commit_topologies(vec![(source, vec![generator])], &[], Vec::new()).unwrap();
        let baseline = game.generator_draw(source);
        let combo = ObjectRef { x: 10715, y: 10273, z: 0, index: 4 };
        let accepted = send_action(&mut game, "ISToggleComboWasherDryer", &[
            ("character", Argument::Player(0, 0)), ("object", Argument::Object(combo)),
        ]);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!((game.generator_draw(source) - baseline - 0.09).abs() < 0.00001);
        game.positions.insert(ACTOR + 1, (10717.5, 10273.5, 0.0));
        game.outbox.clear();
        game.sandbox.water_shut = 0;
        game.tick_laundry_appliances(10000);
        assert!((game.generator_draw(source) - baseline).abs() < 0.00001);

        // 42.23 ClothingWasherLogic sends WASHER_STATE on the dry transition.
        let mut off = vec![0];
        for coord in [10715.0_f32, 10273.0, 0.0] {
            off.extend(coord.to_be_bytes());
        }
        off.extend(4_i32.to_be_bytes());
        off.extend([11, 0]);
        for player in [ACTOR, ACTOR + 1] {
            let mut changes = game.outbox.iter().filter(|packet| {
                packet.target == Target::Player(player) && packet.kind == PacketType::ObjectChange
            });
            assert_eq!(changes.next().unwrap().payload, off);
            assert!(changes.next().is_none());
        }
        game.outbox.clear();
        game.tick_laundry_appliances(20000);
        assert!(!game.outbox.iter().any(|packet| packet.kind == PacketType::ObjectChange));
    }

    #[test]
    fn rosewood_storage_generators_roll_once() {
        let data = media_data();
        let world = &data.world;
        let (wx, wy) = (10644 / 8, 10262 / 8);
        let chunk = world.chunk(wx, wy).unwrap();
        let room = world.room_id_at(10644, 10262, 0).unwrap();
        let mut disabled = open(&data, Box::new(nec_persist::MemoryStore::new()));
        disabled.set_zombie_seed(1);
        disabled.sandbox.generator_spawning = 1;
        disabled.prepare_room_generators(wx, wy, &chunk).unwrap();
        disabled.sandbox.generator_spawning = 7;
        disabled.prepare_room_generators(wx, wy, &chunk).unwrap();
        assert!(disabled.topology.generator_sites.is_empty());

        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = open(&data, store);
        game.set_zombie_seed(1);
        game.sandbox.generator_spawning = 4;
        fail();
        assert!(game.prepare_room_generators(wx, wy, &chunk).is_err());
        assert!(game.topology.generator_sites.is_empty());
        game.prepare_room_generators(wx, wy, &chunk).unwrap();
        let sites = game.topology.generator_sites.clone();
        let mut in_room = sites.iter().copied().filter(|at| {
            world.room_id_at(at.0, at.1, at.2) == Some(room)
        });
        let at = in_room.next().unwrap();
        assert!(in_room.next().is_none());
        let generator = placed(&game, at);
        assert!(!generator.connected && !generator.activated);
        assert_eq!((generator.condition, generator.fuel), (100, 0.0));
        game.prepare_room_generators(wx, wy, &chunk).unwrap();
        assert_eq!(sites, game.topology.generator_sites);
        assert_eq!(game.object_rows(at).len(), 1);
        game.commit_topology(at, vec![], &[], vec![]).unwrap();
        game.prepare_room_generators(wx, wy, &chunk).unwrap();
        assert!(game.object_rows(at).is_empty());
    }

    fn editor_fixture(store: Box<dyn nec_persist::Store>) -> (Game, At) {
        let data = media_data();
        let mut game = open(&data, store);
        game.setup_m7_options("", None, None).unwrap();
        game.load_services().unwrap();
        let login = nec_proto::Login {
            username: "generator-owner".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(ACTOR, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.mark_services_joined(ACTOR);
        game.slots.insert(ACTOR, 0);
        game.sandbox.generator_spawning = 1;
        let at = (10807, 10420, 0);
        let (wx, wy) = (at.0 / 8, at.1 / 8);
        let chunk = data.world.chunk(wx, wy).unwrap();
        game.prepare_authored_generators(wx, wy, &chunk).unwrap();
        game.positions.insert(ACTOR, (10806., 10421., 0.));
        (game, at)
    }

    #[test]
    fn generator_ranges_wait_for_construction_but_exterior_edits_apply_immediately() {
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let (mut game, at) = editor_fixture(store);
        let mut rows = game.object_rows(at).to_vec();
        let Form::Generator(source) = &mut rows[0].form else { panic!() };
        source.connected = true;
        source.activated = true;
        source.fuel = 8.0;
        game.commit_topology(at, rows.clone(), &[], vec![]).unwrap();
        let edit = |radius, floors, exterior| {
            let mut body = Vec::new();
            nec_proto::connection::write_sandbox_options(
                &mut body,
                &[("GeneratorTileRange", radius), ("GeneratorVerticalPowerRange", floors),
                  ("AllowExteriorGenerator", exterior)],
                "Apocalypse",
            );
            body
        };
        let far = (at.0 + 20, at.1, 0);
        let above = (at.0 - 10, at.1, 2);
        let touches = |game: &Game| game.generator_chunk_sources(far.0 / 8, far.1 / 8)
            .contains(&(at.0, at.1, 0));
        let narrow = edit("10", "1", "true");
        assert!(game.on_sandbox_options(ACTOR, &narrow).is_none());
        game.console_command("setrole generator-owner admin");
        fail();
        assert!(game.on_sandbox_options(ACTOR, &narrow).is_none());
        assert_eq!(game.sandbox.generator.radius, 20);
        game.on_sandbox_options(ACTOR, &narrow).unwrap();
        assert_eq!(game.sandbox.generator.radius, 10);
        assert!(game.generator_power_at(far, true) && game.generator_power_at(above, true));
        assert!(touches(&game));
        game.on_sandbox_options(ACTOR, &edit("10", "1", "false")).unwrap();
        assert!(!game.generator_power_at(far, true));
        assert!(game.generator_power_at(far, false));
        game.on_sandbox_options(ACTOR, &narrow).unwrap();
        for active in [false, true] {
            let Form::Generator(source) = &mut rows[0].form else { panic!() };
            source.activated = active;
            game.commit_topology(at, rows.clone(), &[], vec![]).unwrap();
            assert_eq!(game.generator_power_at(far, true), active);
        }
        let cell = (at.0.div_euclid(64), at.1.div_euclid(64));
        game.generator_cells_arriving(&[(0, 0)]);
        assert!(game.generator_power_at(far, true));
        fail();
        game.generator_cells_arriving(&[cell]);
        assert!(game.generator_power_at(far, true) && touches(&game));
        game.generator_cells_arriving(&[]);
        assert!(!game.generator_power_at(far, true) && !touches(&game));
        assert!(!game.generator_power_at(above, true));
        assert!(game.generator_power_at((above.0, above.1, 1), true));

        game.on_sandbox_options(ACTOR, &edit("20", "3", "true")).unwrap();
        assert!(!game.generator_power_at(far, true));
        let mut extra = running_row(&game, 987654, 0.0, 0);
        let Form::Generator(source) = &mut extra.form else { panic!() };
        source.activated = false;
        fail();
        assert!(game.commit_topology(OUTSIDE, vec![extra.clone()], &[], vec![]).is_err());
        assert!(!game.generator_power_at(far, true));
        game.commit_topology(OUTSIDE, vec![extra], &[], vec![]).unwrap();
        assert!(game.generator_power_at(far, true) && game.generator_power_at(above, true));
    }

    #[test]
    fn generator_live_fuel_edits_settle_once_and_restore_pending_range_on_restart() {
        let path = std::env::temp_dir().join(format!("necrod-generator-rate-{}.db", crate::server_nanos()));
        let store = || Box::new(nec_persist::SqliteStore::open(&path).unwrap());
        let (wrapped, fail) = store_with_failure_injection(store());
        let (mut game, at) = editor_fixture(wrapped);
        let packet = |rate, radius| {
            let mut body = Vec::new();
            nec_proto::connection::write_sandbox_options(
                &mut body,
                &[("GeneratorFuelConsumption", rate), ("GeneratorTileRange", radius),
                  ("GeneratorVerticalPowerRange", "1"), ("ElecShutModifier", "0")],
                "Apocalypse",
            );
            body
        };
        let mut rows = game.object_rows(at).to_vec();
        let Form::Generator(source) = &mut rows[0].form else { panic!() };
        source.connected = true;
        source.activated = true;
        source.fuel = 8.0;
        source.last_hour = 6;
        game.world_age = 6.25;
        game.commit_topology(at, rows, &[], vec![]).unwrap();
        assert!(game.on_sandbox_options(ACTOR, &packet("0", "10")).is_none());
        game.console_command("setrole generator-owner admin");
        for bad in ["-0.01", "100.01", "NaN", "inf"] {
            assert!(game.on_sandbox_options(ACTOR, &packet(bad, "10")).is_none());
        }
        game.on_sandbox_options(ACTOR, &packet("0", "20")).unwrap();
        game.world_age = 7.25;
        game.tick_generators();
        assert_eq!(placed(&game, at).fuel, 8.0);
        assert_eq!(placed(&game, at).last_hour, 7);
        let draw = game.generator_draw(at);
        fail();
        assert!(game.on_sandbox_options(ACTOR, &packet("0.5", "10")).is_none());
        assert_eq!(game.sandbox.generator.fuel_consumption, 0.0);
        game.on_sandbox_options(ACTOR, &packet("0.5", "10")).unwrap();
        assert_eq!(game.generator_rules().radius, 20);
        game.world_age = 8.25;
        fail();
        game.tick_generators();
        assert_eq!(placed(&game, at).last_hour, 7);
        assert_eq!(placed(&game, at).fuel, 8.0);
        game.tick_generators();
        let expected = 8.0 - draw * 0.5;
        assert_eq!(placed(&game, at).fuel, expected);
        game.on_sandbox_options(ACTOR, &packet("100", "10")).unwrap();
        drop(game);
        let data = media_data();
        let mut game = Game::new(data.inventory(store(), 417));
        game.set_world(data.world.clone());
        game.world_age = 8.25;
        game.load_topology(None).unwrap();
        game.load_services().unwrap();
        game.rebuild_generator_power().unwrap();
        assert_eq!(game.generator_rules().radius, 10);
        assert_eq!(game.generator_rules().vertical_range, 1);
        assert_eq!(game.generator_rules().fuel_consumption, 100.0);
        assert_eq!(placed(&game, at).fuel, expected);
        game.world_age = 12.25;
        game.tick_generators();
        assert_eq!(placed(&game, at).fuel, 0.0);
        assert!(!placed(&game, at).active());
        assert!(!game.generator_power_at(at, false));
        drop(game);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn generator_recipe_and_instant_powers_are_independent_and_rechecked_at_completion() {
        let (mut game, at) = editor_fixture(Box::new(nec_persist::MemoryStore::new()));
        let plug = [
            ("generator", Argument::Object(ObjectRef { x: at.0, y: at.1, z: 0, index: 1 })),
            ("plug", Argument::Bool(true)),
        ];
        let both = [0, 0, 0, 0, 0, 2, 4, 13];
        let instant = [0, 0, 0, 0, 0, 1, 13];
        game.on_role_packet(ACTOR, PacketType::Cheats, &both);
        assert!(!game.knows_generator(ACTOR) && !game.instant_actions_enabled(ACTOR));
        game.console_command("setrole generator-owner admin");
        game.on_role_packet(ACTOR, PacketType::Cheats, &instant);
        assert!(game.instant_actions_enabled(ACTOR));
        assert_eq!(send_action(&mut game, "ISPlugGenerator", &plug).state, TransactionState::Reject);
        game.on_role_packet(ACTOR, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 4]);
        let accepted = send_action(&mut game, "ISPlugGenerator", &plug);
        assert_eq!(accepted.duration, Some(6000));
        game.on_role_packet(ACTOR, PacketType::Cheats, &instant);
        assert_eq!(complete(&mut game, accepted), TransactionState::Reject);
        assert!(!placed(&game, at).connected);
        game.on_role_packet(ACTOR, PacketType::Cheats, &both);
        let accepted = send_action(&mut game, "ISPlugGenerator", &plug);
        assert_eq!(accepted.duration, Some(20));
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(placed(&game, at).connected);
        game.console_command("setrole generator-owner user");
        assert!(!game.knows_generator(ACTOR) && !game.instant_actions_enabled(ACTOR));
        assert!(game.read_generator_manual(ACTOR).is_none());
    }

    #[test]
    fn editor_generator_sync_changes_fuel_only_after_commit() {
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let (mut game, at) = editor_fixture(store);
        let before = placed(&game, at).state();
        let updated = GeneratorSync { fuel: 4.5, ..before };
        let send = |g: &mut Game, state| g.on_sync_iso_object(
            "127.0.0.1:16261".parse().unwrap(), Some(ACTOR), &generator_sync(at, 1, state));
        send(&mut game, updated);
        assert_eq!(placed(&game, at).state(), before);
        game.console_command("setrole generator-owner admin");
        assert!(game.has_capability(ACTOR, "UseDebugContextMenu"));
        for invalid in [
            GeneratorSync { fuel: f32::NAN, ..before },
            GeneratorSync { fuel: 10.1, ..before },
            GeneratorSync { condition: 20, ..updated },
            GeneratorSync { connected: true, ..updated },
            GeneratorSync { activated: true, ..updated },
        ] {
            send(&mut game, invalid);
            assert_eq!(placed(&game, at).state(), before);
        }
        fail();
        send(&mut game, updated);
        assert_eq!(placed(&game, at).state(), before);
        send(&mut game, updated);
        assert_eq!(placed(&game, at).state(), updated);
    }

    #[test]
    fn authored_generators_convert_once_and_stay_gone_after_pickup() {
        let data = media_data();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = open(&data, store);
        game.sandbox.generator_spawning = 1;
        for (x, y, kind) in [
            (10747, 10390, "Base.Generator_Yellow"),
            (10754, 10411, "Base.Generator_Old"),
            (10807, 10420, "Base.Generator"),
            (7446, 8357, "Base.Generator_Blue"),
        ] {
            let at = (x, y, 0);
            let (wx, wy) = (x / 8, y / 8);
            let chunk = data.world.chunk(wx, wy).unwrap();
            let count = game.site(at).unwrap().sprites.len();
            fail();
            assert!(game.prepare_authored_generators(wx, wy, &chunk).is_err());
            assert!(game.object_rows(at).is_empty());
            assert_eq!(game.site(at).unwrap().sprites.len(), count);
            game.prepare_authored_generators(wx, wy, &chunk).unwrap();
            game.prepare_authored_generators(wx, wy, &chunk).unwrap();
            assert_eq!(game.site(at).unwrap().sprites.len() + 1, count);
            assert_eq!(game.object_rows(at).len(), 1);
            let generator = placed(&game, at);
            assert_eq!(generator.variant, kind);
            assert!(!generator.connected && !generator.activated);
            assert_eq!(generator.fuel, 0.0);
            assert!((1..=100).contains(&generator.condition));
            if kind != "Base.Generator_Old" {
                assert_eq!(generator.condition, 100);
            }
            game.positions
                .insert(ACTOR, (x as f32 + 0.5, y as f32 + 0.5, 0.0));
            game.hands.insert(ACTOR, (-1, -1));
            let id = game.object_rows(at)[0].id;
            game.change_generator(ACTOR, at, id, Change::Take).unwrap();
            game.prepare_authored_generators(wx, wy, &chunk).unwrap();
            assert!(game.object_rows(at).is_empty());
        }
    }

    #[test]
    fn generator_pickup_moves_heavy_hands_to_the_actor_square_atomically() {
        let data = media_data();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = open(&data, store);
        let mut row = running_row(&game, 801, 5.0, 0);
        let Form::Generator(state) = &mut row.form else {
            unreachable!()
        };
        state.connected = false;
        state.activated = false;
        game.commit_topology(OUTSIDE, vec![row], &[], vec![])
            .unwrap();
        let near = (OUTSIDE.0 + 1, OUTSIDE.1, 0);
        game.positions
            .insert(ACTOR, (near.0 as f32 + 0.5, near.1 as f32 + 0.5, 0.0));
        grant(&mut game, "Base.Generator_Blue", 9010);
        game.hands.insert(ACTOR, (9010, 9010));
        fail();
        assert!(game
            .change_generator(ACTOR, OUTSIDE, 801, Change::Take)
            .is_err());
        assert_eq!(placed(&game, OUTSIDE).fuel, 5.0);
        assert!(game.object_rows(near).is_empty());
        assert_eq!(game.hands[&ACTOR], (9010, 9010));
        game.change_generator(ACTOR, OUTSIDE, 801, Change::Take)
            .unwrap();
        assert!(game.object_rows(OUTSIDE).is_empty());
        assert_eq!(game.object_rows(near).len(), 1);
        assert_eq!(placed(&game, near).variant, "Base.Generator_Blue");
        assert!(game
            .own_inventory_item(ACTOR, &player_box(), 9010)
            .is_none());
        let (main, other) = game.hands[&ACTOR];
        assert_eq!(main, other);
        assert!(game
            .own_inventory_item(ACTOR, &player_box(), main)
            .is_some());
        grant(&mut game, "Base.IronBloom", 9011);
        game.hands.insert(ACTOR, (-1, 9011));
        let durable = game.object_rows(near)[0].id;
        game.change_generator(ACTOR, near, durable, Change::Take)
            .unwrap();
        let floor = ContainerId::Floor {
            x: near.0,
            y: near.1,
            z: 0,
            squares: vec![],
        };
        assert!(game
            .inventory
            .items_in(&floor)
            .unwrap()
            .iter()
            .any(|item| item.id() == 9011));
        assert!(game
            .own_inventory_item(ACTOR, &player_box(), 9011)
            .is_none());
    }

    #[test]
    fn generator_repairs_revalidate_and_commit_scrap_condition_and_xp_together() {
        let data = media_data();
        let (store, fail) = store_with_failure_injection(Box::new(nec_persist::MemoryStore::new()));
        let mut game = open(&data, store);
        let mut row = running_row(&game, 701, 5.0, 0);
        let Form::Generator(state) = &mut row.form else {
            unreachable!()
        };
        state.condition = 91;
        state.activated = false;
        game.commit_topology(OUTSIDE, vec![row.clone()], &[], vec![])
            .unwrap();
        let request = [(
            "generator",
            Argument::Object(ObjectRef {
                index: game.site(OUTSIDE).unwrap().sprites.len() as i16,
                x: OUTSIDE.0,
                y: OUTSIDE.1,
                z: 0,
            }),
        )];
        let repair = |game: &mut Game| send_action(game, "ISFixGenerator", &request);
        let xp = |game: &Game, actor| game.bodies[&actor].condition.skill_xp("Electricity");
        assert_eq!(repair(&mut game).state, TransactionState::Reject);
        grant(&mut game, "Base.ElectronicsScrap", 9101);
        game.hands.insert(ACTOR, (9101, -1));
        let accepted = repair(&mut game);
        assert_eq!(accepted.duration, Some(3000));
        game.cancel_timed_action(ACTOR, 3);
        game.skew_ms += 3100;
        game.tick();
        let accepted = repair(&mut game);
        fail();
        assert_eq!(complete(&mut game, accepted), TransactionState::Reject);
        assert_eq!(game.hands[&ACTOR], (9101, -1));
        assert_eq!(placed(&game, OUTSIDE).condition, 91);
        assert_eq!(xp(&game, ACTOR), 0.0);

        let accepted = repair(&mut game);
        let scrap = game.inventory.remove_item(&player_box(), 9101).unwrap();
        assert_eq!(complete(&mut game, accepted), TransactionState::Reject);
        assert_eq!(xp(&game, ACTOR), 0.0);
        game.inventory.insert_item(&player_box(), scrap).unwrap();
        for replacement in [vec![], vec![running_row(&game, 701, 5.0, 0)], {
            let mut other = row.clone();
            other.id = 702;
            vec![other]
        }] {
            let accepted = repair(&mut game);
            game.commit_topology(OUTSIDE, replacement, &[], vec![])
                .unwrap();
            assert_eq!(complete(&mut game, accepted), TransactionState::Reject);
            game.commit_topology(OUTSIDE, vec![row.clone()], &[], vec![])
                .unwrap();
        }
        let accepted = repair(&mut game);
        game.positions.insert(ACTOR, (0.0, 0.0, 0.0));
        assert_eq!(complete(&mut game, accepted), TransactionState::Reject);
        game.positions.insert(ACTOR, (10755.5, 9413.5, 0.0));
        let accepted = repair(&mut game);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert_eq!(game.hands[&ACTOR], (-1, -1));
        assert_eq!(placed(&game, OUTSIDE).condition, 95);
        assert_eq!(xp(&game, ACTOR), 1.25);
        assert!(game
            .own_inventory_item(ACTOR, &player_box(), 9101)
            .is_none());
        for id in 9102..=9103 {
            grant(&mut game, "Base.ElectronicsScrap", id);
        }
        let accepted = repair(&mut game);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert_eq!(placed(&game, OUTSIDE).condition, 99);
        game.prepare_character(OBSERVER, "repair-helper", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(OBSERVER, game.positions[&ACTOR]);
        let bag = ContainerId::PlayerInventory { player: OBSERVER };
        let reg = game
            .inventory
            .catalog()
            .lookup("Base.ElectronicsScrap")
            .unwrap();
        let item = game.inventory.build_item(reg, 9200).unwrap();
        game.inventory.insert_item(&bag, item).unwrap();
        assert!(game
            .generator_change_duration(OBSERVER, OUTSIDE, 701, &Change::Repair)
            .is_ok());
        let accepted = repair(&mut game);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(game
            .change_generator(OBSERVER, OUTSIDE, 701, Change::Repair)
            .is_err());
        assert_eq!(placed(&game, OUTSIDE).condition, 100);
        assert_eq!(xp(&game, ACTOR), 3.75);
        assert_eq!(xp(&game, OBSERVER), 0.0);
        assert!(game.own_inventory_item(OBSERVER, &bag, 9200).is_some());
        assert_eq!(repair(&mut game).state, TransactionState::Reject);
    }

    #[test]
    fn generator_lifecycle_uses_stock_actions_and_commits_power_and_fuel() {
        let data = media_data();
        let save = std::env::temp_dir().join(format!(
            "necrod-generator-lifecycle-{}-{}.db",
            std::process::id(),
            crate::server_nanos()
        ));
        let store = || Box::new(nec_persist::SqliteStore::open(&save).unwrap());
        let (with_fault, fail_next) = nec_game::fixtures::store_with_commit_failure_on(
            store(), crate::game::topology::square_key(OUTSIDE),
        );
        let mut game = open(&data, with_fault);
        game.world_age = 6.25;
        game.sample_carried_food_clock();
        grant(&mut game, "Base.Generator_Yellow", 9000);
        grant(&mut game, MANUAL, 9001);
        grant(&mut game, "Base.PetrolCan", 9002);
        game.hands.insert(ACTOR, (9000, 9000));
        let wire_inventory = ContainerId::PlayerInventory { player: 0 };
        let generator_item = Argument::Item(wire_inventory.clone(), 9000);
        let manual_item = Argument::Item(wire_inventory.clone(), 9001);
        let petrol = Argument::Item(wire_inventory, 9002);
        let square = Argument::Square(OUTSIDE.0, OUTSIDE.1, OUTSIDE.2 as i8);
        let placement = [("item", generator_item), ("sq", square)];
        let accepted = send_action(&mut game, "ISDropWorldItemAction", &placement);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(game
            .own_inventory_item(ACTOR, &player_box(), 9000)
            .is_none());
        assert_eq!(game.hands[&ACTOR], (-1, -1));
        let added = game
            .outbox
            .iter()
            .filter(|p| p.kind == PacketType::AddItemToMap)
            .collect::<Vec<_>>();
        assert_eq!(added.len(), 2);
        assert!(added.iter().all(|p| p.payload[1] == 22));
        let index = game.site(OUTSIDE).unwrap().sprites.len() as i16;
        let object = Argument::Object(ObjectRef {
            index,
            x: OUTSIDE.0,
            y: OUTSIDE.1,
            z: 0,
        });
        let plug = [
            ("generator", object.clone()),
            ("plug", Argument::Bool(true)),
        ];
        let denied = send_action(&mut game, "ISPlugGenerator", &plug);
        assert_eq!(denied.state, TransactionState::Reject);
        let accepted = send_action(&mut game, "ISReadABook", &[("item", manual_item)]);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(game.knows_generator(ACTOR));
        let accepted = send_action(&mut game, "ISPlugGenerator", &plug);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(placed(&game, OUTSIDE).connected);
        let can = game.own_inventory_item(ACTOR, &player_box(), 9002).unwrap();
        let fluid = game.inventory_fluid(&can).unwrap();
        let available = fluid.capacity();
        assert_eq!((available, fluid.amount()), (10.0, 10.0));
        for amount in [1.0, 3.625, 0.0] {
            let saved =
                nec_proto::fluid::FluidContainer::filled(10.0, "GasCan", "Petrol", amount).unwrap();
            let persisted = saved.write_item(&can).unwrap();
            assert_eq!(game.inventory_fluid(&persisted).unwrap().amount(), amount);
        }
        let refuel = [("generator", object.clone()), ("petrol", petrol)];
        let denied = send_action(&mut game, "ISAddFuel", &refuel);
        assert_eq!(denied.state, TransactionState::Reject);
        game.hands.insert(ACTOR, (9002, -1));
        let accepted = send_action(&mut game, "ISAddFuel", &refuel);
        fail_next();
        assert_eq!(complete(&mut game, accepted), TransactionState::Reject);
        assert_eq!(placed(&game, OUTSIDE).fuel, 0.0);
        let preserved = game.own_inventory_item(ACTOR, &player_box(), 9002).unwrap();
        assert_eq!(
            game.inventory_fluid(&preserved).unwrap().amount(),
            available
        );
        let accepted = send_action(&mut game, "ISAddFuel", &refuel);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        let remaining = game.own_inventory_item(ACTOR, &player_box(), 9002).unwrap();
        assert_eq!(
            game.inventory_fluid(&remaining).unwrap().amount(),
            available - 10.0
        );
        let start = [
            ("generator", object.clone()),
            ("activate", Argument::Bool(true)),
        ];
        game.positions.insert(OBSERVER, (10748.5, 9410.5, 3.0));
        let accepted = send_action(&mut game, "ISActivateGenerator", &start);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(game.generator_power_at(FRIDGE, false));
        assert_eq!(
            game.generator_chunk_sources(FRIDGE.0.div_euclid(8), FRIDGE.1.div_euclid(8)),
            [(OUTSIDE.0, OUTSIDE.1, 0)]
        );
        assert!(game.generator_chunk_sources(2_000, 2_000).is_empty());
        assert!(!electricity::grid_available(
            &game.sandbox,
            game.world_age,
            false
        ));
        let fridge_sprite = game.site(FRIDGE).unwrap().sprites[2];
        let cold = data.world.tiles().containers_of(fridge_sprite).unwrap();
        assert_eq!(cold.primary.as_deref(), Some("fridge"));
        assert!(cold.freezer);
        let draw = placed(&game, OUTSIDE).power_draw;
        assert!(draw >= 0.14999, "unexpected generator draw: {draw}");
        assert!(game
            .outbox
            .iter()
            .any(|p| p.target == Target::Player(OBSERVER)
                && p.kind == PacketType::SyncIsoObject
                && SyncIsoObject::decode(&p.payload).unwrap().body[8] == 1));
        drop(game);

        let mut game = open(&data, store());
        assert!(game.knows_generator(ACTOR));
        assert!(game.generator_power_at(FRIDGE, false));
        let chunk = data
            .world
            .chunk(OUTSIDE.0.div_euclid(8), OUTSIDE.1.div_euclid(8))
            .unwrap();
        let objects =
            game.dynamic_chunk_objects(OUTSIDE.0.div_euclid(8), OUTSIDE.1.div_euclid(8), &chunk);
        assert!(objects.iter().any(|(_, _, body)| body.class_id() == 22));
        game.world_age = f64::from(placed(&game, OUTSIDE).last_hour) + 1.0;
        game.sample_carried_food_clock();
        game.tick_generators();
        assert!(
            (placed(&game, OUTSIDE).fuel - (10.0 - placed(&game, OUTSIDE).power_draw * 0.1)).abs()
                < 0.00001
        );
        let stop = [
            ("generator", object.clone()),
            ("activate", Argument::Bool(false)),
        ];
        let accepted = send_action(&mut game, "ISActivateGenerator", &stop);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(!game.generator_power_at(FRIDGE, false));
        let unplug = [
            ("generator", object.clone()),
            ("plug", Argument::Bool(false)),
        ];
        let accepted = send_action(&mut game, "ISPlugGenerator", &unplug);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        let state = placed(&game, OUTSIDE).clone();
        let accepted = send_action(&mut game, "ISTakeGenerator", &[("generator", object)]);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(game.object_rows(OUTSIDE).is_empty());
        let (main, secondary) = game.hands[&ACTOR];
        assert_eq!(main, secondary);
        let picked = game.own_inventory_item(ACTOR, &player_box(), main).unwrap();
        assert_eq!(
            game.inventory
                .catalog()
                .info(picked.registry_id())
                .unwrap()
                .full_type,
            "Base.Generator_Yellow"
        );
        let replacement = fresh_generator("Base.Generator_Yellow", &picked, 100);
        assert_eq!(replacement.fuel, state.fuel);
        assert_eq!(replacement.condition, state.condition);
        drop(game);
        std::fs::remove_file(save).unwrap();
    }

    #[test]
    fn inventory_pane_drop_cancels_and_keeps_the_generator_kind_on_completion() {
        use nec_proto::inventory::TransactionEntry;
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        grant(&mut game, "Base.Generator", 1);
        let floor = ContainerId::Floor {
            x: OUTSIDE.0,
            y: OUTSIDE.1,
            z: 0,
            squares: Vec::new(),
        };
        let request = ItemTransaction {
            id: 11,
            player: 0,
            entries: vec![TransactionEntry {
                item_id: 1,
                source: ContainerId::PlayerInventory { player: 0 },
                destination: floor.clone(),
            }],
            state: TransactionState::Request,
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        let peer = "127.0.0.1:62231".parse().unwrap();
        game.on_item_transaction(peer, ACTOR, &request.encode());
        let accepted = ItemTransaction::decode(&game.outbox.last().unwrap().payload).unwrap();
        assert_eq!(accepted.state, TransactionState::Accept);
        game.on_item_transaction(peer, ACTOR, &super::super::reject(request.id).encode());
        game.skew_ms += accepted.duration.unwrap() as u64 + 1;
        game.tick();
        assert!(game.object_rows(OUTSIDE).is_empty());
        assert!(game.own_inventory_item(ACTOR, &player_box(), 1).is_some());
        game.on_item_transaction(peer, ACTOR, &request.encode());
        let accepted = ItemTransaction::decode(&game.outbox.last().unwrap().payload).unwrap();
        assert_eq!(accepted.state, TransactionState::Accept);
        game.skew_ms += accepted.duration.unwrap() as u64 + 1;
        game.tick();
        assert!(game.own_inventory_item(ACTOR, &player_box(), 1).is_none());
        assert!(game.inventory.items_in(&floor).unwrap().is_empty());
        assert_eq!(placed(&game, OUTSIDE).variant, "Base.Generator");
    }

    #[test]
    fn overlapping_generator_survives_depletion_restart_and_pause_empty() {
        let data = media_data();
        let save = std::env::temp_dir().join(format!(
            "necrod-generator-overlap-{}-{}.db",
            std::process::id(),
            crate::server_nanos()
        ));
        let store = || Box::new(nec_persist::SqliteStore::open(&save).unwrap());
        let mut game = open(&data, store());
        game.world_age = 6.9;
        game.sample_carried_food_clock();
        let second = (OUTSIDE.0 - 1, OUTSIDE.1, 0);
        let first_row = running_row(&game, 1, 0.001, 6);
        let second_row = running_row(&game, 2, 5.0, 6);
        let freezer = ContainerId::ObjectContainer {
            x: FRIDGE.0,
            y: FRIDGE.1,
            z: 0,
            index: 2,
            container_index: 1,
        };
        let registry = game.inventory.catalog().lookup("Base.Apple").unwrap();
        let apple = game.inventory.build_item(registry, 203).unwrap();
        game.inventory.insert_item(&freezer, apple).unwrap();
        game.commit_topologies(
            vec![(OUTSIDE, vec![first_row]), (second, vec![second_row])],
            &[],
            Vec::new(),
        )
        .unwrap();
        let proof = |game: &Game| {
            game.inventory
                .store()
                .meta_entries("m6:food_appliance_power:")
                .unwrap()
        };
        let continuous_power = proof(&game);
        assert!(continuous_power
            .iter()
            .any(|(key, bytes)| key.contains(":10748:9410:0:2:1:") && bytes[0] == 1));
        assert!(game.generator_power_at(FRIDGE, false));

        drop(game);
        let mut game = open(&data, store());
        assert_eq!(game.world_age, 6.9);
        assert_eq!(proof(&game), continuous_power);
        game.health_rules.pause_empty = true;
        game.positions.clear();
        game.skew_ms += 60_000;
        game.tick();
        assert_eq!(game.world_age, 6.9);
        assert_eq!(placed(&game, OUTSIDE).fuel, 0.001);
        assert_eq!(placed(&game, second).fuel, 5.0);
        game.world_age = 7.0;
        game.sample_carried_food_clock();
        game.tick_generators();
        assert!(!placed(&game, OUTSIDE).active());
        assert_eq!(placed(&game, OUTSIDE).fuel, 0.0);
        assert!(placed(&game, second).active());
        assert!(game.generator_power_at(FRIDGE, false));
        assert_eq!(proof(&game), continuous_power);
        game.commit_topology(second, Vec::new(), &[], Vec::new())
            .unwrap();
        assert!(!game.generator_power_at(FRIDGE, false));
        assert_ne!(proof(&game), continuous_power);
        drop(game);
        let game = open(&data, store());
        assert_eq!(game.world_age, 7.0);
        assert!(!game.generator_power_at(FRIDGE, false));
        assert_eq!(placed(&game, OUTSIDE).fuel, 0.0);
        drop(game);
        std::fs::remove_file(save).unwrap();
    }

    /// A map object with a `kind` container: `(x, y, z, object index, container slot)`, optionally
    /// indoors and within the default generator circle around `OUTSIDE`.
    fn find_appliance(game: &mut Game, kind: &str, near_generator: bool) -> Option<(i32, i32, i32, i16, i16)> {
        let map = game.map.clone().unwrap();
        for cx in OUTSIDE.0.div_euclid(8) - 4..=OUTSIDE.0.div_euclid(8) + 4 {
            for cy in OUTSIDE.1.div_euclid(8) - 4..=OUTSIDE.1.div_euclid(8) + 4 {
                let Some(chunk) = map.chunk(cx, cy) else { continue };
                for square in chunk.squares.iter().filter(|square| square.z == 0 && square.room.is_some()) {
                    let (x, y) = (cx * 8 + i32::from(square.x), cy * 8 + i32::from(square.y));
                    if near_generator && !game.sandbox.generator.covers([OUTSIDE.0, OUTSIDE.1, 0], [x, y, 0], false) {
                        continue;
                    }
                    for index in 0..square.sprites.len() as i16 {
                        let Ok(containers) = game.inventory.object_containers(x, y, 0, index) else { continue };
                        if let Some(slot) = containers.iter().position(|container| container.kind == kind) {
                            return Some((x, y, 0, index, slot as i16));
                        }
                    }
                }
            }
        }
        None
    }

    fn fluid_vessel(game: &Game, name: &str, id: i32) -> ItemRecord {
        let registry = game.inventory.catalog().lookup(name).unwrap();
        let item = game.inventory.build_item(registry, id).unwrap();
        let fluid = game.inventory.catalog().info(registry).unwrap().script.fluid.clone().unwrap();
        nec_proto::fluid::FluidContainer::filled(fluid.capacity, &fluid.name, "Water", 1.0)
            .unwrap()
            .write_item(&item)
            .unwrap()
    }

    fn sync_stove(game: &mut Game, key: (i32, i32, i32, i16), on: bool, timer: i32, max: f32) {
        let mut body = timer.to_be_bytes().to_vec();
        body.extend(max.to_be_bytes());
        let wire = SyncIsoObject { class_id: nec_proto::map_object::CLASS_STOVE, x: key.0, y: key.1, z: key.2, index: key.3 as i8, exist: 1, state: u8::from(on), body }.encode();
        game.on_sync_iso_object("127.0.0.1:62231".parse().unwrap(), Some(ACTOR), &wire);
    }

    #[test]
    fn authored_room_switch_updates_generator_load_only_on_valid_toggle() {
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.world_age = 6.25;
        game.sample_carried_food_clock();
        let at = (10748, 9414, 0);
        let square = game.site(at).unwrap();
        let index = square.sprites.iter().position(|&sprite| {
            data.world.tiles().is_room_light_switch(sprite)
        }).expect("authored room switch");
        let sync = SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_LIGHT_SWITCH,
            x: at.0,
            y: at.1,
            z: at.2,
            index: index as i8,
            exist: 1,
            state: 1,
            body: Vec::new(),
        };
        let room = data.world.room_id_at(at.0, at.1, at.2).unwrap();
        let peer = "127.0.0.1:62231".parse().unwrap();
        game.positions.insert(ACTOR, (10748.5, 9413.5, 0.0));
        game.on_sync_iso_object(peer, Some(ACTOR), &sync.encode());
        assert!(!game.room_lights_active(room));

        let running = running_row(&game, 1, 5.0, 6);
        game.commit_topologies(vec![(OUTSIDE, vec![running])], &[], Vec::new()).unwrap();
        let before = game.generator_draw(OUTSIDE);
        game.on_sync_iso_object(peer, Some(ACTOR), &sync.encode());
        assert!(game.room_lights_active(room));
        assert!((game.generator_draw(OUTSIDE) - before - 0.002).abs() < 0.00001);
        game.tick_generators();
        let Form::Generator(generator) = &game.object_rows(OUTSIDE)[0].form else {
            panic!("generator missing");
        };
        assert!((generator.power_draw - before - 0.002).abs() < 0.00001);
        let off = SyncIsoObject { state: 0, ..sync };
        game.on_sync_iso_object(peer, Some(ACTOR), &off.encode());
        assert!(!game.room_lights_active(room));
        assert!((game.generator_draw(OUTSIDE) - before).abs() < 0.00001);

        let object = nec_proto::timed_action::ObjectRef {
            x: at.0, y: at.1, z: 0, index: index as i16,
        };
        let toggle = |game: &mut Game| send_action(game, "ISToggleLightAction", &[
            ("character", Argument::Player(0, 0)), ("object", Argument::Object(object)),
        ]);
        let accepted = toggle(&mut game);
        assert_eq!(accepted.duration, Some(20));
        assert!(!game.room_lights_active(room));
        game.positions.insert(ACTOR, (10760.0, 9413.5, 0.0));
        assert_eq!(complete(&mut game, accepted), TransactionState::Reject);
        assert!(!game.room_lights_active(room));
        game.positions.insert(ACTOR, (10748.5, 9413.5, 0.0));
        game.outbox.clear();
        let accepted = toggle(&mut game);
        assert_eq!(complete(&mut game, accepted), TransactionState::Done);
        assert!(game.room_lights_active(room));
        assert!((game.generator_draw(OUTSIDE) - before - 0.002).abs() < 0.00001);
        assert!(game.outbox.iter().any(|m| m.kind == PacketType::SyncIsoObject
            && m.target == Target::Near && m.payload[14..] == [1, 29]));
    }

    #[test]
    fn authored_television_updates_generator_draw_only_when_powered_and_on() {
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.world_age = 6.25;
        game.sample_carried_food_clock();
        let at = (10639, 10270, 0);
        let index = game.site(at).unwrap().sprites.iter().position(|&sprite| {
            data.world.tiles().moveable_by_id(sprite)
                .is_some_and(|tile| tile.get("signal") == Some("tv"))
        }).expect("authored television");
        let source = (10638, 10268, 0);
        let mut request = vec![1];
        for value in [at.0, at.1, at.2, index as i32] {
            request.extend(value.to_be_bytes());
        }
        request.extend([0, 0, 1]);
        game.positions.insert(ACTOR, (10638.5, 10267.5, 0.0));
        game.on_television_state(ACTOR, &request);
        let running = running_row(&game, 1, 5.0, 6);
        game.commit_topologies(vec![(source, vec![running])], &[], Vec::new()).unwrap();

        let baseline = game.generator_draw(source);
        game.on_television_state(ACTOR, &request);
        game.tick_generators();
        assert!((placed(&game, source).power_draw - baseline - 0.03).abs() < 0.00001);
        // Losing the last supply switches the device off. Restoring power
        // does not count as another press of the television's power button.
        let running = game.objects_on_site(source);
        game.load_mains_devices().unwrap();
        game.outbox.clear();
        game.commit_topology(source, vec![], &[], Vec::new()).unwrap();
        game.tick_radios();
        let mut off = request.clone();
        *off.last_mut().unwrap() = 0;
        assert!(game.outbox.iter().any(|message| {
            message.kind == PacketType::RadioDeviceDataState && message.payload == off
        }));
        game.commit_topology(source, running, &[], Vec::new()).unwrap();
        assert!((game.generator_draw(source) - baseline).abs() < 0.00001);
        game.on_television_state(ACTOR, &request);
        *request.last_mut().unwrap() = 0;
        game.on_television_state(ACTOR, &request);
        game.tick_generators();
        assert!((placed(&game, source).power_draw - baseline).abs() < 0.00001);
    }

    #[test]
    fn authored_colored_light_defaults_on_and_toggles_its_own_generator_draw() {
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.world_age = 6.25;
        game.sample_carried_food_clock();
        let at = (10744, 9415, 0);
        let square = game.site(at).unwrap();
        let index = square.sprites.iter().position(|&sprite| {
            data.world.tiles().fixture_light(sprite).is_some_and(|fixture| !fixture.street)
        }).expect("authored light fixture");
        let sprite = square.sprites[index];
        let running = running_row(&game, 1, 5.0, 6);
        game.commit_topologies(vec![(OUTSIDE, vec![running])], &[], Vec::new()).unwrap();
        let baseline = game.generator_draw(OUTSIDE);
        assert!(game.fixture_light_active(at, sprite));
        let sync = SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_LIGHT_SWITCH,
            x: at.0,
            y: at.1,
            z: at.2,
            index: index as i8,
            exist: 1,
            state: 0,
            body: Vec::new(),
        };
        let peer = "127.0.0.1:62231".parse().unwrap();
        game.positions.insert(ACTOR, (10744.5, 9414.5, 0.0));
        game.on_sync_iso_object(peer, Some(ACTOR), &sync.encode());
        assert!(!game.fixture_light_active(at, sprite));
        assert!((baseline - game.generator_draw(OUTSIDE) - 0.002).abs() < 0.00001);
        game.on_sync_iso_object(peer, Some(ACTOR), &SyncIsoObject { state: 1, ..sync }.encode());
        assert!(game.fixture_light_active(at, sprite));
        assert!((baseline - game.generator_draw(OUTSIDE)).abs() < 0.00001);
    }

    #[test]
    fn appliance_panel_sets_timer_and_temperature_before_toggling_on_generator_power() {
        use nec_proto::table::{Command, Value};
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.world_age = 6.25;
        game.slots.insert(ACTOR, 0);
        for (kind, max, timer) in [("microwave", 130, 1800), ("stove", 300, 3600)] {
            let (x, y, z, index, _) = find_appliance(&mut game, kind, true).unwrap();
            let key = (x, y, z, index);
            let command = |slot, seconds, temp| {
                let args = [("x", x), ("y", y), ("z", z), ("timer", seconds), ("maxTemperature", temp)]
                    .into_iter().map(|(k, v)| (Value::Text(k.into()), Value::Number(f64::from(v)))).collect();
                let mut wire = vec![slot];
                wire.extend(Command {
                    slot, module: "stove".into(), verb: "setOvenParamsAndToggle".into(), args,
                }.encode_server());
                wire
            };
            let request = command(0, timer, max);
            let near = (x as f32 + 0.5, y as f32 + 1.5, z as f32);
            game.positions.insert(ACTOR, near);
            if kind == "microwave" {
                game.on_client_command(ACTOR, &request);
                assert!(!game.stoves.stove_active(key), "grid off");
                let running = running_row(&game, 1, 5.0, 6);
                game.commit_topologies(vec![(OUTSIDE, vec![running])], &[], Vec::new()).unwrap();
            }
            game.outbox.clear();
            game.positions.insert(ACTOR, (near.0 + 10.0, near.1, near.2));
            game.on_client_command(ACTOR, &request);
            game.positions.insert(ACTOR, near);
            game.on_client_command(ACTOR, &command(1, timer, max));
            game.on_client_command(ACTOR, &command(0, -50, max));
            assert!(!game.stoves.stove_active(key));
            assert!(game.outbox.is_empty());
            game.on_client_command(ACTOR, &request);
            assert!(game.stoves.stove_active(key), "{kind} panel did not turn on");
            assert_eq!(game.stoves.stove_max(key), Some(max as f32));
            let sync = SyncIsoObject::decode(&game.outbox.last().unwrap().payload).unwrap();
            assert_eq!(sync.state, 1);
            assert_eq!(sync.body, [timer.to_be_bytes(), (max as f32).to_be_bytes()].concat());
            game.on_client_command(ACTOR, &request);
            assert!(!game.stoves.stove_active(key));
        }
    }

    #[test]
    fn indoor_oven_on_generator_with_grid_off_heats_water_then_cools_when_power_stops() {
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.world_age = 6.25;
        game.sample_carried_food_clock();
        let (x, y, z, index, slot) =
            find_appliance(&mut game, "stove", true).expect("an indoor stove inside the generator circle");
        let key = (x, y, z, index);
        assert!(!electricity::grid_available(&game.sandbox, game.world_age, false), "grid is off");
        assert!(!game.generator_consumer_exterior((x, y, z)), "the oven is indoors");
        game.positions.insert(ACTOR, (x as f32 + 0.5, y as f32 + 1.5, 0.0));
        let oven = ContainerId::ObjectContainer { x, y, z: 0, index, container_index: slot };
        game.inventory.insert_item(&oven, fluid_vessel(&game, "Base.Saucepan", 7001)).unwrap();

        // No generator and no grid: it cannot be switched on.
        sync_stove(&mut game, key, true, -1, 200.0);
        assert!(!game.stoves.stove_active(key));

        let running = running_row(&game, 1, 5.0, 6);
        game.commit_topologies(vec![(OUTSIDE, vec![running])], &[], Vec::new()).unwrap();
        assert!(game.generator_power_at((x, y, z), false));
        let baseline = game.generator_draw(OUTSIDE);
        sync_stove(&mut game, key, true, -1, 1_000.0);
        assert!(game.stoves.stove_active(key));
        assert!((game.generator_draw(OUTSIDE) - baseline - 0.09).abs() < 0.00001);
        game.tick_generators();
        let Form::Generator(generator) = &game.object_rows(OUTSIDE)[0].form else {
            panic!("generator missing");
        };
        assert!((generator.power_draw - baseline - 0.09).abs() < 0.00001);
        assert_eq!(game.stoves.stove_max(key), Some(300.0));
        for _ in 0..4 {
            game.advance_stoves(6.0);
        }
        let hot = game.item_heat(7001);
        assert!(hot > 1.6 && hot <= 3.0, "{hot}");

        // Generator heat advances burnt Food, but Food.update only rolls on grid power.
        let egg = game.inventory.catalog().lookup("Base.Egg").unwrap();
        let egg = game.inventory.build_item(egg, 7002).unwrap();
        let mut burnt = egg.food().unwrap();
        burnt.burnt = true;
        burnt.cooking_time = Some(60.0);
        burnt.heat = Some(3.0);
        game.inventory.insert_item(&oven, egg.with_food(&burnt).unwrap()).unwrap();
        let heaters = game.raw_food_heaters();
        assert!(heaters[&key].temperature > 1.6);
        let mut rng = game.bite_rng.clone();
        game.process_cooking_pass(6_000, [(x.div_euclid(8), y.div_euclid(8))].into(), 1, &heaters).unwrap();
        let burnt = game.inventory.items_in(&oven).unwrap().iter()
            .find(|item| item.id() == egg.id()).unwrap().food().unwrap();
        assert!(burnt.cooking_time.unwrap() > 60.0);
        assert!(burnt.is_cookable);
        assert_eq!(game.bite_rng.clone().below(u32::MAX), rng.below(u32::MAX));
        assert!(game.outbox.iter().all(|packet| packet.kind != PacketType::StartFire));

        game.world_age = 7.0;
        game.tick_generators();
        let Form::Generator(generator) = &game.object_rows(OUTSIDE)[0].form else {
            panic!("generator missing");
        };
        let expected = 5.0 - (baseline + 0.09) * game.sandbox.generator.fuel_consumption as f32;
        assert!((generator.fuel - expected).abs() < 0.00001);

        // The generator stops: the oven switches itself off and the pot cools to ordinary heat.
        game.commit_topology(OUTSIDE, Vec::new(), &[], Vec::new()).unwrap();
        assert!(!game.generator_power_at((x, y, z), false));
        game.outbox.clear();
        game.advance_stoves(0.1);
        assert!(!game.stoves.stove_active(key), "unpowered stove deactivates");
        assert!(game.outbox.iter().any(|p| p.kind == PacketType::SyncIsoObject && SyncIsoObject::decode(&p.payload).unwrap().state == 0));
        for _ in 0..4 {
            game.advance_stoves(6.0);
        }
        assert_eq!(game.item_heat(7001), 1.0);
    }

    #[test]
    fn microwave_heats_an_eligible_vessel_with_default_and_panel_maximum_and_timed_toggle() {
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.world_age = 6.25;
        game.sample_carried_food_clock();
        let Some((x, y, z, index, slot)) = find_appliance(&mut game, "microwave", true) else {
            panic!("no indoor microwave near the generator test area");
        };
        let key = (x, y, z, index);
        game.positions.insert(ACTOR, (x as f32 + 0.5, y as f32 + 1.5, 0.0));
        let running = running_row(&game, 1, 5.0, 6);
        game.commit_topologies(vec![(OUTSIDE, vec![running])], &[], Vec::new()).unwrap();
        let oven = ContainerId::ObjectContainer { x, y, z: 0, index, container_index: slot };
        game.inventory.insert_item(&oven, fluid_vessel(&game, "Base.WaterBottle", 7101)).unwrap();
        game.inventory.insert_item(&oven, fluid_vessel(&game, "Base.Saucepan", 7102)).unwrap();

        let toggle = |game: &mut Game| {
            let object = Argument::Object(ObjectRef { index, x, y, z: 0 });
            let accepted = send_action(game, "ISToggleStoveAction", &[("object", object)]);
            assert_eq!(accepted.duration, Some(DURATION_UNIT_MS));
            // Advance the action deadline, but control world time explicitly.
            // Under test load a tick can span the entire five-game-second timer.
            game.last_condition_ms = u64::MAX;
            complete(game, accepted)
        };
        assert_eq!(toggle(&mut game), TransactionState::Done);
        assert!(game.stoves.stove_active(key));
        assert_eq!(game.stoves.stove_max(key), Some(100.0), "microwave default maximum");
        for _ in 0..3 {
            game.advance_stoves(6.0);
        }
        let hot = game.item_heat(7101);
        assert!(hot > 1.6 && hot <= 2.0, "default microwave temperature caps at 2.0: {hot}");
        assert!(game.item_heat(7102) > 1.6, "a `cookable` vessel also heats in a microwave");

        // A client asking for more than the microwave cap is clamped; timer 5s then expires.
        sync_stove(&mut game, key, true, 5, 500.0);
        assert_eq!(game.stoves.stove_max(key), Some(130.0), "maximum follows the panel");
        game.world_age += 6.0 / 3600.0;
        game.advance_stoves(0.1);
        assert!(!game.stoves.stove_active(key), "timer expired");
        for _ in 0..2 {
            game.advance_stoves(6.0);
        }
        assert_eq!(game.item_heat(7101), 1.0);

        // IsoStove.setActivated only defaults a nonpositive timer to 60.
        // Expiry clears stopTime but preserves our positive five-second setting.
        assert_eq!(toggle(&mut game), TransactionState::Done);
        game.world_age += 4.0 / 3600.0;
        game.advance_stoves(0.1);
        assert!(game.stoves.stove_active(key));
        game.world_age += 2.0 / 3600.0;
        game.advance_stoves(0.1);
        assert!(!game.stoves.stove_active(key), "restarted timer expired");
        assert_eq!(toggle(&mut game), TransactionState::Done);
        assert!(game.stoves.stove_active(key));
        assert_eq!(toggle(&mut game), TransactionState::Done);
        assert!(!game.stoves.stove_active(key), "toggled off");
    }

    #[test]
    fn authored_electric_oven_and_microwave_cook_food_until_power_is_lost() {
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.world_age = 6.25;
        game.sample_carried_food_clock();
        let running = running_row(&game, 1, 5.0, 6);
        game.commit_topologies(vec![(OUTSIDE, vec![running])], &[], Vec::new()).unwrap();
        let baseline = game.generator_draw(OUTSIDE);

        let registry = game.inventory.catalog().lookup("Base.Egg").unwrap();
        let mut now = 5001;
        let mut cookers = Vec::new();
        for (kind, id) in [("stove", 7301), ("microwave", 7302)] {
            let (x, y, z, index, slot) = find_appliance(&mut game, kind, true).unwrap();
            game.positions.insert(ACTOR, (x as f32 + 0.5, y as f32 + 1.5, z as f32));
            let key = (x, y, z, index);
            let container = ContainerId::ObjectContainer { x, y, z: z as i8, index, container_index: slot };
            let egg = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&container, egg).unwrap();
            let setting = if kind == "microwave" { 130.0 } else { 200.0 };
            sync_stove(&mut game, key, true, 600, setting);
            assert!(game.stoves.stove_active(key));
            cookers.push((key, container, id));
        }
        assert!((game.generator_draw(OUTSIDE) - baseline - 0.18).abs() < 0.00001);
        for _ in 0..12 {
            game.advance_stoves(6.0);
        }
        let heaters = game.raw_food_heaters();
        assert!(heaters[&cookers[0].0].temperature > 2.0);
        assert_eq!(heaters[&cookers[1].0].temperature, 2.3);
        let chunks: std::collections::HashSet<_> = cookers.iter()
            .map(|&((x, y, _, _), _, _)| (x.div_euclid(8), y.div_euclid(8)))
            .collect();
        for minute in 0..10 {
            game.inventory.process_appliance_food_with_cooking(now, chunks.clone(), minute, &heaters).unwrap();
            now += 5001;
        }
        let food = |game: &mut Game, container: &ContainerId, id| {
            game.inventory.items_in(container).unwrap().into_iter()
                .find(|item| item.id() == id).unwrap().food().unwrap()
        };
        for (_, container, id) in &cookers {
            let cooked = food(&mut game, container, *id);
            assert!(cooked.cooked && !cooked.burnt);
            assert!(cooked.heat.unwrap() > 1.6);
        }

        game.commit_topologies(vec![(OUTSIDE, Vec::new())], &[], Vec::new()).unwrap();
        game.advance_stoves(0.1);
        let heaters = game.raw_food_heaters();
        for (key, _, _) in &cookers {
            assert_eq!(heaters[key].temperature, 1.0);
        }
        for minute in 10..25 {
            game.inventory.process_appliance_food_with_cooking(now, chunks.clone(), minute, &heaters).unwrap();
            now += 5001;
        }
        for (_, container, id) in &cookers {
            let cold = food(&mut game, container, *id);
            assert_eq!(cold.heat, None);
            assert!(cold.cooked && !cold.burnt);
        }
    }

    #[test]
    fn covered_pump_keeps_its_authoritative_reserve_when_power_stops() {
        let data = media_data();
        let mut game = open(&data, Box::new(nec_persist::MemoryStore::new()));
        game.set_vehicle_content(data.vehicles.clone(), Default::default())
            .unwrap();
        game.sandbox.pump.minimum = 0.3;
        game.sandbox.pump.maximum = 0.3;
        game.sandbox.pump.empty_chance = 0;
        game.world_age = 7.0;
        game.sample_carried_food_clock();
        let at = (10_654, 10_623, 0);
        let source = (at.0, at.1 + 2, at.2);
        let key = Key::Meta("m8:pump:10654:10623:0:1".to_owned());
        let exterior = game.generator_consumer_exterior(at);
        assert!(!exterior, "the authored pump sits under its canopy");
        game.positions
            .insert(ACTOR, (source.0 as f32 + 0.5, source.1 as f32 + 0.5, 0.0));
        let row = running_row(&game, 1, 10.0, 7);
        game.sandbox.generator.allow_exterior = false;
        game.commit_topology(source, vec![row.clone()], &[], Vec::new())
            .unwrap();
        assert!(game.generator_power_at(at, exterior));
        assert!(game.inventory.store().get(&key).is_none());
        game.commit_topology(source, Vec::new(), &[], Vec::new())
            .unwrap();

        game.sandbox.generator.allow_exterior = true;
        game.commit_topology(source, vec![row], &[], Vec::new())
            .unwrap();
        assert!(game.generator_power_at(at, exterior));
        let reserve = game.inventory.store().get(&key).unwrap();
        assert!(f32::from_be_bytes(reserve[4..8].try_into().unwrap()) > 0.0);
        assert!(game
            .outbox
            .iter()
            .any(|packet| packet.kind == PacketType::ObjectModData));
        game.commit_topology(source, Vec::new(), &[], Vec::new())
            .unwrap();
        assert!(!game.generator_power_at(at, exterior));
        assert_eq!(game.inventory.store().get(&key), Some(reserve));
    }
}
