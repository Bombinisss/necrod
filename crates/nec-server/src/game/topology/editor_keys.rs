//! Native debugAction key requests use only the authoritative lock, never a
//! client-supplied key or recipient. Re-keying is a separate negotiated edit.
use super::{Form, Game};
use nec_game::{building_keys, inventory::ItemEdit, object_state};
use nec_proto::{inventory::ContainerId, table::Command, timed_action::ObjectRef};
use nec_world::{DoorKind, DoorTile, ObjectClass};

// Unlike procedural loot, an editor-created lock must not repeat the first
// key from a previous server session just because the world seed is unchanged.
fn random_editor_lock(old: i32) -> i32 {
    use rand_core::{OsRng, RngCore};
    const LIMIT: u64 = 100_000_000;
    loop {
        let n = OsRng.next_u64();
        if n < u64::MAX - u64::MAX % LIMIT {
            let id = (n % LIMIT) as i32;
            if id != old {
                return id;
            }
        }
    }
}

impl Game {
    pub(super) fn assign_editor_key(
        &mut self,
        at: (i32, i32, i32),
        index: i16,
        door: DoorTile,
        visible: i32,
        field: &str,
        value: i32,
    ) -> Option<()> {
        use nec_proto::{inventory, PacketType};
        let (open, locked, by_key, old) = self.door_state(at, index, &door);
        if visible
            != if open {
                door.open_sprite
            } else {
                door.closed_sprite
            }
        {
            return None;
        }
        let (x, y, z) = at;
        let mut writes = Vec::new();
        let store = self.inventory.store();
        let id = match field {
            "SetDoorKeyID" if value >= -1 => value,
            "SetDoorKeyIDRandom" if value == old => random_editor_lock(old),
            "SetDoorKeyIDBuilding" if value == old => {
                let world = self.map.as_ref()?;
                let building = world.building_id_at(x, y, z).or_else(|| {
                    world.building_id_at(x - i32::from(!door.north), y - i32::from(door.north), z)
                })?;
                let (id, write) =
                    building_keys::plan_lock(store, building, self.zombie_seed).ok()?;
                writes.extend(write);
                id
            }
            _ => return None,
        };
        let state = (open, locked, by_key, id);
        writes.push(object_state::door_with_sheet(
            at,
            index,
            state,
            Some(object_state::door_health_of(store, at, index).unwrap_or(door.health)),
            object_state::door_flags(store, at, index),
        ));
        // DoorSync omits the key. Send one native IsoDoor.loadState record to
        // all relevant clients, even those without the editing extension.
        let body = inventory::encode_chunk_object_state(
            x.div_euclid(8) as i16,
            y.div_euclid(8) as i16,
            &[inventory::ObjectState {
                xyz: (x.rem_euclid(8) + y.rem_euclid(8) * 8 + z * 64) as i16,
                object_index: index,
                name_hash: inventory::java_string_hash(object_state::DOOR),
                state: inventory::door_state(open, locked, by_key, id),
            }],
        )?;
        self.inventory.store_mut().commit(&writes).ok()?;
        self.announce_m8_square(at, PacketType::ChunkObjectStateResponse, body);
        Some(())
    }

    // ObjectModDataPacket with a static MovingObject reference. The stock
    // Debug menu has already applied CustomLock on the sender. Admit only
    // that one boolean, not replacement mod data or arbitrary object types.
    pub(in crate::game) fn on_editor_door_data(
        &mut self,
        actor: i16,
        payload: &[u8],
    ) -> Option<()> {
        use nec_proto::{
            table::{self, Value},
            PacketType, Reader,
        };
        if !self.has_capability(actor, "UseDebugContextMenu")
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
        {
            return None;
        }
        let mut r = Reader::new(payload);
        if r.u8().ok()? != 1 {
            return None;
        }
        let index = r.i16().ok()?;
        let x = r.i32().ok()?;
        let y = r.i32().ok()?;
        let z = r.u8().ok()? as i8;
        let at = (x, y, i32::from(z));
        if index < 0
            || !r.bool().ok()?
            || !self.near_site(actor, at, 24.0)
            || !self.house_interaction_allowed(actor, x, y)
            || self.fires.burnt_sprite(at, index as usize).is_some()
        {
            return None;
        }
        let data = table::read(&mut r).ok()?;
        r.finish().ok()?;
        let [(Value::Text(field), Value::Bool(value))] = data.as_slice() else {
            return None;
        };
        if field != "CustomLock" {
            return None;
        }
        let ObjectClass::Door(door) = self.object_of(&ObjectRef { x, y, z, index })? else {
            return None;
        };
        if door.kind != DoorKind::Plain || self.dynamic_object(at, index.into()).is_some() {
            return None;
        }
        let state = self.door_state(at, index, &door);
        let store = self.inventory.store();
        let flags = object_state::door_sheet(store, at, index)
            | object_state::CUSTOM_PRESENT
            | if *value { object_state::CUSTOM_LOCK } else { 0 };
        let health = object_state::door_health_of(store, at, index).unwrap_or(door.health);
        let write = object_state::door_with_sheet(at, index, state, Some(health), flags);
        self.inventory.store_mut().commit(&[write]).ok()?;
        for id in self.m8_recipients(at, 88.) {
            if self.connection_owner(id) != self.connection_owner(actor) {
                self.push(
                    crate::game::Target::Player(id),
                    PacketType::ObjectModData,
                    payload.to_vec(),
                );
            }
        }
        Some(())
    }

