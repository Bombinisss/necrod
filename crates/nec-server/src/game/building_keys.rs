use super::{Effect, Game, Target};
use nec_game::{building_keys, inventory::Reject, object_state};
use nec_persist::{Key, StoreWrite};
use nec_proto::inventory::{DoorSync, SyncIsoObject};
use nec_proto::chunk::ObjectPos;
use nec_proto::map_object::{DoorBody, ObjectBody};
use nec_proto::timed_action::ObjectRef;
use nec_proto::PacketType;
use nec_world::{BuildingId, Chunk, DoorKind, DoorTile, ObjectClass, Room, WorldMap};
use nec_world::tiles::DoorEdge;
use std::sync::Arc;

pub(super) struct DoubleDoorMove {
    pub(super) origin: ObjectRef,
    pub(super) to: (i32, i32, i32),
    pub(super) active_sprite: i32,
    pub(super) open: bool,
    pub(super) north: bool,
}

fn order_key((x, y, z): (i32, i32, i32)) -> String {
    format!("gate-order/{x}/{y}/{z}")
}

// IsoDoor appends the most recently opened leaf last. Store the order together
// with the items that preceded each leaf. Skip leaves that subsequently closed.
fn panel_order(order: &[(i32, i32, i16, Vec<i32>)], origin: ObjectRef) -> (usize, i32, i32, i16) {
    let pos = order.iter().position(|(x, y, slot, _)| (*x, *y, *slot) == (origin.x, origin.y, origin.index));
    (pos.unwrap_or(usize::MAX), origin.y, origin.x, origin.index)
}

fn preceding_items(order: &[(i32, i32, i16, Vec<i32>)], origin: ObjectRef) -> Option<usize> {
    order.get(panel_order(order, origin).0).map(|row| row.3.len())
}

fn projected_panel(origins: &[ObjectRef], order: &[(i32, i32, i16, Vec<i32>)],
    index: usize, prefix: usize, floor: usize) -> Option<ObjectRef> {
    origins.iter().enumerate().find_map(|(slot, &origin)| {
        let before = preceding_items(order, origin).unwrap_or(floor).min(floor);
        (index == prefix + slot + before).then_some(origin)
    })
}

fn remove_moved_door_state(states: &mut Vec<(i16, i16, Vec<u8>)>, origin: ObjectRef) {
    let xyz = (origin.x.rem_euclid(8) + origin.y.rem_euclid(8) * 8 + i32::from(origin.z) * 64) as i16;
    states.retain_mut(|(at, index, _)| {
        if *at != xyz { return true; }
        if *index == origin.index { return false; }
        *index -= i16::from(*index > origin.index);
        true
    });
}

impl Game {
    pub(crate) fn project_double_door_chunk(
        &self,
        (wx, wy): (i32, i32),
        chunk: &Chunk,
        states: &mut Vec<(i16, i16, Vec<u8>)>,
        dynamic: &mut Vec<super::topology::DynamicChunkObject>,
    ) -> Option<Chunk> {
        let tiles = self.map.as_ref()?.tiles();
        let mut moves = Vec::new();
        for sy in wy - 1..=wy + 1 {
            for sx in wx - 1..=wx + 1 {
                moves.extend(self.double_door_moves_from(sx, sy).into_iter().filter(|movement| {
                    (sx, sy) == (wx, wy)
                        || (movement.to.0.div_euclid(8), movement.to.1.div_euclid(8)) == (wx, wy)
                }));
            }
        }
        let mut terrain = None;
        // Reverse index order keeps every removal addressed to its original slot.
        moves.sort_by_key(|movement| std::cmp::Reverse(movement.origin.index));
        for movement in &moves {
            let origin = movement.origin;
            if (origin.x.div_euclid(8), origin.y.div_euclid(8)) != (wx, wy) {
                continue;
            }
            let (x, y, z) = (origin.x.rem_euclid(8) as u8, origin.y.rem_euclid(8) as u8, i32::from(origin.z));
            let Some(square) = terrain.get_or_insert_with(|| chunk.clone()).squares.iter_mut()
                .find(|square| (square.x, square.y, square.z) == (x, y, z))
            else { continue };
            let removed = origin.index as usize;
            square.sprites.remove(removed);
            square.object_attachments.retain_mut(|(index, _)| {
                if *index == removed { return false; }
                *index -= usize::from(*index > removed);
                true
            });
            if let Some((index, _)) = &mut square.floor_overlays {
                *index -= usize::from(*index > removed);
            }
            remove_moved_door_state(states, origin);
            dynamic.retain_mut(|(pos, _, _)| {
                if (pos.x, pos.y, pos.z) != (x, y, z) { return true; }
                if pos.index == removed { return false; }
                pos.index -= usize::from(pos.index > removed);
                true
            });
        }
        // The wire order and the index used by door_action_origin must agree
        // even when different gates project into one square.
        moves.sort_by_key(|m| m.to);
        for group in moves.chunk_by_mut(|a, b| a.to == b.to) {
            if group.len() > 1 {
                let order = self.inventory.gate_layout(group[0].to);
                group.sort_by_key(|m| panel_order(&order, m.origin));
            }
        }
        for movement in moves {
            let (x, y, z) = movement.to;
            if (x.div_euclid(8), y.div_euclid(8)) != (wx, wy) {
                continue;
            }
            let origin = movement.origin;
            let Some(ObjectClass::Door(door)) = self.object_of(&origin) else { continue };
            let at = (origin.x, origin.y, i32::from(origin.z));
            let (open, locked, locked_by_key, key_id) = self.door_state(at, origin.index, &door);
            let mut body = DoorBody::new(door.north, door.health,
                if open { door.closed_sprite } else { movement.active_sprite },
                if open { movement.active_sprite } else { door.open_sprite });
            body.preceding_items = preceding_items(&self.inventory.gate_layout(movement.to), origin);
            body.open = open;
            body.locked = locked;
            body.locked_by_key = locked_by_key;
            body.key_id = key_id;
            body.health = object_state::door_health_of(self.inventory.store(), at, origin.index)
                .unwrap_or(door.health);
            let (x, y) = (x.rem_euclid(8) as u8, y.rem_euclid(8) as u8);
            let Some(square) = terrain.as_ref().unwrap_or(chunk).squares.iter()
                .find(|square| (square.x, square.y, square.z) == (x, y, z))
            else { continue };
            let index = dynamic.iter().filter(|(pos, _, _)| (pos.x, pos.y, pos.z) == (x, y, z))
                .map(|(pos, _, _)| pos.index + 1)
                .fold(square.sprites.len(), usize::max);
            dynamic.push((ObjectPos { x, y, z, index }, movement.active_sprite, ObjectBody::Door(body)));
        }
        // The end panels remain on their authored squares. Embed their open
        // appearance even when the saved door has no key or health override.
        for square in &terrain.as_ref().unwrap_or(chunk).squares {
            let z = square.z;
            let xyz = i16::from(square.x) + i16::from(square.y) * 8 + z as i16 * 64;
            for &(_, index, ref state) in states.iter().filter(|(at, _, _)| *at == xyz) {
                let Ok(index) = usize::try_from(index) else { continue };
                let Some(&sprite) = square.sprites.get(index) else { continue };
                let Some(part) = tiles.double_door_part(sprite) else { continue };
                if part.offset(false) != part.offset(true)
                    || !matches!(state.len(), 11 | 15)
                    || state[4] == 0
                    || !state.starts_with(&nec_proto::inventory::java_string_hash(object_state::DOOR).to_be_bytes())
                    || dynamic.iter().any(|(pos, _, _)| (pos.x, pos.y, pos.z, pos.index) == (square.x, square.y, z, index))
                {
                    continue;
                }
                let mut body = nec_game::map_objects::with_stored_state(
                    nec_game::map_objects::object_body(tiles.class_of(sprite)), state,
                );
                if let ObjectBody::Door(door) = &mut body {
                    door.open = true;
                    door.locked = state[5] != 0;
                    door.locked_by_key = state[6] != 0;
                    door.open_sprite = part.open_sprite;
                }
                dynamic.push((ObjectPos { x: square.x, y: square.y, z, index }, part.open_sprite, body));
            }
        }
        terrain
    }

    pub(super) fn projected_chunk_state_response(&mut self, wx: i32, wy: i32) -> Option<Vec<u8>> {
        let mut states = self.inventory.store().object_states(wx, wy);
        // IsoDoor.saveState writes lockedByKey before checkKeyId promotes a
        // newly keyed exterior lock. Only subsequent requests see that change.
        let mut writes = Vec::new();
        for (xyz, object, value) in &states {
            if let Some(promoted) = object_state::resolved_door_lock(value) {
                let key = Key::ObjectState { wx, wy, xyz: *xyz, object: *object };
                writes.push(StoreWrite::put(key, promoted));
            }
        }
        if !writes.is_empty() {
            if let Err(error) = self.inventory.store_mut().commit(&writes) {
                eprintln!("could not save resolved door locks in ({wx},{wy}): {error}");
            }
        }
        let mut moves = self.double_door_moves_from(wx, wy);
        moves.sort_by_key(|movement| std::cmp::Reverse(movement.origin.index));
        for movement in moves {
            remove_moved_door_state(&mut states, movement.origin);
        }
        object_state::chunk_response_for_states(wx, wy, states)
    }

