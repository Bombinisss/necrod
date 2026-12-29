use super::{consumption, refused, Game, ItemEdit, ItemRecord, ItemRef, Reject, Target};
use nec_game::scripts::ItemScript;
use nec_proto::classes::{LuaTable, LuaValue};
use nec_proto::fluid::FluidContainer;
use nec_proto::inventory::{encode_remove_item_from_square, encode_remove_items, ContainerId};
use nec_proto::timed_action::{arguments, Argument, TimedRequest, DURATION_UNIT_MS};
use nec_proto::PacketType;

pub(in crate::game) const DURATION: i64 = 40 * 5 * DURATION_UNIT_MS;
const WATER: f32 = 0.5;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct Job {
    dressing: ItemRef,
    bottle: ItemRef,
}

struct FloorOutput {
    at: (i32, i32, i32),
    offset: (f32, f32, f32),
    index: i32,
}

fn clean_type(dirty: &str) -> Option<&'static str> {
    Some(match dirty {
        "Base.BandageDirty" => "Base.Bandage",
        "Base.DenimStripsDirty" => "Base.DenimStrips",
        "Base.LeatherStripsDirty" => "Base.LeatherStrips",
        "Base.RippedSheetsDirty" => "Base.RippedSheets",
        _ => return None,
    })
}