    fn editor_door_parts(
        &self,
        origin: ObjectRef,
        door: &DoorTile,
    ) -> Option<Vec<(ObjectRef, DoorTile)>> {
        let mut group = vec![(origin, door.clone())];
        match door.kind {
            DoorKind::Plain => {}
            DoorKind::Garage => group.extend(self.garage_door_parts(origin, door)),
            DoorKind::Double => {
                let tiles = self.map.as_ref()?.tiles();
                let panel = tiles.authored_gate_part(if door.open {
                    door.open_sprite
                } else {
                    door.closed_sprite
                })?;
                let (dx, dy) = panel.offset(door.open);
                for number in 1..=4 {
                    if number == panel.number() {
                        continue;
                    }
                    let (u, v) = panel.offset_for(number, door.open);
                    let x = origin.x - dx + u;
                    let y = origin.y - dy + v;
                    let Some(site) = self.site((x, y, i32::from(origin.z))) else {
                        continue;
                    };
                    for (i, sprite) in site.sprites.into_iter().enumerate() {
                        let Some(ObjectClass::Door(tile)) = tiles.class_of(sprite) else {
                            continue;
                        };
                        if tile.north == door.north
                            && tile.open == door.open
                            && tiles
                                .authored_gate_part(sprite)
                                .is_some_and(|p| p.number() == number)
                        {
                            group.push((
                                ObjectRef {
                                    x,
                                    y,
                                    z: origin.z,
                                    index: i16::try_from(i).ok()?,
                                },
                                tile.clone(),
                            ));
                            break;
                        }
                    }
                }
            }
        }
        Some(group)
    }

    pub(in crate::game) fn editor_key(&mut self, actor: i16, command: &Command) -> Option<()> {
        if !self.has_capability(actor, "AddItem")
            || self.dead.contains(&actor)
            || self.pending_player_deaths.contains_key(&actor)
        {
            return None;
        }
        let mut records = Vec::new();
        let mut built = None;
        let mut label = None;
        let lock = match command.verb.as_str() {
            "getBuildingKey" if command.args.is_empty() => {
                let &(x, y, z) = self.positions.get(&actor)?;
                let at = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
                let world = self.map.as_ref()?;
                let id = world.building_id_at(at.0, at.1, at.2)?;
                let rooms = world.building_rooms(id);
                let names: Vec<_> = rooms.iter().map(|(_, room)| room.name.as_str()).collect();
                if let Some((_, index)) = world.room_id_at(at.0, at.1, at.2) {
                    label = rooms
                        .iter()
                        .find(|(i, _)| *i == index)
                        .and_then(|(_, room)| self.key_names.for_room(&names, &room.name));
                }
                let (key, write) =
                    building_keys::plan_lock(self.inventory.store(), id, self.zombie_seed).ok()?;
                records.extend(write);
                key
            }
            "getDoorKey" if command.args.len() == 4 => {
                let object = ObjectRef {
                    x: command.integer("x")?,
                    y: command.integer("y")?,
                    z: i8::try_from(command.integer("z")?).ok()?,
                    index: i16::try_from(command.integer("index")?).ok()?,
                };
                let at = (object.x, object.y, i32::from(object.z));
                if object.index < 0
                    || !self.near_site(actor, at, 24.0)
                    || !self.house_interaction_allowed(actor, at.0, at.1)
                {
                    return None;
                }
                if let Some((local, _)) = self.dynamic_object(at, i32::from(object.index)) {
                    let mut rows = self.objects_on_site(at);
                    let Form::Thumpable {
                        door: true,
                        lock_key,
                        ..
                    } = &mut rows.get_mut(local)?.form
                    else {
                        return None;
                    };
                    if *lock_key == -1 {
                        *lock_key = random_editor_lock(-1);
                    }
                    let id = *lock_key;
                    built = Some((at, rows));
                    id
                } else {
                    let origin = self.door_action_origin(object);
                    let ObjectClass::Door(door) = self.object_of(&origin)? else {
                        return None;
                    };
                    let mut id = self
                        .door_state(
                            (origin.x, origin.y, i32::from(origin.z)),
                            origin.index,
                            &door,
                        )
                        .3;
                    if id == -1 {
                        id = random_editor_lock(-1);
                    }
                    for (part, tile) in self.editor_door_parts(origin, &door)? {
                        let at = (part.x, part.y, i32::from(part.z));
                        if !self.house_interaction_allowed(actor, at.0, at.1)
                            || self.fires.burnt_sprite(at, part.index as usize).is_some()
                        {
                            return None;
                        }
                        let (open, locked, by_key, _) = self.door_state(at, part.index, &tile);
                        let store = self.inventory.store();
                        records.push(object_state::door_with_sheet(
                            at,
                            part.index,
                            (open, locked, by_key, id),
                            Some(
                                object_state::door_health_of(store, at, part.index)
                                    .unwrap_or(tile.health),
                            ),
                            object_state::door_flags(store, at, part.index),
                        ));
                    }
                    id
                }
            }
            _ => return None,
        };
        let registry = self.inventory.catalog().lookup("Base.Key1")?;
        let id = self.inventory.allocate_container_id();
        let mut key = self.inventory.build_item(registry, id)?.with_key_id(lock)?;
        if let Some(name) = label {
            key = key.with_display_name(&name)?;
        }
        let edit = ItemEdit {
            container: ContainerId::PlayerInventory { player: actor },
            remove: None,
            insert: Some(key),
        };
        if let Some((at, rows)) = built {
            self.commit_topology(at, rows, std::slice::from_ref(&edit), records)
                .ok()?;
            self.send_medical_edits(actor, vec![edit]);
        } else {
            let committed = self.inventory.commit_item_edits(&[edit], records).ok()?;
            self.send_medical_edits(actor, committed);
        }
        Some(())
    }
}