    pub fn set_world(&mut self, world: Arc<WorldMap>) {
        self.reset_redistribution_collision();
        self.vehicles.clear_road_water();
        self.discovery = Default::default();
        self.replenishment = Default::default();
        self.map = Some(world);
    }

    pub(super) fn mark_visited_room(&mut self, x: i32, y: i32, z: i32) {
        let Some((cell, room)) = self
            .map
            .as_ref()
            .and_then(|world| world.room_id_at(x, y, z))
        else {
            return;
        };
        if self.visited_rooms.contains(&(cell, room)) {
            return;
        }
        if let Some(id) = self.map.as_ref().and_then(|map| map.building_id_at(x, y, z)) {
            if let Err(error) = self.note_stash_visit(id) {
                eprintln!("saving building visit: {error}");
                return;
            }
        }
        let name = room_visit(cell, room);
        let store = self.inventory.store_mut();
        if store.meta(&name).is_some() || store.set_meta(&name, &[1]).is_ok() {
            self.visited_rooms.insert((cell, room));
        }
    }

    pub(super) fn stage_spawn_building_exploration(&self, player: i16, writes: &mut Vec<StoreWrite>) {
        let Some(&(x, y, z)) = self.positions.get(&player) else { return };
        let Some(world) = &self.map else { return };
        let Some(building) = world.building_id_at(x.floor() as i32, y.floor() as i32, z.floor() as i32)
        else { return };
        for (index, _) in world.building_rooms(building) {
            let key = Key::Meta(room_visit(building.cell, index));
            if self.inventory.store().get(&key).is_none() {
                writes.push(StoreWrite::put(key, vec![1]));
            }
        }
    }

    pub(super) fn assign_zombie_key(&mut self, zombie: &nec_proto::zombie::ZombiePacket) {
        self.assign_key_before_exploration(zombie, None);
    }

    pub(super) fn assign_key_before_exploration(
        &mut self,
        zombie: &nec_proto::zombie::ZombiePacket,
        exploring: Option<nec_world::BuildingId>,
    ) {
        let threshold = building_keys::threshold(self.sandbox.loot_rates.key());
        if threshold == 0.0 || !building_keys::roll_spawn(&mut self.key_rng, threshold) {
            return;
        }
        let (_, index, _) = nec_game::outfit_table::unpack(zombie.outfit_id);
        let Some(outfit) = self
            .outfits
            .as_ref()
            .and_then(|(_, table)| table.name_at(index as usize))
        else {
            return;
        };
        if zombie.outfit_id == 0 || !building_keys::outfit_eligible(outfit) {
            return;
        }
        let Some(world) = self.map.as_ref() else {
            return;
        };
        let level = i32::from(zombie.z.unwrap_or(0));
        let indoors = world.building_id_at(zombie.x.floor() as i32, zombie.y.floor() as i32, level);
        let Some(building) = indoors.or_else(|| world.nearest_building(zombie.x, zombie.y)) else {
            return;
        };
        let rooms = world.building_rooms(building);
        if rooms.is_empty() {
            return;
        }
        let names: Vec<_> = rooms.iter().map(|(_, room)| room.name.as_str()).collect();
        if !building_keys::building_eligible(outfit, &names) {
            return;
        }
        if indoors.is_some() {
            let Some((_, index)) =
                world.room_id_at(zombie.x.floor() as i32, zombie.y.floor() as i32, level)
            else {
                return;
            };
            if rooms
                .iter()
                .find(|(id, _)| *id == index)
                .is_none_or(|(_, room)| !building_keys::room_eligible(outfit, &room.name))
            {
                return;
            }
        }
        // RBTrashed calls addCorpse before setAllExplored. The durable
        // story decision already contains this building's exploration.
        if indoors.is_none()
            && Some(building) != exploring
            && rooms.iter().all(|(index, _)| {
                self.inventory
                    .store()
                    .meta(&room_visit(building.cell, *index))
                    .is_some()
            })
        {
            return;
        }
        let free_room = self.loaded_room_with_free_square(world, &rooms);
        if indoors.is_none() && free_room.is_none() {
            return;
        }
        let lock =
            match building_keys::lock_id(self.inventory.store_mut(), building, self.zombie_seed) {
                Ok(lock) => lock,
                Err(error) => {
                    eprintln!("m5: could not allocate a lock for {building:?}: {error}");
                    return;
                }
            };
        let ring = (self.key_rng.below(100) as f32) < threshold;
        let name = free_room.and_then(|room| self.key_names.for_room(&names, room));
        if let Some(key) = self
            .inventory
            .mint_building_key(lock, ring, name.as_deref())
        {
            self.zombie_keys.insert(zombie.id, key);
        }
    }

