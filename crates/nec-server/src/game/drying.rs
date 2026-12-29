//! Durable item resources and timed batches for drying processors.
use super::{
    medical::crafting::{entity_id, entity_site},
    topology::Form,
    Game, Reject,
};
use nec_proto::services::{put_f32, put_i32, put_utf};
use nec_game::{craft_content::DryingRecipe, inventory::{ItemCatalog, ItemEdit}, thermal::Weather};
use nec_persist::{Key, Store, StoreWrite};
use nec_proto::{
    inventory::ContainerId,
    item::{ItemContainerData, ItemRecord},
    item_resource::{self, DryingOperation, DryingRequest, Io},
    timed_action::{arguments, Argument, ObjectRef, TimedRequest},
    PacketType,
};
use serde::{Deserialize, Serialize};

const PREFIX: &str = "drying:";
const CAPACITY: usize = 20;
const INPUT_SLOT: &str = "craft_inputs_0";
const OUTPUT_SLOT: &str = "craft_outputs_0";

fn drying_output(catalog: &ItemCatalog, spec: &DryingRecipe, bytes: &[u8]) -> Option<i16> {
    let held = i16::from_be_bytes(bytes.get(..2)?.try_into().ok()?);
    spec.pairs.iter().find_map(|(from, to)| {
        (catalog.lookup(from) == Some(held)).then(|| catalog.lookup(to)).flatten()
    })
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Rack {
    input: Vec<Vec<u8>>,
    output: Vec<Vec<u8>>,
    /// Legacy single-batch field. Read only so old saves load; `Rack::parse` moves it into
    /// `batches` and it is never written back.
    #[serde(default, skip_serializing)]
    batch: Option<Batch>,
    /// Running batches in start order (oldest first).
    #[serde(default)]
    batches: Vec<Batch>,
    site: i64,
    /// Legacy world-age stamp; only used to migrate racks saved before `clock` existed.
    age: f64,
    selected: String,
    /// Stock simulation clock reading at the last update, valid only within `epoch`.
    #[serde(default)]
    clock: Option<f64>,
    #[serde(default)]
    epoch: u64,
    /// Exterior flag last sampled while the rack was loaded. Stock MetaEntity caches
    /// `square.isOutside` when an unloaded object is offloaded and keeps using it.
    #[serde(default)]
    outside: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Batch {
    recipe: String,
    items: Vec<Vec<u8>>,
    elapsed: f64,
    wetness: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct SlotJob {
    entity: i64,
    key: Key,
    transfer: Transfer,
}

#[derive(Debug, Clone, PartialEq)]
enum Transfer {
    Put(ContainerId, i32),
    Take(Io, i32),
}

fn rejected(reason: &'static str) -> Reject {
    Reject::Storage(reason.into())
}

fn at(site: ObjectRef) -> (i32, i32, i32) {
    (site.x, site.y, i32::from(site.z))
}

// Stock SpriteOverlayConfigScript registers every progress block with a numeric suffix.
fn overlay_name(style: &str, progress: u32) -> String {
    format!("{style}_{progress}")
}


fn parse_overlay_name(name: &str) -> (&str, u32) {
    match name.rsplit_once('_') {
        Some((style, suffix)) if suffix.parse::<u32>().is_ok() => (style, suffix.parse().unwrap()),
        _ => (name, 0),
    }
}

/// UpdateOverlaySprite: NetObject, sprite name (empty clears) and an untinted -1 RGBA colour.
pub(super) fn overlay_packet((x, y, z): (i32, i32, i32), index: usize, name: &str) -> Vec<u8> {
    let mut out = vec![1];
    out.extend_from_slice(&(index as u16).to_be_bytes());
    put_i32(&mut out, x);
    put_i32(&mut out, y);
    out.push(z as i8 as u8);
    put_utf(&mut out, name);
    for _ in 0..4 {
        put_f32(&mut out, -1.0);
    }
    out
}

impl Game {
    #[cfg(test)]
    pub(super) fn save_test_rack_contents(
        &mut self,
        id: i32,
        input: ItemRecord,
        output: ItemRecord,
        in_progress: ItemRecord,
    ) -> Key {
        let key = Key::Meta(format!("{PREFIX}built:{id}"));
        let rack = Rack {
            input: vec![input.into_bytes()],
            output: vec![output.into_bytes()],
            batches: vec![Batch {
                recipe: "Base.DryCorn".into(),
                items: vec![in_progress.into_bytes()],
                elapsed: 0.0,
                wetness: 0.0,
            }],
            ..Default::default()
        };
        self.inventory
            .store_mut()
            .commit(&[rack.write(key.clone())])
            .unwrap();
        key
    }

    pub(super) fn take_destroyed_rack_contents(
        &self,
        master_id: i32,
    ) -> Result<(Vec<ItemRecord>, StoreWrite), &'static str> {
        let key = Key::Meta(format!("{PREFIX}built:{master_id}"));
        let rack = Rack::load(self.inventory.store(), &key).map_err(|_| "invalid rack state")?;
        let items = rack
            .input
            .into_iter()
            .chain(rack.output)
            .chain(rack.batches.into_iter().flat_map(|batch| batch.items))
            .map(ItemRecord::from_bytes)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "invalid rack item")?;
        Ok((items, StoreWrite::delete(key)))
    }

    pub(super) fn load_drying_items(&mut self) -> std::io::Result<()> {
        for (_, saved) in self.inventory.store().meta_entries(PREFIX)? {
            let rack = Rack::parse(&saved)?;
            let mut items = ItemContainerData::new("none", 0);
            items.items = rack
                .input
                .into_iter()
                .chain(rack.output)
                .chain(rack.batches.into_iter().flat_map(|batch| batch.items))
                .map(ItemRecord::from_bytes)
                .collect::<Result<_, _>>()
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
            self.inventory.reserve_item_ids(&items);
        }
        Ok(())
    }

    pub(in crate::game) fn drying_tag(&self, site: ObjectRef) -> Option<&str> {
        let sprite = self.craft_surface_sprite(site)?;
        let tiles = self.map.as_ref()?.tiles();
        self.craft_catalog
            .drying_anchors
            .iter()
            .find_map(|(name, tag)| (tiles.sprite_id(name) == Some(sprite)).then_some(tag.as_str()))
    }

    pub(in crate::game) fn drying_capacity(&self, site: ObjectRef) -> usize {
        self.drying_tag(site)
            .and_then(|tag| self.craft_catalog.drying_logic.get(tag))
            .map_or(CAPACITY, |logic| logic.capacity)
    }

    fn drying_key(&self, entity: i64) -> Option<Key> {
        if entity < 0 || entity >> 55 != 0 {
            return None;
        }
        let site = entity_site(entity);
        self.drying_tag(site)?;
        let identity = self
            .dynamic_object(at(site), i32::from(site.index))
            .map(|(_, row)| format!("built:{}", row.id))
            .unwrap_or_else(|| {
                format!("map:{entity}:{}", self.craft_surface_sprite(site).unwrap())
            });
        Some(Key::Meta(format!("{PREFIX}{identity}")))
    }

    fn current_drying_site(&self, key: &str, saved: i64) -> Option<ObjectRef> {
        let mut site = entity_site(saved);
        if let Some(id) = key.strip_prefix("drying:built:") {
            let id = id.parse::<i32>().ok()?;
            let square = self.site(at(site))?;
            let index = self
                .objects_on_site(at(site))
                .iter()
                .position(|row| row.id == id)?;
            site.index = (square.sprites.len() + index).try_into().ok()?;
        }
        (self.drying_key(entity_id(site)) == Some(Key::Meta(key.to_owned()))).then_some(site)
    }

    fn drying_recipe_name(&self, tag: &str, name: &str) -> Option<String> {
        let full = if name.contains('.') {
            name.to_owned()
        } else {
            format!("Base.{name}")
        };
        self.craft_catalog
            .drying_recipes
            .get(&full)
            .filter(|spec| spec.tag == tag)
            .map(|_| full)
    }

    pub(crate) fn on_drying_request(&mut self, actor: i16, payload: &[u8]) {
        let Ok(packet) = DryingRequest::decode(payload) else {
            return;
        };
        if !self.wire_player_is(actor, packet.slot) {
            return;
        }
        let site = entity_site(packet.entity);
        let Some(key) = self.drying_key(packet.entity) else {
            return;
        };
        if !self.uses_drying_rack(actor, site) {
            return;
        }
        let Ok(mut rack) = Rack::load(self.inventory.store(), &key) else {
            return;
        };
        let changed = match packet.operation {
            DryingOperation::Start(recipe) => self
                .drying_tag(site)
                .and_then(|tag| self.drying_recipe_name(tag, &recipe))
                .and_then(|name| {
                    let spec = &self.craft_catalog.drying_recipes[&name];
                    // First staged item the recipe accepts, not merely the first item.
                    let input = rack.input.iter().find_map(|bytes| {
                        let held = bytes.get(..2)?;
                        spec.pairs.iter().find_map(|(from, _)| {
                            self.inventory
                                .catalog()
                                .lookup(from)
                                .filter(|id| id.to_be_bytes() == held[..])
                        })
                    })?;
                    Some(rack.start(&name, spec, input, self.drying_capacity(site)))
                })
                .unwrap_or(false),
            DryingOperation::Stop => {
                self.cancel_drying(packet.entity, site, key, rack);
                return;
            }
        };
        if changed {
            rack.site = packet.entity;
            rack.age = self.world_age;
            self.stamp_drying_clock(&mut rack);
            // CraftLogicSystem.start records one event per accepted batch.
            // Stop returns materials but does not undo that event.
            let mut writes = vec![rack.write(key), self.world_age_write()];
            let Ok(history) = self.stage_recipe_history(actor, &rack.selected, &mut writes) else {
                return;
            };
            if self.inventory.store_mut().commit(&writes).is_ok() {
                self.push(super::Target::Player(actor), PacketType::SyncPlayerFields, history);
                self.publish_drying_slots(site, &rack);
                self.publish_drying_progress(site, &rack);
                let target = self.rack_overlay_target(site, &rack).map(|(style, _)| (style, 0));
                self.apply_rack_overlay(site, target);
            }
        }
    }

    /// Stock Stop: every running batch is cancelled in reverse start order and each consumed
    /// item is offered to the input resource (filtered by the selected recipe), then to the
    /// output resource, then to the ground of the rack's square. One durable commit; on any
    /// failure nothing changes, so no item is lost or duplicated.
    fn cancel_drying(&mut self, entity: i64, site: ObjectRef, key: Key, mut rack: Rack) {
        if rack.batches.is_empty() {
            return;
        }
        let capacity = self.drying_capacity(site);
        let selected = self.drying_tag(site).and_then(|tag| self.drying_recipe_name(tag, &rack.selected));
        let accepts = |bytes: &[u8]| match selected.as_ref().and_then(|name| self.craft_catalog.drying_recipes.get(name)) {
            Some(spec) => spec.pairs.iter().any(|(from, _)| {
                self.inventory.catalog().lookup(from).is_some_and(|id| bytes.get(..2) == Some(&id.to_be_bytes()[..]))
            }),
            None => true,
        };
        let mut ground = Vec::new();
        for batch in std::mem::take(&mut rack.batches).into_iter().rev() {
            for bytes in batch.items {
                if rack.input.len() < capacity && accepts(&bytes) {
                    rack.input.push(bytes);
                } else if rack.output.len() < capacity {
                    rack.output.push(bytes);
                } else {
                    ground.push(bytes);
                }
            }
        }
        let Ok(ground) = ground.into_iter().map(ItemRecord::from_bytes).collect::<Result<Vec<_>, _>>() else {
            return;
        };
        let (x, y, z) = at(site);
        let floor = ContainerId::Floor { x, y, z: z as i8, squares: Vec::new() };
        let mut first_index = 0;
        if !ground.is_empty() {
            let Some(objects) = self.inventory.ground_objects(x, y, z) else { return };
            let Ok(existing) = self.inventory.items_in(&floor) else { return };
            // Item identity guard: never put an id on the floor twice.
            let mut seen = std::collections::HashSet::new();
            if ground.iter().any(|item| !seen.insert(item.id()) || existing.iter().any(|old| old.id() == item.id())) {
                return;
            }
            first_index = objects + existing.len();
        }
        rack.site = entity;
        rack.age = self.world_age;
        self.stamp_drying_clock(&mut rack);
        let mut writes = vec![rack.write(key), self.world_age_write()];
        let edits: Vec<_> = ground
            .iter()
            .cloned()
            .map(|item| ItemEdit { container: floor.clone(), remove: None, insert: Some(item) })
            .collect();
        let committed = if edits.is_empty() {
            self.inventory.store_mut().commit(&writes).map_err(|_| ()).is_ok()
        } else {
            self.inventory.commit_item_edits(&edits, std::mem::take(&mut writes)).is_ok()
        };
        if !committed {
            return;
        }
        for (offset, item) in ground.into_iter().enumerate() {
            let body = super::ground_add_packet(self.inventory.world_hours(), x, y, i32::from(z), (first_index + offset) as i32, (0.5, 0.5, 0.0), item);
            self.announce_m8_square(at(site), PacketType::AddItemToMap, body);
        }
        self.publish_drying_slots(site, &rack);
        self.publish_drying_progress(site, &rack);
        self.apply_rack_overlay(site, None);
    }

    /// Overlay sprite for one rack tile, derived from the applied style persisted on its master row.
    pub(in crate::game) fn rack_tile_overlay(&self, at: (i32, i32, i32), row: &super::topology::Object) -> Option<String> {
        let Form::DryingRack { master_id, origin, .. } = &row.form else { return None };
        let master = self.object_rows(*origin).iter().find(|object| {
            matches!(object.form, Form::DryingRack { master: true, master_id: id, .. } if id == *master_id)
        })?;
        let Form::DryingRack { overlay: Some(applied), .. } = &master.form else { return None };
        let recipe = self.topology.recipes.get(&master.name)?;
        let tiles = self.map.as_ref()?.tiles();
        let (face, _) = recipe.footprint.iter().find(|(name, _)| tiles.sprite_id(name) == Some(master.sprite))?;
        let (style, progress) = parse_overlay_name(applied);
        recipe
            .overlay_sprite(style, progress, face, at.0 - origin.0, at.1 - origin.1)
            .map(str::to_owned)
    }

    /// Overlay style and progress percentage the stock logic would apply for the active batch:
    /// the style the recipe's overlay mapper selects for the first consumed input.
    fn rack_overlay_target(&self, site: ObjectRef, rack: &Rack) -> Option<(String, u32)> {
        // The oldest active batch supplies progress and style.
        let batch = rack.batches.first()?;
        let spec = self.craft_catalog.drying_recipes.get(&batch.recipe)?;
        let input = i16::from_be_bytes(batch.items.first()?.get(..2)?.try_into().ok()?);
        let from = spec
            .pairs
            .iter()
            .find(|(from, _)| self.inventory.catalog().lookup(from) == Some(input))
            .map(|(from, _)| from)?;
        // Stock uses the entity's authored `default` style when the rack holds mixed work:
        // differing recipes, or existing and pending outputs of more than one item type.
        let mixed = rack.batches.iter().any(|other| other.recipe != batch.recipe)
            || rack.output.first().and_then(|bytes| bytes.get(..2)).is_some_and(|first| {
                rack.output.iter().any(|item| item.get(..2) != Some(first))
                    || rack.batches.iter().flat_map(|batch| &batch.items).any(|item| {
                        drying_output(self.inventory.catalog(), spec, item)
                            .is_some_and(|id| id.to_be_bytes() != first)
                    })
            });
        let has_default = self
            .dynamic_object(at(site), i32::from(site.index))
            .and_then(|(_, row)| self.topology.recipes.get(&row.name))
            .is_some_and(|recipe| recipe.overlays.contains_key("default"));
        let style = if mixed && has_default {
            "default".to_owned()
        } else {
            spec.overlay_for(from)?.to_owned()
        };
        let progress = (batch.elapsed / spec.seconds as f64 * 100.0).clamp(0.0, 100.0) as u32;
        Some((style, progress))
    }

    /// Applies (or with `None` clears) the rack's overlay across its footprint, retaining the
    /// applied style on the master row and broadcasting each changed tile sprite.
    pub(in crate::game) fn apply_rack_overlay(&mut self, site: ObjectRef, target: Option<(String, u32)>) {
        let origin = at(site);
        let Some((_, master)) = self.dynamic_object(origin, i32::from(site.index)) else { return };
        let Form::DryingRack { master_id, origin: rack_origin, overlay: old, master: true, .. } = &master.form
        else {
            return;
        };
        let (master_id, rack_origin, old) = (*master_id, *rack_origin, old.clone());
        let Some(recipe) = self.topology.recipes.get(&master.name) else { return };
        let Some(tiles) = self.map.as_ref().map(|map| map.tiles()) else { return };
        let Some((face, shape)) = recipe
            .footprint
            .iter()
            .find(|(name, _)| tiles.sprite_id(name) == Some(master.sprite))
        else {
            return;
        };
        let new = target.and_then(|(style, progress)| {
            let variant = recipe.overlay_variant(&style, progress)?;
            Some(overlay_name(&style, variant.progress))
        });
        if new == old {
            return;
        }
        let sprite = |name: &Option<String>, dx, dy| {
            let (style, progress) = parse_overlay_name(name.as_deref()?);
            recipe.overlay_sprite(style, progress, face, dx, dy).map(str::to_owned)
        };
        let mut packets = Vec::new();
        for tile in shape {
            let tile_at = (rack_origin.0 + tile.dx, rack_origin.1 + tile.dy, rack_origin.2);
            let Some(base) = self.site(tile_at).map(|square| square.sprites.len()) else { return };
            let Some(local) = self.object_rows(tile_at).iter().position(|row| {
                matches!(row.form, Form::DryingRack { master_id: id, .. } if id == master_id)
            }) else {
                return;
            };
            let (before, after) = (sprite(&old, tile.dx, tile.dy), sprite(&new, tile.dx, tile.dy));
            if before != after {
                packets.push((tile_at, base + local, after.unwrap_or_default()));
            }
        }
        let mut rows = self.objects_on_site(rack_origin);
        for row in &mut rows {
            if let Form::DryingRack { master: true, master_id: id, overlay, .. } = &mut row.form {
                if *id == master_id {
                    *overlay = new.clone();
                }
            }
        }
        if self.commit_topology(rack_origin, rows, &[], vec![]).is_err() {
            return;
        }
        for (tile_at, index, name) in packets {
            self.announce_m8_square(tile_at, PacketType::UpdateOverlaySprite, overlay_packet(tile_at, index, &name));
        }
    }

    pub(super) fn prepare_drying_slot(
        &self,
        actor: i16,
        request: &TimedRequest,
    ) -> Option<Result<SlotJob, &'static str>> {
        let put = match request.kind.as_str() {
            "ISItemSlotAddAction" => true,
            "ISItemSlotRemoveAction" => false,
            _ => return None,
        };
        Some((|| {
            let args =
                arguments(&request.arguments).map_err(|_| "invalid resource slot arguments")?;
            if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
            {
                return Err("incorrect resource slot player");
            }
            let Some(Argument::Resource(entity, slot)) = Argument::named(&args, "resource") else {
                return Err("missing resource slot");
            };
            let key = self.drying_key(*entity).ok_or("unknown drying rack")?;
            let site = entity_site(*entity);
            if !self.uses_drying_rack(actor, site) {
                return Err("drying rack is out of reach or not in use");
            }
            let transfer = match (put, slot.as_str()) {
                (true, INPUT_SLOT) => {
                    let Some(Argument::Item(container, item)) = Argument::named(&args, "item")
                    else {
                        return Err("missing resource input");
                    };
                    let mut container = container.clone();
                    self.resolve_container_player(actor, &mut container);
                    if !matches!(container, ContainerId::PlayerInventory { player } | ContainerId::InventoryContainer { player, .. } if player == actor)
                    {
                        return Err("resource input must belong to the player");
                    }
                    Transfer::Put(container, *item)
                }
                (false, INPUT_SLOT | OUTPUT_SLOT) => {
                    let id = Argument::named(&args, "targetItem")
                        .and_then(Argument::number)
                        .filter(|id| {
                            id.fract() == 0.0 && *id >= i32::MIN as f64 && *id <= i32::MAX as f64
                        })
                        .ok_or("missing resource output item")?;
                    let io = if slot == INPUT_SLOT {
                        Io::Input
                    } else {
                        Io::Output
                    };
                    Transfer::Take(io, id as i32)
                }
                _ => return Err("incorrect resource slot"),
            };
            Ok(SlotJob {
                entity: *entity,
                key,
                transfer,
            })
        })())
    }

    pub(super) fn finish_drying_slot(&mut self, actor: i16, job: SlotJob) -> Result<(), Reject> {
        let site = entity_site(job.entity);
        if self.drying_key(job.entity).as_ref() != Some(&job.key)
            || !self.uses_drying_rack(actor, site)
        {
            return Err(rejected("drying rack is no longer in reach"));
        }
        let mut rack = Rack::load(self.inventory.store(), &job.key)
            .map_err(|_| rejected("invalid drying state"))?;
        let edit = match job.transfer {
            Transfer::Put(container, id) => {
                let item = self
                    .inventory
                    .items_in(&container)?
                    .into_iter()
                    .find(|item| item.id() == id)
                    .ok_or(Reject::NotInSource)?;
                let current_input = rack.input.first().and_then(|bytes| bytes.get(..2));
                if current_input.is_some_and(|first| first != item.registry_id().to_be_bytes())
                    || !self.craft_catalog.drying_recipes.values().any(|spec| {
                        self.drying_tag(site) == Some(spec.tag.as_str())
                            && spec.pairs.iter().any(|(from, _)| {
                                self.inventory.catalog().lookup(from) == Some(item.registry_id())
                            })
                    })
                    || !rack.put(item, self.drying_capacity(site))
                {
                    return Err(rejected("drying rack cannot hold that item"));
                }
                ItemEdit {
                    container,
                    remove: Some(id),
                    insert: None,
                }
            }
            Transfer::Take(io, id) => {
                let items = match io {
                    Io::Input => &mut rack.input,
                    Io::Output => &mut rack.output,
                };
                let index = if id == -1 {
                    items.len().checked_sub(1)
                } else {
                    items
                        .iter()
                        .position(|bytes| bytes.get(3..7) == Some(&id.to_be_bytes()))
                }
                .ok_or(Reject::NotInSource)?;
                let item = ItemRecord::from_bytes(items.remove(index))
                    .map_err(|_| rejected("invalid saved resource item"))?;
                ItemEdit {
                    container: ContainerId::PlayerInventory { player: actor },
                    remove: None,
                    insert: Some(item),
                }
            }
        };
        rack.site = job.entity;
        let hands = self.hands_after_edits(actor, std::slice::from_ref(&edit));
        let mut writes = vec![rack.write(job.key)];
        writes.extend(
            self.bodies
                .get(&actor)
                .and_then(|body| self.profile_write_with_hands(actor, body, hands)),
        );
        let edits = self.inventory.commit_item_edits(&[edit], writes)?;
        self.send_medical_edits(actor, edits);
        self.publish_edited_hands(actor, hands);
        self.sync_carry_change(actor);
        self.publish_drying_slots(site, &rack);
        // Stock clears once no recipe is active and every output resource is empty.
        if rack.batches.is_empty() && rack.output.is_empty() {
            self.apply_rack_overlay(site, None);
        }
        Ok(())
    }

    pub(super) fn tick_drying(&mut self) {
        // Same 60 game-second cadence as before, now measured on the stock simulation clock.
        if self.drying_clock - self.drying_tick_clock < 60.0 {
            return;
        }
        self.drying_tick_clock = self.drying_clock;
        let Ok(entries) = self.inventory.store().meta_entries(PREFIX) else {
            return;
        };
        for (key, bytes) in entries {
            let Ok(mut rack) = Rack::parse(&bytes) else {
                continue;
            };
            let seconds = self.drying_seconds_since(&rack);
            if rack.batches.is_empty() {
                continue;
            }
            let Some(site) = self.current_drying_site(&key, rack.site) else {
                continue;
            };
            let specs = &self.craft_catalog.drying_recipes;
            // Every active batch advances with its own progress and wetness.
            let (air, exterior) = self.drying_sample(site, &mut rack.outside, self.thermal_weather());
            let precipitation = if exterior { self.precipitation() } else { 0.0 };
            let snow = self.drying_snow();
            for batch in &mut rack.batches {
                if let Some(spec) = specs.get(&batch.recipe) {
                    batch.advance(spec, seconds, air, precipitation, snow);
                }
            }
            rack.age = self.world_age;
            self.stamp_drying_clock(&mut rack);
            rack.site = entity_id(site);
            let mut target = self.rack_overlay_target(site, &rack);
            // At most one batch completes per update, the oldest finished first.
            let finished = rack.complete(
                |name| specs.get(name).map(|spec| spec.seconds as f64),
                |batch| {
                    let spec = specs.get(&batch.recipe)?;
                    // Each consumed item produces its own mapped output; leather recipes map per input.
                    let outputs = batch
                        .items
                        .iter()
                        .map(|bytes| drying_output(self.inventory.catalog(), spec, bytes))
                        .collect::<Option<Vec<i16>>>()?;
                    outputs
                        .iter()
                        .map(|&output| {
                            let id = self.inventory.allocate_container_id();
                            self.inventory.build_item(output, id)
                        })
                        .collect()
                },
            );
            let age = self.world_age_write();
            if self
                .inventory
                .store_mut()
                .commit(&[rack.write(Key::Meta(key)), age])
                .is_ok()
            {
                if finished {
                    self.publish_drying_slots(site, &rack);
                    if let Some((_, progress)) = &mut target {
                        *progress = 100;
                    }
                }
                self.publish_drying_progress(site, &rack);
                self.apply_rack_overlay(site, target);
            }
        }
    }

    fn stamp_drying_clock(&self, rack: &mut Rack) {
        rack.clock = Some(self.drying_clock);
        rack.epoch = self.drying_epoch;
    }

    /// Stock simulation seconds a rack has accrued since its last stamp.
    /// Legacy racks (no clock) convert their world-age gap once: the old gap ran at
    /// 1440/minutes_per_day game-seconds per real second at normal speed, so
    /// stock seconds = hours * 3600 * 24 / (1440 / minutes_per_day).
    /// A stamp from another process run carries no usable reference (no catch-up).
    fn drying_seconds_since(&self, rack: &Rack) -> f64 {
        match rack.clock {
            None => (self.world_age - rack.age).max(0.0) * 60.0 * self.sandbox.minutes_per_day(),
            Some(last) if rack.epoch == self.drying_epoch => (self.drying_clock - last).max(0.0),
            Some(_) => 0.0,
        }
    }

    /// Temperature and exterior flag for one drying update. A rack in a chunk streamed to a
    /// player's loaded server cell is a live object (square air, live flag). Otherwise stock holds it as a
    /// MetaEntity: ambient climate air and the flag cached at offload (`cached`, refreshed
    /// only while loaded; racks saved before it existed take it from their square once).
    fn drying_sample(&self, site: ObjectRef, cached: &mut Option<bool>, weather: Weather) -> (f32, bool) {
        if self.server_cell_loaded(site.x, site.y) {
            let sample = self.drying_exposure(at(site), weather);
            *cached = Some(sample.1);
            return sample;
        }
        let outside = *cached.get_or_insert_with(|| self.drying_exposure(at(site), weather).1);
        (weather.air, outside)
    }

    fn drying_exposure(&self, (x, y, z): (i32, i32, i32), weather: Weather) -> (f32, bool) {
        let position = [x, y, z];
        let mut enclosure = self.thermal_enclosure(position);
        enclosure.hydro =
            nec_game::electricity::grid_available(&self.sandbox, self.world_age, false);
        enclosure.roof |= enclosure.known_square && self.built_roof_above((x, y, z));
        let sample = weather.exposure(enclosure);
        let (air, _) = self.local_fire_heat(position, sample.air, sample.air);
        // Stock recalculates the exterior flag from room membership and roof cover.
        (air, enclosure.known_square && !sample.sheltered)
    }

    fn publish_drying_slots(&mut self, site: ObjectRef, rack: &Rack) {
        let capacity = self.drying_capacity(site);
        for (slot, io, stack_any, records) in [
            (INPUT_SLOT, Io::Input, false, &rack.input),
            (OUTPUT_SLOT, Io::Output, true, &rack.output),
        ] {
            let Ok(items) = records
                .iter()
                .cloned()
                .map(ItemRecord::from_bytes)
                .collect::<Result<Vec<_>, _>>()
            else {
                continue;
            };
            let snapshot = item_resource::snapshot(
                entity_id(site),
                slot,
                io,
                capacity as u16,
                stack_any,
                &items,
            );
            self.announce_m8_square(at(site), PacketType::SyncEntityResource, snapshot);
        }
    }

    pub(in crate::game) fn sync_drying_rack(&mut self, site: ObjectRef) {
        let Some(key) = self.drying_key(entity_id(site)) else {
            return;
        };
        if let Ok(rack) = Rack::load(self.inventory.store(), &key) {
            self.publish_drying_slots(site, &rack);
            self.publish_drying_progress(site, &rack);
        }
    }

    fn publish_drying_progress(&mut self, site: ObjectRef, rack: &Rack) {
        let Some(tag) = self.drying_tag(site) else {
            return;
        };
        let active: Vec<_> = rack
            .batches
            .iter()
            .filter_map(|batch| {
                let items = batch
                    .items
                    .iter()
                    .cloned()
                    .map(ItemRecord::from_bytes)
                    .collect::<Result<Vec<_>, _>>()
                    .ok()?;
                let spec = self.craft_catalog.drying_recipes.get(&batch.recipe)?;
                Some((batch, items, spec))
            })
            .collect();
        let batch: Vec<_> = active
            .iter()
            .map(|(batch, items, spec)| item_resource::DryingBatch {
                recipe: &batch.recipe,
                script_version: spec.script_version,
                elapsed: batch.elapsed,
                wetness: batch.wetness,
                ratio: items.len() as f32 / spec.minimum as f32,
                consumed: items,
            })
            .collect();
        let selection = rack
            .selected
            .strip_prefix("Base.")
            .unwrap_or(&rack.selected);
        let anim = self
            .craft_catalog
            .drying_logic
            .get(tag)
            .map_or("Untie_High", |logic| logic.anim.as_str());
        let snapshot =
            item_resource::drying_progress(entity_id(site), tag, anim, selection, &batch);
        self.announce_m8_square(at(site), PacketType::GameEntity, snapshot);
    }
}

