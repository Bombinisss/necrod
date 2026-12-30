use super::{consumption, refused, Game, ItemEdit, ItemRef, ObjectRef, Reject};
use nec_game::{body_damage::coverage, scripts::ItemScript};
use nec_world::map::SurfaceMark;
use nec_proto::{
    classes::ClothingTail,
    health::WETNESS,
    inventory::ContainerId,
    item::ItemRecord,
    timed_action::{self, Argument, TimedRequest, DURATION_UNIT_MS},
};

#[cfg(test)]
mod tests;

const TOWEL_STEP_MS: u64 = 200;
const CLEANER_PER_STAIN: f32 = 0.0999;
const GRAFFITI_PETROL: f32 = 1.24999;

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    CleanSurface((i32, i32, i32), ItemRef, SurfaceMark),
    Wring(ItemRef),
    WashClothing {
        item: ItemRef,
        sink: ObjectRef,
        no_soap: bool,
    },
    WashSelf(ObjectRef),
    Towel(ItemRef),
}

#[derive(Debug, Clone, PartialEq)]
pub(in crate::game) struct Job {
    pub(in crate::game) duration: i64,
    kind: Kind,
}

impl Job {
    pub(in crate::game) fn handles(kind: &str) -> bool {
        matches!(
            kind,
            "ISCleanBlood" | "ISCleanGraffiti" | "ISWringClothing" | "ISWashClothing" | "ISWashYourself" | "ISDryMyself"
        )
    }

    pub(in crate::game) fn is_towel(&self) -> bool {
        matches!(self.kind, Kind::Towel(_))
    }

    pub(in crate::game) fn start_towel(&mut self, duration: i64) -> u64 {
        self.duration = duration;
        duration.clamp(0, TOWEL_STEP_MS as i64) as u64
    }

    pub(in crate::game) fn adjusts_own_duration(&self) -> bool {
        // ISWashClothing.getDuration calls adjustMaxTime before NetTimedAction does.
        matches!(self.kind, Kind::WashClothing { .. })
    }
}