impl Game {
    pub(in crate::game) fn prepare_dressing_craft(
        &mut self,
        actor: i16,
        request: &TimedRequest,
    ) -> Option<Result<Job, &'static str>> {
        if request.kind != "ISHandcraftAction" {
            return None;
        }
        let Ok(args) = arguments(&request.arguments) else {
            return Some(Err("invalid handcraft arguments"));
        };
        if !matches!(Argument::named(&args, "craftRecipe"), Some(Argument::Text(name)) if name == "Base.CleanBandage")
        {
            return None;
        }
        // The generic matcher discovers ingredients for stock repeat actions.
        if matches!(Argument::named(&args, "items"), None | Some(Argument::Null)) {
            return None;
        }
        Some((|| {
            if !matches!(Argument::named(&args, "character"), Some(Argument::Player(id, 0)) if self.wire_player_is(actor, *id))
            {
                return Err("wrong dressing craft actor");
            }
            let Some(Argument::List(inputs)) = Argument::named(&args, "items") else {
                return Err("missing dressing craft inputs");
            };
            let [Argument::Item(first, first_id), Argument::Item(second, second_id)] =
                inputs.as_slice()
            else {
                return Err("dressing craft requires two inputs");
            };
            if first_id == second_id {
                return Err("dressing craft requires distinct inputs");
            }
            let mut first = ItemRef {
                container: first.clone(),
                id: *first_id,
            };
            let mut second = ItemRef {
                container: second.clone(),
                id: *second_id,
            };
            self.resolve_container_player(actor, &mut first.container);
            self.resolve_container_player(actor, &mut second.container);
            self.resolve_craft_floor_input(actor, &mut first)?;
            self.resolve_craft_floor_input(actor, &mut second)?;
            let item = self.accessible_craft_input(actor, &first)?;
            let is_dressing = self
                .inventory
                .catalog()
                .info(item.registry_id())
                .is_some_and(|info| clean_type(&info.full_type).is_some());
            if !is_dressing {
                std::mem::swap(&mut first, &mut second);
            }
            let job = Job {
                dressing: first,
                bottle: second,
            };
            self.stage_dressing_inputs(actor, &job)?;
            Ok(job)
        })())
    }

    pub(super) fn resolve_craft_floor_input(
        &mut self,
        actor: i16,
        input: &mut ItemRef,
    ) -> Result<(), &'static str> {
        let ContainerId::Floor { x, y, z, squares } = &input.container else {
            return Ok(());
        };
        let anchor = [(*x, *y)];
        let candidates = if squares.is_empty() {
            &anchor[..]
        } else {
            squares.as_slice()
        };
        for &(x, y) in candidates {
            let loose = ItemRef {
                container: ContainerId::WorldObject {
                    x,
                    y,
                    z: *z,
                    world_item_id: input.id,
                },
                id: input.id,
            };
            if self.accessible_craft_input(actor, &loose).is_ok() {
                *input = loose;
                return Ok(());
            }
        }
        Err("selected floor item is missing or out of reach")
    }

    pub(super) fn accessible_craft_input(
        &mut self,
        actor: i16,
        input: &ItemRef,
    ) -> Result<ItemRecord, &'static str> {
        let container = &input.container;
        if self.dead.contains(&actor) || !self.bodies.contains_key(&actor) {
            return Err("dressing craft requires a living player");
        }
        if !self.craft_container_allowed(actor, container) {
            return Err("dressing craft input is inaccessible");
        }
        self.lookup_medical_item(input)
            .ok_or("dressing craft input is missing")
    }

    pub(in crate::game) fn craft_container_allowed(&self, actor: i16, container: &ContainerId) -> bool {
        let accessible = match *container {
            ContainerId::PlayerInventory { player }
            | ContainerId::InventoryContainer { player, .. } => player == actor,
            ContainerId::Vehicle { .. } | ContainerId::ObjectInVehicle { .. } => self
                .vehicles
                .container_allowed(actor, self.positions.get(&actor).copied(), container),
            ContainerId::ObjectContainer { x, y, z, .. }
            | ContainerId::WorldObject { x, y, z, .. }
            | ContainerId::DeadBody { x, y, z, .. } => {
                self.near_site(actor, (x, y, i32::from(z)), 2.75)
                    && self
                        .topology
                        .container_allowed(container, self.map.as_deref())
                    && self.trough_container_allowed(container)
            }
            _ => false,
        };
        accessible && self.services.house_container_allowed(actor, container)
    }

    fn stage_dressing_inputs(
        &mut self,
        actor: i16,
        job: &Job,
    ) -> Result<
        (
            &'static str,
            ItemRecord,
            ItemRecord,
            ItemScript,
            FluidContainer,
        ),
        &'static str,
    > {
        let dirty = self.accessible_craft_input(actor, &job.dressing)?;
        let clean = self
            .inventory
            .catalog()
            .info(dirty.registry_id())
            .and_then(|info| clean_type(&info.full_type))
            .ok_or("input is not a dirty dressing")?;
        if matches!(job.bottle.container, ContainerId::WorldObject { world_item_id, .. } if world_item_id == job.bottle.id)
        {
            // Stock crafting reads the item component. Dropping the bottle moves it to the world object.
            return Err("pick up the dropped water bottle before crafting");
        }
        let bottle = self.accessible_craft_input(actor, &job.bottle)?;
        let script = &self
            .inventory
            .catalog()
            .info(bottle.registry_id())
            .ok_or("unknown fluid source")?
            .script;
        let fluid = consumption::item_fluid(&bottle, script)
            .filter(|fluid| fluid.water_source() && fluid.amount() >= WATER)
            .ok_or("dressing craft needs half a litre of water")?;
        Ok((clean, dirty, bottle, script.clone(), fluid))
    }

    pub(in crate::game) fn finish_dressing_craft(
        &mut self,
        actor: i16,
        job: Job,
    ) -> Result<(), Reject> {
        let (clean, dirty, bottle, script, mut fluid) =
            self.stage_dressing_inputs(actor, &job).map_err(refused)?;
        fluid
            .consume(WATER)
            .ok_or_else(|| refused("could not deduct dressing craft water"))?;
        let bottle = fluid
            .write_item(&bottle)
            .ok_or_else(|| refused("could not update dressing craft bottle"))?;
        let mut result = self.give_medical_item(actor, clean)?;
        let dirty_type = &self
            .inventory
            .catalog()
            .info(dirty.registry_id())
            .ok_or_else(|| refused("unknown dirty dressing"))?
            .full_type;
        let mut output = result
            .insert
            .take()
            .and_then(|item| {
                item.with_mod_data(&LuaTable(vec![(
                    LuaValue::Str(dirty_type.clone()),
                    LuaValue::Num(1.0),
                )]))
            })
            .ok_or_else(|| refused("could not record the consumed dressing"))?;
        if dirty.favorite() {
            output = output
                .with_favorite()
                .ok_or_else(|| refused("could not preserve dressing favorite"))?;
        }
        let fluid_edit = consumption::edited(job.bottle.clone(), bottle.clone());
        let floor = self.dressing_output_floor(actor, &fluid_edit, &output, &job.dressing)?;
        if let Some(floor) = &floor {
            let (x, y, z) = floor.at;
            result.container = ContainerId::Floor {
                x,
                y,
                z: z as i8,
                squares: Vec::new(),
            };
        }
        result.insert = Some(output.clone());
        let removed = ItemEdit {
            container: job.dressing.container.clone(),
            remove: Some(job.dressing.id),
            insert: None,
        };
        let (remove_kind, remove_payload) = self.craft_removal(&job.dressing)?;
        let hands = self.hands_after_edits(actor, std::slice::from_ref(&removed));
        let writes = self
            .profile_write_with_hands(actor, &self.bodies[&actor], hands)
            .into_iter()
            .collect();
        let offset = floor.as_ref().map_or((0.5, 0.5, 0.0), |floor| floor.offset);
        self.inventory.commit_item_edits_with_floor_offset(
            &[removed, fluid_edit, result.clone()],
            writes,
            offset,
        )?;
        self.send_craft_change(actor, &job.dressing.container, remove_kind, remove_payload);
        if let Some(floor) = floor {
            let (x, y, z) = floor.at;
            self.announce_m8_square(
                floor.at,
                PacketType::AddItemToMap,
                crate::game::ground_add_packet(self.inventory.world_hours(), x, y, z, floor.index, floor.offset, output),
            );
        } else {
            self.send_medical_edits(actor, vec![result]);
        }
        let stats = consumption::item_stats(
            &job.bottle.container,
            &bottle,
            &script,
        );
        self.send_craft_change(actor, &job.bottle.container, PacketType::ItemStats, stats);
        self.publish_edited_hands(actor, hands);
        self.sync_carry_change(actor);
        Ok(())
    }

    fn dressing_output_floor(
        &mut self,
        actor: i16,
        fluid_edit: &ItemEdit,
        output: &ItemRecord,
        dressing: &ItemRef,
    ) -> Result<Option<FloorOutput>, Reject> {
        if self.player_unlimited_carry(actor) {
            return Ok(None);
        }
        let (primary, secondary) = self.hands.get(&actor).copied().unwrap_or((-1, -1));
        let worn = self.worn_garments.get(&actor);
        if self.inventory.player_can_stow_craft_output(
            actor,
            fluid_edit,
            output,
            |item| {
                item == primary
                    || item == secondary
                    || worn.is_some_and(|garments| garments.iter().any(|worn| worn.item_id == item))
            },
            self.health_rules.equipped_carry_multiplier,
        )? {
            return Ok(None);
        }
        let &(px, py, pz) = self
            .positions
            .get(&actor)
            .ok_or_else(|| refused("missing craft position"))?;
        let (x, y, z) = (px.floor() as i32, py.floor() as i32, pz.floor() as i32);
        let at = (x, y, z);
        let base = self
            .inventory
            .ground_objects(x, y, z)
            .ok_or_else(|| refused("craft position has no square"))?;
        let floor = self
            .inventory
            .floor_items_in_chunk(x.div_euclid(8), y.div_euclid(8));
        let local = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, z);
        let count = floor
            .iter()
            .find(|(at, _)| *at == local)
            .map_or(0, |(_, items)| items.len());
        let same_square = matches!(dressing.container, ContainerId::WorldObject { x, y, z, world_item_id } if dressing.id == world_item_id && (x, y, i32::from(z)) == at);
        let remaining = count
            .checked_sub(usize::from(same_square))
            .ok_or_else(|| refused("dropped dressing disappeared"))?;
        let index = i32::try_from(base + remaining)
            .map_err(|_| refused("craft output index is out of range"))?;
        let offset = (px - x as f32, py - y as f32, pz - z as f32);
        Ok(Some(FloorOutput { at, offset, index }))
    }

    pub(super) fn craft_removal(&self, item: &ItemRef) -> Result<(PacketType, Vec<u8>), Reject> {
        if let ContainerId::WorldObject {
            x,
            y,
            z,
            world_item_id,
        } = item.container
        {
            if item.id == world_item_id {
                let floor = self
                    .inventory
                    .floor_items_in_chunk(x.div_euclid(8), y.div_euclid(8));
                let local = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, i32::from(z));
                let position = floor
                    .iter()
                    .find(|(at, _)| *at == local)
                    .and_then(|(_, items)| {
                        items.iter().position(|entry| entry.record.id() == item.id)
                    })
                    .ok_or_else(|| refused("dropped dressing disappeared"))?;
                let base = self
                    .inventory
                    .ground_objects(x, y, i32::from(z))
                    .ok_or_else(|| refused("dropped dressing has no square"))?;
                let index = i16::try_from(base + position)
                    .map_err(|_| refused("dropped dressing index is out of range"))?;
                return Ok((
                    PacketType::RemoveItemFromSquare,
                    encode_remove_item_from_square(x, y, z, index),
                ));
            }
        }
        Ok((
            PacketType::RemoveInventoryItemFromContainer,
            encode_remove_items(&item.container, &[item.id]),
        ))
    }

    pub(in crate::game) fn send_craft_change(
        &mut self,
        actor: i16,
        container: &ContainerId,
        packet: PacketType,
        bytes: Vec<u8>,
    ) {
        match *container {
            ContainerId::Vehicle { x, y, z, .. }
            | ContainerId::ObjectInVehicle { x, y, z, .. }
            | ContainerId::ObjectContainer { x, y, z, .. }
            | ContainerId::WorldObject { x, y, z, .. }
            | ContainerId::DeadBody { x, y, z, .. } => {
                self.announce_m8_square((x, y, i32::from(z)), packet, bytes)
            }
            _ => self.push(Target::Player(actor), packet, bytes),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_game::fixtures::store_with_failure_injection;
    use nec_persist::MemoryStore;
    use std::path::Path;

    #[test]
    fn dressing_craft_capacity_uses_the_drained_bottle_and_still_counts_the_dirty_item() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let mut inventory = data.inventory(Box::new(MemoryStore::new()), 83);
        inventory.player_joined(1, "owner", 0);
        let root = ContainerId::PlayerInventory { player: 1 };
        let make = |inventory: &nec_game::inventory::Inventory, name, id| {
            inventory
                .build_item(inventory.catalog().lookup(name).unwrap(), id)
                .unwrap()
        };
        for (id, name) in (101..109)
            .map(|id| (id, "Base.Sledgehammer"))
            .chain([(109, "Base.Hammer")])
        {
            let item = make(&inventory, name, id);
            inventory.insert_item(&root, item).unwrap();
        }
        let bottle = make(&inventory, "Base.WaterBottle", 110);
        let mut fluid = FluidContainer::filled(1.0, "BottlePlastic", "Water", 0.75).unwrap();
        inventory
            .insert_item(&root, fluid.write_item(&bottle).unwrap())
            .unwrap();
        assert!(inventory.player_carry_weight(1, |_| false, 0.3) > 50.0);
        fluid.consume(WATER).unwrap();
        let replacement = consumption::edited(
            ItemRef {
                container: root.clone(),
                id: 110,
            },
            fluid.write_item(&bottle).unwrap(),
        );
        let clean = make(&inventory, "Base.Bandage", 111);
        assert!(inventory
            .player_can_stow_craft_output(1, &replacement, &clean, |_| false, 0.3)
            .unwrap());
        let dirty = make(&inventory, "Base.BandageDirty", 112);
        inventory.insert_item(&root, dirty).unwrap();
        assert!(!inventory
            .player_can_stow_craft_output(1, &replacement, &clean, |_| false, 0.3)
            .unwrap());
    }

    #[test]
    fn loose_dressing_craft_drops_overflow_after_removing_the_selected_object() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 82));
        game.set_world(data.world.clone());
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        let (x, y) = (10760, 9426);
        game.positions
            .insert(1, (x as f32 + 0.25, y as f32 + 0.75, 0.0));
        let root = ContainerId::PlayerInventory { player: 1 };
        let make = |game: &Game, name, id| {
            game.inventory
                .build_item(game.inventory.catalog().lookup(name).unwrap(), id)
                .unwrap()
        };
        let control = make(&game, "Base.Hammer", 110);
        let dirty = make(&game, "Base.BandageDirty", 111)
            .with_favorite()
            .unwrap();
        let bottle = make(&game, "Base.WaterBottle", 112);
        let fluid = FluidContainer::filled(1.0, "BottlePlastic", "Water", 1.0).unwrap();
        game.inventory
            .insert_item(&root, fluid.write_item(&bottle).unwrap())
            .unwrap();
        for id in 120..130 {
            let ballast = make(&game, "Base.Sledgehammer", id);
            game.inventory.insert_item(&root, ballast).unwrap();
        }
        game.inventory
            .drop_on_ground(x, y, 0, control, (0.37, 0.42, 0.0))
            .unwrap();
        let index = game
            .inventory
            .drop_on_ground(x, y, 0, dirty, (0.25, 0.75, 0.0))
            .unwrap();
        let loose_bottle = fluid
            .write_item(&make(&game, "Base.WaterBottle", 113))
            .unwrap();
        game.inventory
            .drop_on_ground(x, y, 0, loose_bottle, (0.27, 0.63, 0.0))
            .unwrap();
        let mut dressing = ItemRef {
            container: ContainerId::Floor {
                x: x - 1,
                y,
                z: 0,
                squares: vec![(x - 1, y), (x, y)],
            },
            id: 111,
        };
        game.resolve_craft_floor_input(1, &mut dressing).unwrap();
        assert_eq!(
            dressing.container,
            ContainerId::WorldObject {
                x,
                y,
                z: 0,
                world_item_id: 111
            }
        );
        let job = Job {
            dressing,
            bottle: ItemRef {
                container: root,
                id: 112,
            },
        };
        let with_loose_bottle = Job {
            dressing: job.dressing.clone(),
            bottle: ItemRef {
                container: ContainerId::WorldObject {
                    x,
                    y,
                    z: 0,
                    world_item_id: 113,
                },
                id: 113,
            },
        };
        assert_eq!(
            game.stage_dressing_inputs(1, &with_loose_bottle).err(),
            Some("pick up the dropped water bottle before crafting"),
        );
        game.outbox.clear();
        fail_next();
        assert!(game.finish_dressing_craft(1, job.clone()).is_err());
        assert!(game.lookup_medical_item(&job.dressing).is_some());
        assert!(game.outbox.is_empty());
        assert_eq!(
            FluidContainer::from_item(&game.lookup_medical_item(&job.bottle).unwrap())
                .unwrap()
                .amount(),
            1.0
        );
        game.finish_dressing_craft(1, job.clone()).unwrap();
        assert!(game.lookup_medical_item(&job.dressing).is_none());
        let packets: Vec<_> = game
            .outbox
            .iter()
            .filter(|event| {
                matches!(
                    event.kind,
                    PacketType::RemoveItemFromSquare | PacketType::AddItemToMap
                )
            })
            .collect();
        assert_eq!(packets.len(), 2);
        assert_eq!(packets[0].kind, PacketType::RemoveItemFromSquare);
        assert_eq!(
            packets[0].payload,
            encode_remove_item_from_square(x, y, 0, index as i16)
        );
        let add = nec_proto::world_item::AddItemToMap::decode(&packets[1].payload).unwrap();
        assert_eq!((add.x, add.y, add.z), (x, y, 0));
        assert_eq!(add.object_index, index + 1);
        assert_eq!((add.object.xoff, add.object.yoff), (0.25, 0.75));
        assert!(add.object.item.favorite());
        let floor = game
            .inventory
            .floor_items_in_chunk(x.div_euclid(8), y.div_euclid(8));
        let tiles = &floor
            .iter()
            .find(|(at, _)| *at == (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8, 0))
            .unwrap()
            .1;
        assert_eq!(
            tiles
                .iter()
                .map(|item| item.record.id())
                .collect::<Vec<_>>(),
            [110, 113, add.object.item.id()]
        );
        assert_eq!(tiles[2].offset, (0.25, 0.75, 0.0));
        let volume = FluidContainer::from_item(&game.lookup_medical_item(&job.bottle).unwrap())
            .unwrap()
            .amount();
        assert_eq!(volume, 0.5);
    }

    #[test]
    fn dressing_craft_commits_the_water_and_favorite_result_once() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&assets, "Muldraugh, KY").unwrap();
        let (store, fail_next) = store_with_failure_injection(Box::new(MemoryStore::new()));
        let mut game = Game::new(data.inventory(store, 81));
        game.prepare_character(1, "owner", 0, &[], &[], &[])
            .unwrap();
        let root = ContainerId::PlayerInventory { player: 1 };
        let dirty = game
            .inventory
            .build_item(
                game.inventory
                    .catalog()
                    .lookup("Base.DenimStripsDirty")
                    .unwrap(),
                101,
            )
            .unwrap()
            .with_favorite()
            .unwrap();
        let bottle = game
            .inventory
            .build_item(
                game.inventory.catalog().lookup("Base.WaterBottle").unwrap(),
                102,
            )
            .unwrap();
        let bottle = FluidContainer::filled(1.0, "BottlePlastic", "Water", 1.0)
            .unwrap()
            .write_item(&bottle)
            .unwrap();
        game.inventory.insert_item(&root, dirty).unwrap();
        game.inventory.insert_item(&root, bottle).unwrap();
        let job = Job {
            dressing: ItemRef {
                container: root.clone(),
                id: 101,
            },
            bottle: ItemRef {
                container: root.clone(),
                id: 102,
            },
        };
        let output = |game: &mut Game| {
            let items = game.inventory.items_in(&root).unwrap();
            let volume =
                FluidContainer::from_item(items.iter().find(|item| item.id() == 102).unwrap())
                    .unwrap()
                    .amount();
            let dressing = items.iter().find(|item| item.id() != 102).unwrap();
            (
                game.inventory
                    .catalog()
                    .info(dressing.registry_id())
                    .unwrap()
                    .full_type
                    .clone(),
                dressing.favorite(),
                volume,
            )
        };
        fail_next();
        assert!(game.finish_dressing_craft(1, job.clone()).is_err());
        assert_eq!(
            output(&mut game),
            ("Base.DenimStripsDirty".into(), true, 1.0)
        );
        game.finish_dressing_craft(1, job.clone()).unwrap();
        assert_eq!(output(&mut game), ("Base.DenimStrips".into(), true, 0.5));
        assert!(game.finish_dressing_craft(1, job).is_err());
        assert_eq!(output(&mut game), ("Base.DenimStrips".into(), true, 0.5));
    }
}