impl Rack {
    fn load(store: &dyn Store, key: &Key) -> Result<Self, serde_json::Error> {
        store
            .get(key)
            .map(|value| Self::parse(&value))
            .unwrap_or_else(|| Ok(Self::default()))
    }

    /// Decodes a saved rack, moving a legacy single `batch` in front of the ordered list.
    fn parse(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let mut rack: Self = serde_json::from_slice(bytes)?;
        if let Some(legacy) = rack.batch.take() {
            rack.batches.insert(0, legacy);
        }
        Ok(rack)
    }

    /// Items held by running batches, which keep their slots reserved.
    fn reserved(&self) -> usize {
        self.batches.iter().map(|batch| batch.items.len()).sum()
    }

    fn write(&self, key: Key) -> StoreWrite {
        StoreWrite::put(
            key,
            serde_json::to_vec(self).expect("drying state is serializable"),
        )
    }

    fn put(&mut self, item: ItemRecord, capacity: usize) -> bool {
        // Stock input capacity counts only stored input items; running batches reserve
        // output space, which `start` enforces. Cancellation overflow falls back to
        // output and then the ground, so staged items are never lost.
        if self.input.len() >= capacity {
            return false;
        }
        self.input.push(item.into_bytes());
        true
    }

    fn start(
        &mut self,
        recipe: &str,
        spec: &DryingRecipe,
        input_type: i16,
        capacity: usize,
    ) -> bool {
        let count = self
            .input
            .iter()
            .filter(|item| item.get(..2) == Some(&input_type.to_be_bytes()))
            .count()
            .min(spec.maximum);
        // Output space is reserved across every running batch.
        if count < spec.minimum || count + self.reserved() + self.output.len() > capacity {
            return false;
        }
        let mut items = Vec::with_capacity(count);
        self.input.retain(|item| {
            if items.len() < count && item.get(..2) == Some(&input_type.to_be_bytes()) {
                items.push(item.clone());
                false
            } else {
                true
            }
        });
        self.batches.push(Batch {
            recipe: recipe.to_owned(),
            items,
            elapsed: 0.0,
            wetness: 0.0,
        });
        self.selected = recipe.to_owned();
        true
    }