impl Game {
    pub(in crate::game) fn prepare_laundry_action(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<Job, &'static str> {
        let args =
            timed_action::arguments(&request.arguments).map_err(|_| "invalid laundry arguments")?;
        let root = ContainerId::PlayerInventory { player: actor };
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong laundry actor");
        }
        if !self.bodies.contains_key(&actor) || self.dead.contains(&actor) {
            return Err("laundry action requires a living player");
        }
        if matches!(request.kind.as_str(), "ISCleanBlood" | "ISCleanGraffiti") {
            let Some(Argument::Square(x, y, z)) = Argument::named(&args, "square") else {
                return Err("missing cleaning square");
            };
            let Some(Argument::Item(container, id)) = Argument::named(&args, "cleaner") else {
                return Err("missing cleaner");
            };
            let at = (*x, *y, i32::from(*z));
            let mut cleaner = ItemRef { container: container.clone(), id: *id };
            self.resolve_container_player(actor, &mut cleaner.container);
            let mark = if request.kind == "ISCleanGraffiti" { SurfaceMark::Graffiti } else { SurfaceMark::Grime };
            self.cleaning_item(actor, at, &cleaner, mark).map_err(|_| "invalid cleaning supplies or square")?;
            return Ok(Job { duration: 150 * DURATION_UNIT_MS, kind: Kind::CleanSurface(at, cleaner, mark) });
        }
        if request.kind == "ISWashYourself" {
            let Some(Argument::Object(sink)) = Argument::named(&args, "sink") else {
                return Err("missing self-wash water source");
            };
            let limit = self
                .available_water(actor, *sink)
                .ok_or("no reachable self-wash water source")?
                .amount();
            let (_, stained, _) = self
                .visuals
                .get(&actor)
                .and_then(|visual| nec_proto::lifecycle::wash_human_visual(visual, usize::MAX))
                .ok_or("missing owner skin visual")?;
            let soap = !self.laundry_soap(actor, false).is_empty();
            let time = (stained as f32).min(limit) * if soap { 70.0 } else { 126.0 };
            return Ok(Job {
                kind: Kind::WashSelf(*sink),
                duration: (time * DURATION_UNIT_MS as f32) as i64,
            });
        }
        let Some(Argument::Item(container, id)) = Argument::named(&args, "item") else {
            return Err("missing laundry item");
        };
        let mut container = container.clone();
        self.resolve_container_player(actor, &mut container);
        if container != root {
            return Err("laundry item must be in main inventory of a living player");
        }
        let item = ItemRef {
            container: root,
            id: *id,
        };
        let (record, script) = self
            .laundry_item(&item)
            .map_err(|_| "laundry item is unavailable")?;
        let (kind, time) = match request.kind.as_str() {
            "ISWringClothing" => {
                let wetness = clothes(&record, &script)
                    .and_then(|tail| tail.wetness)
                    .unwrap_or(0.0);
                if wetness <= 10.0 {
                    return Err("clothing is too dry to wring");
                }
                (Kind::Wring(item), (wetness * 5.0).ceil())
            }
            "ISWashClothing" => {
                let Some(Argument::Object(sink)) = Argument::named(&args, "sink") else {
                    return Err("missing wash water source");
                };
                let stains = Stains::read(&record, &script);
                if script.kind == "weapon" && stains.blood <= 0.0 {
                    return Err("weapon has no blood to wash");
                }
                if self
                    .available_water(actor, *sink)
                    .is_none_or(|water| water.amount() < stains.water(&script))
                {
                    return Err("not enough reachable water to wash clothes");
                }
                let no_soap = Argument::named(&args, "noSoap")
                    .and_then(Argument::boolean)
                    .unwrap_or(true)
                    || self.laundry_soap(actor, true).is_empty();
                let time = ((stains.blood + stains.dirtiness) * 15.0).min(500.0);
                let time = (time * if no_soap { 5.0 } else { 1.0 }).clamp(100.0, 800.0);
                (
                    Kind::WashClothing {
                        item,
                        sink: *sink,
                        no_soap,
                    },
                    time,
                )
            }
            "ISDryMyself" => {
                if self.bodies[&actor].condition.stats[WETNESS] <= 0.0
                    || towel_uses(&record, &script) == 0
                {
                    return Err("an owned dry towel and wet body are required");
                }
                (Kind::Towel(item), 200.0)
            }
            _ => return Err("unknown laundry action"),
        };
        Ok(Job {
            kind,
            duration: (time * DURATION_UNIT_MS as f32) as i64,
        })
    }

    fn has_petrol_supply(&self, items: &[ItemRecord]) -> bool {
        items.iter().any(|item| {
            self.inventory_fluid(item).is_some_and(|fluid| {
                fluid.reported_amount() >= GRAFFITI_PETROL
                    && fluid.ingredients().any(|(name, amount)| name == Some("Petrol") && amount > 0.0)
            }) || item.bag().is_some_and(|bag| self.has_petrol_supply(&bag.contents.items))
        })
    }

    fn cleaning_item(
        &mut self,
        actor: i16,
        at: (i32, i32, i32),
        cleaner: &ItemRef,
        mark: SurfaceMark,
    ) -> Result<(ItemRecord, nec_proto::fluid::FluidContainer), Reject> {
        // ISCleanBlood checks the main inventory for the tool and allows a nested cleaner.
        if !self.near_site(actor, at, 3.0) || !self.house_interaction_allowed(actor, at.0, at.1)
        {
            return Err(Reject::Unsupported("cleaning square is unavailable"));
        }
        let square = self.site(at).ok_or(Reject::NotInSource)?;
        if mark == SurfaceMark::Graffiti {
            let tiles = self.map.as_ref().ok_or(Reject::NotInSource)?.tiles();
            if !square.floor_overlays.iter().chain(&square.object_attachments)
                .any(|(_, sprites)| sprites.iter().any(|&sprite| tiles.is_graffiti(sprite)))
            {
                return Err(Reject::NotInSource);
            }
        }
        let items = self.inventory.items_in(&ContainerId::PlayerInventory { player: actor })?;
        if !items.iter().any(|item| item.condition() != Some(0)
            && self.inventory.catalog().info(item.registry_id()).is_some_and(|info| {
                info.script.tags.iter().any(|tag| tag == "base:cleanstains")
            }))
        {
            return Err(Reject::NotInSource);
        }
        let item = self.own_inventory_item(actor, &cleaner.container, cleaner.id)
            .ok_or(Reject::NotInSource)?;
        let mut fluid = self.inventory_fluid(&item).ok_or(Reject::NotInSource)?;
        match mark {
            SurfaceMark::Grime => {
                if !fluid.ingredients().any(|(name, amount)| amount > 0.0
                    && matches!(name, Some("Bleach" | "CleaningLiquid")))
                {
                    return Err(Reject::NotInSource);
                }
                fluid.consume(0.24999)
            }
            SurfaceMark::Graffiti => {
                // isValid searches recursively for a qualifying supply. The menu
                // selects the first petrol bottle, which may be smaller than that.
                if !fluid.ingredients().any(|(name, amount)| name == Some("Petrol") && amount > 0.0)
                    || (fluid.reported_amount() < GRAFFITI_PETROL && !self.has_petrol_supply(&items))
                {
                    return Err(Reject::NotInSource);
                }
                fluid.adjust_amount(fluid.reported_amount() - GRAFFITI_PETROL)
            }
        }.ok_or(Reject::NotInSource)?;
        let changed = fluid.write_item(&item).ok_or(Reject::NotInSource)?;
        Ok((changed, fluid))
    }

    pub(in crate::game) fn finish_laundry_action(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<(), Reject> {
        if self.dead.contains(&actor) || !self.bodies.contains_key(&actor) {
            return Err(Reject::NotInSource);
        }
        match &job.kind {
            Kind::CleanSurface(at, cleaner, mark) => {
                let (item, fluid) = self.cleaning_item(actor, *at, cleaner, *mark)?;
                let info = self.inventory.catalog().info(item.registry_id()).ok_or(Reject::NotInSource)?;
                let (packet, payload, mut writes) = match mark {
                    SurfaceMark::Grime => {
                        let (packet, payload) = consumption::fluid_item_update(
                            actor, &cleaner.container, &item, &info.script, &fluid,
                        );
                        (packet, payload, self.remove_blood_writes(*at, false))
                    }
                    SurfaceMark::Graffiti => (
                        nec_proto::PacketType::ItemStats,
                        consumption::item_stats(&cleaner.container, &item, &info.script),
                        Vec::new(),
                    ),
                };
                let changes = self.stage_surface_cleanup(*at, *mark, &mut writes)?;
                self.inventory.apply_item_edits(&[consumption::edited(cleaner.clone(), item)], writes)?;
                self.push(super::super::Target::Player(actor), packet, payload);
                if *mark == SurfaceMark::Grime {
                    self.publish_remove_blood(*at, false);
                }
                self.publish_surface_cleanup(*at, *mark, changes);
                Ok(())
            }
            Kind::Wring(reference) => {
                let (mut item, script) = self.laundry_item(reference)?;
                let mut tail = clothes(&item, &script).ok_or_else(|| refused("not clothing"))?;
                if tail.wetness.is_some_and(|wetness| wetness > 10.0) {
                    // 42.22.2 compares ItemBodyLocation userdata to the string "Shoes".
                    tail.wetness = Some(10.0);
                    item.set_clothing_tail(&tail)
                        .ok_or_else(|| refused("clothing payload"))?;
                    let edit = consumption::edited(reference.clone(), item);
                    self.inventory
                        .apply_item_edits(std::slice::from_ref(&edit), Vec::new())?;
                    self.publish_laundry_wetness(actor, reference.id, 10.0);
                }
                Ok(())
            }
            Kind::WashClothing {
                item,
                sink,
                no_soap,
            } => self.wash_owned_clothing(actor, item, *sink, *no_soap),
            Kind::WashSelf(sink) => self.wash_self(actor, *sink),
            Kind::Towel(_) => unreachable!("towels run in steps"),
        }
    }

    pub(in crate::game) fn advance_laundry_towel(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<Option<u64>, Reject> {
        let Kind::Towel(reference) = &job.kind else {
            return Ok(None);
        };
        let Some(mut body) = self
            .bodies
            .get(&actor)
            .filter(|_| !self.dead.contains(&actor))
            .cloned()
        else {
            return Ok(None);
        };
        let Some(item) = self.lookup_medical_item(reference) else {
            return Ok(None);
        };
        let script = &self
            .inventory
            .catalog()
            .info(item.registry_id())
            .ok_or_else(|| refused("unknown towel"))?
            .script;
        let uses = towel_uses(&item, script);
        if uses <= 0 || body.condition.stats[WETNESS] <= 0.0 {
            return Ok(None);
        }
        let replacement = script.replace_on_deplete.clone();
        let edit = self.spend_laundry_use(reference, item, uses, replacement.as_deref())?;
        let decrease = body.condition.stats[WETNESS] / 10.0;
        for part in &mut body.condition.body.parts {
            part.wetness = (part.wetness - decrease).max(0.0);
        }
        body.condition.stats[WETNESS] -= decrease;
        let hands = self.hands_after_edits(actor, std::slice::from_ref(&edit));
        let profile = self
            .profile_write_with_hands(actor, &body, hands)
            .ok_or_else(|| refused("missing towel user profile"))?;
        self.inventory
            .apply_item_edits(std::slice::from_ref(&edit), vec![profile])?;
        self.bodies.insert(actor, body);
        self.send_medical_edits(actor, vec![edit]);
        self.publish_edited_hands(actor, hands);
        self.send_condition(actor);
        self.sync_injury(actor);
        // ISDryMyself uses a 1 ms event for the instant action. Stock processes
        // one event per server update, not every elapsed millisecond. Commit a
        // single use for a short action instead of draining the remaining towel.
        Ok((uses > 1 && job.duration > TOWEL_STEP_MS as i64).then_some(TOWEL_STEP_MS))
    }

    fn laundry_item(&mut self, reference: &ItemRef) -> Result<(ItemRecord, ItemScript), Reject> {
        let item = self
            .lookup_medical_item(reference)
            .ok_or_else(|| refused("missing laundry item"))?;
        let script = self
            .inventory
            .catalog()
            .info(item.registry_id())
            .ok_or_else(|| refused("unknown laundry item"))?
            .script
            .clone();
        Ok((item, script))
    }

    fn laundry_soap(&mut self, owner: i16, include_liquid: bool) -> Vec<(ItemRef, ItemRecord)> {
        let root = ContainerId::PlayerInventory { player: owner };
        let equipped = self.hands.get(&owner).copied().unwrap_or((-1, -1));
        let worn = self.worn_garments.get(&owner);
        let mut soap = Vec::new();
        let Some(data) = self.inventory.player_inventory(owner) else {
            return soap;
        };
        let mut push = |container: &ContainerId, item: &ItemRecord| {
            if self
                .inventory
                .catalog()
                .info(item.registry_id())
                .is_some_and(|info| {
                    (info.full_type == "Base.Soap2" && current_uses(item) > 0)
                        || (include_liquid && soap_fluid(item, &info.script).is_some())
                })
            {
                soap.push((
                    ItemRef {
                        container: container.clone(),
                        id: item.id(),
                    },
                    item.clone(),
                ));
            }
        };
        for item in data.items {
            push(&root, &item);
            let is_equipped = item.id() == equipped.0
                || item.id() == equipped.1
                || worn.is_some_and(|worn| worn.iter().any(|garment| garment.item_id == item.id()));
            let Some(bag) = item.bag().filter(|_| is_equipped) else {
                continue;
            };
            let container = ContainerId::InventoryContainer {
                player: owner,
                world_item_id: item.id(),
            };
            for soap in &bag.contents.items {
                push(&container, soap);
            }
        }
        soap
    }

    fn soap_edits(
        &mut self,
        actor: i16,
        stains: usize,
        allow_liquid: bool,
    ) -> Result<Vec<ItemEdit>, Reject> {
        let mut remaining = stains;
        let mut edits = Vec::new();
        for (reference, item) in self.laundry_soap(actor, allow_liquid) {
            if remaining == 0 {
                break;
            }
            let info = self
                .inventory
                .catalog()
                .info(item.registry_id())
                .ok_or_else(|| refused("unknown soap"))?;
            if let Some(mut fluid) = soap_fluid(&item, &info.script) {
                let total = fluid.amount();
                let used = remaining.min((total / CLEANER_PER_STAIN).ceil() as usize);
                let next = total - CLEANER_PER_STAIN * used as f32;
                fluid
                    .adjust_amount(if next <= 0.001 { 0.0 } else { next })
                    .ok_or_else(|| refused("could not spend cleaning liquid"))?;
                let item = fluid
                    .write_item(&item)
                    .ok_or_else(|| refused("could not write cleaning liquid"))?;
                edits.push(consumption::edited(reference, item));
                remaining -= used;
            } else {
                let uses = current_uses(&item);
                let used = remaining.min(uses as usize);
                let replacement = info.script.replace_on_deplete.clone();
                edits.push(self.spend_laundry_use(
                    &reference,
                    item,
                    uses - used as i32 + 1,
                    replacement.as_deref(),
                )?);
                remaining -= used;
            }
        }
        Ok(edits)
    }

    fn spend_laundry_use(
        &mut self,
        reference: &ItemRef,
        item: ItemRecord,
        uses: i32,
        replacement: Option<&str>,
    ) -> Result<ItemEdit, Reject> {
        let insert = if uses > 1 {
            Some(
                self.inventory.catalog().with_item_uses(&item, uses - 1)
                    .ok_or_else(|| refused("item uses"))?,
            )
        } else if let Some(name) = replacement {
            let owner = match reference.container {
                ContainerId::PlayerInventory { player }
                | ContainerId::InventoryContainer { player, .. } => player,
                _ => return Err(refused("laundry item has no owner")),
            };
            self.give_medical_item(owner, name)?.insert
        } else {
            None
        };
        Ok(ItemEdit {
            container: reference.container.clone(),
            remove: Some(reference.id),
            insert,
        })
    }

    fn wash_owned_clothing(
        &mut self,
        actor: i16,
        reference: &ItemRef,
        sink: ObjectRef,
        no_soap: bool,
    ) -> Result<(), Reject> {
        let (mut item, script) = self.laundry_item(reference)?;
        let stains = Stains::read(&item, &script);
        let water = self
            .available_water(actor, sink)
            .filter(|source| source.amount() >= stains.water(&script))
            .ok_or_else(|| refused("not enough reachable wash water"))?;
        let water = self.prepare_water_change(sink, water, stains.water(&script))?;
        let weapon_wash = script.kind == "weapon";
        let soap_stains = if no_soap && !weapon_wash {
            0
        } else {
            stains.bloody_parts
        };
        let mut edits = self.soap_edits(actor, soap_stains, true)?;
        if script.kind == "container" {
            let mut bag = item.bag().ok_or_else(|| refused("invalid washable bag"))?;
            edits.retain(|edit| {
                if matches!(edit.container, ContainerId::InventoryContainer { player, world_item_id }
                    if player == actor && world_item_id == reference.id)
                {
                    if let Some(id) = edit.remove {
                        bag.contents.items.retain(|item| item.id() != id);
                    }
                    if let Some(replacement) = &edit.insert {
                        bag.contents.items.push(replacement.clone());
                    }
                    false
                } else {
                    true
                }
            });
            item = item.with_bag(&bag).ok_or_else(|| refused("could not update bag contents"))?;
        }
        stains.clean_visual(&mut item)?;
        let mut item_update = None;
        if let Some(mut tail) = clothes(&item, &script) {
            tail.wetness = Some(100.0);
            tail.dirtyness = None;
            tail.blood_level = None;
            tail.last_wetness_update = Some(self.world_age as f32);
            item.set_clothing_tail(&tail)
                .ok_or_else(|| refused("clothing payload"))?;
            item_update = item
                .clothing_field_sync(
                    actor,
                    &reference.container,
                    &tail,
                    script.condition_max,
                    script.weight,
                )
                .map(|body| (nec_proto::PacketType::SyncItemFields, body));
        } else if let Some(result) = &script.item_after_cleaning {
            let favorite = item.favorite();
            item = self
                .give_medical_item(actor, result)?
                .insert
                .expect("new washed item");
            if favorite {
                item = item
                    .with_favorite()
                    .ok_or_else(|| refused("washed item favorite"))?;
            }
        } else if weapon_wash {
            let mut weapon = item
                .weapon()
                .ok_or_else(|| refused("missing weapon fields"))?;
            weapon.blood_level = 0.0;
            item = item
                .with_weapon(&weapon)
                .ok_or_else(|| refused("weapon payload"))?;
            item_update = Some((
                nec_proto::PacketType::ReplaceInventoryItemInContainer,
                nec_proto::inventory::replace_item(&reference.container, reference.id, &item),
            ));
        } else if script.kind == "container" {
            item_update = Some((
                nec_proto::PacketType::ReplaceInventoryItemInContainer,
                nec_proto::inventory::replace_item(&reference.container, reference.id, &item),
            ));
        } else {
            return Err(refused("unsupported washable item"));
        }
        edits.push(consumption::edited(reference.clone(), item));
        let mut owned_edits = edits.clone();
        let hands = self.hands_after_edits(actor, &owned_edits);
        let mut writes = Vec::new();
        if let Some(body) = self.bodies.get(&actor) {
            writes.extend(self.profile_write_with_hands(actor, body, hands));
        }
        self.commit_water_change(sink, water, edits, writes)?;
        if weapon_wash || script.kind == "container" {
            owned_edits.retain(|edit| edit.remove != Some(reference.id));
        }
        self.send_medical_edits(actor, owned_edits);
        self.publish_edited_hands(actor, hands);
        if let Some((packet, update)) = item_update {
            self.push(super::Target::Player(actor), packet, update);
        }
        if (weapon_wash || script.kind == "container")
            && (hands.0 == reference.id || hands.1 == reference.id)
        {
            self.send_equip(actor, super::Target::Player(actor));
        }
        self.publish_wash_visuals(actor);
        Ok(())
    }

    fn wash_self(&mut self, actor: i16, sink: ObjectRef) -> Result<(), Reject> {
        let water = self
            .wash_water_source(actor, sink)
            .ok_or_else(|| refused("no reachable wash water"))?;
        let remaining = water.amount();
        // Stock washes a part before checking whether the source has been exhausted.
        let parts = (remaining.ceil() as usize).max(1);
        let (visual, washed, bloody) = self
            .visuals
            .get(&actor)
            .and_then(|visual| nec_proto::lifecycle::wash_human_visual(visual, parts))
            .ok_or_else(|| refused("missing skin visual"))?;
        let water = self.prepare_water_change(sink, water, (washed as f32).min(remaining))?;
        let mut body = self.bodies[&actor].clone();
        let unhappy = &mut body.condition.stats[nec_proto::health::UNHAPPINESS];
        *unhappy = (*unhappy - 2.0 * washed as f32).max(0.0);
        let makeup: Vec<_> = self
            .worn_garments
            .get(&actor)
            .into_iter()
            .flatten()
            .filter(|garment| {
                let key = garment.location.rsplit(':').next().unwrap_or_default();
                matches!(
                    key.to_ascii_lowercase().as_str(),
                    "makeup_fullface" | "makeup_eyes" | "makeup_eyesshadow" | "makeup_lips"
                )
            })
            .map(|garment| garment.item_id)
            .collect();
        let mut edits = self.soap_edits(actor, bloody, false)?;
        edits.extend(makeup.iter().map(|&id| ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: Some(id),
            insert: None,
        }));
        let owned_edits = edits.clone();
        let hands = self.hands_after_edits(actor, &owned_edits);
        let profile = self
            .profile_write_with_visual(actor, &body, hands, Some(&visual))
            .ok_or_else(|| refused("missing self-wash profile"))?;
        self.commit_water_change(sink, water, edits, vec![profile])?;
        self.bodies.insert(actor, body);
        self.visuals.insert(actor, visual);
        if !makeup.is_empty() {
            if let (Some(worn), Some(inventory)) = (
                self.worn_garments.get_mut(&actor),
                self.inventory.player_inventory(actor),
            ) {
                worn.retain(|garment| !makeup.contains(&garment.item_id));
                let saved = super::super::worn_indices(&inventory.items, worn);
                self.garments
                    .insert(actor, self.inventory.garments(actor, &saved));
            }
        }
        self.send_medical_edits(actor, owned_edits);
        self.publish_edited_hands(actor, hands);
        self.publish_wash_visuals(actor);
        self.send_condition(actor);
        Ok(())
    }

    fn publish_laundry_wetness(&mut self, actor: i16, item: i32, wetness: f32) {
        self.push(
            super::Target::Player(actor),
            nec_proto::PacketType::ClothingWetness,
            nec_proto::health::thermal::clothing_wetness(actor, &[(item, wetness)]),
        );
    }
}

