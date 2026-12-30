use super::{craft_skill_level, At, Form, Game, MovedLaundryKind, Object, REMOVED_MAP_OBJECTS};
use nec_game::inventory::{ItemEdit, Reject, DEFAULT_CAPACITY};
use nec_game::item_build::picked_up_moveable;
use nec_game::loot::Rng;
use nec_persist::{Key, StoreWrite};
use nec_proto::inventory::ContainerId;
use nec_proto::item::ItemRecord;
use nec_proto::map_object::{placed_scarecrow_body, CLASS_MANNEQUIN};
use nec_proto::timed_action::{
    arguments, Argument, Arguments, ObjectRef, TimedRequest, DURATION_UNIT_MS,
};
use nec_proto::PacketType;
use super::super::laundry::{Machine, State};
use nec_world::RemovedMapObject;

pub(in crate::game) struct AuthoredRemoval {
    pub(in crate::game) object: RemovedMapObject,
    pub(in crate::game) writes: Vec<StoreWrite>,
    pub(in crate::game) laundry: Vec<(Machine, State)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::game) struct FixturePlacement {
    at: At,
    item_id: i32,
    original_sprite: String,
    direction: String,
    pub(in crate::game) duration: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::game) struct FixturePickup {
    at: At,
    index: i16,
    source: FixturePickupSource,
    sprite: String,
    pub(in crate::game) duration: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FixturePickupSource {
    Placed(i32),
    Authored(usize),
}

fn contains_tool(items: &[ItemRecord], registry: i16) -> bool {
    items.iter().any(|item| {
        item.registry_id() == registry
            || item
                .bag()
                .is_some_and(|bag| contains_tool(&bag.contents.items, registry))
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::game) enum FixtureMove {
    Place(FixturePlacement),
    Pickup(FixturePickup),
    Rotate(FixturePickup, String),
}

impl Game {
    fn moveable_laundry(&self, sprite: i32) -> Option<MovedLaundryKind> {
        MovedLaundryKind::from_kind(self.laundry_kind(sprite)?)
    }

    // Ordinary floor furniture uses the default action time. Stateful
    // appliances, plumbing, wall fixtures and multi-piece grids have
    // separate requirements and must not enter this path.
    fn ordinary_furniture(&self, sprite: i32) -> bool {
        let Some(map) = self.map.as_ref() else { return false };
        let tiles = map.tiles();
        let Some(tile) = tiles.moveable_by_id(sprite) else { return false };
        if tile.grid.is_some() || tile.custom_item().is_some() || tile.emits_light()
            || tiles.class_of(sprite).is_some() || tiles.water_source(sprite).is_some()
            || ["PickUpTool", "PlaceTool", "IsTableTop", "IsHigh", "WallObject", "MoveType"]
                .iter().any(|key| tile.get(key).is_some())
        {
            return false;
        }
        let storage = tile.get("container");
        if let Some(kind) = storage {
            return matches!(kind, "sidetable" | "counter" | "shelves" | "wardrobe" | "dresser" | "bookcase");
        }
        tile.get("IsTable").is_some()
            || ["chairN", "chairE", "chairS", "chairW", "BedType"]
                .iter().any(|key| tile.get(key).is_some())
    }

    pub(super) fn furniture_storage(&self, sprite: i32) -> Option<(String, i32)> {
        let tile = self.map.as_ref()?.tiles().containers_of(sprite)?;
        Some((tile.primary.clone()?, tile.primary_capacity.unwrap_or(DEFAULT_CAPACITY)))
    }

    pub(super) fn furniture_form(&self, sprite: i32) -> Form {
        Form::Furniture { storage: self.furniture_storage(sprite) }
    }

    fn scarecrow_sprite(&self, sprite: i32) -> bool {
        self.map
            .as_ref()
            .and_then(|map| map.tiles().sprite_id("location_shop_mall_01_68"))
            == Some(sprite)
    }

    pub(in crate::game) fn finish_furniture_rotation(
        &mut self,
        actor: i16,
        job: FixturePickup,
        direction: String,
    ) -> Result<(), Reject> {
        self.check_fixture_target(actor, &job, true).map_err(Reject::Unsupported)?;
        let tiles = self.map.as_ref().ok_or(Reject::Unsupported("missing map"))?.tiles();
        if tiles.sprite_id(&job.sprite).and_then(|id| self.wheel_recipe(id)).is_some() {
            return self.rotate_wheel(actor, &job, &direction).map_err(Reject::Unsupported);
        }
        let sprite = tiles.moveable_facing(&job.sprite, &direction)
            .filter(|&id| self.ordinary_furniture(id) || self.pillar_offset(id).is_some())
            .ok_or(Reject::Unsupported("invalid furniture facing"))?;
        let name = tiles.name_of(sprite).ok_or(Reject::Unsupported("missing sprite"))?.0;
        let mut rows = self.objects_on_site(job.at);
        let mut replacement = Object {
            id: self.next_object_id().ok_or(Reject::Unsupported("missing furniture id"))?,
            name, sprite, health: 100, max_health: 100, form: self.furniture_form(sprite),
        };
        match job.source {
            FixturePickupSource::Placed(id) => {
                let (local, old) = self.dynamic_object(job.at, i32::from(job.index))
                    .filter(|(_, row)| row.id == id && matches!(row.form, Form::Furniture { .. } | Form::Pillar(_)))
                    .ok_or(Reject::Unsupported("furniture has moved"))?;
                if let Form::Pillar(mut light) = old.form {
                    light.offset = self.pillar_offset(sprite).ok_or(Reject::Unsupported("invalid pillar rotation"))?;
                    replacement.form = Form::Pillar(light);
                    replacement.name = old.name.clone();
                }
                replacement.id = id;
                replacement.health = old.health;
                replacement.max_health = old.max_health;
                rows[local] = replacement.clone();
                self.commit_topology(job.at, rows, &[], Vec::new()).map_err(Reject::Unsupported)?;
            }
            FixturePickupSource::Authored(index) => {
                self.commit_authored_object_removal(job.at, job.index, index, &[], vec![], Some(replacement.clone()))?;
            }
        }
        self.tell_topology_removed(job.at, job.index as usize);
        let site = self.site(job.at).ok_or(Reject::Unsupported("missing rotation square"))?;
        let slot = self.object_rows(job.at).iter().position(|row| row.id == replacement.id)
            .ok_or(Reject::Unsupported("missing rotated object"))?;
        self.tell_topology_added(job.at, site.dynamic_index(slot), &replacement);
        Ok(())
    }

    pub(in crate::game) fn prepare_fixture_move(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Result<FixtureMove, &'static str> {
        let args = arguments(&request.arguments).map_err(|_| "invalid moveable request")?;
        if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
        {
            return Err("wrong moveable actor");
        }
        match Argument::named(&args, "mode") {
            Some(Argument::Text(mode)) if mode == "place" => self
                .prepare_fixture_placement(actor, &args)
                .map(FixtureMove::Place),
            Some(Argument::Text(mode)) if mode == "pickup" => self
                .prepare_fixture_pickup(actor, &args)
                .map(FixtureMove::Pickup),
            Some(Argument::Text(mode)) if mode == "rotate" => {
                let Some(Argument::Text(direction)) = Argument::named(&args, "direction") else {
                    return Err("missing furniture facing");
                };
                let job = self.prepare_fixture_pickup(actor, &args)?;
                let tiles = self.map.as_ref().ok_or("missing map")?.tiles();
                if tiles.sprite_id(&job.sprite).and_then(|id| self.wheel_recipe(id)).is_some() {
                    self.wheel_rotation(actor, &job, direction)?;
                    return Ok(FixtureMove::Rotate(job, direction.clone()));
                }
                if !tiles.sprite_id(&job.sprite).is_some_and(|id| self.ordinary_furniture(id) || self.pillar_offset(id).is_some())
                    || !tiles.moveable_facing(&job.sprite, direction).is_some_and(|id| self.ordinary_furniture(id) || self.pillar_offset(id).is_some())
                {
                    return Err("invalid furniture rotation");
                }
                Ok(FixtureMove::Rotate(job, direction.clone()))
            }
            _ => Err("unsupported moveable action"),
        }
    }

    // ForceSingleItem grids return the anchor even when the child was clicked.
    // Use the recipe's footprint instead of the first matching facing sprite
    // (the south-facing child has a lower sprite number than its anchor).
    fn wheel_recipe(&self, sprite: i32) -> Option<&super::BuildRecipe> {
        let tiles = self.map.as_ref()?.tiles();
        let tile = tiles.moveable_by_id(sprite)?;
        tile.get("ForceSingleItem")?;
        let recipe = self.topology.recipes.get("Pottery_Wheel")?;
        recipe.footprint.values().any(|face| face.iter()
            .any(|part| tiles.sprite_id(&part.sprite) == Some(sprite))).then_some(recipe)
    }

    fn wheel_anchor(&self, recipe: &super::BuildRecipe, direction: &str) -> Result<i32, &'static str> {
        let tiles = self.map.as_ref().ok_or("missing wheel tiles")?.tiles();
        recipe.footprint.keys().find_map(|name| {
            let tile = tiles.moveable_by_name(name)?;
            (tile.get("Facing") == Some(direction)).then(|| tiles.sprite_id(name))?
        }).ok_or("unsupported wheel facing")
    }

    fn wheel_rotation(&self, actor: i16, job: &FixturePickup, direction: &str)
        -> Result<(super::BenchFootprint, Vec<(At, i32, usize)>), &'static str>
    {
        let (_, row) = self.dynamic_object(job.at, i32::from(job.index)).ok_or("missing wheel")?;
        let Form::CraftBench { footprint: Some(group), .. } = &row.form else {
            return Err("missing wheel footprint");
        };
        let recipe = self.wheel_recipe(row.sprite).ok_or("missing wheel recipe")?;
        let sprite = self.wheel_anchor(recipe, direction)?;
        let face = self.checked_replacement_footprint(actor, group.origin, sprite, recipe, Some(group.master_id))?;
        Ok((group.clone(), face))
    }

    fn rotate_wheel(&mut self, actor: i16, job: &FixturePickup, direction: &str)
        -> Result<(), &'static str>
    {
        let (group, face) = self.wheel_rotation(actor, job, direction)?;
        let [_, (other, _, _)] = face.as_slice() else { return Err("invalid rotated footprint") };
        let tiles = self.map.as_ref().ok_or("missing wheel tiles")?.tiles();
        let mut removes = Vec::new();
        let mut adds = Vec::new();
        let mut squares = Vec::new();
        for (old, &(at, sprite, index)) in [group.origin, group.other].into_iter().zip(&face) {
            let mut rows = self.objects_on_site(old);
            let local = rows.iter().position(|row| matches!(&row.form,
                Form::CraftBench { footprint: Some(tile), .. } if tile.master_id == group.master_id))
                .ok_or("missing wheel part")?;
            let mut part = rows.remove(local);
            let Form::CraftBench { footprint: Some(tile), thumpable, blocks_placement,
                can_pass_through, .. } = &mut part.form else { return Err("invalid wheel part") };
            tile.other = *other;
            tile.previous_move = group.moved;
            tile.moved = true;
            tile.rotated = true;
            tile.materials.clear();
            *thumpable = !tile.master;
            (*blocks_placement, *can_pass_through) = tiles.construction_collision(sprite);
            part.sprite = sprite;
            removes.push((old, self.site(old).ok_or("missing wheel square")?.dynamic_index(local)));
            if old != at {
                squares.push((old, rows));
                rows = Vec::new();
            }
            adds.push((at, index, part.clone()));
            rows.push(part);
            squares.push((at, rows));
        }
        self.commit_topologies(squares, &[], Vec::new())?;
        for (at, index) in removes {
            self.tell_topology_removed(at, index);
            for (owner, reply) in self.transactions.object_removed(at, index) {
                self.push(super::super::Target::Player(owner as i16), PacketType::ItemTransaction, reply.encode());
            }
        }
        for (at, index, part) in adds {
            self.tell_topology_added(at, index, &part);
        }
        Ok(())
    }

    fn place_wheel(&mut self, actor: i16, job: &FixturePlacement, sprite: i32)
        -> Result<(), &'static str>
    {
        let item = self.own_inventory_item(actor, &ContainerId::PlayerInventory { player: actor }, job.item_id)
            .ok_or("missing wheel")?;
        let data = item.mod_data().unwrap_or_default();
        let recipe = self.wheel_recipe(sprite).ok_or("missing wheel recipe")?;
        let face = self.checked_footprint(actor, job.at, sprite, recipe)?;
        let [_, (other, _, _)] = face.as_slice() else { return Err("invalid wheel footprint") };
        let bench = recipe.bench.as_ref().ok_or("missing wheel definition")?;
        let max = recipe.health.max(1);
        let hp = data.get_num("health").map_or(max, |v| (v as i32).clamp(1, max));
        let master_id = self.next_object_id().ok_or("object IDs exhausted")?;
        let tiles = self.map.as_ref().ok_or("missing wheel tiles")?.tiles();
        let mut rows = Vec::new();
        for &(at, part, index) in &face {
            let master = at == job.at;
            let (blocks_placement, can_pass_through) = tiles.construction_collision(part);
            let row = Object {
                id: master_id.checked_add(i32::from(!master)).ok_or("object IDs exhausted")?,
                name: recipe.name.clone(), sprite: part,
                health: if master { hp } else { 400 }, max_health: if master { max } else { 400 },
                form: Form::CraftBench {
                    north: false, skin: bench.skin.clone(), style: bench.style.clone(),
                    recipe_query: bench.recipe_query.clone(), thumpable: !master,
                    footprint: Some(super::BenchFootprint {
                        moved: true, materials: Default::default(), rotated: false, previous_move: false,
                        master, master_id, origin: job.at, other: *other, extensions: Vec::new(),
                    }),
                    blocks_placement, can_pass_through,
                },
            };
            rows.push((at, index, row));
        }
        let edits = vec![ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: Some(job.item_id), insert: None,
        }];
        self.commit_topologies(rows.iter().map(|(at, _, row)| (*at, vec![row.clone()])).collect(),
            &edits, Vec::new())?;
        for (at, index, row) in rows {
            self.tell_topology_added(at, index, &row);
        }
        self.publish_item_edits(actor, edits);
        Ok(())
    }

    fn prepare_fixture_placement(
        &mut self,
        actor: i16,
        args: &Arguments,
    ) -> Result<FixturePlacement, &'static str> {
        let Some(Argument::Square(x, y, z)) = Argument::named(args, "square") else {
            return Err("missing moveable destination");
        };
        let Some(Argument::Text(original_sprite)) = Argument::named(args, "origSpriteName") else {
            return Err("missing original moveable sprite");
        };
        let direction = match Argument::named(args, "direction") {
            Some(Argument::Text(d)) => d.as_str(),
            // The native cursor sends an explicit null for non-directional storage.
            Some(Argument::Null) if self.map.as_ref().is_some_and(|map| {
                map.tiles().moveable_by_name(original_sprite).is_some_and(|tile|
                    tile.get("Facing").is_none() && tile.get("container").is_some())
            }) => "W",
            _ => return Err("missing moveable facing"),
        };
        let Some(Argument::Item(ContainerId::PlayerInventory { player }, item_id)) =
            Argument::named(args, "item")
        else {
            return Err("moveable must be in the main inventory");
        };
        if !self.wire_player_is(actor, *player)
            || !matches!(direction, "N" | "W" | "S" | "E")
        {
            return Err("invalid moveable owner or facing");
        }
        let mut job = FixturePlacement {
            at: (*x, *y, i32::from(*z)),
            item_id: *item_id,
            original_sprite: original_sprite.clone(),
            direction: direction.to_owned(),
            duration: 0,
        };
        let (_, _, _, _, duration) = self.fixture_placement_at(actor, &job)?;
        job.duration = duration;
        Ok(job)
    }

    fn fixture_placement_at(
        &mut self,
        actor: i16,
        job: &FixturePlacement,
    ) -> Result<(i32, i16, f32, i16, i64), &'static str> {
        let items = self.check_moveable_cursor_access(actor, job.at)?;
        let hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let item = items
            .iter()
            .find(|item| item.id() == job.item_id && item.id() != hands.0 && item.id() != hands.1)
            .ok_or("movable fixture is missing")?;
        if !self
            .inventory
            .catalog()
            .info(item.registry_id())
            .is_some_and(|info| info.script.kind == "moveable")
            || !item
                .moveable()
                .is_some_and(|tail| tail.world_sprite == job.original_sprite)
        {
            return Err("item does not match fixture sprite");
        }
        let site = self.site(job.at).ok_or("placement square is missing")?;
        let tiles = self.map.as_ref().ok_or("world is unavailable")?.tiles();
        if let Some(recipe) = tiles.sprite_id(&job.original_sprite).and_then(|id| self.wheel_recipe(id)) {
            if !recipe.footprint.contains_key(&job.original_sprite) {
                return Err("wheel item must carry the anchor sprite");
            }
            let anchor = self.wheel_anchor(recipe, &job.direction)?;
            self.checked_footprint(actor, job.at, anchor, recipe)?;
            let weight = tiles.moveable_by_id(anchor).and_then(|t| t.pick_up_weight())
                .ok_or("missing wheel weight")?;
            return Ok((anchor, 0, weight, item.registry_id(), 100 * DURATION_UNIT_MS));
        }
        let chosen = tiles
            .moveable_facing(&job.original_sprite, &job.direction)
            .or_else(|| tiles.sprite_id(&job.original_sprite))
            .ok_or("unknown fixture sprite")?;
        let picked_tile = tiles
            .moveable_by_id(chosen)
            .ok_or("missing fixture tile properties")?;
        let weight = picked_tile
            .pick_up_weight()
            .ok_or("fixture weight is unavailable")?;
        let built_storage = self.restore_storage(item, chosen, 0).is_some();
        let duration = self.fixture_move_duration(actor, &items, chosen, weight, built_storage)?;
        let props = |sprite| tiles.moveable_by_id(sprite);
        let rows = self.object_rows(job.at);
        let sprites = site
            .sprites
            .iter()
            .copied()
            .chain(rows.iter().map(|row| row.sprite));
        if self.ordinary_furniture(chosen)
            || built_storage
            || self.pillar_offset(chosen).is_some()
            || self.scarecrow_sprite(chosen)
        {
            if self.vehicle_intersects_square(job.at)
                || rows.iter().any(|row| self.scarecrow_sprite(row.sprite))
                || !site.sprites.iter().any(|&sprite| tiles.is_floor(sprite))
                || sprites.clone().any(|sprite| {
                    tiles.construction_collision(sprite).0
                        || matches!(tiles.class_of(sprite), Some(nec_world::tiles::ObjectClass::Tree(_)))
                })
            {
                return Err("furniture requires a clear floor tile");
            }
            return Ok((chosen, 0, weight, item.registry_id(), duration));
        }
        if self.moveable_laundry(chosen).is_some() {
            if picked_tile.get("PlaceTool") != Some("Electrician")
                || !site.sprites.iter().any(|&sprite| tiles.is_floor(sprite))
                || sprites
                    .clone()
                    .any(|sprite| tiles.construction_collision(sprite).0)
                || sprites.clone().any(|sprite| {
                    matches!(
                        tiles.class_of(sprite),
                        Some(nec_world::tiles::ObjectClass::Tree(_))
                    )
                })
            {
                return Err("laundry appliance requires a clear floor tile");
            }
            return Ok((chosen, 0, weight, item.registry_id(), duration));
        }
        if !site.sprites.iter().any(|&sprite| tiles.is_floor(sprite))
            || sprites
                .clone()
                .any(|sprite| props(sprite).is_some_and(|tile| tile.get("IsTableTop").is_some()))
        {
            return Err("fixture requires a clear counter");
        }
        let (surface, parent) = sprites
            .rev()
            .filter_map(props)
            .find_map(|tile| {
                tile.get("IsTable")?;
                Some((tile.get("Surface")?.parse::<i16>().ok()?, tile))
            })
            .filter(|(height, _)| (0..=64).contains(height))
            .ok_or("fixture requires a usable counter")?;
        let sprite = parent
            .get("Facing")
            .and_then(|facing| tiles.moveable_facing(&job.original_sprite, facing))
            .unwrap_or(chosen);
        let tile = props(sprite).ok_or("missing placed fixture properties")?;
        if tile.get("IsTableTop").is_none()
            || picked_tile.get("PlaceTool") != Some("Wrench")
            || !tiles
                .water_source(sprite)
                .is_some_and(|water| water.piped && !water.infinite && water.footprint.is_none())
        {
            return Err("moveable is not a supported piped countertop fixture");
        }
        let offset = tile
            .get("IsSurfaceOffset")
            .and_then(|_| tile.get("Surface"))
            .and_then(|height| height.parse::<i16>().ok())
            .unwrap_or(0);
        Ok((
            sprite,
            surface
                .checked_sub(offset)
                .ok_or("fixture render offset is invalid")?,
            weight,
            item.registry_id(),
            duration,
        ))
    }

    pub(in crate::game) fn check_fixture_move_access(
        &mut self,
        actor: i16,
        at: At,
    ) -> Result<Vec<ItemRecord>, &'static str> {
        self.check_fixture_reach(actor, at, 1)
    }

    // Only the moveable cursor skips adjacency. Other actions sharing the
    // fixture inventory lookup (trees, grass, refrigeration) stay local.
    pub(super) fn check_moveable_cursor_access(
        &mut self,
        actor: i16,
        at: At,
    ) -> Result<Vec<ItemRecord>, &'static str> {
        let reach = self.moveable_cursor_reach(actor);
        self.check_fixture_reach(actor, at, reach)
    }

    pub(super) fn moveable_cursor_reach(&self, actor: i16) -> u32 {
        if self.player_movables_cheat(actor) {
            u32::from(self.player_relevant_range(actor)) * 8
        } else {
            1
        }
    }

    pub(in crate::game) fn within_fixture_reach(&self, actor: i16, (x, y, z): At, reach: u32) -> bool {
        self.positions.get(&actor).is_some_and(|&(px, py, pz)| {
            pz.floor() as i32 == z
                && (px.floor() as i32).abs_diff(x) <= reach
                && (py.floor() as i32).abs_diff(y) <= reach
        })
    }

    fn check_fixture_reach(
        &mut self,
        actor: i16,
        (x, y, z): At,
        reach: u32,
    ) -> Result<Vec<ItemRecord>, &'static str> {
        if self.dead.contains(&actor)
            || !self.within_fixture_reach(actor, (x, y, z), reach)
            || !self.services.house_container_allowed(
                actor,
                &ContainerId::Floor {
                    x,
                    y,
                    z: z as i8,
                    squares: vec![],
                },
            )
        {
            return Err("moveable square is out of reach");
        }
        self.inventory
            .items_in(&ContainerId::PlayerInventory { player: actor })
            .map_err(|_| "inventory is unavailable")
    }

    fn fixture_move_duration(
        &self,
        actor: i16,
        items: &[ItemRecord],
        sprite: i32,
        raw_weight: f32,
        built_storage: bool,
    ) -> Result<i64, &'static str> {
        if self.player_movables_cheat(actor) {
            return Ok(DURATION_UNIT_MS);
        }
        if built_storage || self.ordinary_furniture(sprite)
            || self.wheel_recipe(sprite).is_some()
            || self.pillar_offset(sprite).is_some()
            || self.scarecrow_sprite(sprite)
        {
            return Ok(100 * DURATION_UNIT_MS);
        }
        let mut ticks = 100.0 + 2.0 * raw_weight;
        let catalog = self.inventory.catalog();
        if self.moveable_laundry(sprite).is_some() {
            let level = self
                .bodies
                .get(&actor)
                .map_or(0, |body| craft_skill_level(&body.condition, "Electricity"));
            let required = self
                .map
                .as_ref()
                .and_then(|map| map.tiles().moveable_by_id(sprite))
                .and_then(|tile| tile.get("PickUpLevel"))
                .and_then(|level| level.parse().ok())
                .unwrap_or(0);
            if level < required
                || !catalog
                    .lookup("Base.Screwdriver")
                    .is_some_and(|id| contains_tool(items, id))
            {
                return Err("laundry appliance requires Electricity skill and a screwdriver");
            }
            ticks *= 1.0 - f32::from(level) * 0.05;
        } else {
            let hands = self.hands.get(&actor).copied().unwrap_or((-1, -1));
            let usable_wrench = items
                .iter()
                .filter(|item| item.id() == hands.0 || item.id() == hands.1)
                .filter(|item| item.condition() != Some(0))
                .filter_map(|item| catalog.info(item.registry_id()))
                .any(|info| matches!(info.full_type.as_str(), "Base.Wrench" | "Base.PipeWrench"));
            if !usable_wrench {
                return Err("equip a wrench before moving the fixture");
            }
        }
        Ok((ticks * DURATION_UNIT_MS as f32) as i64)
    }

    pub(in crate::game) fn finish_fixture_placement(
        &mut self,
        actor: i16,
        job: FixturePlacement,
    ) -> Result<(), Reject> {
        let (sprite, render_y_offset, _, item_registry, _) = self
            .fixture_placement_at(actor, &job)
            .map_err(Reject::Unsupported)?;
        if self.wheel_recipe(sprite).is_some() {
            return self.place_wheel(actor, &job, sprite).map_err(Reject::Unsupported);
        }
        let mut rows = self.objects_on_site(job.at);
        let index = self
            .site(job.at)
            .ok_or(Reject::Unsupported("placement square is missing"))?
            .dynamic_index(rows.len());
        let id = self
            .next_object_id()
            .ok_or(Reject::Unsupported("object ID is unavailable"))?;
        let (mut health, mut max_health) = (100, 100);
        let form = if self.pillar_offset(sprite).is_some() {
            let item = self.own_inventory_item(actor, &ContainerId::PlayerInventory { player: actor }, job.item_id)
                .ok_or(Reject::Unsupported("missing pillar item"))?;
            let (light, hp, max) = self.unpack_pillar(&item, sprite)
                .ok_or(Reject::Unsupported("invalid pillar metadata"))?;
            health = hp;
            max_health = max;
            Form::Pillar(light)
        } else if self.scarecrow_sprite(sprite) {
            let item = self
                .own_inventory_item(
                    actor,
                    &ContainerId::PlayerInventory { player: actor },
                    job.item_id,
                )
                .ok_or(Reject::Unsupported("missing scarecrow"))?;
            let maximum = self
                .inventory
                .catalog()
                .info(item_registry)
                .ok_or(Reject::Unsupported("missing scarecrow script"))?
                .script
                .condition_max;
            let condition = item.condition().unwrap_or(maximum);
            health = i32::from(condition);
            max_health = i32::from(maximum);
            Form::Fixture {
                class: CLASS_MANNEQUIN,
                special: true,
                header: 64,
                body: placed_scarecrow_body(condition, maximum),
            }
        } else if self.ordinary_furniture(sprite) {
            self.furniture_form(sprite)
        } else if let Some(kind) = self.moveable_laundry(sprite) {
            let capacity = self
                .map
                .as_ref()
                .and_then(|map| map.tiles().containers_of(sprite))
                .and_then(|tile| tile.primary_capacity)
                .unwrap_or(DEFAULT_CAPACITY);
            Form::MovedLaundry {
                kind,
                capacity,
                connected: false,
                item_registry,
            }
        } else {
            Form::MovedPipedFixture {
                connected: false,
                render_y_offset,
                item_registry: Some(item_registry),
            }
        };
        let name = match form {
            Form::Pillar(_) => "WoodLampPillar".into(),
            Form::MovedLaundry { .. }
            | Form::Furniture { .. }
            | Form::Fixture {
                class: CLASS_MANNEQUIN,
                ..
            } => job.original_sprite,
            _ => "Piped fixture".into(),
        };
        let object = Object {
            id,
            name,
            sprite,
            health,
            max_health,
            form,
        };
        let object = self.own_inventory_item(
            actor, &ContainerId::PlayerInventory { player: actor }, job.item_id,
        ).and_then(|item| self.restore_storage(&item, sprite, id)).unwrap_or(object);
        let consumed = ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: Some(job.item_id),
            insert: None,
        };
        rows.push(object.clone());
        self.commit_topology(job.at, rows, std::slice::from_ref(&consumed), Vec::new())
            .map_err(Reject::Unsupported)?;
        self.publish_item_edits(actor, vec![consumed]);
        self.tell_topology_added(job.at, index, &object);
        self.sync_carry_change(actor);
        Ok(())
    }

    fn prepare_fixture_pickup(
        &mut self,
        actor: i16,
        args: &Arguments,
    ) -> Result<FixturePickup, &'static str> {
        let Some(Argument::Object(ObjectRef { x, y, z, index })) = Argument::named(args, "object")
        else {
            return Err("fixture pickup target is missing");
        };
        let Some(Argument::Text(sprite)) = Argument::named(args, "origSpriteName") else {
            return Err("fixture pickup sprite is missing");
        };
        if !matches!(Argument::named(args, "square"), Some(Argument::Square(sx, sy, sz)) if (x,y,z)==(sx,sy,sz))
        {
            return Err("fixture pickup square does not match the target");
        }
        let at = (*x, *y, i32::from(*z));
        let site = self.site(at).ok_or("fixture square is missing")?;
        let live = usize::try_from(*index).map_err(|_| "invalid fixture index")?;
        let source = if live < site.sprites.len() - site.generated_nature {
            FixturePickupSource::Authored(site.legacy_object_index(live))
        } else {
            let (_, row) = self
                .dynamic_object(at, i32::from(*index))
                .ok_or("fixture pickup target is missing")?;
            FixturePickupSource::Placed(row.id)
        };
        let mut job = FixturePickup {
            at,
            index: *index,
            source,
            sprite: sprite.clone(),
            duration: 0,
        };
        let rotating = matches!(Argument::named(args, "mode"), Some(Argument::Text(mode)) if mode == "rotate");
        let (_, _, duration) = self.check_fixture_target(actor, &job, rotating)?;
        job.duration = duration;
        Ok(job)
    }

    fn check_fixture_target(
        &mut self,
        actor: i16,
        job: &FixturePickup,
        rotating: bool,
    ) -> Result<(i16, bool, i64), &'static str> {
        let items = self.check_moveable_cursor_access(actor, job.at)?;
        let map = self.map.as_ref().ok_or("world is unavailable")?;
        let tiles = map.tiles();
        let mut built_storage = false;
        let (sprite, item_registry) = match job.source {
            FixturePickupSource::Placed(durable) => {
                let (_, row) = self
                    .dynamic_object(job.at, i32::from(job.index))
                    .filter(|(_, row)| row.id == durable)
                    .ok_or("fixture has moved or disappeared")?;
                let item_registry = match row.form {
                    Form::CraftBench { footprint: Some(ref group), .. }
                        if self.wheel_recipe(row.sprite).is_some() => {
                            for at in [group.origin, group.other] {
                                if !self.house_construction_allowed(actor, at.0, at.1)
                                    || !self.object_rows(at).iter().any(|part| {
                                        matches!(&part.form, Form::CraftBench { footprint: Some(other), .. }
                                            if other.master_id == group.master_id && other.origin == group.origin
                                            && other.other == group.other && other.master == (at == group.origin))
                                    })
                                {
                                    return Err("wheel footprint is incomplete or protected");
                                }
                            }
                            None
                        }
                    Form::Furniture { .. } | Form::Pillar(_) => None,
                    Form::Thumpable { .. } if self.movable_storage(row, row.sprite) => {
                        built_storage = true;
                        None
                    }
                    Form::Fixture {
                        class: CLASS_MANNEQUIN,
                        ..
                    } if self.scarecrow_sprite(row.sprite) && !rotating => None,
                    Form::MovedPipedFixture { item_registry, .. } => item_registry,
                    Form::MovedLaundry { item_registry, .. } => Some(item_registry),
                    _ => return Err("target is not a supported moved fixture"),
                };
                (row.sprite, item_registry)
            }
            FixturePickupSource::Authored(authored) => {
                let site = map
                    .square(job.at.0, job.at.1, job.at.2)
                    .ok_or("fixture square is missing")?;
                let index = job.index as usize;
                let sprite = site
                    .sprites
                    .get(index)
                    .copied()
                    .filter(|_| {
                        site.live_object_index(authored) == Some(index)
                            && self.fires.burnt_sprite(job.at, index).is_none()
                    })
                    .ok_or("fixture has moved or disappeared")?;
                if !self.ordinary_furniture(sprite) && self.moveable_laundry(sprite).is_none()
                    && (tiles.containers_of(sprite).is_some()
                        || !tiles.water_source(sprite).is_some_and(|water| {
                            water.piped && !water.infinite && water.footprint.is_none()
                        })
                        || !tiles.moveable_by_id(sprite).is_some_and(|tile| {
                            tile.get("IsTableTop").is_some()
                                && tile.get("PlaceTool") == Some("Wrench")
                        }))
                {
                    return Err("target is not a supported piped countertop fixture");
                }
                (sprite, None)
            }
        };
        if tiles.sprite_id(&job.sprite) != Some(sprite) {
            return Err("fixture pickup sprite does not match the target");
        }
        let tile = tiles
            .moveable_by_id(sprite)
            .ok_or("fixture tile is not movable")?;
        let laundry = self.moveable_laundry(sprite).is_some();
        if laundry && tile.get("PickUpTool") != Some("Electrician") {
            return Err("target is not a movable laundry appliance");
        }
        let furniture = built_storage || self.ordinary_furniture(sprite) || self.wheel_recipe(sprite).is_some();
        if furniture && tile.get("IsTable").is_some() {
            let at = job.at;
            let site = map.square(at.0, at.1, at.2).ok_or("missing furniture square")?;
            if site.sprites.iter().copied().chain(self.object_rows(at).iter().map(|row| row.sprite))
                .any(|id| tiles.moveable_by_id(id).is_some_and(|tile| tile.get("IsTableTop").is_some()))
            {
                return Err("remove the tabletop object first");
            }
        }
        if !laundry
            && !furniture
            && !self.scarecrow_sprite(sprite)
            && self.pillar_offset(sprite).is_none()
            && (tile.get("PickUpTool") != Some("Wrench")
                || tile.get("Material") != Some("Plumbing"))
        {
            return Err("fixture pickup requires wrench-based plumbing");
        }
        let registry = item_registry
            .or_else(|| {
                self.inventory
                    .catalog()
                    .lookup(tile.custom_item().unwrap_or("Base.Moveable"))
            })
            .filter(|&id| {
                self.inventory
                    .catalog()
                    .info(id)
                    .is_some_and(|info| info.script.kind == "moveable")
            })
            .ok_or("fixture has no registered moveable item")?;
        let weight = tile
            .pick_up_weight()
            .ok_or("fixture weight is unavailable")?;
        let can_break = tile.get("CanBreak").is_some() && !self.player_movables_cheat(actor);
        let duration = self.fixture_move_duration(actor, &items, sprite, weight, built_storage)?;
        if laundry || (furniture && tiles.containers_of(sprite).is_some()) {
            let (x, y, z) = job.at;
            let empty = match job.source {
                FixturePickupSource::Placed(id) => self
                    .inventory
                    .built_contents(id)
                    .is_some_and(|container| container.items.is_empty()),
                FixturePickupSource::Authored(_) => self
                    .inventory
                    .object_containers(x, y, z, job.index)
                    .is_ok_and(|containers| {
                        containers
                            .iter()
                            .all(|container| container.explored && container.items.is_empty())
                    }),
            };
            if !empty && !(built_storage && !rotating && self.player_movables_cheat(actor)) {
                return Err("open and empty the container first");
            }
        }
        if rotating && self.player_seating.iter().any(|(id, state)| {
            matches!(state, super::super::PlayerSeating::Furniture(_))
                && self.positions.get(id).is_some_and(|&(x,y,z)| {
                    (x.floor() as i32, y.floor() as i32, z.floor() as i32) == job.at
                })
        }) {
            return Err("furniture is occupied");
        }
        if !rotating && (laundry || furniture) && !self.player_movables_cheat(actor) {
            let capacity = self
                .inventory
                .player_inventory(actor)
                .ok_or("inventory is unavailable")?
                .capacity;
            let (_, _, carried) = self
                .player_carry_sample(actor)
                .ok_or("player is unavailable")?;
            if carried + weight / 10.0 > capacity as f32 {
                return Err("not enough inventory capacity for the moveable");
            }
        }
        Ok((registry, can_break, duration))
    }

    pub(in crate::game) fn finish_fixture_pickup(
        &mut self,
        actor: i16,
        job: FixturePickup,
    ) -> Result<(), Reject> {
        let identity = match job.source {
            FixturePickupSource::Placed(id) => id as u64,
            FixturePickupSource::Authored(index) => {
                (job.at.0 as u64).rotate_left(16) ^ job.at.1 as u64 ^ index as u64
            }
        };
        let mut rng = Rng::new(self.now_ms() ^ identity.rotate_left(32) ^ actor as u64);
        self.commit_fixture_pickup(actor, job, &mut rng)
    }

    fn commit_fixture_pickup(
        &mut self,
        actor: i16,
        job: FixturePickup,
        rng: &mut Rng,
    ) -> Result<(), Reject> {
        let (registry, can_break, _) = self
            .check_fixture_target(actor, &job, false)
            .map_err(Reject::Unsupported)?;
        if let Some((_, Object { form: Form::CraftBench { footprint: Some(group), .. }, .. })) =
            self.dynamic_object(job.at, i32::from(job.index))
        {
            let group = group.clone();
            let id = self.inventory.allocate_container_id();
            let master = self.object_rows(group.origin).iter().find(|row| row.id == group.master_id)
                .ok_or(Reject::Unsupported("missing wheel anchor"))?;
            let tiles = self.map.as_ref().ok_or(Reject::Unsupported("missing map"))?.tiles();
            let (name, _) = tiles.name_of(master.sprite).ok_or(Reject::Unsupported("missing anchor sprite"))?;
            let tile = tiles.moveable_by_id(master.sprite).ok_or(Reject::Unsupported("missing anchor tile"))?;
            let item = picked_up_moveable(registry, id, &name, tile)
                .ok_or(Reject::Unsupported("invalid wheel item"))?;
            let mut data = item.mod_data().unwrap_or_default();
            master.save_bench_parameters(&mut data);
            let item = item.with_mod_data(&data).ok_or(Reject::Unsupported("invalid wheel data"))?;
            let edits = vec![ItemEdit {
                container: ContainerId::PlayerInventory { player: actor },
                remove: None, insert: Some(item),
            }];
            self.take_bench_footprint(&group, Default::default(), edits.clone(), Vec::new()).map_err(Reject::Unsupported)?;
            self.publish_item_edits(actor, edits);
            return Ok(());
        }
        let mut drops = Vec::new();
        let mut edits = Vec::new();
        if let Some((_, row)) = self.dynamic_object(job.at, i32::from(job.index))
            .filter(|(_, row)| self.movable_storage(row, row.sprite))
        {
            // Stock silently loses contents on privileged pickup. Use the same
            // atomic floor transfer as demolition, including unchanged item IDs.
            drops = self.topology_contents(&row.clone()).map_err(Reject::Unsupported)?;
            if !drops.is_empty() && !self.player_movables_cheat(actor) {
                return Err(Reject::Unsupported("empty the container first"));
            }
        }
        if can_break && rng.below(100) < 25 {
            for _ in 0..rng.below(4) {
                if rng.below(101) < 10 {
                    if let Some(screws) = self.inventory.catalog().lookup("Base.Screws") {
                        let id = self.inventory.allocate_container_id();
                        if let Some(item) = self.inventory.build_item(screws, id) {
                            drops.push(item);
                        }
                    }
                }
            }
        } else {
            let id = self.inventory.allocate_container_id();
            let tile = self
                .map
                .as_ref()
                .and_then(|map| map.tiles().moveable_by_name(&job.sprite))
                .ok_or(Reject::Unsupported("fixture tile is not movable"))?;
            let item = picked_up_moveable(registry, id, &job.sprite, tile)
                .ok_or(Reject::Unsupported("invalid moveable metadata"))?;
            let item = match self.dynamic_object(job.at, i32::from(job.index)) {
                Some((_, row)) if self.movable_storage(row, row.sprite) => {
                    item.with_mod_data(&row.storage_mod_data(None))
                        .ok_or(Reject::Unsupported("cannot pack storage"))?
                }
                Some((
                    _,
                    Object {
                        form:
                            Form::Fixture {
                                class: CLASS_MANNEQUIN,
                                ..
                            },
                        health,
                        max_health,
                        ..
                    },
                )) => {
                    let mut item = item;
                    if health != max_health {
                        item.set_condition((*health).clamp(0, 255) as u8)
                            .ok_or(Reject::Unsupported("invalid scarecrow condition"))?;
                    }
                    item
                }
                Some((
                    _,
                    row @ Object {
                        form: Form::Pillar(light),
                        ..
                    },
                )) => {
                    let fuel = self
                        .inventory
                        .catalog()
                        .info(light.fuel)
                        .ok_or(Reject::Unsupported("missing light fuel"))?;
                    light.pack(row, &item, &fuel.full_type)
                        .ok_or(Reject::Unsupported("cannot pack light"))?
                }
                _ => item,
            };
            edits.push(ItemEdit {
                container: ContainerId::PlayerInventory { player: actor },
                remove: None,
                insert: Some(item),
            });
        }
        let first_drop = match job.source {
            FixturePickupSource::Placed(_) => {
                let mut rows = self.objects_on_site(job.at);
                let (local, _) = self
                    .dynamic_object(job.at, i32::from(job.index))
                    .ok_or(Reject::Unsupported("fixture has moved or disappeared"))?;
                rows.remove(local);
                self.commit_topology_with_drops(job.at, rows, &drops, edits.clone(), Vec::new())
                    .map_err(Reject::Unsupported)?
            }
            FixturePickupSource::Authored(authored) => {
                self.commit_authored_object_removal(job.at, job.index, authored, &drops, edits.clone(), None)?
            }
        };
        self.tell_topology_removed(job.at, job.index as usize);
        self.tell_topology_drops(job.at, first_drop, drops);
        for (owner, reply) in self.transactions.object_removed(job.at, job.index as usize) {
            self.push(
                super::super::Target::Player(owner as i16),
                PacketType::ItemTransaction,
                reply.encode(),
            );
        }
        self.publish_item_edits(actor, edits);
        self.sync_carry_change(actor);
        Ok(())
    }

    pub(in crate::game) fn commit_authored_object_removal(
        &mut self,
        at: At,
        live_index: i16,
        authored_index: usize,
        drops: &[ItemRecord],
        mut edits: Vec<ItemEdit>,
        replacement: Option<Object>,
    ) -> Result<usize, Reject> {
        let (x, y, z) = at;
        let index = live_index as usize;
        let site = self
            .map
            .as_ref()
            .and_then(|map| map.square(x, y, z))
            .ok_or(Reject::Unsupported("fixture square is missing"))?;
        let sprite = *site.sprites.get(index).ok_or(Reject::Unsupported("fixture is missing"))?;
        let count = site.sprites.len() - 1 + self.objects_on_site(at).len()
            + usize::from(replacement.is_some());
        let first_drop = self
            .append_topology_drops(at, count, drops, &mut edits)
            .map_err(Reject::Unsupported)?;
        let removal = self.stage_authored_removal(at, live_index, authored_index, sprite, &site.sprites)?;
        if let Some(replacement) = replacement {
            let mut rows = self.objects_on_site(at);
            rows.push(replacement);
            self.commit_topology(at, rows, &edits, removal.writes).map_err(Reject::Unsupported)?;
        } else {
            self.inventory.apply_item_edits(&edits, removal.writes)?;
        }
        self.finish_authored_removal(removal.object, removal.laundry);
        Ok(first_drop)
    }

    /// MapObjects replaces the sprite with a named IsoObject on first load.
    /// Save its removal together with the new container and logical campfire.
    pub(crate) fn prepare_map_campfires(
        &mut self, wx: i32, wy: i32, terrain: &nec_world::Chunk,
    ) -> Result<(), &'static str> {
        let Some(map) = self.map.as_ref() else { return Ok(()) };
        let sprites = ["camping_01_4", "camping_01_5", "camping_01_6"]
            .map(|name| map.tiles().sprite_id(name));
        for tile in &terrain.squares {
            let Some(&sprite) = tile.sprites.iter().find(|s| sprites.contains(&Some(**s))) else {
                continue;
            };
            let at = (wx * 8 + i32::from(tile.x), wy * 8 + i32::from(tile.y), tile.z);
            if self.has_campfire_at(at) {
                continue;
            }
            // A second queued chunk may predate a removal committed by another client.
            let Some(site) = self.site(at) else { continue };
            let Some(index) = site.sprites.iter().position(|&s| s == sprite) else { continue };
            let removal = self.stage_authored_removal(
                at, index as i16, site.legacy_object_index(index), sprite, &site.sprites,
            ).map_err(|_| "campfire map removal failed")?;
            let fuel = if Some(sprite) == sprites[0] {
                (3 + self.craft_wear_rng.below(3)) * 60
            } else if Some(sprite) == sprites[1] {
                30 + self.craft_wear_rng.below(30)
            } else {
                0
            };
            self.import_campfire(at, fuel as f64, removal.writes)?;
            self.finish_authored_removal(removal.object, removal.laundry);
        }
        Ok(())
    }

    pub(in crate::game) fn stage_authored_removal(
        &self, at: At, live_index: i16, authored_index: usize, sprite: i32, sprites: &[i32],
    ) -> Result<AuthoredRemoval, Reject> {
        let (x, y, z) = at;
        let mut writes = self.shift_plumbing_connections(at, sprites, live_index as usize);
        if self.topology.editor_tiles.contains_key(&at)
            && self.map.as_ref().is_some_and(|map| map.tiles().containers_of(sprite).is_some())
        {
            writes.extend(self.inventory.map_object_burn_writes(at, live_index));
        } else {
            writes.push(nec_game::object_state::remove_authored_object_state(at, live_index));
        }
        let laundry = self.reindex_authored_laundry(at, live_index);
        writes.extend(
            laundry
                .iter()
                .map(|&(machine, state)| super::super::laundry::state_write(machine, state)),
        );
        let removal = RemovedMapObject {
            square: at,
            authored_index,
            sprite,
        };
        writes.push(StoreWrite::put(
            Key::Meta(format!("{REMOVED_MAP_OBJECTS}{x}:{y}:{z}:{authored_index}")),
            serde_json::to_vec(&(at, authored_index, sprite))
                .map_err(|error| Reject::Storage(error.to_string()))?,
        ));
        Ok(AuthoredRemoval { object: removal, writes, laundry })
    }

    pub(in crate::game) fn finish_authored_removal(&mut self, removal: RemovedMapObject, laundry: Vec<(Machine, State)>) {
        self.apply_map_object_removal(removal);
        for (machine, state) in laundry {
            self.set_laundry_state(machine, state);
        }
    }

    pub(super) fn remove_authored_door_panels(
        &mut self, actor: i16, panels: impl IntoIterator<Item = (ObjectRef, Vec<ItemRecord>)>,
        publish_damage: impl FnOnce(&mut Self),
    ) -> Result<(), Reject> {
        let mut writes = Vec::new();
        let mut removals = Vec::new();
        let mut edits = Vec::new();
        for (panel, drops) in panels {
            let at = (panel.x, panel.y, i32::from(panel.z));
            if !self.house_interaction_allowed(actor, at.0, at.1) {
                return Err(Reject::Unsupported("door panel is protected"));
            }
            let index = panel.index as usize;
            let square = self.site(at).ok_or(Reject::Unsupported("door square is missing"))?;
            let sprite = *square.sprites.get(index).ok_or(Reject::Unsupported("door panel is missing"))?;
            let removal = self.stage_authored_removal(
                at, panel.index, square.legacy_object_index(index), sprite, &square.sprites,
            )?;
            let count = square.sprites.len() - 1 + self.object_rows(at).len();
            let first_drop = self.append_topology_drops(at, count, &drops, &mut edits)
                .map_err(Reject::Unsupported)?;
            writes.extend(removal.writes);
            removals.push((panel, removal.object, removal.laundry, first_drop, drops));
        }
        self.inventory.apply_item_edits(&edits, writes)?;
        publish_damage(self);
        for (panel, removal, laundry, first_drop, drops) in removals {
            let at = removal.square;
            self.finish_authored_removal(removal, laundry);
            self.tell_topology_removed(at, panel.index as usize);
            self.tell_topology_drops(at, first_drop, drops);
            for (owner, reply) in self.transactions.object_removed(at, panel.index as usize) {
                self.push(super::super::Target::Player(owner as i16), PacketType::ItemTransaction, reply.encode());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;
    use nec_proto::map_object::{ObjectBody, FLAG_SPECIAL_OBJECT};
    use nec_proto::services::{put_i16, put_i32, put_utf};
    use std::path::Path;

    fn request(kind: &str, fields: &[(&str, Argument)]) -> TimedRequest {
        let mut arguments = Vec::new();
        put_i32(&mut arguments, fields.len() as i32 + 1);
        arguments.push(1);
        put_utf(&mut arguments, "character");
        arguments.extend([8, 0, 1, 0]);
        for (name, value) in fields {
            arguments.push(1);
            put_utf(&mut arguments, name);
            match value {
                Argument::Null => arguments.push(27),
                Argument::Text(text) => {
                    arguments.push(1);
                    put_utf(&mut arguments, text);
                }
                Argument::Object(object) => {
                    arguments.extend([7, 1]);
                    put_i16(&mut arguments, object.index);
                    put_i32(&mut arguments, object.x);
                    put_i32(&mut arguments, object.y);
                    arguments.push(object.z as u8);
                }
                Argument::Square(x, y, z) => {
                    arguments.push(13);
                    put_i32(&mut arguments, *x);
                    put_i32(&mut arguments, *y);
                    arguments.push(*z as u8);
                }
                Argument::Item(container, id) => {
                    arguments.push(6);
                    arguments.extend(container.encode());
                    put_i32(&mut arguments, *id);
                }
                _ => panic!("unsupported fixture argument"),
            }
        }
        TimedRequest {
            kind: kind.into(),
            name: String::new(),
            arguments,
            object: None,
            equip: None,
            wear_item: None,
            lock: None,
            health: None,
        }
    }

    #[test]
    fn moveable_cheat_rechecks_capability_and_keeps_unrelated_interactions_local() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(MemoryStore::new()), 82));
        game.set_world(data.world.clone());
        game.console_command("adduser medic necrod-fixture");
        let login = nec_proto::Login {
            username: "medic".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, "127.0.0.1".parse().unwrap(), &login).unwrap();
        game.prepare_character(1, "medic", 0, &[], &[], &[]).unwrap();
        game.player_ready(1, (10640.5, 9463.5, 0.));
        game.mark_services_joined(1);
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.Mov_PlasticChair").unwrap();
        let chair = game.inventory.build_item(registry, 77).unwrap();
        let job = FixturePlacement {
            at: (10644, 9463, 0), item_id: chair.id(),
            original_sprite: chair.moveable().unwrap().world_sprite,
            direction: "S".into(), duration: 20,
        };
        game.inventory.insert_item(&root, chair.clone()).unwrap();
        let request = |game: &mut Game| {
            game.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 12]);
        };
        request(&mut game);
        assert!(game.fixture_placement_at(1, &job).is_err());
        game.console_command("setrole medic admin");
        assert!(game.fixture_placement_at(1, &job).is_err());
        request(&mut game);
        assert!(game.player_movables_cheat(1));
        assert_eq!(game.fixture_placement_at(1, &job).unwrap().4, 20);
        assert!(game.check_fixture_move_access(1, job.at).is_err());
        assert!(game.check_moveable_cursor_access(1, (10644, 9463, 1)).is_err());
        assert!(game.check_moveable_cursor_access(1, (11644, 9463, 0)).is_err());
        let washer = data.world.square(10775, 10134, 0).unwrap().sprites.iter().copied()
            .find(|&sprite| game.moveable_laundry(sprite).is_some()).unwrap();
        assert_eq!(game.fixture_move_duration(1, &[], washer, 300., false).unwrap(), 20);
        game.console_command("setrole medic user");
        assert!(!game.player_movables_cheat(1));
        assert!(game.fixture_move_duration(1, &[], washer, 300., false).is_err());
        assert!(game.finish_fixture_placement(1, job.clone()).is_err());
        assert!(game.object_rows(job.at).is_empty());
        assert_eq!(game.inventory.items_in(&root).unwrap(), [chair]);
    }

    #[test]
    fn moved_laundry_retains_its_class_and_built_drum_through_pickup_placement_and_use() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.sandbox.water_shut = 14;
        game.prepare_character(1, "electrician", 0, &[], &[], &[])
            .unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        for (kind, id) in [("Base.Screwdriver", 11), ("Base.PipeWrench", 12)] {
            let registry = game.inventory.catalog().lookup(kind).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
        }
        let tiles = data.world.tiles();
        for ((x, y, z), class, initial_bits, toggle) in [
            ((10775, 10134, 0), 14, 2054, "ISToggleClothingWasher"),
            ((10775, 10135, 0), 13, 2050, "ISToggleClothingDryer"),
            ((10715, 10273, 0), 34, 2054, "ISToggleComboWasherDryer"),
        ] {
            game.world_age = 2.0;
            let at = (x, y, z);
            game.positions
                .insert(1, (x as f32 + 1.5, y as f32 + 0.5, 0.0));
            let site = game.site(at).unwrap();
            let (index, sprite, name, direction) = site
                .sprites
                .iter()
                .enumerate()
                .find_map(|(index, &sprite)| {
                    let tile = tiles.moveable_by_id(sprite)?;
                    let name = match game.moveable_laundry(sprite)? {
                        MovedLaundryKind::Washer if class == 14 => "IsoClothingWasher",
                        MovedLaundryKind::Dryer if class == 13 => "IsoClothingDryer",
                        MovedLaundryKind::Combination if class == 34 => "IsoCombinationWasherDryer",
                        _ => return None,
                    };
                    assert_eq!(tile.get("IsoType"), Some(name));
                    let name = (0..16)
                        .map(|id| format!("appliances_laundry_01_{id}"))
                        .find(|name| tiles.sprite_id(name) == Some(sprite))?;
                    Some((index as i16, sprite, name, tile.get("Facing")?))
                })
                .unwrap();
            let object = ObjectRef {
                x,
                y,
                z: z as i8,
                index,
            };
            let square = Argument::Square(x, y, z as i8);
            let pickup_request = |object| {
                request(
                    "ISMoveablesAction",
                    &[
                        ("mode", Argument::Text("pickup".into())),
                        ("square", square.clone()),
                        ("origSpriteName", Argument::Text(name.clone())),
                        ("object", Argument::Object(object)),
                    ],
                )
            };
            let drum = ContainerId::ObjectContainer {
                x,
                y,
                z: z as i8,
                index,
                container_index: 0,
            };
            game.bodies
                .get_mut(&1)
                .unwrap()
                .condition
                .set_skill_level("Electricity", 2);
            assert!(game
                .prepare_fixture_move(1, &pickup_request(object))
                .is_err());
            game.bodies
                .get_mut(&1)
                .unwrap()
                .condition
                .set_skill_level("Electricity", 3);
            assert!(game
                .prepare_fixture_move(1, &pickup_request(object))
                .is_err());
            for item in game.inventory.open_container(&drum).unwrap() {
                game.inventory
                    .apply_item_edits(
                        &[ItemEdit {
                            container: drum.clone(),
                            remove: Some(item.id()),
                            insert: None,
                        }],
                        vec![],
                    )
                    .unwrap();
            }
            let FixtureMove::Pickup(job) = game
                .prepare_fixture_move(1, &pickup_request(object))
                .unwrap()
            else {
                panic!("expected pickup")
            };
            assert_eq!(job.duration, 8500);
            if class == 14 {
                fail_next();
                assert!(game.finish_fixture_pickup(1, job.clone()).is_err());
                assert_eq!(game.site(at).unwrap().sprites[index as usize], sprite);
            }
            game.finish_fixture_pickup(1, job).unwrap();
            let carried = game
                .inventory
                .items_in(&root)
                .unwrap()
                .into_iter()
                .find(|item| {
                    item.moveable()
                        .is_some_and(|tail| tail.world_sprite == name)
                })
                .unwrap();
            let place_request = request(
                "ISMoveablesAction",
                &[
                    ("mode", Argument::Text("place".into())),
                    ("square", square.clone()),
                    ("origSpriteName", Argument::Text(name.clone())),
                    ("direction", Argument::Text(direction.into())),
                    ("item", Argument::Item(root.clone(), carried.id())),
                ],
            );
            let FixtureMove::Place(job) = game.prepare_fixture_move(1, &place_request).unwrap()
            else {
                panic!("expected placement")
            };
            assert_eq!(job.duration, 8500);
            fail_next();
            assert!(game.finish_fixture_placement(1, job.clone()).is_err());
            assert!(game.own_inventory_item(1, &root, carried.id()).is_some());
            game.finish_fixture_placement(1, job).unwrap();
            let index = game.site(at).unwrap().sprites.len() as i16;
            let object = ObjectRef { index, ..object };
            let row = &game.object_rows(at)[0];
            let row_id = row.id;
            assert_eq!(row.sprite, sprite);
            let saved = row.body(None);
            assert_eq!(saved.class_id(), class);
            assert_eq!(saved.flags_obj(), FLAG_SPECIAL_OBJECT);
            let ObjectBody::Custom { body, .. } = saved else {
                panic!("expected native laundry")
            };
            assert_eq!(&body[..2], &u16::to_be_bytes(initial_bits));
            let toggle = request(toggle, &[("object", Argument::Object(object))]);
            if class != 13 {
                assert_eq!(game.fixture_water_source(object).unwrap().amount(), 0.0);
                assert!(game
                    .finish_laundry_appliance(
                        1,
                        game.prepare_laundry_appliance(1, &toggle).unwrap()
                    )
                    .is_err());
                let roof = (-1..=1)
                    .flat_map(|dy| (-1..=1).map(move |dx| (x + dx, y + dy, 1)))
                    .find(|&at| game.site(at).is_some())
                    .unwrap();
                let mut collector =
                    super::super::CollectorState::new(nec_game::build_content::Collector {
                        capacity: 400.0,
                        rain_factor: 0.4,
                    });
                collector.water = 3.25;
                let id = game.next_object_id().unwrap();
                game.commit_topology(
                    roof,
                    vec![Object {
                        id,
                        name: "RainCollector".into(),
                        sprite: tiles.sprite_id("carpentry_02_54").unwrap(),
                        health: 100,
                        max_health: 100,
                        form: Form::RainCollector(collector),
                    }],
                    &[],
                    vec![],
                )
                .unwrap();
                game.hands.insert(1, (12, -1));
                let plumbing = request(
                    "ISPlumbItem",
                    &[
                        ("itemToPipe", Argument::Object(object)),
                        ("wrench", Argument::Item(root.clone(), 12)),
                    ],
                );
                let job = game.prepare_plumbing(1, &plumbing).unwrap();
                game.finish_plumbing(1, job).unwrap();
                assert_eq!(game.fixture_water_source(object).unwrap().amount(), 3.25);
            }
            let drum = ContainerId::ObjectContainer {
                x,
                y,
                z: z as i8,
                index,
                container_index: 0,
            };
            let item_type = if class == 13 {
                "Base.BathTowelWet"
            } else {
                "Base.Shirt_Denim"
            };
            let registry = game.inventory.catalog().lookup(item_type).unwrap();
            let item = game
                .inventory
                .build_item(registry, 100 + i32::from(class))
                .unwrap();
            game.inventory.insert_item(&drum, item).unwrap();
            assert!(game
                .prepare_fixture_move(1, &pickup_request(object))
                .is_err());
            let toggle = game.prepare_laundry_appliance(1, &toggle).unwrap();
            game.finish_laundry_appliance(1, toggle).unwrap();
            assert!(!game.laundry_container_allowed(&drum));
            game.world_age += 0.025;
            game.tick_laundry_appliances(game.laundry_next_check);
            let item = game
                .inventory
                .built_contents(row_id)
                .unwrap()
                .items
                .pop()
                .unwrap();
            if class == 13 {
                assert_eq!(item.item_stats_fields().unwrap().wet_cooldown, Some(9750.0));
            } else {
                assert_eq!(item.clothing().unwrap().wetness, Some(100.0));
                assert_eq!(game.fixture_water_source(object).unwrap().amount(), 2.25);
            }
            game.finish_laundry_appliance(1, toggle).unwrap();
            if class == 34 {
                let mode = request(
                    "ISSetComboWasherDryerMode",
                    &[
                        ("object", Argument::Object(object)),
                        ("mode", Argument::Text("dryer".into())),
                    ],
                );
                let mode = game.prepare_laundry_appliance(1, &mode).unwrap();
                game.finish_laundry_appliance(1, mode).unwrap();
                game.laundry_appliances.clear();
                game.load_topology(None).unwrap();
                game.load_laundry_appliances().unwrap();
                let row = game.object_rows(at)[0].clone();
                let container = game.inventory.built_contents(row_id).unwrap();
                let saved = game.moved_laundry_body(at, &row, Some(&container)).unwrap();
                let ObjectBody::Custom { body, .. } = saved else {
                    panic!("expected native laundry")
                };
                assert_eq!(&body[..2], &2086_u16.to_be_bytes());
                assert_eq!(body[body.len() - 7], 1);
                assert_eq!(container.items, vec![item.clone()]);
                game.finish_laundry_appliance(1, toggle).unwrap();
                game.world_age += 0.025;
                game.tick_laundry_appliances(game.laundry_next_check);
                let dried = game.inventory.items_in(&drum).unwrap().pop().unwrap();
                assert_eq!(dried.clothing().unwrap().wetness, Some(99.0));
                assert_eq!(game.fixture_water_source(object).unwrap().amount(), 2.25);
                game.finish_laundry_appliance(1, toggle).unwrap();
            }
            game.inventory
                .apply_item_edits(
                    &[ItemEdit {
                        container: drum,
                        remove: Some(item.id()),
                        insert: None,
                    }],
                    vec![],
                )
                .unwrap();
            let FixtureMove::Pickup(job) = game
                .prepare_fixture_move(1, &pickup_request(object))
                .unwrap()
            else {
                panic!("expected pickup")
            };
            game.finish_fixture_pickup(1, job).unwrap();
            assert!(game.object_rows(at).is_empty());
            assert!(game.inventory.built_contents(row_id).is_none());
            let item = game
                .inventory
                .items_in(&root)
                .unwrap()
                .into_iter()
                .find(|item| {
                    item.moveable()
                        .is_some_and(|tail| tail.world_sprite == name)
                })
                .unwrap();
            game.inventory
                .apply_item_edits(
                    &[ItemEdit {
                        container: root.clone(),
                        remove: Some(item.id()),
                        insert: None,
                    }],
                    vec![],
                )
                .unwrap();
        }
    }

    #[test]
    fn authored_fixture_replacement_and_inventory_award_commit_together() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.prepare_character(1, "owner", 0, &[], &[], &[]).unwrap();
        let at = (10_720, 9_453, 0);
        let original = game.site(at).unwrap();
        let sprite = data.world.tiles().sprite_id("fixtures_sinks_01_5").unwrap();
        let index = original.sprites.iter().position(|&id| id == sprite).unwrap();
        let stable = original.legacy_object_index(index);
        let replacement = Object {
            id: game.next_object_id().unwrap(),
            sprite,
            name: "Fixture".into(),
            health: 100,
            max_health: 100,
            form: Form::RainCollector(super::super::CollectorState::new(
                nec_game::build_content::Collector { capacity: 15.0, rain_factor: 0.0 },
            )),
        };
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.WaterDispenserBottle").unwrap();
        let bottle = game.inventory.build_item(registry, 11).unwrap();
        let edit = ItemEdit { container: root.clone(), remove: None, insert: Some(bottle.clone()) };
        let before = game.inventory.items_in(&root).unwrap();
        fail_next();
        assert!(game.commit_authored_object_removal(
            at, index as i16, stable, &[], vec![edit.clone()], Some(replacement.clone()),
        ).is_err());
        assert_eq!(game.site(at).unwrap(), original);
        assert!(game.object_rows(at).is_empty());
        assert_eq!(game.inventory.items_in(&root).unwrap(), before);

        game.commit_authored_object_removal(
            at, index as i16, stable, &[], vec![edit], Some(replacement.clone()),
        ).unwrap();
        assert_eq!(game.site(at).unwrap().live_object_index(stable), None);
        assert_eq!(game.object_rows(at)[0].id, replacement.id);
        assert!(game.inventory.items_in(&root).unwrap().contains(&bottle));
    }

    #[test]
    fn original_sink_pickup_commits_item_and_removal_together() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.prepare_character(1, "owner", 0, &[], &[], &[]).unwrap();
        let at = (10_720, 9_453, 0);
        game.positions.insert(1, (10_721.5, 9_453.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let wrench = game.inventory.catalog().lookup("Base.PipeWrench").unwrap();
        let item = game.inventory.build_item(wrench, 11).unwrap();
        game.inventory.insert_item(&root, item).unwrap();
        game.hands.insert(1, (11, -1));

        let sprite = "fixtures_sinks_01_5";
        let original = game.site(at).unwrap();
        let id = data.world.tiles().sprite_id(sprite).unwrap();
        let index = original
            .sprites
            .iter()
            .position(|&value| value == id)
            .unwrap();
        let stable = original.legacy_object_index(index);
        let pickup = FixturePickup {
            at,
            index: index as i16,
            source: FixturePickupSource::Authored(stable),
            sprite: sprite.into(),
            duration: 4000,
        };
        let intact = (1..).find(|&seed| Rng::new(seed).below(100) >= 25).unwrap();
        fail_next();
        assert!(game
            .commit_fixture_pickup(1, pickup.clone(), &mut Rng::new(intact))
            .is_err());
        assert_eq!(game.site(at).unwrap(), original);
        assert_eq!(game.inventory.items_in(&root).unwrap().len(), 1);
        game.commit_fixture_pickup(1, pickup.clone(), &mut Rng::new(intact))
            .unwrap();
        let updated = game.site(at).unwrap();
        assert_eq!(updated.live_object_index(stable), None);
        assert_eq!(updated.sprites[index], original.sprites[index + 1]);
        let items = game.inventory.items_in(&root).unwrap();
        assert_eq!(
            items
                .iter()
                .filter(|item| item
                    .moveable()
                    .is_some_and(|tail| tail.world_sprite == sprite))
                .count(),
            1
        );
        assert!(game
            .commit_fixture_pickup(1, pickup, &mut Rng::new(intact))
            .is_err());
        // The durable record is keyed by its original authored position.
        let entries = game
            .inventory
            .store()
            .meta_entries(REMOVED_MAP_OBJECTS)
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            serde_json::from_slice::<(At, usize, i32)>(&entries[0].1).unwrap(),
            (at, stable, id)
        );
    }

    #[test]
    fn stock_scarecrow_placement_and_pickup_preserve_the_mannequin_after_reload() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10637.5, 10267.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let reg = data.items.lookup("Base.Mov_Scarecrow").unwrap();
        let item = game.inventory.build_item(reg, 11).unwrap();
        let mut job = FixturePlacement {
            at: (10638, 10267, 0),
            item_id: 11,
            original_sprite: item.moveable().unwrap().world_sprite,
            direction: "W".into(),
            duration: 2000,
        };
        game.inventory.insert_item(&root, item).unwrap();
        assert_eq!(game.fixture_placement_at(1, &job).unwrap().4, 2000);
        fail_next();
        assert!(game.finish_fixture_placement(1, job.clone()).is_err());
        assert!(game.object_rows(job.at).is_empty());
        game.finish_fixture_placement(1, job.clone()).unwrap();
        assert!(game.inventory.items_in(&root).unwrap().is_empty());
        // Stock 42.23.0 frames 2125 and 2682, before and after the first pickup.
        let hex = concat!(
            "01180001dc444000840000000100000d6974656d436f6e646974696f6e020000000200000576616c7565014024000000",
            "0000000000036d6178014024000000000000c1800000000100000000144d616e6e657175696e536361726563726f7730",
            "320006706f7365303178ffffffffffff000e4d616c655f536361726563726f7700000000120000000000000000000000",
            "000000000000001200000000000000000000000000000000000012000000000000000000000000000000000000000000",
            "0001ffffffff00096d616e6e657175696e0100000000000032000000298e0000281b00000000000000010100",
        );
        let expected: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|n| u8::from_str_radix(&hex[n..n + 2], 16).unwrap())
            .collect();
        let check = |game: &Game| {
            let row = &game.object_rows(job.at)[0];
            assert_eq!(row.body(None).to_remote(row.sprite, job.at, 1), expected);
            row.id
        };
        let id = check(&game);
        let mut game = Game::new(game.inventory);
        game.set_world(data.world.clone());
        game.load_topology(None).unwrap();
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10637.5, 10267.5, 0.0));
        assert_eq!(check(&game), id);
        let pickup = FixturePickup {
            at: job.at,
            index: 1,
            source: FixturePickupSource::Placed(id),
            sprite: job.original_sprite.clone(),
            duration: 2000,
        };
        fail_next();
        assert!(game.finish_fixture_pickup(1, pickup.clone()).is_err());
        assert_eq!(check(&game), id);
        game.finish_fixture_pickup(1, pickup.clone()).unwrap();
        assert!(game.finish_fixture_pickup(1, pickup).is_err());
        let items = game.inventory.items_in(&root).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].registry_id(),
            data.items.lookup("Base.Moveable").unwrap()
        );
        assert_eq!(
            items[0].moveable().unwrap().world_sprite,
            job.original_sprite
        );
        job.item_id = items[0].id();
        game.finish_fixture_placement(1, job.clone()).unwrap();
        check(&game);
    }

    #[test]
    fn pottery_wheel_moves_as_one_item_from_either_tile_and_rolls_back_both_squares() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.prepare_character(1, "potter", 0, &[], &[], &[]).unwrap();
        let at = (10760, 9426, 0);
        game.positions.insert(1, (10760.5, 9426.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.Moveable").unwrap();
        let tiles = data.world.tiles();
        let name = "crafted_01_66";
        let initial = picked_up_moveable(registry, 11, name, tiles.moveable_by_name(name).unwrap()).unwrap();
        game.inventory.insert_item(&root, initial).unwrap();

        for (facing, anchor, child, other, click_child) in [
            ("E", "crafted_01_66", "crafted_01_67", (10761, 9426, 0), true),
            ("S", "crafted_01_65", "crafted_01_64", (10760, 9427, 0), false),
        ] {
            let before = game.inventory.items_in(&root).unwrap();
            let item = &before[0];
            let place = FixturePlacement {
                at, item_id: item.id(), original_sprite: item.moveable().unwrap().world_sprite,
                direction: facing.into(), duration: 100 * DURATION_UNIT_MS,
            };
            assert_eq!(game.fixture_placement_at(1, &place).unwrap().0, tiles.sprite_id(anchor).unwrap());
            fail_next();
            assert!(game.finish_fixture_placement(1, place.clone()).is_err());
            assert_eq!(game.inventory.items_in(&root).unwrap(), before);
            assert!(game.object_rows(at).is_empty() && game.object_rows(other).is_empty());
            game.finish_fixture_placement(1, place.clone()).unwrap();
            assert!(game.finish_fixture_placement(1, place).is_err());
            assert!(game.inventory.items_in(&root).unwrap().is_empty());
            for (square, sprite, expected_class) in [(at, anchor, 0), (other, child, 18)] {
                let [row] = game.object_rows(square) else { panic!("missing wheel tile") };
                assert_eq!(row.sprite, tiles.sprite_id(sprite).unwrap());
                assert!(matches!(row.body(None), ObjectBody::Custom { class, .. } if class == expected_class));
                let key = Key::Meta(format!("m8:square:{}:{}:0", square.0, square.1));
                let saved: Vec<Object> = serde_json::from_slice(&game.inventory.store().get(&key).unwrap()).unwrap();
                assert_eq!(saved[0].body(None), row.body(None));
            }
            if click_child {
                let rotate = FixturePickup {
                    at, index: game.site(at).unwrap().dynamic_index(0) as i16,
                    source: FixturePickupSource::Placed(game.object_rows(at)[0].id),
                    sprite: anchor.into(), duration: 50 * DURATION_UNIT_MS,
                };
                let south = (at.0, at.1 + 1, 0);
                assert!(game.wheel_rotation(1, &rotate, "N").is_err());
                let obstruction = Object {
                    id: 501, name: "obstacle".into(), sprite: tiles.sprite_id(child).unwrap(),
                    health: 100, max_health: 100,
                    form: Form::Fixture { class: 0, special: false, header: 0, body: Vec::new() },
                };
                game.commit_topology(south, vec![obstruction], &[], Vec::new()).unwrap();
                assert!(game.wheel_rotation(1, &rotate, "S").is_err());
                game.commit_topology(south, vec![], &[], Vec::new()).unwrap();
                fail_next();
                assert!(game.finish_furniture_rotation(1, rotate.clone(), "S".into()).is_err());
                assert_eq!(game.object_rows(at)[0].sprite, tiles.sprite_id(anchor).unwrap());
                assert_eq!(game.object_rows(other).len(), 1);
                assert!(game.object_rows(south).is_empty());
                game.finish_furniture_rotation(1, rotate.clone(), "S".into()).unwrap();
                assert!(game.object_rows(other).is_empty());
                assert_eq!(game.object_rows(south)[0].sprite, tiles.sprite_id("crafted_01_64").unwrap());
                assert!(game.finish_furniture_rotation(1, rotate.clone(), "S".into()).is_err());
                let back = FixturePickup { sprite: "crafted_01_65".into(), ..rotate };
                game.finish_furniture_rotation(1, back, "E".into()).unwrap();
                assert!(game.object_rows(south).is_empty());
                assert_eq!(game.object_rows(other)[0].sprite, tiles.sprite_id(child).unwrap());
                assert!(game.inventory.items_in(&root).unwrap().is_empty());
            }
            let target = if click_child { other } else { at };
            let pick = FixturePickup {
                at: target, index: game.site(target).unwrap().dynamic_index(0) as i16,
                source: FixturePickupSource::Placed(game.object_rows(target)[0].id),
                sprite: if click_child { child } else { anchor }.into(), duration: 100 * DURATION_UNIT_MS,
            };
            assert_eq!(game.check_fixture_target(1, &pick, false).unwrap().2, pick.duration);
            fail_next();
            assert!(game.finish_fixture_pickup(1, pick.clone()).is_err());
            assert!(game.inventory.items_in(&root).unwrap().is_empty());
            assert_eq!((game.object_rows(at).len(), game.object_rows(other).len()), (1, 1));
            game.finish_fixture_pickup(1, pick.clone()).unwrap();
            assert!(game.finish_fixture_pickup(1, pick).is_err());
            assert!(game.object_rows(at).is_empty() && game.object_rows(other).is_empty());
            let items = game.inventory.items_in(&root).unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].moveable().unwrap().world_sprite, anchor);
        }
    }

    #[test]
    fn built_storage_pickup_rechecks_permission_and_preserves_every_item() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.load_topology(Some(&assets)).unwrap();
        game.console_command("adduser mover necrod-fixture");
        let login = nec_proto::Login {
            username: "mover".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, "127.0.0.1".parse().unwrap(), &login).unwrap();
        game.prepare_character(1, "mover", 0, &[], &[], &[]).unwrap();
        game.player_ready(1, (10636.5, 9465.5, 0.));
        game.mark_services_joined(1);
        let root = ContainerId::PlayerInventory { player: 1 };
        let registry = game.inventory.catalog().lookup("Base.Moveable").unwrap();
        let tile = data.world.tiles().moveable_by_name("carpentry_01_19").unwrap();
        let mut params = nec_proto::classes::LuaTable::default();
        params.insert_str("name", "Wood_Crate_Lvl1");
        params.insert_num("health", 0.);
        params.insert_num("maxHealth", 0.);
        params.insert_bool("canBeLockedByPadlock", true);
        let item = picked_up_moveable(registry, 953, "carpentry_01_19", tile)
            .unwrap().with_mod_data(&params).unwrap();
        let metal = data.world.tiles().sprite_id("constructedobjects_01_45").unwrap();
        assert!(game.restore_storage(&item, metal, 1).is_none());
        let at = (10637, 9465, 0);
        game.inventory.insert_item(&root, item).unwrap();
        let place = |id| request("ISMoveablesAction", &[
            ("mode", Argument::Text("place".into())),
            ("origSpriteName", Argument::Text("carpentry_01_19".into())),
            ("square", Argument::Square(at.0, at.1, 0)),
            ("item", Argument::Item(root.clone(), id)),
            ("direction", Argument::Null),
        ]);
        let FixtureMove::Place(job) = game.prepare_fixture_move(1, &place(953)).unwrap() else { panic!() };
        game.finish_fixture_placement(1, job).unwrap();
        let row = game.object_rows(at)[0].clone();
        let index = game.site(at).unwrap().dynamic_index(0) as i16;
        let pickup = FixturePickup {
            at, index, source: FixturePickupSource::Placed(row.id),
            sprite: "carpentry_01_19".into(), duration: 20,
        };
        let storage = ContainerId::ObjectContainer { x: at.0, y: at.1, z: 0, index, container_index: 0 };
        let floor = ContainerId::Floor { x: at.0, y: at.1, z: 0, squares: vec![] };
        let pencil = game.inventory.catalog().lookup("Base.Pencil").unwrap();
        let original = game.inventory.build_item(pencil, 652).unwrap();
        game.inventory.insert_item(&storage, original.clone()).unwrap();
        let enable = |g: &mut Game| {
            g.console_command("setrole mover admin");
            g.on_role_packet(1, PacketType::Cheats, &[0, 0, 0, 0, 0, 1, 12]);
        };
        assert!(game.check_fixture_target(1, &pickup, false).is_err());
        enable(&mut game);
        assert_eq!(game.check_fixture_target(1, &pickup, false).unwrap().2, 20);
        assert!(game.check_fixture_target(1, &pickup, true).is_err());
        let mut locked = row.clone();
        if let Form::Thumpable { lock_code, .. } = &mut locked.form { *lock_code = 1234; }
        assert!(!game.movable_storage(&locked, row.sprite));
        game.console_command("setrole mover user");
        assert!(game.finish_fixture_pickup(1, pickup.clone()).is_err());
        enable(&mut game);
        fail();
        assert!(game.finish_fixture_pickup(1, pickup.clone()).is_err());
        assert_eq!(game.inventory.items_in(&storage).unwrap(), vec![original.clone()]);
        assert!(game.inventory.items_in(&floor).unwrap().is_empty());
        game.finish_fixture_pickup(1, pickup.clone()).unwrap();
        assert!(game.finish_fixture_pickup(1, pickup).is_err());
        assert!(game.inventory.built_contents(row.id).is_none());
        assert_eq!(game.inventory.items_in(&floor).unwrap(), vec![original.clone()]);
        let packed = game.inventory.items_in(&root).unwrap().into_iter()
            .find(|i| i.registry_id() == registry).unwrap();
        let FixtureMove::Place(job) = game.prepare_fixture_move(1, &place(packed.id())).unwrap() else { panic!() };
        game.finish_fixture_placement(1, job).unwrap();
        let mut restored = Game::new(game.inventory);
        restored.set_world(data.world.clone());
        restored.load_topology(Some(&assets)).unwrap();
        let new = &restored.object_rows(at)[0];
        assert_eq!((new.health, new.max_health), (0, 0));
        assert_eq!(new.container(), Some(("crate".into(), 40)));
        assert!(restored.inventory.items_in(&storage).unwrap().is_empty());
        assert_eq!(restored.inventory.items_in(&floor).unwrap(), vec![original]);
    }

    #[test]
    fn ordinary_furniture_requires_a_clear_square_and_returns_a_generic_moveable() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10640.5, 9463.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        for (i, name) in ["Base.Mov_PlasticChair", "Base.Mov_BrownLowTable"].iter().enumerate() {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let id = i as i32 + 11;
            let item = game.inventory.build_item(registry, id).unwrap();
            let original_sprite = item.moveable().unwrap().world_sprite;
            let tile = data.world.tiles().moveable_by_name(&original_sprite).unwrap();
            let job = FixturePlacement {
                at: (10641, 9463, 0),
                item_id: id,
                original_sprite: original_sprite.clone(),
                direction: tile.get("Facing").unwrap_or("W").into(),
                duration: 2000,
            };
            game.inventory.insert_item(&root, item).unwrap();
            let (_, _, _, _, duration) = game.fixture_placement_at(1, &job).unwrap();
            assert_eq!(duration, 2000);
            fail_next();
            assert!(game.finish_fixture_placement(1, job.clone()).is_err());
            assert!(game.object_rows(job.at).is_empty());
            game.finish_fixture_placement(1, job.clone()).unwrap();
            assert!(game.finish_fixture_placement(1, job.clone()).is_err());
            let row = game.object_rows(job.at)[0].clone();
            assert_eq!(row.sprite, data.world.tiles().sprite_id(&original_sprite).unwrap());
            let pickup = FixturePickup {
                at: job.at,
                index: game.site(job.at).unwrap().sprites.len() as i16,
                source: FixturePickupSource::Placed(row.id),
                sprite: original_sprite.clone(),
                duration: 2000,
            };
            let extra = game.inventory.build_item(registry, 100 + id).unwrap();
            game.inventory.insert_item(&root, extra).unwrap();
            let mut second = job.clone();
            second.item_id = 100 + id;
            assert_eq!(game.fixture_placement_at(1, &second), Err("furniture requires a clear floor tile"));
            game.inventory.remove_item(&root, second.item_id).unwrap();
            if i == 0 {
                game.player_seating.insert(2, super::super::super::PlayerSeating::Furniture(Vec::new()));
                game.positions.insert(2, (10641.5, 9463.5, 0.0));
                assert!(game.finish_furniture_rotation(1, pickup.clone(), "W".into()).is_err());
                game.player_seating.remove(&2);
                game.finish_furniture_rotation(1, pickup.clone(), "W".into()).unwrap();
                assert!(game.check_fixture_target(1, &pickup, false).is_err());
                let mut turned = pickup.clone();
                turned.sprite = "furniture_seating_outdoor_01_19".into();
                game.finish_furniture_rotation(1, turned, "S".into()).unwrap();
            } else {
                let storage = ContainerId::ObjectContainer {
                    x: job.at.0, y: job.at.1, z: 0, index: pickup.index, container_index: 0,
                };
                let pencil = game.inventory.catalog().lookup("Base.Pencil").unwrap();
                let content = game.inventory.build_item(pencil, 242).unwrap();
                game.inventory.insert_item(&storage, content.clone()).unwrap();
                assert!(game.check_fixture_target(1, &pickup, false).is_err());
                assert!(game.check_fixture_target(1, &pickup, true).is_err());
                let mut restored = Game::new(game.inventory);
                restored.set_world(data.world.clone());
                restored.load_topology(None).unwrap();
                restored.prepare_character(1, "owner", 0, &[], &[], &[]).unwrap();
                restored.positions.insert(1, (10640.5, 9463.5, 0.0));
                assert_eq!(restored.object_rows(job.at)[0].id, row.id);
                assert_eq!(restored.inventory.remove_item(&storage, 242).unwrap(), content);
                game = restored;
            }
            let mut rng = Rng::new(1);
            game.commit_fixture_pickup(1, pickup.clone(), &mut rng).unwrap();
            assert!(game.commit_fixture_pickup(1, pickup, &mut rng).is_err());
            assert!(game.object_rows(job.at).is_empty());
            let items = game.inventory.items_in(&root).unwrap();
            let generic = game.inventory.catalog().lookup("Base.Moveable").unwrap();
            assert!(items.iter().any(|item| item.registry_id() == generic &&
                item.moveable().is_some_and(|t| t.world_sprite == original_sprite)));
        }
    }

    #[test]
    fn placement_commit_consumes_one_sink_and_keeps_the_stock_counter_offset() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        game.positions.insert(1, (10779.5, 9418.5, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        for (name, id) in [("Base.PipeWrench", 11), ("Base.Mov_DarkIndustrialSink", 12)] {
            let registry = game.inventory.catalog().lookup(name).unwrap();
            let item = game.inventory.build_item(registry, id).unwrap();
            game.inventory.insert_item(&root, item).unwrap();
        }
        game.hands.insert(1, (11, -1));
        let job = FixturePlacement {
            at: (10780, 9418, 0),
            item_id: 12,
            original_sprite: "fixtures_sinks_01_16".into(),
            direction: "W".into(),
            duration: 4000,
        };
        let sprite = data.world.tiles().sprite_id(&job.original_sprite).unwrap();
        let registry = game
            .inventory
            .catalog()
            .lookup("Base.Mov_DarkIndustrialSink")
            .unwrap();
        assert_eq!(
            game.fixture_placement_at(1, &job),
            Ok((sprite, 1, 50.0, registry, 4000))
        );
        fail_next();
        assert!(game.finish_fixture_placement(1, job.clone()).is_err());
        assert!(game.object_rows(job.at).is_empty());
        assert!(game.own_inventory_item(1, &root, 12).is_some());
        game.finish_fixture_placement(1, job.clone()).unwrap();
        assert!(game.own_inventory_item(1, &root, 12).is_none());
        assert_eq!(game.object_rows(job.at).len(), 1);
        assert!(matches!(
            game.object_rows(job.at)[0].form,
            Form::MovedPipedFixture {
                connected: false,
                render_y_offset: 1,
                item_registry: Some(_),
            }
        ));
        assert!(game.finish_fixture_placement(1, job.clone()).is_err());

        let pickup = FixturePickup {
            at: job.at,
            index: game.site(job.at).unwrap().sprites.len() as i16,
            source: FixturePickupSource::Placed(game.object_rows(job.at)[0].id),
            sprite: job.original_sprite.clone(),
            duration: 4000,
        };
        let intact = (1..).find(|&seed| Rng::new(seed).below(100) >= 25).unwrap();
        fail_next();
        assert!(game
            .commit_fixture_pickup(1, pickup.clone(), &mut Rng::new(intact))
            .is_err());
        assert_eq!(game.object_rows(job.at).len(), 1);
        assert_eq!(game.inventory.items_in(&root).unwrap().len(), 1);
        game.commit_fixture_pickup(1, pickup.clone(), &mut Rng::new(intact))
            .unwrap();
        assert!(game.object_rows(job.at).is_empty());
        let items = game.inventory.items_in(&root).unwrap();
        let restored = items
            .iter()
            .find(|item| item.registry_id() == registry)
            .unwrap();
        assert_ne!(restored.id(), 12);
        assert_eq!(restored.moveable().unwrap().world_sprite, pickup.sprite);
        assert!(game
            .commit_fixture_pickup(1, pickup, &mut Rng::new(intact))
            .is_err());

        let next_job = FixturePlacement {
            item_id: restored.id(),
            ..job
        };
        game.finish_fixture_placement(1, next_job.clone()).unwrap();
        let pickup = FixturePickup {
            at: next_job.at,
            index: game.site(next_job.at).unwrap().sprites.len() as i16,
            source: FixturePickupSource::Placed(game.object_rows(next_job.at)[0].id),
            sprite: next_job.original_sprite,
            duration: 4000,
        };
        let breaks = (1..).find(|&seed| Rng::new(seed).below(100) < 25).unwrap();
        game.commit_fixture_pickup(1, pickup, &mut Rng::new(breaks))
            .unwrap();
        assert_eq!(game.inventory.items_in(&root).unwrap().len(), 1);
        assert!(game.object_rows(next_job.at).is_empty());
    }
}