    pub(super) fn loaded_room_with_free_square<'a>(
        &self,
        world: &WorldMap,
        rooms: &'a [(usize, Room)],
    ) -> Option<&'a str> {
        for (_, room) in rooms {
            for &(x, y, width, height) in &room.rectangles {
                if width <= 0 || height <= 0 {
                    continue;
                }
                for wy in y.div_euclid(8)..=(y + height - 1).div_euclid(8) {
                    for wx in x.div_euclid(8)..=(x + width - 1).div_euclid(8) {
                        if !self.spawned_chunks.contains(&(wx, wy)) {
                            continue;
                        }
                        if world.chunk(wx, wy).is_some_and(|chunk| {
                            chunk.squares.iter().any(|square| {
                                let sx = wx * 8 + i32::from(square.x);
                                let sy = wy * 8 + i32::from(square.y);
                                square.z == room.level
                                    && (x..x + width).contains(&sx)
                                    && (y..y + height).contains(&sy)
                                    && world.tiles().is_walkable_floor(&square.sprites)
                            })
                        }) {
                            return Some(&room.name);
                        }
                    }
                }
            }
        }
        None
    }

    /// Initialize authored apertures before sending their first chunk. Saved
    /// states keep their original result when the sandbox option changes.
    pub fn prepare_chunk_apertures(
        &mut self,
        wx: i32,
        wy: i32,
        chunk: &Chunk,
    ) -> std::io::Result<()> {
        let Some(world) = self.map.clone() else {
            return Ok(());
        };
        let existing: std::collections::HashSet<_> = self
            .inventory
            .store()
            .object_states(wx, wy)
            .into_iter()
            .map(|(square, index, _)| (square, index))
            .collect();
        let mut writes = Vec::new();
        for square in &chunk.squares {
            let at = (
                wx * 8 + i32::from(square.x),
                wy * 8 + i32::from(square.y),
                square.z,
            );
            for (index, sprite) in square.sprites.iter().enumerate() {
                if self.fires.burnt_sprite(at, index).is_some() {
                    continue;
                }
                let Ok(index) = i16::try_from(index) else {
                    continue;
                };
                let square_index =
                    i16::from(square.x) + 8 * i16::from(square.y) + 64 * square.z as i16;
                let recorded = existing.contains(&(square_index, index));
                match world.tiles().class_of(*sprite) {
                    Some(ObjectClass::Door(door)) => {
                        if let Some(state) = self.prepare_building_door(&world, at, index, door)? {
                            let store = self.inventory.store();
                            writes.push(object_state::door_with_sheet(
                                at, index, state,
                                Some(object_state::door_health_of(store, at, index).unwrap_or(door.health)),
                                object_state::door_flags(store, at, index),
                            ));
                        }
                    }
                    Some(ObjectClass::Window(window)) if !recorded => {
                        let (x, y, z) = at;
                        let house = world.building_id_at(x, y, z).or_else(|| {
                            if window.north {
                                world.building_id_at(x, y - 1, z)
                            } else {
                                world.building_id_at(x - 1, y, z)
                            }
                        });
                        let damage = window.authored_damage(*sprite);
                        let open = damage.is_none() && !window.perma_locked
                            && self.aperture_rng(at, index ^ 0x4000).below(80) == 0
                            && !self.aperture_is_barricaded(at, window.north)
                            && if let Some(id) = house {
                                self.basic_house(&world, id)?
                            } else {
                                false
                            };
                        if let Some(id) = house.filter(|_| open) {
                            writes.push(StoreWrite::put(Self::building_alarm_key(id), vec![1]));
                        }
                        let locked = !open
                            && self.aperture_rng(at, index).below(100)
                                < window_lock_chance(self.sandbox.locked_houses);
                        writes.push(object_state::window_sync_write(
                            at,
                            index,
                            &nec_proto::map_object::WindowSync {
                                open,
                                destroyed: damage.is_some(),
                                locked,
                                perma_locked: window.perma_locked,
                                glass_removed: damage.unwrap_or(false),
                                health: nec_game::map_objects::WINDOW_HEALTH,
                            },
                        ));
                    }
                    Some(ObjectClass::Curtain { north, .. }) if !recorded => {
                        let (x, y, z) = at;
                        let Some(id) = world.building_id_at(x, y, z) else {
                            continue;
                        };
                        if self.aperture_rng(at, index ^ 0x2000).below(15) == 0
                            && self.basic_house(&world, id)?
                        {
                            let window = |s: &i32| matches!(world.tiles().class_of(*s),Some(ObjectClass::Window(w)) if w.north==*north);
                            if square.sprites.iter().any(window)
                                || world
                                    .square(x + i32::from(!north), y + i32::from(*north), z)
                                    .is_some_and(|s| s.sprites.iter().any(window))
                            {
                                writes.push(object_state::curtain_write(at, index, false));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if !writes.is_empty() {
            self.inventory.store_mut().commit(&writes)?;
        }
        Ok(())
    }

    // RandomizedBuildingBase chooses once per building, even if a later
    // chunk is streamed after the player has entered the house.
    pub(super) fn basic_house(
        &mut self,
        world: &WorldMap,
        id: BuildingId,
    ) -> std::io::Result<bool> {
        let marker = format!("story:basic:{}:{}:{}", id.cell.0, id.cell.1, id.index);
        if let Some(record) = self.inventory.store().try_meta(&marker)? {
            return Ok(record == [1]);
        }
        let rooms = world.building_rooms(id);
        let has = |name| rooms.iter().any(|(_, r)| r.name == name);
        let eligible = self.house_roll(id).0 == super::special_buildings::Story::Basic
            && rooms.len() <= 500
            && has("bedroom")
            && has("bathroom")
            && (has("kitchen") || has("livingroom"))
            && !self.is_registered_spawn_building(id)
            && !self.positions.values().any(|&(x, y, z)| {
                world.building_id_at(x.floor() as i32, y.floor() as i32, z.floor() as i32)
                    == Some(id)
            })
            && !rooms.iter().any(|(i, _)| {
                self.inventory
                    .store()
                    .meta(&room_visit(id.cell, *i))
                    .is_some()
            });
        self.inventory
            .store_mut()
            .set_meta(&marker, &[u8::from(eligible)])?;
        Ok(eligible)
    }

    pub(super) fn aperture_rng(&self, (x, y, z): (i32, i32, i32), index: i16) -> nec_game::loot::Rng {
        let square = (u64::from(x as u32) << 32) | u64::from(y as u32);
        let object = (u64::from(z as u32) << 16) | u64::from(index as u16);
        nec_game::loot::Rng::new(
            self.zombie_seed ^ square ^ object.wrapping_mul(0x9e37_79b9_7f4a_7c15),
        )
    }

    pub(super) fn prepare_building_door(
        &mut self,
        world: &WorldMap,
        at: (i32, i32, i32),
        index: i16,
        door: &DoorTile,
    ) -> std::io::Result<Option<(bool, bool, bool, i32)>> {
        let saved = object_state::door_of(self.inventory.store(), at, index);
        if saved.is_some_and(|(_, _, _, key)| key != -1) {
            return Ok(None);
        }
        let (x, y, z) = at;
        let first = world.building_id_at(x, y, z);
        let opposite = if door.north {
            world.building_id_at(x, y - 1, z)
        } else {
            world.building_id_at(x - 1, y, z)
        };
        let building = door_building(first, opposite, door.force_locked);
        if saved.is_some() && building.is_none() {
            return Ok(None);
        }
        let key = if let Some(building) = building {
            building_keys::lock_id(self.inventory.store_mut(), building, self.zombie_seed)?
        } else {
            -1
        };
        let toggle = saved.is_none()
            && door.kind == DoorKind::Plain
            && first == opposite
            && self.aperture_rng(at, index ^ 0x1000).below(100) <= 65
            && !self.aperture_is_barricaded(at, door.north)
            && if let Some(id) = first {
                self.basic_house(world, id)?
            } else {
                false
            };
        let (open, locked, by_key, _) = saved.unwrap_or_else(|| {
            self.initial_door_state(at, index, door, toggle)
        });
        Ok(Some((open, locked, by_key || saved.is_some() && locked && key != -1, key)))
    }

    pub(super) fn initial_door_state(
        &self, at: (i32, i32, i32), index: i16, door: &DoorTile, toggle: bool,
    ) -> (bool, bool, bool, i32) {
        // CellLoader overrides IsoDoor's random lock for multi-panel doors.
        match door.kind {
            DoorKind::Double => return (door.open, false, false, -1),
            DoorKind::Garage => return (door.open, !door.open, false, -1),
            DoorKind::Plain => {}
        }
        let mut rng = self.aperture_rng(at, index);
        let locked = !door.open
            && (door.force_locked
                || rng.below(100) < door_lock_chance(self.sandbox.locked_houses));
        let by_key = locked && (door.force_locked || rng.below(3) == 0);
        (door.open ^ toggle, locked, by_key, -1)
    }

    pub(super) fn can_use_lock(&mut self, online_id: i16, at: ObjectRef, key: i32) -> bool {
        let Some((x, y, z)) = self.positions.get(&online_id).copied() else {
            return false;
        };
        let (dx, dy) = (x - (at.x as f32 + 0.5), y - (at.y as f32 + 0.5));
        if z.floor() as i8 != at.z || dx.abs() > 2.0 || dy.abs() > 2.0 {
            return false;
        }
        self.inventory.has_building_key(online_id, key)
            || self.map.as_ref().is_some_and(|world| {
                world
                    .room_id_at(x.floor() as i32, y.floor() as i32, z.floor() as i32)
                    .is_some()
            })
    }

    pub(super) fn door_within_reach(&self, actor: i16, at: ObjectRef) -> bool {
        self.positions.get(&actor).is_some_and(|&(x, y, z)| {
            z.floor() as i8 == at.z
                && (x - (at.x as f32 + 0.5)).abs() <= 2.0
                && (y - (at.y as f32 + 0.5)).abs() <= 2.0
        })
    }

    // ISOpenCloseDoor.complete succeeds even when IsoDoor refuses the toggle.
    // Send the attempt flags so the native client plays its feedback.
    pub(super) fn finish_door_attempt(&mut self, actor: i16, id: i8, target: ObjectRef) -> Result<(), Reject> {
        let at = self.door_action_origin(target);
        let Some(ObjectClass::Door(door)) = self.object_of(&at) else {
            return Err(Reject::Unsupported("missing door"));
        };
        let square = (at.x, at.y, i32::from(at.z));
        let (open, locked, by_key, key) = self.door_state(square, at.index, &door);
        let blocked = self.aperture_is_barricaded(square, door.north);
        let custom = object_state::custom_locked(self.inventory.store(), square, at.index);
        let denied = !blocked && !open && (locked || by_key || custom) && !match door.kind {
            DoorKind::Garage => self.can_open_locked_garage(actor, at, &door),
            _ => self.can_open_authored_lock(actor, at, &door, key),
        };
        if !blocked && !denied {
            return self.toggle_door(actor, id, target);
        }
        if !self.door_within_reach(actor, target) || !self.house_interaction_allowed(actor, at.x, at.y) {
            return Err(Reject::Unsupported("door is unreachable or protected"));
        }
        let health = object_state::door_health_of(self.inventory.store(), square, at.index).unwrap_or(door.health);
        let locked_by_key = by_key || (denied && (!custom || locked) && key != -1);
        if locked_by_key != by_key {
            object_state::set_door_status(self.inventory.store_mut(), square, at.index,
                (open, locked, locked_by_key, key), None)
                .map_err(|error| Reject::Storage(error.to_string()))?;
        }
        let body = DoorSync {
            open, locked, locked_by_key, health, last_player: actor, has_parts: false,
            was_trying_toggle_locked: denied, was_trying_toggle_barricaded: blocked,
        };
        let packet = SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_DOOR,
            x: target.x, y: target.y, z: target.z.into(), index: target.index as i8,
            exist: 1, state: 0, body: body.encode(),
        };
        self.push(Target::Near, PacketType::SyncIsoObject, packet.encode());
        self.complete_smoking_door_toggle(actor, id, square);
        Ok(())
    }

    pub(super) fn can_open_authored_lock(
        &mut self,
        actor: i16,
        door_ref: ObjectRef,
        door: &DoorTile,
        key: i32,
    ) -> bool {
        let Some(&(x, y, z)) = self.positions.get(&actor) else {
            return false;
        };
        if z.floor() as i8 != door_ref.z
            || (x - (door_ref.x as f32 + 0.5)).abs() > 2.0
            || (y - (door_ref.y as f32 + 0.5)).abs() > 2.0
        {
            return false;
        }
        // IsoDoor.ToggleDoorActual checks CustomLock after the ordinary
        // inside/admin unlocks, and still requires the matching key.
        if object_state::custom_locked(self.inventory.store(),
            (door_ref.x, door_ref.y, door_ref.z.into()), door_ref.index)
        {
            return key != -1 && self.inventory.has_building_key(actor, key);
        }
        if self.has_capability(actor, "CanOpenLockedDoors")
            || (key != -1 && self.inventory.has_building_key(actor, key))
        {
            return true;
        }
        let Some(world) = &self.map else { return false };
        if world.tiles().is_hoppable(door.closed_sprite, door.north) {
            return true;
        }
        if door.force_locked {
            return false;
        }
        let floor = i32::from(door_ref.z);
        let room = world.room_id_at(x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let opposite = (
            door_ref.x - i32::from(!door.north),
            door_ref.y - i32::from(door.north),
        );
        room.is_some_and(|room| {
            world.room_id_at(door_ref.x, door_ref.y, floor) == Some(room)
                || world.room_id_at(opposite.0, opposite.1, floor) == Some(room)
        })
    }

    pub(super) fn judge_door_lock(
        &mut self,
        online_id: i16,
        at: Option<ObjectRef>,
        lock: Option<bool>,
    ) -> Result<Effect, &'static str> {
        let (Some(at), Some(lock)) = (at, lock) else {
            return Err("it names no valid door and lock state");
        };
        let Some(ObjectClass::Door(door)) = self.object_of(&at) else {
            return Err("the object is not a door");
        };
        let (_, _, _, key) = self.door_state((at.x, at.y, at.z.into()), at.index, &door);
        if key == -1 || object_state::custom_locked(self.inventory.store(), (at.x, at.y, at.z.into()), at.index)
            || !self.can_use_lock(online_id, at, key) {
            return Err("player cannot use the door lock");
        }
        Ok(Effect::DoorLock(at, lock))
    }

    pub(super) fn change_lock(
        &mut self,
        online_id: i16,
        at: ObjectRef,
        locked: bool,
    ) -> Result<(), Reject> {
        if !self.house_interaction_allowed(online_id, at.x, at.y) {
            return Err(Reject::Unsupported("safehouse interaction denied"));
        }
        let Some(ObjectClass::Door(door)) = self.object_of(&at) else {
            return Err(Reject::Unsupported("missing door"));
        };
        let square = (at.x, at.y, i32::from(at.z));
        let (open, was_locked, by_key, key) = self.door_state(square, at.index, &door);
        if key == -1 || object_state::custom_locked(self.inventory.store(), square, at.index)
            || !self.can_use_lock(online_id, at, key) {
            return Err(Reject::Unsupported("player cannot use the door lock"));
        }
        if was_locked == locked && by_key == locked {
            return Ok(());
        }
        self.save_and_relay_door(online_id, at, door.health, key, (open, locked, locked))?;
        Ok(())
    }

    pub(super) fn save_and_relay_door(
        &mut self,
        online_id: i16,
        at: ObjectRef,
        health: i32,
        key: i32,
        (open, locked, by_key): (bool, bool, bool),
    ) -> Result<(), Reject> {
        let z = i32::from(at.z);
        let square = (at.x, at.y, z);
        let health = object_state::door_health_of(self.inventory.store(), square, at.index)
            .unwrap_or(health);
        object_state::set_door_status(
            self.inventory.store_mut(),
            square,
            at.index,
            (open, locked, by_key, key),
            None,
        )
        .map_err(|error| Reject::Storage(error.to_string()))?;
        self.invalidate_redistribution_collision(square);
        let body = DoorSync {
            open,
            locked,
            locked_by_key: by_key,
            was_trying_toggle_locked: false,
            was_trying_toggle_barricaded: false,
            health,
            last_player: online_id,
            has_parts: false,
        };
        let packet = SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_DOOR,
            x: at.x,
            y: at.y,
            z,
            index: at.index as i8,
            exist: 1,
            state: 0,
            body: body.encode(),
        };
        self.push(Target::Near, PacketType::SyncIsoObject, packet.encode());
        Ok(())
    }

    /// Inner panels whose saved state differs from their authored placement.
    pub(super) fn double_door_moves_from(
        &self,
        wx: i32,
        wy: i32,
    ) -> Vec<DoubleDoorMove> {
        let Some(map) = self.map.as_ref() else { return Vec::new() };
        let door_hash = nec_proto::inventory::java_string_hash(object_state::DOOR).to_be_bytes();
        let mut chunk = None;
        let mut moves = Vec::new();
        for (xyz, index, state) in self.inventory.store().object_states(wx, wy) {
            if !matches!(state.len(), 11 | 15) || state[..4] != door_hash {
                continue;
            }
            let Some(chunk) = chunk.get_or_insert_with(|| map.chunk(wx, wy)) else { break };
            let x = xyz.rem_euclid(8) as u8;
            let y = (xyz.div_euclid(8).rem_euclid(8)) as u8;
            let z = i32::from(xyz.div_euclid(64));
            let Some(square) = chunk.squares.iter().find(|sq| (sq.x, sq.y, sq.z) == (x, y, z))
            else { continue };
            let Ok(index) = usize::try_from(index) else { continue };
            let Some(&sprite) = square.sprites.get(index) else { continue };
            let Some(part) = map.tiles().authored_gate_part(sprite) else { continue };
            let Some(ObjectClass::Door(door)) = map.tiles().class_of(sprite) else { continue };
            let open = state[4] != 0;
            if open == door.open { continue; }
            let (cx, cy) = part.offset(door.open);
            let (ox, oy) = part.offset(open);
            if (cx, cy) != (ox, oy) {
                let origin = ObjectRef {
                    x: wx * 8 + i32::from(x),
                    y: wy * 8 + i32::from(y),
                    z: z as i8,
                    index: index as i16,
                };
                moves.push(DoubleDoorMove {
                    origin,
                    to: (origin.x + ox - cx, origin.y + oy - cy, z),
                    active_sprite: if open { part.open_sprite } else { part.closed_sprite },
                    open,
                    north: door.north,
                });
            }
        }
        moves
    }

    /// Find a moved panel's authored reference, which remains its save key.
    pub(super) fn moved_double_door_origins(&self, dest: (i32, i32, i32)) -> Vec<ObjectRef> {
        let Some(map) = self.map.as_ref() else { return Vec::new() };
        let mut origins = Vec::new();
        // The inner panels move one tile diagonally in either orientation.
        for (dx, dy) in [(1, -1), (-1, -1), (-1, 1), (1, 1)] {
            let source = (dest.0 + dx, dest.1 + dy, dest.2);
            let Some(site) = self.site(source) else { continue };
            for (index, sprite) in site.sprites.iter().enumerate() {
                let Some(part) = map.tiles().authored_gate_part(*sprite) else { continue };
                let Some(ObjectClass::Door(door)) = map.tiles().class_of(*sprite) else { continue };
                let (from_x, from_y) = part.offset(door.open);
                let (to_x, to_y) = part.offset(!door.open);
                if (from_x - to_x, from_y - to_y) == (dx, dy)
                    && object_state::door_of(self.inventory.store(), source, index as i16)
                        .is_some_and(|state| state.0 != door.open)
                {
                    origins.push(ObjectRef {
                        x: source.0,
                        y: source.1,
                        z: dest.2 as i8,
                        index: index as i16,
                    });
                }
            }
        }
        if origins.len() > 1 {
            let order = self.inventory.gate_layout(dest);
            origins.sort_by_key(|o| panel_order(&order, *o));
        }
        origins
    }

    pub(super) fn door_action_origin(&self, reference: ObjectRef) -> ObjectRef {
        let at = (reference.x, reference.y, i32::from(reference.z));
        let Some(prefix) = self.inventory.ground_objects(at.0, at.1, at.2) else {
            return reference;
        };
        let Ok(index) = usize::try_from(reference.index) else { return reference };
        if index < prefix {
            return reference;
        }
        let origins = self.moved_double_door_origins(at);
        if origins.is_empty() { return reference; }
        let order = self.inventory.gate_layout(at);
        let floor = self.inventory.floor_items_at(at).len();
        projected_panel(&origins, &order, index, prefix, floor).unwrap_or(reference)
    }

    pub(super) fn attached_double_door_panel(
        &self,
        origin: ObjectRef,
        door: &DoorTile,
    ) -> Option<(ObjectRef, DoorTile)> {
        let tiles = self.map.as_ref()?.tiles();
        let part = tiles.double_door_part(door.closed_sprite)?;
        let (step, number) = match part.number() {
            1 => (1, 2),
            4 => (-1, 3),
            _ => return None,
        };
        let x = origin.x + step * i32::from(door.north);
        let y = origin.y - step * i32::from(!door.north);
        let site = self.site((x, y, i32::from(origin.z)))?;
        site.sprites.into_iter().enumerate().find_map(|(index, sprite)| {
            let part = tiles.double_door_part(sprite)?;
            let Some(ObjectClass::Door(tile)) = tiles.class_of(sprite) else { return None };
            (part.number() == number && tile.north == door.north)
                .then(|| (ObjectRef { x, y, z: origin.z, index: index as i16 }, tile.clone()))
        })
    }

    // IsoDoor.hasSomething4x4 checks a two-by-two swing area for each
    // present half, including vehicles and the interior square edges.
    pub(super) fn gate_swing_clear(
        &self,
        (x, y, z): (i32, i32, i32),
        was_open: bool,
        group: &[((i32, i32, i32), i16)],
        built_panels: &[i32],
    ) -> Result<bool, Reject> {
        let tiles = self.map.as_ref().ok_or(Reject::Unsupported("missing gate map"))?.tiles();
        for at in [(x, y, z), (x + 1, y, z), (x, y + 1, z), (x + 1, y + 1, z)] {
            let solid = |sprite| tiles.blocks_foot_traffic(sprite) || tiles.is_solid_trans(sprite);
            if self.vehicle_intersects_square(at)
                || self.site(at).is_some_and(|square| square.sprites.into_iter().any(solid))
                || self.object_rows(at).iter().any(|row| solid(row.visible_sprite()))
            {
                return Err(Reject::Unsupported("double door swing is obstructed"));
            }
        }
        // Stock checks east, south and southeast from the northwest square.
        // The diagonal contributes both of its incoming edges.
        for (at, direction) in [
            ((x + 1, y, z), DoorEdge::West),
            ((x, y + 1, z), DoorEdge::North),
            ((x + 1, y + 1, z), DoorEdge::West),
            ((x + 1, y + 1, z), DoorEdge::North),
            ((x, y, z), DoorEdge::East),
            ((x, y, z), DoorEdge::South),
        ] {
            let north = direction == DoorEdge::North;
            let grid_edge = matches!(direction, DoorEdge::North | DoorEdge::West);
            let edge = usize::from(!north);
            let blocks = |sprite| {
                let flags = tiles.population_edges(sprite);
                grid_edge && (flags.collide[edge] || flags.aperture[edge])
            };
            let authored = self.site(at).is_some_and(|square| {
                square.sprites.into_iter().enumerate().any(|(index, sprite)| {
                    let index = index as i16;
                    // A gate authored open can face into its own swing
                    // rectangle. Stock checks the actual sprite edge.
                    if !was_open && group.contains(&(at, index)) {
                        return false;
                    }
                    match tiles.class_of(sprite) {
                        Some(ObjectClass::Door(tile)) => {
                            let open = self.door_state(at, index, tile).0;
                            if !open && tile.open && tiles.authored_gate_part(sprite)
                                .is_some_and(|p| p.offset(false) != p.offset(true)) {
                                return false;
                            }
                            let sprite = if open {
                                if let Some(part) = tiles.double_door_part(sprite) {
                                    if part.offset(false) != part.offset(true) {
                                        return false;
                                    }
                                    part.open_sprite
                                } else {
                                    tile.open_sprite
                                }
                            } else {
                                sprite
                            };
                            tiles.door_leaf_edge(sprite, tile.north, open && tile.kind != DoorKind::Garage)
                                == direction
                        }
                        Some(ObjectClass::Window(tile)) => grid_edge && tile.north == north,
                        _ => blocks(sprite),
                    }
                })
            });
            let built = self.object_rows(at).iter().any(|row| match row.form {
                _ if built_panels.contains(&row.id) => false,
                super::topology::Form::Thumpable { north: facing, door: true, open, .. } => {
                    tiles.door_leaf_edge(row.visible_sprite(), facing, open) == direction
                }
                _ => blocks(row.visible_sprite()),
            });
            let moved = self.moved_double_door_origins(at).into_iter().any(|origin| {
                if group.contains(&((origin.x, origin.y, i32::from(origin.z)), origin.index)) {
                    return false;
                }
                let Some(ObjectClass::Door(tile)) = self.object_of(&origin) else { return false };
                let sprite = if tile.open { tile.open_sprite } else { tile.closed_sprite };
                tiles.authored_gate_part(sprite).is_some_and(|part| {
                    let active = if tile.open { part.closed_sprite } else { part.open_sprite };
                    tiles.door_leaf_edge(active, tile.north, !tile.open) == direction
                })
            });
            if authored || built || moved {
                // ISOpenCloseDoor.complete returns true even if ToggleDoor
                // leaves an obstructed, initially open panel in place.
                if was_open { return Ok(false); }
                return Err(Reject::Unsupported("double door swing edge is obstructed"));
            }
        }
        Ok(true)
    }

    pub(super) fn toggle_double_door(
        &mut self,
        actor: i16,
        origin: ObjectRef,
        door: &DoorTile,
        origin_state: (bool, bool, bool, i32),
    ) -> Result<(), Reject> {
        let Some(map) = self.map.as_ref() else { return Ok(()) };
        let tiles = map.tiles();
        let Some(panel) = tiles.authored_gate_part(if door.open { door.open_sprite } else { door.closed_sprite }) else {
            return Err(Reject::Unsupported("unknown double door panel"));
        };
        let (dx, dy) = panel.offset(door.open);
        let base = (origin.x - dx, origin.y - dy);
        let (open, ..) = origin_state;
        let z = i32::from(origin.z);
        let store = self.inventory.store();
        let mut writes = Vec::new();
        let mut collision_squares = Vec::new();
        let mut group = Vec::new();
        let mut anchor = None;
        let mut ends = [false; 2];
        for number in 1..=4 {
            let (dx, dy) = panel.offset_for(number, door.open);
            let at = (base.0 + dx, base.1 + dy, z);
            let Some(site) = self.site(at) else { continue };
            let Some((index, tile, panel)) = site.sprites.iter().enumerate().find_map(|(index, sprite)| {
                let part = tiles.authored_gate_part(*sprite)?;
                let Some(ObjectClass::Door(tile)) = tiles.class_of(*sprite) else { return None };
                (part.number() == number && tile.north == door.north && tile.open == door.open)
                    .then_some((index as i16, tile, part))
            }) else { continue };
            let (dx, dy) = panel.offset(!door.open);
            let moved = (base.0 + dx, base.1 + dy, z);
            if !self.house_interaction_allowed(actor, at.0, at.1)
                || !self.house_interaction_allowed(actor, moved.0, moved.1)
                || self.aperture_is_barricaded(at, tile.north)
            {
                return Err(Reject::Unsupported("double door is protected or obstructed"));
            }
            // IsoDoor.toggleDoubleDoorObject clears both locks on every panel.
            let key = self.door_state(at, index, tile).3;
            let state = (open, false, false, key);
            let health = object_state::door_health_of(store, at, index);
            writes.push(object_state::door_status_write(at, index, state, health));
            if moved != at {
                let previous = self.inventory.gate_layout(moved);
                let items: Vec<_> = self.inventory.floor_items_at(moved).iter().map(|r| r.record.id()).collect();
                let mut sequence: Vec<_> = self.moved_double_door_origins(moved).into_iter()
                    .filter(|r| (r.x, r.y, r.index) != (at.0, at.1, index))
                    .map(|r| previous.get(panel_order(&previous, r).0).cloned()
                        .unwrap_or_else(|| (r.x, r.y, r.index, items.clone()))).collect();
                if open != door.open {
                    sequence.push((at.0, at.1, index, items));
                }
                let dest = Key::Meta(order_key(moved));
                if !sequence.is_empty() {
                    let bytes = serde_json::to_vec(&sequence).map_err(|e| Reject::Storage(e.to_string()))?;
                    writes.push(StoreWrite::put(dest, bytes));
                } else if store.get(&dest).is_some() {
                    writes.push(StoreWrite::delete(dest));
                }
            }
            group.push((at, index));
            collision_squares.extend([at, moved]);
            ends[0] |= number == 1;
            ends[1] |= number == 4;
            if (number == 1 || number == 4) && anchor.is_none() {
                anchor = Some((at, index, state, health.unwrap_or(tile.health)));
            }
        }
        if anchor.is_none() && (!door.open || group.is_empty()) {
            return Err(Reject::Unsupported("double door has no end panel"));
        }
        let (x, y) = base;
        let sections = if door.north {
            [(x, y), (x + 2, y)]
        } else {
            [(x, y - 1), (x, y - 3)]
        };
        for ((x, y), present) in sections.into_iter().zip(ends) {
            if present && !self.gate_swing_clear((x, y, z), door.open, &group, &[])? {
                return Ok(());
            }
        }
        self.inventory.store_mut().commit(&writes)
            .map_err(|error| Reject::Storage(error.to_string()))?;
        for square in collision_squares {
            self.invalidate_redistribution_collision(square);
        }
        // IsoDoor.toggleDoubleDoor only syncs via an end panel. A lone
        // inner panel still moves on the server and appears on reload.
        let Some((at, index, (_, locked, by_key, _), health)) = anchor else { return Ok(()) };
        let packet = SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_DOOR,
            x: at.0, y: at.1, z, index: index as i8, exist: 1, state: 0,
            body: DoorSync {
                open, locked, locked_by_key: by_key,
                was_trying_toggle_locked: false, was_trying_toggle_barricaded: false,
                health, last_player: actor, has_parts: false,
            }.encode(),
        };
        self.push(Target::Near, PacketType::SyncIsoObject, packet.encode());
        Ok(())
    }

    pub(super) fn garage_door_parts(&self, origin: ObjectRef, door: &DoorTile) -> Vec<(ObjectRef, DoorTile)> {
        let Some(map) = self.map.as_ref() else { return Vec::new() };
        let tiles = map.tiles();
        let Some(origin_part) = tiles.garage_part(door.closed_sprite)
            .or_else(|| tiles.garage_part(door.open_sprite))
        else { return Vec::new() };
        let mut parts = Vec::new();
        for toward_next in [false, true] {
            let step = if toward_next { 1 } else { -1 };
            let (mut reference, mut part) = (origin, origin_part);
            while parts.len() < i8::MAX as usize - 1
                && if toward_next { part < 3 } else { part > 1 }
            {
                reference.x += step * i32::from(door.north);
                reference.y -= step * i32::from(!door.north);
                let square = (reference.x, reference.y, i32::from(reference.z));
                let Some(site) = self.site(square) else { break };
                let next = site.sprites.iter().enumerate().find_map(|(index, sprite)| {
                    let Some(ObjectClass::Door(candidate)) = tiles.class_of(*sprite) else { return None };
                    if candidate.kind != DoorKind::Garage || candidate.north != door.north {
                        return None;
                    }
                    let position = tiles.garage_part(*sprite)?;
                    (if toward_next { position >= part } else { position <= part })
                        .then(|| (index as i16, position, candidate.clone()))
                });
                let Some((index, position, candidate)) = next else { break };
                reference.index = index;
                part = position;
                parts.push((reference, candidate));
            }
        }
        parts
    }

    pub(super) fn toggle_garage_door(
        &mut self,
        actor: i16,
        origin: ObjectRef,
        door: &DoorTile,
        open: bool,
        key: i32,
    ) -> Result<(), Reject> {
        let square = (origin.x, origin.y, i32::from(origin.z));
        if open && !self.can_open_locked_garage(actor, origin, door) {
            return Err(Reject::Unsupported("player cannot open the locked garage door"));
        }
        let parts = self.garage_door_parts(origin, door);
        let part_square = |part: &ObjectRef| (part.x, part.y, i32::from(part.z));
        let panels = std::iter::once(&origin).chain(parts.iter().map(|(part, _)| part));
        for part in panels.clone() {
            let at = part_square(part);
            if !self.house_interaction_allowed(actor, at.0, at.1)
                || self.aperture_is_barricaded(at, door.north)
            {
                return Err(Reject::Unsupported("garage door is protected or obstructed"));
            }
        }
        // IsoDoor leaves the group open, but ISOpenCloseDoor.complete still succeeds.
        if !open && panels.into_iter().any(|part| self.vehicle_straddles_edge(part_square(part), door.north)) {
            return Ok(());
        }
        let store = self.inventory.store();
        let saved_health = |at, index| object_state::door_health_of(store, at, index);
        let health = saved_health(square, origin.index);
        let mut writes = vec![object_state::door_status_write(
            square, origin.index, (open, false, false, key), health,
        )];
        for (reference, tile) in &parts {
            let at = part_square(reference);
            let (_, locked, _, key) = self.door_state(at, reference.index, tile);
            writes.push(object_state::door_status_write(
                at, reference.index, (open, locked, false, key), saved_health(at, reference.index),
            ));
        }
        self.inventory.store_mut().commit(&writes)
            .map_err(|error| Reject::Storage(error.to_string()))?;
        self.invalidate_redistribution_collision(square);
        let mut body = DoorSync {
            open, locked: false, locked_by_key: false,
            was_trying_toggle_locked: false, was_trying_toggle_barricaded: false,
            health: health.unwrap_or(door.health), last_player: actor, has_parts: true,
        }.encode();
        body.push((parts.len() + 1) as u8);
        for reference in std::iter::once(&origin).chain(parts.iter().map(|(part, _)| part)) {
            if reference != &origin {
                self.invalidate_redistribution_collision(part_square(reference));
            }
            body.push(1);
            body.extend(reference.index.to_be_bytes());
            body.extend(reference.x.to_be_bytes());
            body.extend(reference.y.to_be_bytes());
            body.push(reference.z as u8);
        }
        let packet = SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_DOOR,
            x: origin.x, y: origin.y, z: square.2, index: origin.index as i8,
            exist: 1, state: 0, body,
        };
        self.push(Target::Near, PacketType::SyncIsoObject, packet.encode());
        Ok(())
    }

    fn can_open_locked_garage(&mut self, actor: i16, origin: ObjectRef, door: &DoorTile) -> bool {
        let at = (origin.x, origin.y, i32::from(origin.z));
        let (_, locked, by_key, key) = self.door_state(at, origin.index, door);
        if !locked && !by_key {
            return true;
        }
        let Some(&(x, y, z)) = self.positions.get(&actor) else { return false };
        if self.has_capability(actor, "CanOpenLockedDoors") {
            return self.door_within_reach(actor, origin);
        }
        let Some(world) = self.map.as_ref() else { return false };
        let opposite = (at.0 - i32::from(!door.north), at.1 - i32::from(door.north), at.2);
        let indoors = world.room_id_at(x.floor() as i32, y.floor() as i32, z.floor() as i32);
        if !door.force_locked && indoors.is_some_and(|room| {
            world.room_id_at(at.0, at.1, at.2) == Some(room)
                || world.room_id_at(opposite.0, opposite.1, opposite.2) == Some(room)
        }) {
            return true;
        }
        if by_key || key != -1 {
            return key != -1 && self.inventory.has_building_key(actor, key);
        }
        let positive_side = if door.north { y >= at.1 as f32 } else { x >= at.0 as f32 };
        positive_side == world.tiles().garage_interior_side(door.closed_sprite)
    }
}

pub(super) fn room_visit((x, y): (i32, i32), room: usize) -> String {
    format!("room-visited/{x}/{y}/{room}")
}

fn door_lock_chance(option: u8) -> u32 {
    [0, 5, 10, 50, 60, 70].get(usize::from(option.saturating_sub(1))).copied().unwrap_or(69)
}

pub(super) fn window_lock_chance(option: u8) -> u32 {
    // Stock's window enum starts at zero while the sandbox value starts at one.
    [0, 5, 10, 50, 60, 70].get(usize::from(option)).copied().unwrap_or(70)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_smashed_office_window_keeps_later_glass_removal() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        let at = (10606, 10363, 0);
        let (wx, wy) = (at.0 / 8, at.1 / 8);
        let chunk = data.world.chunk(wx, wy).unwrap();
        let square = data.world.square(at.0, at.1, at.2).unwrap();
        let sprite = data.world.tiles().sprite_id("walls_commercial_01_44").unwrap();
        let slot = square.sprites.iter().position(|&id| id == sprite).unwrap() as i16;
        game.prepare_chunk_apertures(wx, wy, &chunk).unwrap();
        let mut state = object_state::window_sync_of(game.inventory.store(), at, slot).unwrap();
        assert!(state.destroyed && !state.open && !state.glass_removed);
        state.glass_removed = true;
        object_state::set_window_sync(game.inventory.store_mut(), at, slot, &state).unwrap();
        game.prepare_chunk_apertures(wx, wy, &chunk).unwrap();
        assert_eq!(object_state::window_sync_of(game.inventory.store(), at, slot), Some(state));
    }

    #[test]
    fn fresh_panel_groups_override_house_lock_frequency_and_keep_saved_changes() {
        let media = nec_game::find_media_dir().unwrap();
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        for frequency in 1..=6 {
            let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
            game.set_world(data.world.clone());
            game.sandbox.locked_houses = frequency;
            for (at, kind) in [((10695, 9409, 0), DoorKind::Garage), ((10779, 9515, 0), DoorKind::Double)] {
                let (wx, wy) = (at.0 / 8, at.1 / 8);
                let chunk = data.world.chunk(wx, wy).unwrap();
                let square = data.world.square(at.0, at.1, at.2).unwrap();
                let index = square.sprites.iter().position(|&id| {
                    matches!(data.world.tiles().class_of(id), Some(ObjectClass::Door(d)) if d.kind == kind)
                }).unwrap() as i16;
                game.prepare_chunk_apertures(wx, wy, &chunk).unwrap();
                let (open, locked, keyed, key) = object_state::door_of(game.inventory.store(), at, index).unwrap();
                assert_eq!((open, locked, keyed), (false, kind == DoorKind::Garage, false));
                let changed = (false, !locked, false, key);
                object_state::set_door_status(game.inventory.store_mut(), at, index, changed, None).unwrap();
                game.prepare_chunk_apertures(wx, wy, &chunk).unwrap();
                assert_eq!(object_state::door_of(game.inventory.store(), at, index), Some(changed));
            }
        }
    }

    #[test]
    fn authored_aperture_locks_are_initialized_once_with_the_stock_tables() {
        assert_eq!((1..=6).map(door_lock_chance).collect::<Vec<_>>(), [0, 5, 10, 50, 60, 70]);
        assert_eq!((1..=6).map(window_lock_chance).collect::<Vec<_>>(), [5, 10, 50, 60, 70, 70]);
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.sandbox.locked_houses = 1;
        let mut doors = 0;
        let mut windows = 0;
        for wx in 1343..=1345 {
            for wy in 1175..=1177 {
                let Some(chunk) = data.world.chunk(wx, wy) else { continue };
                game.prepare_chunk_apertures(wx, wy, &chunk).unwrap();
                for square in &chunk.squares {
                    let at = (wx * 8 + i32::from(square.x), wy * 8 + i32::from(square.y), square.z);
                    for (index, sprite) in square.sprites.iter().enumerate() {
                        match data.world.tiles().class_of(*sprite) {
                            Some(ObjectClass::Door(door)) => {
                                let locked = match door.kind {
                                    DoorKind::Garage => !door.open,
                                    DoorKind::Double => false,
                                    DoorKind::Plain => door.force_locked && !door.open,
                                };
                                assert_eq!(game.door_state(at, index as i16, door).1, locked);
                                doors += 1;
                            }
                            Some(ObjectClass::Window(_)) => {
                                let state = object_state::window_sync_of(game.inventory.store(), at, index as i16).unwrap();
                                assert_eq!(state.locked, game.aperture_rng(at, index as i16).below(100) < 5);
                                windows += 1;
                            }
                            _ => {}
                        }
                    }
                }
                let before = game.inventory.store().object_states(wx, wy);
                game.sandbox.locked_houses = 6;
                game.prepare_chunk_apertures(wx, wy, &chunk).unwrap();
                assert_eq!(game.inventory.store().object_states(wx, wy), before);
                game.sandbox.locked_houses = 1;
            }
        }
        assert!(doors > 0 && windows > 0);
    }

    #[test]
    fn breaking_an_end_double_door_panel_removes_only_its_half_and_drops_both_knobs() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.prepare_character(1, "gateworker", 0, &[], &[], &[]).unwrap();
        let bat = game.inventory.catalog().lookup("Base.BaseballBat").unwrap();
        let item = game.inventory.build_item(bat, 123).unwrap();
        game.inventory.insert_item(&nec_proto::inventory::ContainerId::PlayerInventory { player: 1 }, item).unwrap();
        let end = (10779, 9515, 0);
        object_state::set_door_status(game.inventory.store_mut(), end, 1, (false, false, false, 700), Some(1)).unwrap();
        assert!(game.hit_built_structure(1, 123, end, 1, 1));
        for (x, survives) in [(10779, false), (10780, false), (10781, true), (10782, true)] {
            let at = (x, 9515, 0);
            assert_eq!(matches!(game.inventory.object_class_at(x, 9515, 0, 1), Some(ObjectClass::Door(_))), survives);
            let knob = game.inventory.catalog().lookup("Base.Doorknob").unwrap();
            assert_eq!(game.inventory.floor_items_at(at).iter()
                .filter(|item| item.record.registry_id() == knob).count(), usize::from(!survives));
        }
        assert_eq!(game.inventory.store().meta_entries("map:removed-object:").unwrap().len(), 2);
    }

    #[test]
    fn overlapping_panel_slots_follow_open_order_after_loose_items() {
        let a = ObjectRef { x: 8, y: 7, z: 0, index: 1 };
        let b = ObjectRef { x: 6, y: 7, z: 0, index: 2 };
        let mut origins = vec![b, a];
        let order = [(8, 7, 1, vec![71]), (6, 7, 2, vec![71, 72])];
        origins.sort_by_key(|r| panel_order(&order, *r));
        assert_eq!(projected_panel(&origins, &order, 1, 1, 2), None);
        assert_eq!(projected_panel(&origins, &order, 2, 1, 2), Some(a));
        assert_eq!(projected_panel(&origins, &order, 3, 1, 2), None);
        assert_eq!(projected_panel(&origins, &order, 4, 1, 2), Some(b));
    }

    #[test]
    fn authored_open_gate_inner_leaves_close_without_an_end_sync() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.prepare_character(1, "gateworker", 0, &[], &[], &[]).unwrap();
        for (x, y) in [(6251, 5323), (6250, 5323), (6250, 5326), (6251, 5326)] {
            let at = ObjectRef { x, y, z: 0, index: 1 };
            assert!(matches!(game.object_of(&at), Some(ObjectClass::Door(d)) if d.open && d.north));
            game.toggle_door(1, 1, at).unwrap();
        }
        assert!(!game.outbox.iter().any(|m| m.kind == PacketType::SyncIsoObject));
        let chunk = data.world.chunk(781, 665).unwrap();
        let mut states = game.inventory.store().object_states(781, 665);
        let mut dynamic = Vec::new();
        let projected = game.project_double_door_chunk((781, 665), &chunk, &mut states, &mut dynamic).unwrap();
        for (x, y, index, sprite, original_y) in [(6250, 5322, 2, 65, 5323), (6252, 5325, 1, 74, 5326)] {
            let id = data.world.tiles().sprite_id(&format!("fixtures_doors_fences_01_{sprite}")).unwrap();
            let origin = ObjectRef { x: 6251, y: original_y, z: 0, index: 1 };
            assert_eq!(game.door_action_origin(ObjectRef { x, y, z: 0, index }), origin);
            assert!(dynamic.iter().any(|(pos, active, body)| {
                (pos.x, pos.y, pos.index) == ((x % 8) as u8, (y % 8) as u8, index as usize)
                    && *active == id && matches!(body, ObjectBody::Door(d) if !d.open && d.north)
            }));
            assert_eq!(projected.squares.iter().find(|sq| sq.x == 3 && sq.y == (original_y % 8) as u8
                && sq.z == 0).unwrap().sprites.len(), 1);
        }
    }

    #[test]
    fn streamed_double_door_uses_moved_positions_and_preserves_door_identity() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.prepare_character(1, "gateworker", 0, &[], &[], &[]).unwrap();
        let chunk = data.world.chunk(1347, 1189).unwrap();
        let other_leaf = (10781, 9515, 0);
        object_state::set_door_status(game.inventory.store_mut(), other_leaf, 1,
            (false, true, true, 123), Some(84)).unwrap();
        game.toggle_door(1, 1, ObjectRef { x: 10780, y: 9515, z: 0, index: 1 }).unwrap();
        assert_eq!(object_state::door_of(game.inventory.store(), other_leaf, 1),
            Some((true, false, false, 123)));
        assert_eq!(object_state::door_health_of(game.inventory.store(), other_leaf, 1), Some(84));
        let mut states = game.inventory.store().object_states(1347, 1189);
        let mut dynamic = Vec::new();
        let projected = game.project_double_door_chunk((1347, 1189), &chunk, &mut states, &mut dynamic).unwrap();
        let square = |x, y| projected.squares.iter().find(|sq| (sq.x, sq.y, sq.z) == (x, y, 0)).unwrap();
        assert_eq!(square(4, 3).sprites.len(), 1);
        assert_eq!(square(5, 3).sprites.len(), 1);
        assert_eq!(states.iter().map(|(xyz, index, _)| (*xyz, *index)).collect::<Vec<_>>(), [(27, 1), (30, 1)]);
        for (x, y, expected) in [(3, 3, 119), (3, 4, 118), (6, 4, 126), (6, 3, 127)] {
            let id = data.world.tiles().sprite_id(&format!("fixtures_doors_fences_01_{expected}")).unwrap();
            let (_, sprite, body) = dynamic.iter().find(|(pos, _, _)| (pos.x, pos.y) == (x, y)).unwrap();
            assert_eq!(*sprite, id);
            assert!(matches!(body, ObjectBody::Door(door) if door.open && door.north && door.open_sprite == id));
        }
    }

    #[test]
    fn authored_double_door_persists_the_group_and_relays_from_the_first_panel() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.prepare_character(1, "gateworker", 0, &[], &[], &[]).unwrap();
        let panel = |x| ObjectRef { x, y: 9515, z: 0, index: 1 };
        let tiles = data.world.tiles();
        let sprite = (0..64)
            .filter_map(|index| tiles.sprite_id(&format!("fixtures_counters_01_{index}")))
            .find(|&sprite| tiles.is_solid_trans(sprite) || tiles.blocks_foot_traffic(sprite))
            .unwrap();
        let blocked = (10780, 9516, 0);
        game.commit_topology(blocked, vec![super::super::topology::Object {
            id: 1,
            name: "Counter".into(),
            sprite,
            health: 100,
            max_health: 100,
            form: super::super::topology::Form::EmptyDispenser,
        }], &[], Vec::new()).unwrap();
        assert!(game.toggle_door(1, 1, panel(10780)).is_err());
        assert!(object_state::door_of(game.inventory.store(), (10780, 9515, 0), 1).is_none());
        game.commit_topology(blocked, Vec::new(), &[], Vec::new()).unwrap();
        let edge = (10780, 9515, 0);
        let wall_sprite = tiles.sprite_id("walls_exterior_wooden_01_24").unwrap();
        game.commit_topology(edge, vec![super::super::topology::Object {
            id: 2,
            name: "WoodenWallLvl3".into(),
            sprite: wall_sprite,
            health: 100,
            max_health: 100,
            form: super::super::topology::Form::EmptyDispenser,
        }], &[], Vec::new()).unwrap();
        assert!(matches!(
            game.toggle_door(1, 1, panel(10780)),
            Err(Reject::Unsupported("double door swing edge is obstructed"))
        ));
        game.commit_topology(edge, Vec::new(), &[], Vec::new()).unwrap();
        let moved_at = (10779, 9516, 0);
        let moved = ObjectRef {
            x: moved_at.0,
            y: moved_at.1,
            z: 0,
            index: game.inventory.ground_objects(moved_at.0, moved_at.1, moved_at.2).unwrap() as i16,
        };
        for (reference, open) in [(panel(10780), true), (panel(10782), false), (panel(10780), true), (moved, false)] {
            game.outbox.clear();
            if reference == moved {
                assert_eq!(game.door_action_origin(moved), panel(10780));
                assert!(matches!(
                    game.judge_action(1, "ISOpenCloseDoor", Some(moved)),
                    Ok(Effect::ToggleDoor(reference)) if reference == moved
                ));
            }
            game.toggle_door(1, 1, reference).unwrap();
            for x in 10779..=10782 {
                let state = object_state::door_of(game.inventory.store(), (x, 9515, 0), 1);
                assert_eq!(state.unwrap().0, open);
            }
            let mut messages = game.outbox.iter().filter(|msg| msg.kind == PacketType::SyncIsoObject);
            let packet = SyncIsoObject::decode(&messages.next().unwrap().payload).unwrap();
            assert!(messages.next().is_none());
            assert_eq!((packet.x, packet.y, packet.index), (10779, 9515, 1));
            let sync = DoorSync::parse(&packet.body).unwrap();
            assert_eq!(sync.open, open);
            assert!(!sync.has_parts);
        }
        assert_eq!(game.door_action_origin(moved), moved);
        let direct_open = SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_DOOR,
            x: 10779, y: 9515, z: 0, index: 1, exist: 1, state: 0,
            body: DoorSync {
                open: true, locked: false, locked_by_key: false,
                was_trying_toggle_locked: false, was_trying_toggle_barricaded: false,
                health: 100, last_player: 1, has_parts: false,
            }.encode(),
        }.encode();
        let peer = "127.0.0.1:12345".parse().unwrap();
        game.positions.insert(1, (10760.5, 9514.5, 0.0));
        game.on_sync_iso_object(peer, Some(1), &direct_open);
        assert!(!object_state::door_of(game.inventory.store(), (10779, 9515, 0), 1).unwrap().0);
        game.positions.insert(1, (10779.5, 9514.5, 0.0));
        game.on_sync_iso_object(peer, Some(1), &direct_open);
        for x in 10779..=10782 {
            assert!(object_state::door_of(game.inventory.store(), (x, 9515, 0), 1).unwrap().0);
        }
    }

    #[test]
    fn authored_garage_toggle_and_break_affect_all_connected_panels() {
        let media = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let data = nec_game::GameData::load(&media, "Muldraugh, KY").unwrap();
        let mut game = Game::new(data.inventory(Box::new(nec_persist::MemoryStore::new()), 19));
        game.set_world(data.world.clone());
        game.prepare_character(1, "garageworker", 0, &[], &[], &[]).unwrap();
        let panels: Vec<_> = (9408..=9411).filter_map(|y| {
            let at = (10695, y, 0);
            game.site(at)?.sprites.iter().enumerate().find_map(|(index, sprite)| {
                match data.world.tiles().class_of(*sprite) {
                    Some(ObjectClass::Door(door)) if door.kind == DoorKind::Garage => {
                        Some(ObjectRef { x: at.0, y, z: 0, index: index as i16 })
                    }
                    _ => None,
                }
            })
        }).collect();
        assert!(panels.len() >= 3);
        let origin = panels[1];
        let Some(ObjectClass::Door(door)) = game.object_of(&origin) else { panic!("missing garage door") };
        assert_eq!(data.world.tiles().door_sound(door.closed_sprite), "GarageDoor");
        let linked = game.garage_door_parts(origin, &door);
        assert!(linked.len() >= 2);
        let neighbor = linked[0].0;
        let neighbor_at = (neighbor.x, neighbor.y, i32::from(neighbor.z));
        object_state::set_door_status(game.inventory.store_mut(), neighbor_at, neighbor.index,
            (false, false, false, 504), Some(317)).unwrap();
        let origin_at = (origin.x, origin.y, i32::from(origin.z));
        object_state::set_door_status(game.inventory.store_mut(), origin_at, origin.index,
            (false, true, false, -1), None).unwrap();
        assert!(data.world.tiles().garage_interior_side(door.closed_sprite));
        game.positions.insert(1, (origin.x as f32 - 0.5, origin.y as f32 + 0.5, 0.0));
        assert!(game.toggle_door(1, 1, origin).is_err());
        assert!(!object_state::door_of(game.inventory.store(), origin_at, origin.index).unwrap().0);
        let login = nec_proto::Login {
            username: "garageworker".into(),
            password: crate::game::services::FIXTURE_VERIFIER.into(),
            client_version: "42.23.0".into(),
            auth_type: 1,
        };
        game.login_account(1, std::net::Ipv4Addr::LOCALHOST.into(), &login).unwrap();
        game.console_command("setrole garageworker observer");
        assert!(game.can_open_locked_garage(1, origin, &door));
        game.positions.insert(1, (origin.x as f32 - 0.5, origin.y as f32 + 0.5, 1.0));
        assert!(!game.can_open_locked_garage(1, origin, &door));
        game.console_command("setrole garageworker user");
        game.positions.insert(1, (origin.x as f32 + 0.5, origin.y as f32 + 0.5, 0.0));
        game.toggle_door(1, 1, origin).unwrap();
        assert_eq!(object_state::door_of(game.inventory.store(), origin_at, origin.index),
            Some((true, false, false, -1)));
        let sync = game.outbox.iter().find(|msg| msg.kind == PacketType::SyncIsoObject).unwrap();
        let packet = SyncIsoObject::decode(&sync.payload).unwrap();
        assert!(DoorSync::parse(&packet.body).unwrap().has_parts);
        assert_eq!(usize::from(packet.body[12]), linked.len() + 1);
        assert_eq!(packet.body.len(), 13 + 12 * (linked.len() + 1));
        assert_eq!(&packet.body[13..25], &[
            1, 0, 1, 0, 0, 0x29, 0xc7, 0, 0, 0x24, 0xc1, 0,
        ]);
        for (reference, _) in &linked {
            let at = (reference.x, reference.y, i32::from(reference.z));
            assert!(object_state::door_of(game.inventory.store(), at, reference.index).unwrap().0);
        }
        assert_eq!(object_state::door_health_of(game.inventory.store(), neighbor_at, neighbor.index), Some(317));
        assert_eq!(object_state::door_of(game.inventory.store(), neighbor_at, neighbor.index).unwrap().3, 504);
        let mut content = nec_game::vehicle_content::VehicleContent::load(&media, "");
        let chunk = (10694 / 8, 9410 / 8);
        content.spawns.insert(chunk, vec![nec_game::vehicle_content::Spawn {
            key: "garage-obstruction".into(),
            script: "Base.CarNormal".into(),
            position: [10694.0, 9410.0, 0.0],
            facing_east: true,
        }]);
        let rules = super::super::VehicleRules::default().overlay("CarSpawnRate = 5");
        game.set_vehicle_content(std::sync::Arc::new(content), rules).unwrap();
        game.vehicle_chunk(1, chunk.0, chunk.1);
        assert!(game.vehicle_straddles_edge(origin_at, false));
        assert!(!game.vehicle_straddles_edge((10695, 9409, 1), false));
        game.outbox.clear();
        game.toggle_door(1, 2, origin).unwrap();
        assert!(!game.outbox.iter().any(|msg| msg.kind == PacketType::SyncIsoObject));
        for part in &panels {
            let at = (part.x, part.y, 0);
            assert!(object_state::door_of(game.inventory.store(), at, part.index).unwrap().0);
        }
        game.vehicles = Default::default();
        game.positions.insert(1, (neighbor.x as f32 + 0.5, neighbor.y as f32 + 0.5, 0.0));
        let close = SyncIsoObject {
            class_id: nec_proto::map_object::CLASS_DOOR,
            x: neighbor.x, y: neighbor.y, z: 0, index: neighbor.index as i8, exist: 1, state: 0,
            body: DoorSync {
                open: false, locked: false, locked_by_key: false,
                was_trying_toggle_locked: false, was_trying_toggle_barricaded: false,
                health: 317, last_player: 1, has_parts: false,
            }.encode(),
        };
        game.on_sync_iso_object("127.0.0.1:62210".parse().unwrap(), Some(1), &close.encode());
        for reference in linked.iter().map(|(part, _)| part).chain(std::iter::once(&origin)) {
            let at = (reference.x, reference.y, i32::from(reference.z));
            assert!(!object_state::door_of(game.inventory.store(), at, reference.index).unwrap().0);
        }

        let bat = game.inventory.catalog().lookup("Base.BaseballBat").unwrap();
        let item = game.inventory.build_item(bat, 123).unwrap();
        game.inventory.insert_item(&nec_proto::inventory::ContainerId::PlayerInventory { player: 1 }, item).unwrap();
        let at = (origin.x, origin.y, i32::from(origin.z));
        object_state::set_door_status(game.inventory.store_mut(), at, origin.index,
            (false, false, false, -1), Some(10)).unwrap();
        game.outbox.clear();
        // Native Baseball Bat hit on the middle garage panel, captured in the live comparison.
        let mut swing: Vec<_> = "00 00 00 8c 62 ac 01 00 00 00 9a 00 00 01 00 00\n00 00 00 00 00 08 48 65 61 64 4c 65 66 74 00 00\n00 00 00 00 00 00 00 00 3f 83 35 c4 08 00 00 00\n00 00 00 00 00 00 00 00 00 00 00 00 00 8c 62 ac\n01 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00\n00 00 00 00 00 00 46 27 1c 00 46 13 04 00 00 00\n00 00 00 00 00 01"
            .split_ascii_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect();
        swing[0..2].copy_from_slice(&1_i16.to_be_bytes());
        swing[2..6].copy_from_slice(&123_i32.to_be_bytes());
        swing[11..13].copy_from_slice(&1_i16.to_be_bytes());
        swing[60..64].copy_from_slice(&123_i32.to_be_bytes());
        swing[98..102].copy_from_slice(&i32::from(origin.index).to_be_bytes());
        swing.insert(80, 0); // 42.23 Hit.isMiss before removeKnife.
        game.on_player_hit(1, &swing);
        for reference in linked.iter().map(|(part, _)| part).chain(std::iter::once(&origin)) {
            let at = (reference.x, reference.y, i32::from(reference.z));
            let site = game.site(at).unwrap();
            assert!(!site.sprites.iter().any(|sprite| {
                matches!(data.world.tiles().class_of(*sprite),
                    Some(ObjectClass::Door(door)) if door.kind == DoorKind::Garage)
            }));
        }
        assert_eq!(game.inventory.store().meta_entries("map:removed-object:").unwrap().len(), linked.len() + 1);
        assert!(!game.outbox.iter().any(|msg| msg.kind == PacketType::AddItemToMap));
        assert!(game.outbox.iter().any(|msg| msg.kind == PacketType::PlayWorldSound
            && msg.payload.windows(b"GarageDoorBreak".len()).any(|name| name == b"GarageDoorBreak")));
    }
}

pub(super) fn door_building(
    first: Option<BuildingId>,
    opposite: Option<BuildingId>,
    force_locked: bool,
) -> Option<BuildingId> {
    match (first, opposite) {
        (Some(building), None) | (None, Some(building)) => Some(building),
        (Some(building), Some(_)) if force_locked => Some(building),
        _ => None,
    }
}