fn clothes(item: &ItemRecord, script: &ItemScript) -> Option<ClothingTail> {
    match script.kind.as_str() {
        "clothing" => item.clothing(),
        "alarmclockclothing" => Some(item.alarm_clothing()?.clothing),
        _ => None,
    }
}

fn towel_uses(item: &ItemRecord, script: &ItemScript) -> i32 {
    if script.kind != "drainable"
        || !matches!(
            script.replace_on_deplete.as_deref(),
            Some("Base.BathTowelWet" | "Base.DishClothWet")
        )
    {
        return 0;
    }
    current_uses(item)
}

fn current_uses(item: &ItemRecord) -> i32 {
    item.base_fields()
        .and_then(|base| base.uses)
        .unwrap_or(1)
        .max(0)
}

fn soap_fluid(item: &ItemRecord, script: &ItemScript) -> Option<nec_proto::fluid::FluidContainer> {
    let fluid = consumption::item_fluid(item, script)?;
    let total = fluid.amount();
    let cleaner = fluid
        .ingredients()
        .filter(|(name, _)| *name == Some("CleaningLiquid"))
        .map(|(_, amount)| amount)
        .sum::<f32>();
    (total >= CLEANER_PER_STAIN && cleaner / total >= 0.499).then_some(fluid)
}