    /// Completes the oldest finished batch, if any, and returns after that one, as stock does.
    /// A batch whose output cannot be produced stays active and is retried next update.
    fn complete(
        &mut self,
        seconds: impl Fn(&str) -> Option<f64>,
        mut produce: impl FnMut(&Batch) -> Option<Vec<ItemRecord>>,
    ) -> bool {
        for index in 0..self.batches.len() {
            let batch = &self.batches[index];
            if seconds(&batch.recipe).is_none_or(|needed| batch.elapsed < needed) {
                continue;
            }
            let Some(output) = produce(batch) else {
                continue;
            };
            if output.len() != batch.items.len() {
                continue;
            }
            self.output
                .extend(output.into_iter().map(ItemRecord::into_bytes));
            self.batches.remove(index);
            return true;
        }
        false
    }
}

impl Batch {
    fn advance(
        &mut self,
        spec: &DryingRecipe,
        seconds: f64,
        temperature: f32,
        precipitation: f32,
        snow: bool,
    ) {
        let factor = temperature.clamp(0.0, 40.0) / 20.0;
        let factor = f64::from(if factor < 1.0 {
            factor * factor
        } else {
            factor
        });
        if precipitation > 0.0 {
            let snow_factor = if snow { 0.5 } else { 1.0 };
            self.wetness =
                (self.wetness + 0.001 * f64::from(precipitation) * snow_factor * seconds).min(1.0);
        } else if self.wetness > 0.0 {
            self.wetness = (self.wetness - 0.0002 * factor * seconds).max(0.0);
        }
        if self.wetness == 0.0 {
            self.elapsed = (self.elapsed + seconds * factor).min(spec.seconds as f64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::topology::{Form, Object};
    use nec_game::{craft_content::Catalog, GameData};
    use nec_persist::MemoryStore;
    use nec_proto::services::{put_i16, put_i32, put_i64, put_utf};
    use std::path::Path;

    #[test]
    fn drying_clock_is_stock_24_seconds_per_second_for_every_day_length_and_migrates_legacy_racks() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        for day_length in [1u8, 2, 3, 4, 5, 8, 27] {
            let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 99));
            game.sandbox.day_length = day_length;
            game.positions.insert(0, (0.0, 0.0, 0.0));
            let minutes = game.sandbox.minutes_per_day();
            let age = game.world_age;
            game.advance_condition(10_000);
            assert!((game.drying_clock - 240.0).abs() < 1e-6, "day length {day_length}");
            // Calendar time still follows DayLength; drying no longer does.
            assert!(((game.world_age - age) * 3600.0 - 240.0 * 60.0 / minutes).abs() < 1e-6);
            let mut rack = Rack::default();
            game.stamp_drying_clock(&mut rack);
            game.advance_condition(20_000);
            assert!((game.drying_seconds_since(&rack) - 240.0).abs() < 1e-6);
            // A stamp from another process run gives no catch-up.
            rack.epoch ^= 1;
            assert_eq!(game.drying_seconds_since(&rack), 0.0);
            // Legacy racks convert their world-age gap with the day length they accrued under.
            let legacy = Rack { age: game.world_age - 1.0, ..Default::default() };
            assert!((game.drying_seconds_since(&legacy) - 60.0 * minutes).abs() < 1e-6);
        }
        // Sixty-minute days keep the historical 3600 seconds per game hour.
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 99));
        game.sandbox.day_length = 3;
        let legacy = Rack { age: game.world_age - 1.0, ..Default::default() };
        assert!((game.drying_seconds_since(&legacy) - 3600.0).abs() < 1e-6);
        let old: Rack = serde_json::from_str(
            r#"{"input":[],"output":[],"batch":null,"site":0,"age":1.5,"selected":""}"#,
        )
        .unwrap();
        assert_eq!((old.clock, old.epoch), (None, 0));
    }

    #[test]
    fn cold_outdoor_drying_pauses_while_powered_room_dries_through_rain() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 99));
        game.set_world(data.world.clone());
        let outdoor = (10_755, 9_413, 0);
        let room = (10_748, 9_410, 0);
        let weather = Weather {
            air: -5.0,
            wind: 0.1,
            humidity: 0.4,
            rain: Some(1.0),
            daylight: 0.5,
        };
        assert_eq!(game.drying_exposure(outdoor, weather), (-5.0, true));
        assert_eq!(game.drying_exposure(room, weather), (22.0, false));

        let catalog = Catalog::load(&assets);
        let recipe = &catalog.drying_recipes["Base.DryCorn"];
        let batch_at = |site| {
            let mut batch = Batch {
                recipe: "Base.DryCorn".into(),
                items: vec![],
                elapsed: 0.0,
                wetness: 0.0,
            };
            let (air, exterior) = game.drying_exposure(site, weather);
            batch.advance(recipe, 60.0, air, if exterior { 1.0 } else { 0.0 }, false);
            batch
        };
        let outside = batch_at(outdoor);
        assert_eq!(outside.elapsed, 0.0);
        assert!(outside.wetness > 0.0);
        let inside = batch_at(room);
        assert!((inside.elapsed - 66.0).abs() < 1e-5);
        assert_eq!(inside.wetness, 0.0);
    }

    #[test]
    fn unloaded_rack_uses_ambient_air_and_cached_outside_flag_until_streamed_again() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 99));
        game.set_world(data.world.clone());
        let room = (10_748, 9_410, 0);
        let site = ObjectRef { x: room.0, y: room.1, z: 0, index: 0 };
        let weather = Weather { air: -5.0, wind: 0.1, humidity: 0.4, rain: Some(1.0), daylight: 0.5 };
        // Nobody streams the chunk: ambient air, and a legacy rack caches the square's flag once.
        let mut cached = None;
        assert!(!game.server_cell_loaded(room.0, room.1));
        assert_eq!(game.drying_sample(site, &mut cached, weather), (-5.0, false));
        assert_eq!(cached, Some(false));
        // A cached exterior flag is kept while unloaded even though the square is indoors.
        cached = Some(true);
        assert_eq!(game.drying_sample(site, &mut cached, weather), (-5.0, true));
        // In a loaded server cell, with no chunk streamed: live square air and flag, cached.
        game.positions.insert(0, (room.0 as f32 + 0.5, room.1 as f32 + 0.5, 0.0));
        game.set_relevant_range(0, 9);
        assert!(game.server_cell_loaded(room.0, room.1));
        assert_eq!(game.drying_sample(site, &mut cached, weather), (22.0, false));
        assert_eq!(cached, Some(false));
        // Width 9 / 2 = 4 -> dist 32. Room cell x is 10688..=10751 (cell 167), y cell 147.
        let y = room.1 as f32;
        for (x, loaded) in [(10656.0, true), (10655.5, false), (10783.9, true), (10784.0, false)] {
            game.positions.insert(0, (x, y, 0.0));
            assert_eq!(game.server_cell_loaded(room.0, room.1), loaded, "x={x}");
        }
        // y boundary: cell 147 is 9408..=9471.
        for (py, loaded) in [(9376.0, true), (9375.5, false), (9439.9, true), (9440.0, true), (9503.9, true), (9504.0, false)] {
            game.positions.insert(0, (room.0 as f32, py, 0.0));
            assert_eq!(game.server_cell_loaded(room.0, room.1), loaded, "y={py}");
        }
        // Negative positions floor: square -1 is in cell -1; player 31 reaches it, 32 does not.
        for (x, loaded) in [(31.0, true), (32.0, false), (-33.0, true)] {
            game.positions.insert(0, (x, 0.0, 0.0));
            assert_eq!(game.server_cell_loaded(-1, 0), loaded, "x={x}");
        }
        game.positions.insert(0, (room.0 as f32 + 8.0 * 20.0, room.1 as f32, 0.0));
        assert_eq!(game.drying_sample(site, &mut cached, weather), (-5.0, false));
        // Width 13 preloads 48 squares and retains cells with a corner within 64.
        game.set_relevant_range(0, 13);
        game.positions.insert(0, (10_816.0, y, 0.0));
        game.update_loaded_server_cells();
        assert_eq!(game.drying_sample(site, &mut cached, weather), (-5.0, false));
        game.positions.insert(0, (room.0 as f32, y, 0.0));
        game.update_loaded_server_cells();
        game.positions.insert(0, (10_816.0, y, 0.0));
        game.update_loaded_server_cells();
        assert_eq!(game.drying_sample(site, &mut cached, weather), (22.0, false));
        game.positions.insert(0, (10_816.5, y, 0.0));
        game.update_loaded_server_cells();
        assert_eq!(game.drying_sample(site, &mut cached, weather), (-5.0, false));
        // Rack state saved before the flag existed still loads.
        let old: Rack = serde_json::from_str(
            r#"{"input":[],"output":[],"batch":null,"site":0,"age":1.5,"selected":"","clock":1.0,"epoch":2}"#,
        )
        .unwrap();
        assert_eq!(old.outside, None);
    }

    #[test]
    fn native_dry_corn_load_start_stop_resume_and_collect() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) =
            nec_game::fixtures::store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 99));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(0, "owner", 0, &[], &[], &[])
            .unwrap();
        game.slots.insert(0, 0);
        let square = (10_760, 9_426, 0);
        let sprite = data
            .world
            .tiles()
            .sprite_id("vegetation_drying_01_17")
            .unwrap();
        game.commit_topology(
            square,
            vec![Object {
                id: 2827,
                name: "Drying_Rack".into(),
                sprite,
                health: 100,
                max_health: 100,
                form: Form::Fixture {
                    class: 0,
                    special: false,
                    header: 0,
                    body: vec![],
                },
            }],
            &[],
            vec![],
        )
        .unwrap();
        let site = ObjectRef {
            x: square.0,
            y: square.1,
            z: 0,
            index: game.site(square).unwrap().sprites.len() as i16,
        };
        let entity = entity_id(site);
        let key = game.drying_key(entity).unwrap();
        game.positions
            .insert(0, (site.x as f32 + 0.5, site.y as f32 + 0.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 0 };
        let corn = game.inventory.catalog().lookup("Base.Corn").unwrap();
        let seed = game.inventory.catalog().lookup("Base.CornSeed").unwrap();
        for id in [111, 112] {
            let item = game.inventory.build_item(corn, id).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
        }
        let mut claim = vec![];
        put_i64(&mut claim, entity);
        for field in [-1, -1, 1000] {
            put_i16(&mut claim, field);
        }
        claim.push(1);
        put_utf(&mut claim, "owner");
        put_i16(&mut claim, 0);
        game.on_craft_bench_claim(0, "owner", &claim);
        assert!(game.uses_drying_rack(0, site));
        let action = |time_id: u8, name, resource, item_id| {
            let mut request = vec![time_id, 1, 0, 0];
            put_utf(&mut request, name);
            put_utf(&mut request, "");
            put_i32(&mut request, 3);
            request.push(1);
            put_utf(&mut request, "character");
            request.extend_from_slice(&[8, 0, 0, 0]);
            request.push(1);
            put_utf(&mut request, "resource");
            request.push(19);
            put_i64(&mut request, entity);
            put_utf(&mut request, resource);
            request.push(1);
            if name == "ISItemSlotAddAction" {
                put_utf(&mut request, "item");
                request.push(6);
                root.write(&mut request);
            } else {
                put_utf(&mut request, "targetItem");
                request.push(0);
            }
            put_i32(&mut request, item_id);
            request
        };
        let processor = |operation, recipe: Option<&str>| {
            let mut packet = vec![];
            put_i64(&mut packet, entity);
            for field in [-1, 22, operation] {
                put_i16(&mut packet, field);
            }
            packet.extend_from_slice(&[1, 0, 0]);
            if let Some(recipe) = recipe {
                put_utf(&mut packet, recipe);
            }
            packet
        };
        let peer = "127.0.0.1:1234".parse().unwrap();
        for (id, time) in [(111, 1), (112, 2)] {
            let add = action(time, "ISItemSlotAddAction", INPUT_SLOT, id);
            game.on_net_timed_action(peer, 0, &add);
            assert!(matches!(
                game.timed[0].effect,
                crate::game::Effect::DryingSlot(_)
            ));
            game.skew_ms += 1_000;
            game.tick();
        }
        assert!(game.inventory.items_in(&root).unwrap().is_empty());
        let mut rack = Rack::load(game.inventory.store(), &key).unwrap();
        assert_eq!(rack.input.len(), 2);
        let start = processor(1005, Some("DryCorn"));
        let stop = processor(1006, None);
        let history_key = game.craft_knowledge_key(0).unwrap();
        let assert_history = |game: &Game, count: usize| {
            let stored = game.inventory.store().get(&history_key)
                .map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).unwrap())
                .unwrap_or_default();
            assert_eq!(stored["history"]["DryCorn"][0].as_u64().unwrap_or(0), count as u64);
            let updates: Vec<_> = game.outbox.iter().filter(|p|
                p.kind == PacketType::SyncPlayerFields && p.payload.get(2) == Some(&64)
            ).collect();
            assert_eq!(updates.len(), count);
            for (i, update) in updates.iter().enumerate() {
                assert!(matches!(update.target, super::super::Target::Player(0)));
                let mut expected = b"\0\0\x40\0\0\0\x01\0\x07DryCorn".to_vec();
                put_i32(&mut expected, (i + 1) as i32);
                assert_eq!(&update.payload[..update.payload.len() - 8], expected);
            }
        };
        fail_next();
        game.on_drying_request(0, &start);
        assert_eq!(Rack::load(game.inventory.store(), &key).unwrap(), rack);
        assert_history(&game, 0);
        game.on_drying_request(0, &start);
        assert_history(&game, 1);
        game.on_drying_request(0, &start); // empty input
        assert_history(&game, 1);
        assert_eq!(
            Rack::load(game.inventory.store(), &key).unwrap().batches.len(),
            1
        );
        game.on_drying_request(0, &stop);
        assert_history(&game, 1);
        assert_eq!(
            Rack::load(game.inventory.store(), &key).unwrap().input,
            rack.input
        );
        game.on_drying_request(0, &start);
        assert_history(&game, 2);
        rack = Rack::load(game.inventory.store(), &key).unwrap();
        rack.batches[0].elapsed =
            game.craft_catalog.drying_recipes["Base.DryCorn"].seconds as f64;
        game.inventory
            .store_mut()
            .commit(&[rack.write(key.clone())])
            .unwrap();
        game.world_age += 1.0 / 30.0;
        game.drying_clock += 120.0;
        game.tick_drying();
        assert_history(&game, 2);
        rack = Rack::load(game.inventory.store(), &key).unwrap();
        assert!(rack.batches.is_empty());
        assert_eq!(rack.output.len(), 2);
        let output = ItemRecord::from_bytes(rack.output[0].clone()).unwrap();
        assert_eq!(output.registry_id(), seed);
        let take = action(3, "ISItemSlotRemoveAction", OUTPUT_SLOT, output.id());
        game.on_net_timed_action(peer, 0, &take);
        game.skew_ms += 1_000;
        game.tick();
        let inventory = game.inventory.items_in(&root).unwrap();
        assert_eq!(inventory.len(), 1);
        assert_eq!(inventory[0].id(), output.id());
        assert_eq!(inventory[0].registry_id(), seed);
        assert_eq!(
            Rack::load(game.inventory.store(), &key)
                .unwrap()
                .output
                .len(),
            1
        );
    }

    #[test]
    fn leather_racks_dry_mapped_inputs_by_size_with_native_slots_and_persisted_progress() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        // (tag, recipe, master sprite, input, output, input from another size)
        let cases = [
            ("DryLeatherLarge", "DryLargeLeather", "crafted_05_81",
                "Base.Leather_Crude_Large_Tan_Wet", "Base.Leather_Crude_Large_Tan", "Base.RabbitLeather_Fur_Tan_Wet"),
            ("DryLeatherMedium", "DryMediumLeather", "crafted_05_108",
                "Base.SheepLeather_Fur_Tan_Wet", "Base.SheepLeather_Fur_Tan", "Base.Leather_Crude_Large_Tan_Wet"),
            ("DryLeatherSmall", "DrySmallLeather", "crafted_05_74",
                "Base.RabbitLeather_Fur_Tan_Wet", "Base.RabbitLeather_Fur_Tan", "Base.SheepLeather_Fur_Tan_Wet"),
        ];
        for (number, (tag, recipe, sprite_name, input_name, output_name, foreign)) in cases.into_iter().enumerate() {
            let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 99));
            game.set_world(data.world.clone());
            game.load_topology(Some(&assets)).unwrap();
            game.prepare_character(0, "owner", 0, &[], &[], &[]).unwrap();
            game.slots.insert(0, 0);
            let square = (10_760, 9_426, 0);
            let sprite = data.world.tiles().sprite_id(sprite_name).unwrap();
            game.commit_topology(
                square,
                vec![Object {
                    id: 2827 + number as i32,
                    name: "DryingRack".into(),
                    sprite,
                    health: 100,
                    max_health: 100,
                    form: Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
                }],
                &[],
                vec![],
            )
            .unwrap();
            let site = ObjectRef {
                x: square.0,
                y: square.1,
                z: 0,
                index: game.site(square).unwrap().sprites.len() as i16,
            };
            assert_eq!(game.drying_tag(site), Some(tag));
            assert_eq!(game.drying_capacity(site), 1);
            let entity = entity_id(site);
            let key = game.drying_key(entity).unwrap();
            game.positions.insert(0, (site.x as f32 + 0.5, site.y as f32 + 0.5, 0.0));
            let root = ContainerId::PlayerInventory { player: 0 };
            let catalog = game.inventory.catalog();
            let (input, output, other) = (
                catalog.lookup(input_name).unwrap(),
                catalog.lookup(output_name).unwrap(),
                catalog.lookup(foreign).unwrap(),
            );
            for (id, registry) in [(111, input), (112, input), (113, other)] {
                let item = game.inventory.build_item(registry, id).unwrap();
                game.inventory.insert_item(&root, item).unwrap();
            }
            let mut claim = vec![];
            put_i64(&mut claim, entity);
            for field in [-1, -1, 1000] {
                put_i16(&mut claim, field);
            }
            claim.push(1);
            put_utf(&mut claim, "owner");
            put_i16(&mut claim, 0);
            game.on_craft_bench_claim(0, "owner", &claim);
            assert!(game.uses_drying_rack(0, site));
            let action = |time_id: u8, name: &str, resource: &str, item_id| {
                let mut request = vec![time_id, 1, 0, 0];
                put_utf(&mut request, name);
                put_utf(&mut request, "");
                put_i32(&mut request, 3);
                request.push(1);
                put_utf(&mut request, "character");
                request.extend_from_slice(&[8, 0, 0, 0]);
                request.push(1);
                put_utf(&mut request, "resource");
                request.push(19);
                put_i64(&mut request, entity);
                put_utf(&mut request, resource);
                request.push(1);
                if name == "ISItemSlotAddAction" {
                    put_utf(&mut request, "item");
                    request.push(6);
                    root.write(&mut request);
                } else {
                    put_utf(&mut request, "targetItem");
                    request.push(0);
                }
                put_i32(&mut request, item_id);
                request
            };
            let peer = "127.0.0.1:1234".parse().unwrap();
            let mut time = 0;
            let mut run = |game: &mut Game, name: &str, resource: &str, id| {
                time += 1;
                game.on_net_timed_action(peer, 0, &action(time, name, resource, id));
                game.skew_ms += 1_000;
                game.tick();
            };
            // An input of another size, and a second input beyond capacity 1, are refused.
            run(&mut game, "ISItemSlotAddAction", INPUT_SLOT, 113);
            assert!(Rack::load(game.inventory.store(), &key).unwrap().input.is_empty());
            run(&mut game, "ISItemSlotAddAction", INPUT_SLOT, 111);
            run(&mut game, "ISItemSlotAddAction", INPUT_SLOT, 112);
            let mut rack = Rack::load(game.inventory.store(), &key).unwrap();
            assert_eq!(rack.input.len(), 1);
            let mut start = vec![];
            put_i64(&mut start, entity);
            for field in [-1, 22, 1005] {
                put_i16(&mut start, field);
            }
            start.extend_from_slice(&[1, 0, 0]);
            put_utf(&mut start, recipe);
            game.on_drying_request(0, &start);
            rack = Rack::load(game.inventory.store(), &key).unwrap();
            let spec = game.craft_catalog.drying_recipes[&format!("Base.{recipe}")].clone();
            assert_eq!(spec.seconds, 604_800);
            assert!(!rack.batches.is_empty() && rack.input.is_empty());
            // Persisted progress survives a reload and does not finish early.
            game.world_age += 1.0 / 30.0;
        game.drying_clock += 120.0;
            game.tick_drying();
            assert!(!Rack::load(game.inventory.store(), &key).unwrap().batches.is_empty());
            rack.batches[0].elapsed = spec.seconds as f64;
            game.inventory.store_mut().commit(&[rack.write(key.clone())]).unwrap();
            game.world_age += 1.0 / 30.0;
        game.drying_clock += 120.0;
            game.tick_drying();
            rack = Rack::load(game.inventory.store(), &key).unwrap();
            assert!(rack.batches.is_empty());
            let finished = ItemRecord::from_bytes(rack.output[0].clone()).unwrap();
            assert_eq!((rack.output.len(), finished.registry_id()), (1, output));
            run(&mut game, "ISItemSlotRemoveAction", OUTPUT_SLOT, finished.id());
            assert!(game.inventory.items_in(&root).unwrap().iter().any(|item| item.registry_id() == output));
        }
    }

    #[test]
    fn leather_rack_overlay_updates_footprint_tiles_and_retains_applied_style() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 99));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(0, "owner", 0, &[], &[], &[]).unwrap();
        game.slots.insert(0, 0);
        let origin = (10_760, 9_423, 0); // Second tile falls in the next chunk row.
        game.positions.insert(0, (origin.0 as f32 + 0.5, origin.1 as f32 + 0.5, 0.0));
        let shape = game.topology.recipes["DryingRackLarge"].footprint["crafted_05_81"].clone();
        let tile_ids = shape.iter().map(|tile| {
            data.world.tiles().sprite_id(&tile.sprite).unwrap()
        });
        let squares = shape
            .iter()
            .zip(tile_ids)
            .enumerate()
            .map(|(number, (tile, sprite))| {
                let row = Object {
                    id: 3000 + number as i32,
                    name: "DryingRackLarge".into(),
                    sprite,
                    health: 100,
                    max_health: 100,
                    form: Form::DryingRack {
                        north: false,
                        master: number == 0,
                        master_id: 3000,
                        origin,
                        skin: "default".into(),
                        style: "ES_DryingRackLarge".into(),
                        recipe_query: "DryLeatherLarge".into(),
                        thumpable: false,
                        blocks_placement: true,
                        can_pass_through: false,
                        capacity: 1,
                        anim: "Untie_High".into(),
                        overlay: None,
                    },
                };
                ((origin.0 + tile.dx, origin.1 + tile.dy, 0), vec![row])
            })
            .collect();
        game.commit_topologies(squares, &[], vec![]).unwrap();
        let site = ObjectRef {
            x: origin.0,
            y: origin.1,
            z: 0,
            index: game.site(origin).unwrap().sprites.len() as i16,
        };
        let sent = |game: &mut Game| {
            let events: Vec<_> = game
                .outbox
                .drain(..)
                .filter(|event| event.kind == PacketType::UpdateOverlaySprite)
                .map(|event| event.payload)
                .collect();
            events
        };
        let applied = |game: &Game| match &game.object_rows(origin)[0].form {
            Form::DryingRack { overlay, .. } => overlay.clone(),
            _ => unreachable!(),
        };
        let names = |packets: &[Vec<u8>]| {
            packets.iter().map(|packet| {
                let length = u16::from_be_bytes(packet[12..14].try_into().unwrap()) as usize;
                String::from_utf8(packet[14..14 + length].to_vec()).unwrap()
            }).collect::<Vec<_>>()
        };
        game.outbox.clear();
        // Progress 60 selects the nearest variant at or below it; only occupied cells change.
        game.apply_rack_overlay(site, Some(("DeerLeather".into(), 60)));
        assert_eq!(applied(&game).as_deref(), Some("DeerLeather_50"));
        let packets = sent(&mut game);
        assert_eq!(names(&packets), ["crafted_skins_drying_01_0", "crafted_skins_drying_01_1"]);
        assert_eq!(packets[0][0], 1);
        assert_eq!(&packets[0][3..7], &origin.0.to_be_bytes());
        assert_eq!(&packets[0][7..11], &(origin.1 + 1).to_be_bytes());
        assert_eq!(&packets[0][packets[0].len() - 16..], &[0xBF, 0x80, 0, 0].repeat(4)[..]);
        // The same target again is not rebroadcast.
        game.apply_rack_overlay(site, Some(("DeerLeather".into(), 70)));
        assert!(sent(&mut game).is_empty());
        game.apply_rack_overlay(site, Some(("DeerLeather".into(), 100)));
        assert_eq!(applied(&game).as_deref(), Some("DeerLeather_100"));
        assert_eq!(names(&sent(&mut game)), ["crafted_skins_drying_01_48", "crafted_skins_drying_01_49"]);
        // Retained component 24: has-script, dictionary reference, version, has-style, style.
        let body = game.object_rows(origin)[0].body(None);
        let nec_proto::map_object::ObjectBody::Custom { body, .. } = body else { unreachable!() };
        let tail = [&[1u8][..], &[0, 15][..], b"DeerLeather_100"].concat();
        assert!(body.windows(tail.len()).any(|window| window == tail));
        // Initial bodies: every tile (master and the one in the next chunk) carries its own sprite.
        let initial = |game: &Game, at: (i32, i32, i32)| {
            let row = &game.object_rows(at)[0];
            let sprite = game.rack_tile_overlay(at, row);
            let nec_proto::map_object::ObjectBody::Custom { body, .. } =
                row.body_with_overlay(None, sprite.as_deref()) else { unreachable!() };
            let at_header = 3 + row.name.len();
            (sprite, u16::from_be_bytes([body[at_header], body[at_header + 1]]), body[at_header + 2..].to_vec())
        };
        let tiles: Vec<_> = shape.iter().map(|tile| (origin.0 + tile.dx, origin.1 + tile.dy, 0)).collect();
        let mut seen = Vec::new();
        for &tile in &tiles {
            let (sprite, header, rest) = initial(&game, tile);
            let count = if tile == origin { 8 } else { 2 };
            match sprite {
                Some(name) => {
                    assert_eq!(header, 4096 | 256 | 512);
                    assert_eq!(u16::from_be_bytes([rest[0], rest[1]]) as usize, name.len());
                    assert_eq!(&rest[2..2 + name.len()], name.as_bytes());
                    // loadEntity's component-count byte follows the overlay name directly.
                    assert_eq!(rest[2 + name.len()], count);
                    seen.push((tile, name));
                }
                None => assert_eq!((header, rest[0]), (4096, count)),
            }
        }
        let mut found: Vec<_> = seen.iter().map(|(_, name)| name.as_str()).collect();
        found.sort();
        assert_eq!(found, ["crafted_skins_drying_01_48", "crafted_skins_drying_01_49"]);
        // At least one overlaid non-master tile lies in a different chunk from the master.
        assert!(seen.iter().any(|((x, y, _), _)| (x.div_euclid(8), y.div_euclid(8)) != (origin.0.div_euclid(8), origin.1.div_euclid(8))));
        game.apply_rack_overlay(site, None);
        for &tile in &tiles {
            let (sprite, header, rest) = initial(&game, tile);
            assert_eq!((sprite, header), (None, 4096));
            assert_eq!(rest[0], if tile == origin { 8 } else { 2 });
        }
        assert_eq!(applied(&game), None);
        assert_eq!(names(&sent(&mut game)), ["", ""]);
        assert_eq!(overlay_name("PigBlackLeather", 0), "PigBlackLeather_0");
        assert_eq!(parse_overlay_name("PigBlackLeather_50"), ("PigBlackLeather", 50));
    }

    #[test]
    fn every_authored_herb_and_grain_recipe_loads_with_resolvable_items() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let game = Game::new(data.inventory(Box::new(MemoryStore::new()), 99));
        let catalog = Catalog::load(&assets);
        let mut expected = 0;
        for file in ["entity_Drying_Rack_craftRecipe.txt", "entity_Herb_Drying_Rack_craftRecipe.txt"] {
            let text = std::fs::read_to_string(
                assets.join("scripts/generated/entities/agricultural/workstations").join(file),
            )
            .unwrap();
            expected += text.matches("craftRecipe ").count();
        }
        let loaded: Vec<_> = catalog
            .drying_recipes
            .values()
            .filter(|spec| matches!(spec.tag.as_str(), "DryingRackGrain" | "DryingRackHerb"))
            .collect();
        assert_eq!(loaded.len(), expected);
        assert_eq!(loaded.iter().filter(|spec| spec.tag == "DryingRackHerb").count(), 25);
        for spec in loaded {
            assert_eq!((spec.minimum, spec.maximum), (1, 20));
            for (from, to) in &spec.pairs {
                for name in [from, to] {
                    assert!(game.inventory.catalog().lookup(name).is_some(), "{name}");
                }
            }
        }
        let rose = &catalog.drying_recipes["Base.DryRoses"];
        assert_eq!((rose.seconds, rose.overlay_for("Base.Roses")), (86_400, Some("Rose")));
    }

    #[test]
    fn herb_rack_dries_roses_with_stock_overlays_and_returns_every_item() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 99));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(0, "owner", 0, &[], &[], &[]).unwrap();
        game.slots.insert(0, 0);
        let origin = (10_760, 9_426, 0);
        game.positions.insert(0, (origin.0 as f32 + 0.5, origin.1 as f32 + 0.5, 0.0));
        let shape = game.topology.recipes["Herb_Drying_Rack"].footprint["vegetation_drying_01_1"].clone();
        assert_eq!(shape.len(), 2);
        let squares = shape
            .iter()
            .enumerate()
            .map(|(number, tile)| {
                let row = Object {
                    id: 4000 + number as i32,
                    name: "Herb_Drying_Rack".into(),
                    sprite: data.world.tiles().sprite_id(&tile.sprite).unwrap(),
                    health: 100,
                    max_health: 100,
                    form: Form::DryingRack {
                        north: false,
                        master: number == 0,
                        master_id: 4000,
                        origin,
                        skin: "default".into(),
                        style: "ES_DryingRackHerb".into(),
                        recipe_query: "DryingRackHerb".into(),
                        thumpable: false,
                        blocks_placement: true,
                        can_pass_through: false,
                        capacity: 20,
                        anim: "Untie_Low".into(),
                        overlay: None,
                    },
                };
                ((origin.0 + tile.dx, origin.1 + tile.dy, 0), vec![row])
            })
            .collect();
        game.commit_topologies(squares, &[], vec![]).unwrap();
        let site = ObjectRef {
            x: origin.0,
            y: origin.1,
            z: 0,
            index: game.site(origin).unwrap().sprites.len() as i16,
        };
        assert_eq!(game.drying_tag(site), Some("DryingRackHerb"));
        assert_eq!(game.drying_capacity(site), 20);
        let entity = entity_id(site);
        let key = game.drying_key(entity).unwrap();
        let roses = game.inventory.catalog().lookup("Base.Roses").unwrap();
        let petals = game.inventory.catalog().lookup("Base.RosePetalsDried").unwrap();
        let mut rack = Rack::default();
        for id in [211, 212, 213] {
            rack.input.push(game.inventory.build_item(roses, id).unwrap().into_bytes());
        }
        game.inventory.store_mut().commit(&[rack.write(key.clone())]).unwrap();
        let mut claim = vec![];
        put_i64(&mut claim, entity);
        for field in [-1, -1, 1000] {
            put_i16(&mut claim, field);
        }
        claim.push(1);
        put_utf(&mut claim, "owner");
        put_i16(&mut claim, 0);
        game.on_craft_bench_claim(0, "owner", &claim);
        assert!(game.uses_drying_rack(0, site));
        let mut start = vec![];
        put_i64(&mut start, entity);
        for field in [-1, 22, 1005] {
            put_i16(&mut start, field);
        }
        start.extend_from_slice(&[1, 0, 0]);
        put_utf(&mut start, "DryRoses");
        let applied = |game: &Game| match &game.object_rows(origin)[0].form {
            Form::DryingRack { overlay, .. } => overlay.clone(),
            _ => unreachable!(),
        };
        // Tile overlay sprites by occupied cell, read from the broadcast packets.
        let sent = |game: &mut Game| {
            let mut tiles: Vec<_> = game
                .outbox
                .drain(..)
                .filter(|event| event.kind == PacketType::UpdateOverlaySprite)
                .map(|event| {
                    let packet = event.payload;
                    let y = i32::from_be_bytes(packet[7..11].try_into().unwrap());
                    let length = u16::from_be_bytes(packet[12..14].try_into().unwrap()) as usize;
                    (y, String::from_utf8(packet[14..14 + length].to_vec()).unwrap())
                })
                .collect();
            tiles.sort();
            tiles
        };
        game.outbox.clear();
        game.on_drying_request(0, &start);
        let batch = Rack::load(game.inventory.store(), &key).unwrap().batches.remove(0);
        assert_eq!(batch.items.len(), 3);
        assert_eq!(applied(&game).as_deref(), Some("Rose_0"));
        // Stock Rose progress 0: south face rows 81 (y) and 80 (y + 1).
        assert_eq!(
            sent(&mut game),
            [(origin.1, "vegetation_drying_02_81".to_owned()), (origin.1 + 1, "vegetation_drying_02_80".to_owned())]
        );
        let mut rack = Rack::load(game.inventory.store(), &key).unwrap();
        rack.batches[0].elapsed = 86_400.0;
        game.inventory.store_mut().commit(&[rack.write(key.clone())]).unwrap();
        game.drying_clock += 120.0;
        game.tick_drying();
        let rack = Rack::load(game.inventory.store(), &key).unwrap();
        assert!(rack.batches.is_empty());
        assert_eq!(rack.output.len(), 3);
        for bytes in &rack.output {
            assert_eq!(ItemRecord::from_bytes(bytes.clone()).unwrap().registry_id(), petals);
        }
        assert_eq!(applied(&game).as_deref(), Some("Rose_100"));
        assert_eq!(
            sent(&mut game),
            [(origin.1, "vegetation_drying_02_85".to_owned()), (origin.1 + 1, "vegetation_drying_02_84".to_owned())]
        );
        // Other representative authored styles resolve on the same entity.
        for (style, progress, expected) in [
            ("BlackSage", 50, ["vegetation_drying_02_3", "vegetation_drying_02_2"]),
            ("Habanero", 100, ["vegetation_drying_02_37", "vegetation_drying_02_36"]),
            ("Herb", 0, ["vegetation_drying_01_3", "vegetation_drying_01_2"]),
        ] {
            game.apply_rack_overlay(site, Some((style.into(), progress)));
            let names: Vec<_> = sent(&mut game).into_iter().map(|(_, name)| name).collect();
            assert_eq!(names, expected, "{style}");
        }
    }

    #[test]
    fn legacy_single_batch_save_loads_into_ordered_list_and_is_rewritten_without_it() {
        let legacy = r#"{"input":[[0,1]],"output":[],"batch":{"recipe":"Base.DryCorn","items":[[0,2]],"elapsed":5.0,"wetness":0.5},"site":0,"age":1.5,"selected":"Base.DryCorn"}"#;
        let mut rack = Rack::parse(legacy.as_bytes()).unwrap();
        assert_eq!((rack.batches.len(), rack.batch.is_none()), (1, true));
        assert_eq!((rack.batches[0].elapsed, rack.batches[0].wetness), (5.0, 0.5));
        assert_eq!(rack.reserved(), 1);
        // A legacy batch is the oldest; later starts append behind it.
        rack.batches.push(Batch { recipe: "Base.DryCorn".into(), items: vec![vec![0, 3]], elapsed: 0.0, wetness: 0.0 });
        let saved = serde_json::to_value(&rack).unwrap();
        assert!(saved.get("batch").is_none());
        let back = Rack::parse(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(back.batches, rack.batches);
        let mut store = MemoryStore::new();
        let key = Key::Meta("drying:built:1".into());
        store.commit(&[StoreWrite::put(key.clone(), legacy.as_bytes().to_vec())]).unwrap();
        assert_eq!(Rack::load(&store, &key).unwrap().batches.len(), 1);
    }

    #[test]
    fn simultaneous_batches_reserve_capacity_advance_separately_and_complete_one_per_update() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let recipes = Catalog::load(&assets);
        let name = "Base.DryCorn";
        let recipe = &recipes.drying_recipes[name];
        let inventory = data.inventory(Box::new(MemoryStore::new()), 99);
        let corn = inventory.catalog().lookup(&recipe.input).unwrap();
        let seed = inventory.catalog().lookup(&recipe.output).unwrap();
        let mut rack = Rack::default();
        let add = |rack: &mut Rack, id| rack.put(inventory.build_item(corn, id).unwrap(), 4);
        assert!(add(&mut rack, 1) && add(&mut rack, 2));
        assert!(rack.start(name, recipe, corn, 4));
        assert!(add(&mut rack, 3));
        assert!(rack.start(name, recipe, corn, 4));
        assert_eq!(rack.batches.iter().map(|b| b.items.len()).collect::<Vec<_>>(), [2, 1]);
        // Start reserved output across both running batches: 3 reserved, 1 free.
        assert!(add(&mut rack, 4));
        assert!(add(&mut rack, 5), "staged input has independent capacity");
        assert!(!rack.start(name, recipe, corn, 4));
        rack.input.pop();
        assert!(rack.start(name, recipe, corn, 4));
        assert_eq!(rack.reserved(), 4);
        rack.batches.pop();
        assert!(add(&mut rack, 6));
        rack.output.push(vec![0, 9]);
        assert!(!rack.start(name, recipe, corn, 4), "reserved + output over capacity");
        // Own wetness and progress per batch.
        rack.batches[1].wetness = 0.5;
        for batch in &mut rack.batches {
            batch.advance(recipe, 100.0, 20.0, 0.0, false);
        }
        assert_eq!(rack.batches[0].elapsed, 100.0);
        assert_eq!(rack.batches[1].elapsed, 0.0);
        assert!(rack.batches[1].wetness < 0.5);
        // Both finished: only the oldest completes in one update, the next in the following one.
        for batch in &mut rack.batches {
            batch.elapsed = recipe.seconds as f64;
        }
        let seconds = |_: &str| Some(recipe.seconds as f64);
        let mut next = 100;
        let mut produce = |batch: &Batch| {
            (0..batch.items.len())
                .map(|_| {
                    next += 1;
                    inventory.build_item(seed, next)
                })
                .collect::<Option<Vec<_>>>()
        };
        assert!(rack.complete(seconds, &mut produce));
        assert_eq!((rack.batches.len(), rack.output.len()), (1, 3));
        assert!(rack.complete(seconds, &mut produce));
        assert_eq!((rack.batches.len(), rack.output.len()), (0, 4));
        assert!(!rack.complete(seconds, &mut produce));
    }

    #[test]
    fn stop_cancels_in_reverse_order_filters_input_by_selected_recipe_then_output_then_ground() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 99));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(0, "owner", 0, &[], &[], &[]).unwrap();
        game.slots.insert(0, 0);
        let square = (10_760, 9_426, 0);
        let sprite = data.world.tiles().sprite_id("vegetation_drying_01_17").unwrap();
        game.commit_topology(
            square,
            vec![Object {
                id: 2827,
                name: "Drying_Rack".into(),
                sprite,
                health: 100,
                max_health: 100,
                form: Form::Fixture { class: 0, special: false, header: 0, body: vec![] },
            }],
            &[],
            vec![],
        )
        .unwrap();
        let site = ObjectRef { x: square.0, y: square.1, z: 0, index: game.site(square).unwrap().sprites.len() as i16 };
        let entity = entity_id(site);
        let key = game.drying_key(entity).unwrap();
        game.positions.insert(0, (site.x as f32 + 0.5, site.y as f32 + 0.5, 0.0));
        let mut claim = vec![];
        put_i64(&mut claim, entity);
        for field in [-1, -1, 1000] {
            put_i16(&mut claim, field);
        }
        claim.push(1);
        put_utf(&mut claim, "owner");
        put_i16(&mut claim, 0);
        game.on_craft_bench_claim(0, "owner", &claim);
        assert!(game.uses_drying_rack(0, site));
        let mut stop = vec![];
        put_i64(&mut stop, entity);
        for field in [-1, 22, 1006] {
            put_i16(&mut stop, field);
        }
        stop.extend_from_slice(&[1, 0, 0]);
        let corn = game.inventory.catalog().lookup("Base.Corn").unwrap();
        let seed = game.inventory.catalog().lookup("Base.CornSeed").unwrap();
        let record = |game: &Game, registry, id| game.inventory.build_item(registry, id).unwrap().into_bytes();
        let batch = |game: &Game, registry, ids: &[i32]| Batch {
            recipe: "Base.DryCorn".into(),
            items: ids.iter().map(|&id| record(game, registry, id)).collect(),
            elapsed: 0.0,
            wetness: 0.0,
        };
        let id_of = |bytes: &Vec<u8>| ItemRecord::from_bytes(bytes.clone()).unwrap().id();
        // Reverse start order; the selected recipe filters input and the output takes the rest.
        let rack = Rack {
            batches: vec![batch(&game, corn, &[11]), batch(&game, seed, &[12]), batch(&game, corn, &[13, 14])],
            selected: "Base.DryCorn".into(),
            ..Default::default()
        };
        game.inventory.store_mut().commit(&[rack.write(key.clone())]).unwrap();
        game.on_drying_request(0, &stop);
        let rack = Rack::load(game.inventory.store(), &key).unwrap();
        assert!(rack.batches.is_empty());
        assert_eq!(rack.input.iter().map(id_of).collect::<Vec<_>>(), [13, 14, 11]);
        assert_eq!(rack.output.iter().map(id_of).collect::<Vec<_>>(), [12]);
        // With input and output full the item lands on the ground exactly once.
        let floor = ContainerId::Floor { x: square.0, y: square.1, z: 0, squares: Vec::new() };
        let before = game.inventory.items_in(&floor).unwrap().len();
        let full = Rack {
            input: (0..20).map(|id| record(&game, corn, 100 + id)).collect(),
            output: (0..20).map(|id| record(&game, seed, 200 + id)).collect(),
            batches: vec![batch(&game, corn, &[500])],
            selected: "Base.DryCorn".into(),
            ..Default::default()
        };
        game.inventory.store_mut().commit(&[full.write(key.clone())]).unwrap();
        game.on_drying_request(0, &stop);
        game.on_drying_request(0, &stop);
        let rack = Rack::load(game.inventory.store(), &key).unwrap();
        assert!(rack.batches.is_empty());
        assert_eq!((rack.input.len(), rack.output.len()), (20, 20));
        let dropped = game.inventory.items_in(&floor).unwrap();
        assert_eq!(dropped.len(), before + 1);
        assert_eq!(dropped.iter().filter(|item| item.id() == 500).count(), 1);
        // The destroy path sees every item still held, none twice.
        let master = 2827;
        let held = game.take_destroyed_rack_contents(master).unwrap().0;
        assert_eq!(held.len(), 40);
    }

    #[test]
    fn installed_dry_corn_batch_recovers_inputs_and_resumes_progress_after_store_load() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let recipes = Catalog::load(&assets);
        let name = "Base.DryCorn";
        let recipe = &recipes.drying_recipes[name];
        let data = GameData::load(&assets, "Muldraugh, KY").unwrap();
        let inventory = data.inventory(Box::new(MemoryStore::new()), 99);
        let corn = inventory.catalog().lookup(&recipe.input).unwrap();
        let seed = inventory.catalog().lookup(&recipe.output).unwrap();
        let key = Key::Meta("drying:fixture".into());
        let mut store = MemoryStore::new();
        let mut rack = Rack::load(&store, &key).unwrap();
        let items = [1, 2, 3].map(|id| inventory.build_item(corn, id).unwrap());
        for item in &items {
            assert!(rack.put(item.clone(), 20));
        }
        let before = rack.input.clone();
        assert!(rack.start(name, recipe, corn, 20));
        assert!(rack.input.is_empty());
        // Nothing left to start with.
        assert!(!rack.start(name, recipe, corn, 20));
        rack.input = before.clone();
        rack.batches.clear();
        assert!(rack.start(name, recipe, corn, 20));
        let batch = &mut rack.batches[0];
        batch.advance(recipe, 120.0, 20.0, 1.0, false);
        assert_eq!(batch.elapsed, 0.0);
        assert!(batch.wetness > 0.0);
        batch.advance(recipe, 120.0, 20.0, 0.0, false);
        assert_eq!(batch.elapsed, 0.0);
        store.commit(&[rack.write(key.clone())]).unwrap();
        rack = Rack::load(&store, &key).unwrap();
        let batch = &mut rack.batches[0];
        assert_eq!(batch.recipe, name);
        batch.advance(recipe, 1_000.0, 20.0, 0.0, false);
        assert_eq!(batch.elapsed, 1_000.0);
        batch.advance(recipe, 1_000.0, 10.0, 0.0, false);
        assert_eq!(batch.elapsed, 1_250.0);
        batch.advance(recipe, recipe.seconds as f64, 20.0, 0.0, false);
        let seconds = |_: &str| Some(recipe.seconds as f64);
        assert!(rack.complete(seconds, |batch| {
            (0..batch.items.len())
                .map(|index| inventory.build_item(seed, 101 + index as i32))
                .collect()
        }));
        assert!(!rack.complete(seconds, |_| panic!("batch already completed")));
        store.commit(&[rack.write(key.clone())]).unwrap();
        let restored = Rack::load(&store, &key).unwrap();
        assert!(restored.batches.is_empty());
        let outputs: Vec<_> = restored
            .output
            .into_iter()
            .map(|bytes| ItemRecord::from_bytes(bytes).unwrap())
            .collect();
        assert_eq!(outputs.len(), 3);
        assert!(outputs.iter().all(|item| item.registry_id() == seed));
    }
}