struct Stains {
    blood: f32,
    dirt: f32,
    dirtiness: f32,
    bloody_parts: usize,
    covered: Vec<usize>,
}

impl Stains {
    fn read(item: &ItemRecord, script: &ItemScript) -> Self {
        if script.kind == "weapon" {
            let blood = item
                .weapon()
                .map_or(0.0, |weapon| weapon.blood_level.clamp(0.0, 1.0));
            return Self {
                blood,
                dirt: 0.0,
                dirtiness: 0.0,
                bloody_parts: usize::from(blood > 0.0),
                covered: Vec::new(),
            };
        }
        let clothes = clothes(item, script);
        let covered: Vec<_> = script
            .blood_location
            .iter()
            .flat_map(|kind| {
                let covered = coverage(kind).into_iter().map(|part| part as usize);
                covered.chain((kind == "Bag").then_some(17))
            })
            .collect();
        let visual = item.visual();
        let mut blood = 0.0;
        let mut dirt = 0.0;
        let mut bloody_parts = 0;
        if let Some(visual) = &visual {
            for &part in &covered {
                let stain = visual.arrays[0].get(part).copied().unwrap_or(0);
                bloody_parts += usize::from(stain != 0);
                blood += f32::from(stain) / 255.0;
                dirt += f32::from(visual.arrays[1].get(part).copied().unwrap_or(0)) / 255.0;
            }
        }
        Self {
            blood,
            dirt,
            dirtiness: clothes.and_then(|tail| tail.dirtyness).unwrap_or(0.0),
            bloody_parts,
            covered,
        }
    }

    fn water(&self, script: &ItemScript) -> f32 {
        let dirt = if script.kind == "container" { 0.0 } else { self.dirt };
        (4.0 + self.blood * 3.0 + dirt).ceil()
    }

    fn clean_visual(&self, item: &mut ItemRecord) -> Result<(), Reject> {
        let Some(mut visual) = item.visual() else {
            return Ok(());
        };
        if self.blood == 0.0 && self.dirt == 0.0 {
            return Ok(());
        }
        for part in &self.covered {
            for array in &mut visual.arrays[..2] {
                if let Some(value) = array.get_mut(*part) {
                    *value = 0;
                }
            }
        }
        item.set_visual(&visual)
            .ok_or_else(|| refused("garment marks"))?;
        Ok(())
    }
}
