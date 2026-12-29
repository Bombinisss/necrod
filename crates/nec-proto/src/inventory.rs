//! The inventory packets (`docs/M4-PERSISTENCE.md`): `ContainerID`,
//! `ItemTransaction` (120), `RequestItemsForContainer` (134),
//! `AddInventoryItemToContainer` (125), `RemoveInventoryItemFromContainer`
//! (126), `ObjectChange` with `CONTAINERS` (200) and the chunk object-state pair
//! (216 / 215). Field order follows the `parse` / `write` methods,
//! not the generated tables: see `docs/M4-STATUS.md` for where they differ.

use crate::item::{write_items, ItemContainerData, ItemRecord};
use crate::writer::{put_f32, put_i16, put_i32, put_i64, put_utf};
use crate::{DecodeError, Reader};

/// `ContainerID.ContainerType`, in ordinal order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerId {
    Undefined,
    DeadBody {
        x: i32,
        y: i32,
        z: i8,
        index: i16,
    },
    WorldObject {
        x: i32,
        y: i32,
        z: i8,
        world_item_id: i32,
    },
    IsoObject {
        x: i32,
        y: i32,
        z: i8,
        index: i16,
    },
    ObjectContainer {
        x: i32,
        y: i32,
        z: i8,
        index: i16,
        container_index: i16,
    },
    ObjectInVehicle {
        x: i32,
        y: i32,
        z: i8,
        vehicle: i16,
        part: i16,
        world_item_id: i32,
    },
    Vehicle {
        x: i32,
        y: i32,
        z: i8,
        vehicle: i16,
        part: i16,
    },
    PlayerInventory {
        player: i16,
    },
    InventoryContainer {
        player: i16,
        world_item_id: i32,
    },
    /// Drop or pick up on the ground. `squares` lists the squares the container
    /// is made of; **empty means the one square `(x, y, z)`**, which is how the
    /// reference encodes a single square (see [`ContainerId::write`]).
    Floor {
        x: i32,
        y: i32,
        z: i8,
        squares: Vec<(i32, i32)>,
    },
}

pub fn replace_item(container: &ContainerId, old: i32, item: &ItemRecord) -> Vec<u8> {
    let mut payload = container.encode();
    put_i32(&mut payload, old);
    payload.push(1);
    payload.extend(item.as_bytes());
    payload
}

impl ContainerId {
    const TYPE_NAMES: [&'static str; 10] = [
        "Undefined",
        "DeadBody",
        "WorldObject",
        "IsoObject",
        "ObjectContainer",
        "ObjectInVehicle",
        "Vehicle",
        "PlayerInventory",
        "InventoryContainer",
        "Floor",
    ];

    pub fn type_name(&self) -> &'static str {
        Self::TYPE_NAMES[usize::from(self.type_byte())]
    }

    fn type_byte(&self) -> u8 {
        match self {
            Self::Undefined => 0,
            Self::DeadBody { .. } => 1,
            Self::WorldObject { .. } => 2,
            Self::IsoObject { .. } => 3,
            Self::ObjectContainer { .. } => 4,
            Self::ObjectInVehicle { .. } => 5,
            Self::Vehicle { .. } => 6,
            Self::PlayerInventory { .. } => 7,
            Self::InventoryContainer { .. } => 8,
            Self::Floor { .. } => 9,
        }
    }

    /// `ContainerID.write`. Two things the generated tables get wrong:
    /// `PlayerInventory` and `InventoryContainer` carry **no coordinates**, only
    /// the player (and the bag's item id); and a `Floor` of exactly one square
    /// writes a count of `0`, never `1`.
    pub fn write(&self, out: &mut Vec<u8>) {
        out.push(self.type_byte());
        let coordinates = |out: &mut Vec<u8>, x: i32, y: i32, z: i8| {
            put_i32(out, x);
            put_i32(out, y);
            out.push(z as u8);
        };
        match self {
            Self::Undefined => {}
            Self::DeadBody { x, y, z, index } => {
                coordinates(out, *x, *y, *z);
                put_i16(out, *index);
            }
            Self::WorldObject {
                x,
                y,
                z,
                world_item_id,
            } => {
                coordinates(out, *x, *y, *z);
                put_i32(out, *world_item_id);
            }
            Self::IsoObject { x, y, z, index } => {
                coordinates(out, *x, *y, *z);
                put_i16(out, *index);
            }
            Self::ObjectContainer {
                x,
                y,
                z,
                index,
                container_index,
            } => {
                coordinates(out, *x, *y, *z);
                put_i16(out, *index);
                put_i16(out, *container_index);
            }
            Self::ObjectInVehicle {
                x,
                y,
                z,
                vehicle,
                part,
                world_item_id,
            } => {
                coordinates(out, *x, *y, *z);
                put_i16(out, *vehicle);
                put_i16(out, *part);
                put_i32(out, *world_item_id);
            }
            Self::Vehicle {
                x,
                y,
                z,
                vehicle,
                part,
            } => {
                coordinates(out, *x, *y, *z);
                put_i16(out, *vehicle);
                put_i16(out, *part);
            }
            Self::PlayerInventory { player } => put_i16(out, *player),
            Self::InventoryContainer {
                player,
                world_item_id,
            } => {
                put_i16(out, *player);
                put_i32(out, *world_item_id);
            }
            Self::Floor { x, y, z, squares } => {
                coordinates(out, *x, *y, *z);
                if squares.len() > 1 {
                    // The count is a signed byte, so at most 127 squares.
                    let count = squares.len().min(127);
                    out.push(count as u8);
                    for (square_x, square_y) in &squares[..count] {
                        put_i32(out, *square_x);
                        put_i32(out, *square_y);
                    }
                } else {
                    out.push(0);
                }
            }
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write(&mut out);
        out
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let kind = reader.u8()?;
        let coordinates = |reader: &mut Reader<'_>| -> Result<(i32, i32, i8), DecodeError> {
            Ok((reader.i32()?, reader.i32()?, reader.u8()? as i8))
        };
        Ok(match kind {
            0 => Self::Undefined,
            1 => {
                let (x, y, z) = coordinates(reader)?;
                Self::DeadBody {
                    x,
                    y,
                    z,
                    index: reader.i16()?,
                }
            }
            2 => {
                let (x, y, z) = coordinates(reader)?;
                Self::WorldObject {
                    x,
                    y,
                    z,
                    world_item_id: reader.i32()?,
                }
            }
            3 => {
                let (x, y, z) = coordinates(reader)?;
                Self::IsoObject {
                    x,
                    y,
                    z,
                    index: reader.i16()?,
                }
            }
            4 => {
                let (x, y, z) = coordinates(reader)?;
                Self::ObjectContainer {
                    x,
                    y,
                    z,
                    index: reader.i16()?,
                    container_index: reader.i16()?,
                }
            }
            5 => {
                let (x, y, z) = coordinates(reader)?;
                Self::ObjectInVehicle {
                    x,
                    y,
                    z,
                    vehicle: reader.i16()?,
                    part: reader.i16()?,
                    world_item_id: reader.i32()?,
                }
            }
            6 => {
                let (x, y, z) = coordinates(reader)?;
                Self::Vehicle {
                    x,
                    y,
                    z,
                    vehicle: reader.i16()?,
                    part: reader.i16()?,
                }
            }
            7 => Self::PlayerInventory {
                player: reader.i16()?,
            },
            8 => Self::InventoryContainer {
                player: reader.i16()?,
                world_item_id: reader.i32()?,
            },
            9 => {
                let (x, y, z) = coordinates(reader)?;
                let count = reader.u8()? as i8;
                let mut squares = Vec::new();
                for _ in 0..count.max(0) {
                    squares.push((reader.i32()?, reader.i32()?));
                }
                Self::Floor { x, y, z, squares }
            }
            other => return Err(DecodeError::BadContainerType(other)),
        })
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let id = Self::read(&mut reader)?;
        reader.finish()?;
        Ok(id)
    }
}

/// `Transaction.TransactionState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionState {
    Reject,
    Request,
    Accept,
    Done,
}

impl TransactionState {
    pub(crate) fn from_byte(byte: u8) -> Result<Self, DecodeError> {
        Ok(match byte {
            0 => Self::Reject,
            1 => Self::Request,
            2 => Self::Accept,
            3 => Self::Done,
            other => return Err(DecodeError::BadTransactionState(other)),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionEntry {
    /// `-1` when the entry moves a world object rather than a listed item.
    pub item_id: i32,
    pub source: ContainerId,
    pub destination: ContainerId,
}

/// `ItemTransactionPacket`. The same shape goes both ways; only the server
/// sets `duration`.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemTransaction {
    pub id: i8,
    pub state: TransactionState,
    /// `ConnectionPlayer`: the player's online id. Absent when rejecting.
    pub player: i16,
    pub entries: Vec<TransactionEntry>,
    pub extra: Option<String>,
    /// `IsoDirections` ordinal.
    pub direction: Option<u8>,
    /// Milliseconds the client should take over the action.
    pub duration: Option<i64>,
    pub offset: Option<(f32, f32, f32)>,
}

impl ItemTransaction {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![self.id as u8, self.state as u8];
        if self.state == TransactionState::Reject {
            return out;
        }
        put_i16(&mut out, self.player);
        put_i32(&mut out, self.entries.len() as i32);
        for entry in &self.entries {
            put_i32(&mut out, entry.item_id);
            entry.source.write(&mut out);
            entry.destination.write(&mut out);
        }
        let flags = u8::from(self.extra.is_some())
            | u8::from(self.direction.is_some()) << 1
            | u8::from(self.duration.is_some()) << 2
            | u8::from(self.offset.is_some()) << 3;
        out.push(flags);
        if let Some(extra) = &self.extra {
            put_utf(&mut out, extra);
        }
        if let Some(direction) = self.direction {
            out.push(direction);
        }
        if let Some(duration) = self.duration {
            put_i64(&mut out, duration);
        }
        if let Some((x, y, z)) = self.offset {
            put_f32(&mut out, x);
            put_f32(&mut out, y);
            put_f32(&mut out, z);
        }
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let id = reader.u8()? as i8;
        let state = TransactionState::from_byte(reader.u8()?)?;
        let mut packet = Self {
            id,
            state,
            player: -1,
            entries: Vec::new(),
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        if state == TransactionState::Reject {
            reader.finish()?;
            return Ok(packet);
        }
        packet.player = reader.i16()?;
        let count = reader.i32()?;
        // Each entry is at least an id and two type bytes.
        if count < 0 || count as usize > reader.remaining() / 6 {
            return Err(DecodeError::BadItem("transaction entry count"));
        }
        for _ in 0..count {
            packet.entries.push(TransactionEntry {
                item_id: reader.i32()?,
                source: ContainerId::read(&mut reader)?,
                destination: ContainerId::read(&mut reader)?,
            });
        }
        let flags = reader.u8()?;
        if flags & 1 != 0 {
            packet.extra = Some(reader.utf()?);
        }
        if flags & 2 != 0 {
            packet.direction = Some(reader.u8()?);
        }
        if flags & 4 != 0 {
            packet.duration = Some(reader.i64()?);
        }
        if flags & 8 != 0 {
            packet.offset = Some((reader.f32()?, reader.f32()?, reader.f32()?));
        }
        reader.finish()?;
        Ok(packet)
    }
}

/// `RequestItemsForContainerPacket`: the player asking, and the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestItemsForContainer {
    pub player: i16,
    pub container: ContainerId,
}

impl RequestItemsForContainer {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let player = reader.i16()?;
        let container = ContainerId::read(&mut reader)?;
        reader.finish()?;
        Ok(Self { player, container })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i16(&mut out, self.player);
        self.container.write(&mut out);
        out
    }
}

/// `AddInventoryItemToContainerPacket`: the container, then
/// `CompressIdenticalItems.save` of the items.
pub fn encode_add_items(container: &ContainerId, items: &[ItemRecord]) -> Vec<u8> {
    let mut out = container.encode();
    write_items(&mut out, items);
    out
}

/// `RemoveInventoryItemFromContainerPacket`: the container, an `i16` count and
/// the ids.
pub fn encode_remove_items(container: &ContainerId, ids: &[i32]) -> Vec<u8> {
    let mut out = container.encode();
    put_i16(&mut out, ids.len() as i16);
    for id in ids {
        put_i32(&mut out, *id);
    }
    out
}

/// Staff inventory requests (42.23). The requested player is an online ID.
/// Only the caller is a connection-local slot.
#[derive(Debug, PartialEq, Eq)]
pub enum StaffItem {
    TakeId { slot: u8, id: i32 },
    TakeType { slot: u8, name: String },
    Remove(i32),
    Update(ItemRecord),
}

pub fn decode_staff_item(kind: crate::PacketType, bytes: &[u8]) -> Result<(i16, StaffItem), DecodeError> {
    use crate::PacketType::*;
    let mut r = Reader::new(bytes);
    let target = r.i16()?;
    let action = match kind {
        InventoryRequestItem => {
            let slot = u8::try_from(r.i16()?).map_err(|_| DecodeError::BadItem("caller slot"))?;
            if slot >= 4 {
                return Err(DecodeError::BadItem("caller slot"));
            }
            if r.bool()? {
                StaffItem::TakeType { slot, name: r.utf()? }
            } else {
                StaffItem::TakeId { slot, id: r.i32()? }
            }
        }
        InventoryRemoveItem => StaffItem::Remove(r.i32()?),
        InventoryUpdateItem => {
            let len = usize::try_from(r.i32()?).map_err(|_| DecodeError::BadItem("item length"))?;
            let item = ItemRecord::from_bytes(r.take(len)?.to_vec())?;
            item.tail_offset().ok_or(DecodeError::BadItem("item header"))?;
            StaffItem::Update(item)
        }
        _ => return Err(DecodeError::BadItem("inventory action")),
    };
    r.finish()?;
    Ok((target, action))
}

pub fn decode_remove_items(bytes: &[u8]) -> Result<(ContainerId, Vec<i32>), DecodeError> {
    let mut r = Reader::new(bytes);
    let container = ContainerId::read(&mut r)?;
    let n = r.i16()?;
    if n < 0 || r.remaining() != n as usize * 4 {
        return Err(DecodeError::BadItem("remove count"));
    }
    let ids = (0..n).map(|_| r.i32()).collect::<Result<_, _>>()?;
    Ok((container, ids))
}

/// Which object an `ObjectChange` is about.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ObjectChangeTarget {
    /// The `index`-th object of the square: selector 0.
    SquareObject { x: f32, y: f32, z: f32, index: i32 },
    /// A player (selector 1): its online id.
    Player { id: i16 },
    /// A world item on a square (selector 3), by item id.
    WorldItem {
        x: f32,
        y: f32,
        z: f32,
        item_id: i32,
    },
}

/// `IsoObjectChange.CONTAINERS`.
const CHANGE_CONTAINERS: u8 = 2;
const CHANGE_REPLACE_WITH: u8 = 6;

/// IsoDoor.saveChange writes one byte for adding/toggling and none for removal.
pub fn encode_door_sheet_change(
    (x, y, z): (i32, i32, i32),
    index: i16,
    before: u8,
    after: u8,
) -> Vec<u8> {
    let mut out = vec![0];
    for coord in [x, y, z] {
        put_f32(&mut out, coord as f32);
    }
    put_i32(&mut out, i32::from(index));
    if after & 1 == 0 {
        out.push(19);
    } else if before & 1 == 0 {
        out.extend([18, u8::from(after & 4 != 0)]);
    } else {
        out.extend([20, u8::from(after & 2 != 0)]);
    }
    out
}

/// `IsoObjectChange.USES_EXTERNAL_WATER_SOURCE` on a square object.
pub fn encode_external_water_change((x, y, z): (i32, i32, i32), index: i32) -> Vec<u8> {
    let mut out = vec![0];
    for coord in [x, y, z] {
        put_f32(&mut out, coord as f32);
    }
    put_i32(&mut out, index);
    out.extend([7, 1]);
    out
}

/// Replace an existing square object in place with the stock IsoObject save body.
pub fn encode_object_replacement((x, y, z): (i32, i32, i32), index: i32, sprite: i32) -> Vec<u8> {
    let mut out = vec![0]; // square-object selector
    put_f32(&mut out, x as f32);
    put_f32(&mut out, y as f32);
    put_f32(&mut out, z as f32);
    put_i32(&mut out, index);
    out.push(CHANGE_REPLACE_WITH);
    crate::map_object::ObjectBody::Plain.write_save(sprite, &mut out);
    out
}

/// `ObjectChange` (200) telling clients an object's containers changed. The
/// client **replaces every container on the object** with these, so `containers`
/// is the complete list. A `Square` in the target is three `f32`, not integers.
pub fn encode_object_change_containers(
    target: ObjectChangeTarget,
    containers: &[ItemContainerData],
) -> Vec<u8> {
    let mut out = Vec::new();
    match target {
        ObjectChangeTarget::SquareObject { x, y, z, index } => {
            out.push(0);
            put_f32(&mut out, x);
            put_f32(&mut out, y);
            put_f32(&mut out, z);
            put_i32(&mut out, index);
        }
        ObjectChangeTarget::Player { id } => {
            out.push(1);
            put_i16(&mut out, id);
        }
        ObjectChangeTarget::WorldItem { x, y, z, item_id } => {
            out.push(3);
            put_f32(&mut out, x);
            put_f32(&mut out, y);
            put_f32(&mut out, z);
            put_i32(&mut out, item_id);
        }
    }
    out.push(CHANGE_CONTAINERS);
    out.push(containers.len() as u8);
    for container in containers {
        container.write(&mut out);
    }
    out
}

/// `ChunkObjectStateRequestPacket`: `i32 size` counting shorts, then `size / 2`
/// pairs of `i16 wx, i16 wy`.
pub fn decode_chunk_object_state_request(payload: &[u8]) -> Result<Vec<(i16, i16)>, DecodeError> {
    let mut reader = Reader::new(payload);
    let size = reader.i32()?;
    if size < 0 || size as usize > reader.remaining() / 2 {
        return Err(DecodeError::BadItem("chunk object state count"));
    }
    let mut chunks = Vec::new();
    let mut index = 0;
    while index < size {
        chunks.push((reader.i16()?, reader.i16()?));
        index += 2;
    }
    Ok(chunks)
}

pub fn encode_chunk_object_state_request(chunks: &[(i16, i16)]) -> Vec<u8> {
    let mut out = Vec::new();
    put_i32(&mut out, chunks.len() as i32 * 2);
    for (wx, wy) in chunks {
        put_i16(&mut out, *wx);
        put_i16(&mut out, *wy);
    }
    out
}

/// One object whose state differs from what the map says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectState {
    /// `x + y * 8 + z * 64` within the chunk.
    pub xyz: i16,
    /// Index of the object in the square's object list.
    pub object_index: i16,
    /// `getObjectName().hashCode()`: `"Door"`, `"Window"`, ...
    pub name_hash: i32,
    pub state: Vec<u8>,
}

/// `ChunkObjectStateResponse` (215): the chunk, then the records and a `-1`
/// terminator. **`None` when there is nothing to say**: the reference cancels the
/// packet instead of sending an empty list.
pub fn encode_chunk_object_state(wx: i16, wy: i16, states: &[ObjectState]) -> Option<Vec<u8>> {
    let states: Vec<&ObjectState> = states.iter().filter(|s| !s.state.is_empty()).collect();
    if states.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    put_i16(&mut out, wx);
    put_i16(&mut out, wy);
    for state in states {
        put_i16(&mut out, state.xyz);
        put_i16(&mut out, state.object_index);
        put_i32(&mut out, state.name_hash);
        put_i16(&mut out, state.state.len() as i16);
        out.extend_from_slice(&state.state);
    }
    put_i16(&mut out, -1);
    Some(out)
}

/// `String.hashCode()`: `31 * h + c` over UTF-16 code units, wrapping.
pub fn java_string_hash(text: &str) -> i32 {
    text.encode_utf16().fold(0i32, |hash, unit| {
        hash.wrapping_mul(31).wrapping_add(i32::from(unit))
    })
}

/// `SyncIsoObject` (197): the envelope every object type shares, then a body that
/// belongs to the class of the object. `packet-spec.csv` lists every class body
/// as one flat table; **only the envelope is the same for all of them**, so this
/// reads the envelope and leaves the body for whoever knows the class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncIsoObject {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    /// Index of the object in the square object list.
    pub index: i8,
    /// `exist`: the spec names the first flag; what `false` means is not
    /// documented, and the door case never sends it.
    pub exist: u8,
    /// `state`: the spec names it and says nothing about its values.
    pub state: u8,
    /// 42.23 IsoObject.factoryGetClassID, independent of the object index.
    pub class_id: u8,
    pub body: Vec<u8>,
}

impl SyncIsoObject {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        Ok(Self {
            x: reader.i32()?,
            y: reader.i32()?,
            z: reader.i32()?,
            index: reader.u8()? as i8,
            exist: reader.u8()?,
            state: reader.u8()?,
            class_id: reader.u8()?,
            body: reader.rest().to_vec(),
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i32(&mut out, self.x);
        put_i32(&mut out, self.y);
        put_i32(&mut out, self.z);
        out.push(self.index as u8);
        out.push(self.exist);
        out.push(self.state);
        out.push(self.class_id);
        out.extend_from_slice(&self.body);
        out
    }
}

/// The door body of `SyncIsoObject` (receive rows 112-121 of `packet-spec.csv`):
/// five flags, health, the last player online id, and whether door parts follow.
/// The parts themselves (`NetObject`) are not specified, so they are neither
/// read nor interpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoorSync {
    pub open: bool,
    pub locked: bool,
    pub locked_by_key: bool,
    pub was_trying_toggle_locked: bool,
    pub was_trying_toggle_barricaded: bool,
    pub health: i32,
    pub last_player: i16,
    pub has_parts: bool,
}

impl DoorSync {
    /// Bytes before the optional parts: 5 flags, `i32`, `i16`, 1 flag.
    const FIXED: usize = 5 + 4 + 2 + 1;

    /// `None` when the body is not a door body: too short, a flag that is not 0 or
    /// 1, or (with no parts announced) bytes left over. The server uses that to
    /// refuse a body it classified as a door and that is not one.
    pub fn parse(body: &[u8]) -> Option<Self> {
        let fixed = body.get(..Self::FIXED)?;
        if fixed[..5]
            .iter()
            .chain(&fixed[11..12])
            .any(|flag| *flag > 1)
        {
            return None;
        }
        let has_parts = fixed[11] != 0;
        if !has_parts && body.len() != Self::FIXED {
            return None;
        }
        Some(Self {
            open: fixed[0] != 0,
            locked: fixed[1] != 0,
            locked_by_key: fixed[2] != 0,
            was_trying_toggle_locked: fixed[3] != 0,
            was_trying_toggle_barricaded: fixed[4] != 0,
            health: i32::from_be_bytes(fixed[5..9].try_into().ok()?),
            last_player: i16::from_be_bytes(fixed[9..11].try_into().ok()?),
            has_parts,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![
            u8::from(self.open),
            u8::from(self.locked),
            u8::from(self.locked_by_key),
            u8::from(self.was_trying_toggle_locked),
            u8::from(self.was_trying_toggle_barricaded),
        ];
        put_i32(&mut out, self.health);
        put_i16(&mut out, self.last_player);
        out.push(u8::from(self.has_parts));
        out
    }
}

/// `RemoveItemFromSquare` (132): the square and the world item index in its
/// object list.
pub fn encode_remove_item_from_square(x: i32, y: i32, z: i8, index: i16) -> Vec<u8> {
    let mut out = Vec::new();
    put_i32(&mut out, x);
    put_i32(&mut out, y);
    out.push(z as u8);
    put_i16(&mut out, index);
    out
}

pub fn decode_remove_item_from_square(payload: &[u8]) -> Result<(i32, i32, i8, i16), DecodeError> {
    let mut reader = Reader::new(payload);
    let found = (
        reader.i32()?,
        reader.i32()?,
        reader.u8()? as i8,
        reader.i16()?,
    );
    reader.finish()?;
    Ok(found)
}

/// `IsoDoor.saveState`.
pub fn door_state(open: bool, locked: bool, locked_by_key: bool, key_id: i32) -> Vec<u8> {
    let mut out = vec![u8::from(open), u8::from(locked), u8::from(locked_by_key)];
    put_i32(&mut out, key_id);
    out
}

/// `IsoWindow.saveState`.
pub fn window_state(locked: bool) -> Vec<u8> {
    vec![u8::from(locked)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_inspector_requests_are_exact_and_length_checked() {
        use crate::PacketType::*;
        // Stock 42.23.0, 20261217-215150-stock-4223-inv, frames
        // 10607, 10773, 11011, 11182 and 11379.
        let hammer = [
            0x00, 0x00, 0x00, 0x00, 0x00, 0x79, 0x11, 0x2f, 0xff, 0x45, 0xe9, 0x9b, 0xe9, 0x44,
            0x03, 0x26, 0x00, 0x20, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x0a, 0x63, 0x75,
            0x73, 0x74, 0x6f, 0x6d, 0x4e, 0x61, 0x6d, 0x65, 0x00, 0x00, 0x0b, 0x43, 0x6c, 0x61,
            0x77, 0x20, 0x48, 0x61, 0x6d, 0x6d, 0x65, 0x72, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00,
            0x00, 0x00, 0x0f, 0x00, 0x01, 0x08, 0x00, 0x02, 0x04, 0x00, 0x00, 0x00, 0x00, 0x01,
            0x00, 0x00, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x11, 0x00, 0x09, 0x01, 0x01, 0x00, 0x0b,
            0x42, 0x61, 0x73, 0x65, 0x2e, 0x48, 0x61, 0x6d, 0x6d, 0x65, 0x72, 0x00, 0x00, 0x00,
            0x01, 0x01, 0x80, 0x02, 0x19, 0x3f, 0x8c, 0xcc, 0xcd, 0x3f, 0x00, 0x00, 0x00, 0x3f,
            0x80, 0x00, 0x00, 0x3f, 0x2b, 0x85, 0x1f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00,
        ];
        let (target, StaffItem::Update(item)) =
            decode_staff_item(InventoryUpdateItem, &hammer).unwrap() else { panic!() };
        assert_eq!((target, item.id(), item.condition()), (0, 1172937705, Some(3)));
        let pencil = [0, 4, 0, 0, 0, 0x71, 0xb2, 0x39, 0x6e];
        let bandage = b"\0\x04\0\0\x01\0\x0cBase.Bandage";
        let pen = [0, 4, 0x41, 0x9f, 0x17, 0x6f];
        assert_eq!(decode_staff_item(InventoryRequestItem, &pencil).unwrap(),
            (4, StaffItem::TakeId { slot: 0, id: 1907505518 }));
        assert_eq!(decode_staff_item(InventoryRequestItem, bandage).unwrap(),
            (4, StaffItem::TakeType { slot: 0, name: "Base.Bandage".into() }));
        assert_eq!(decode_staff_item(InventoryRemoveItem, &pen).unwrap(),
            (4, StaffItem::Remove(1100945263)));
        for (kind, body) in [(InventoryUpdateItem, hammer.as_slice()),
            (InventoryRequestItem, &pencil), (InventoryRequestItem, bandage),
            (InventoryRemoveItem, &pen)] {
            assert!(decode_staff_item(kind, &body[..body.len()-1]).is_err());
            assert!(decode_staff_item(kind, &[body, &[0]].concat()).is_err());
        }
        let debug = [7, 0, 0, 0, 1, 0x2e, 0x68, 0x32, 0xc5];
        assert_eq!(decode_remove_items(&debug).unwrap(),
            (ContainerId::PlayerInventory { player: 0 }, vec![778580677]));
        assert!(decode_remove_items(&debug[..8]).is_err());
    }

    fn sample_ids() -> Vec<ContainerId> {
        vec![
            ContainerId::Undefined,
            ContainerId::DeadBody {
                x: 10_745,
                y: 9_412,
                z: 0,
                index: 3,
            },
            ContainerId::WorldObject {
                x: -5,
                y: 70_000,
                z: -1,
                world_item_id: 1_233_424,
            },
            ContainerId::IsoObject {
                x: 1,
                y: 2,
                z: 3,
                index: 4,
            },
            ContainerId::ObjectContainer {
                x: 10_745,
                y: 9_412,
                z: 0,
                index: 5,
                container_index: 1,
            },
            ContainerId::ObjectInVehicle {
                x: 1,
                y: 2,
                z: 0,
                vehicle: 9,
                part: 2,
                world_item_id: 77,
            },
            ContainerId::Vehicle {
                x: 1,
                y: 2,
                z: 0,
                vehicle: 9,
                part: 2,
            },
            ContainerId::PlayerInventory { player: 4 },
            ContainerId::InventoryContainer {
                player: 4,
                world_item_id: 2_000_000_000,
            },
            ContainerId::Floor {
                x: 10,
                y: 20,
                z: 0,
                squares: Vec::new(),
            },
            ContainerId::Floor {
                x: 10,
                y: 20,
                z: 1,
                squares: vec![(10, 20), (11, 20), (10, 21)],
            },
        ]
    }

    #[test]
    fn every_container_type_round_trips() {
        for id in sample_ids() {
            let bytes = id.encode();
            assert_eq!(
                ContainerId::decode(&bytes).unwrap(),
                id,
                "{}",
                id.type_name()
            );
        }
    }

    #[test]
    fn the_type_bytes_are_the_enum_ordinals() {
        let first_bytes: Vec<u8> = sample_ids().iter().map(|id| id.encode()[0]).collect();
        assert_eq!(first_bytes, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 9]);
    }

    #[test]
    fn player_containers_carry_no_coordinates() {
        // The generated table lists x, y, z for every type but Undefined; the
        // source says the player types write only the player (and the bag id).
        assert_eq!(
            ContainerId::PlayerInventory { player: 4 }.encode(),
            [7, 0, 4]
        );
        assert_eq!(
            ContainerId::InventoryContainer {
                player: 4,
                world_item_id: 1
            }
            .encode(),
            [8, 0, 4, 0, 0, 0, 1]
        );
    }

    #[test]
    fn a_floor_of_one_square_is_written_as_none() {
        // `floorXY.length != 2` is false for one square, so the writer sends 0.
        let one = ContainerId::Floor {
            x: 1,
            y: 2,
            z: 0,
            squares: vec![(1, 2)],
        };
        let bytes = one.encode();
        assert_eq!(*bytes.last().unwrap(), 0);
        assert_eq!(bytes.len(), 1 + 4 + 4 + 1 + 1);
        // Zero squares and n squares are the two shapes that round-trip exactly.
        let many = ContainerId::Floor {
            x: 1,
            y: 2,
            z: 0,
            squares: vec![(1, 2), (2, 2)],
        };
        assert_eq!(bytes.len() + 2 * 8, many.encode().len());
    }

    #[test]
    fn a_negative_square_count_means_no_squares() {
        // `squareCount > 0` is the reader's test, and the count is a signed byte.
        let mut bytes = vec![9];
        bytes.extend_from_slice(&1i32.to_be_bytes());
        bytes.extend_from_slice(&2i32.to_be_bytes());
        bytes.push(0);
        bytes.push(0x80);
        assert_eq!(
            ContainerId::decode(&bytes).unwrap(),
            ContainerId::Floor {
                x: 1,
                y: 2,
                z: 0,
                squares: Vec::new()
            }
        );
    }

    #[test]
    fn an_unknown_container_type_is_rejected() {
        assert_eq!(
            ContainerId::decode(&[10]),
            Err(DecodeError::BadContainerType(10))
        );
    }

    #[test]
    fn truncated_container_ids_are_errors() {
        for id in sample_ids() {
            let bytes = id.encode();
            for cut in 0..bytes.len() {
                assert!(ContainerId::decode(&bytes[..cut]).is_err());
            }
        }
    }

    fn sample_transaction(state: TransactionState) -> ItemTransaction {
        ItemTransaction {
            id: 7,
            state,
            player: 2,
            entries: vec![
                TransactionEntry {
                    item_id: 1_300_000,
                    source: ContainerId::ObjectContainer {
                        x: 10_745,
                        y: 9_412,
                        z: 0,
                        index: 4,
                        container_index: 0,
                    },
                    destination: ContainerId::PlayerInventory { player: 2 },
                },
                TransactionEntry {
                    item_id: -1,
                    source: ContainerId::WorldObject {
                        x: 10_745,
                        y: 9_413,
                        z: 0,
                        world_item_id: 5,
                    },
                    destination: ContainerId::PlayerInventory { player: 2 },
                },
            ],
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        }
    }

    #[test]
    fn a_transaction_round_trips_in_every_state_with_every_optional_part() {
        for state in [
            TransactionState::Request,
            TransactionState::Accept,
            TransactionState::Done,
        ] {
            let mut packet = sample_transaction(state);
            assert_eq!(ItemTransaction::decode(&packet.encode()).unwrap(), packet);
            packet.extra = Some("Open".to_owned());
            packet.direction = Some(3);
            packet.duration = Some(1_000);
            packet.offset = Some((0.5, -0.25, 0.0));
            let bytes = packet.encode();
            assert_eq!(ItemTransaction::decode(&bytes).unwrap(), packet);
        }
    }

    #[test]
    fn a_reject_is_two_bytes() {
        let reject = ItemTransaction {
            id: -3,
            state: TransactionState::Reject,
            player: -1,
            entries: Vec::new(),
            extra: None,
            direction: None,
            duration: None,
            offset: None,
        };
        assert_eq!(reject.encode(), [0xfd, 0]);
        assert_eq!(ItemTransaction::decode(&[0xfd, 0]).unwrap(), reject);
    }

    #[test]
    fn flags_are_extra_direction_duration_offset() {
        let mut packet = sample_transaction(TransactionState::Accept);
        packet.duration = Some(1_000);
        let bytes = packet.encode();
        // The flag byte sits before the duration: 1 byte flag, 8 bytes duration.
        assert_eq!(bytes[bytes.len() - 9], 4);
        packet.offset = Some((1.0, 2.0, 3.0));
        let bytes = packet.encode();
        assert_eq!(bytes[bytes.len() - 1 - 12 - 8], 4 | 8);
    }

    #[test]
    fn a_transaction_with_a_corrupt_count_is_an_error() {
        let mut bytes = sample_transaction(TransactionState::Request).encode();
        bytes[4..8].copy_from_slice(&i32::MAX.to_be_bytes());
        assert!(ItemTransaction::decode(&bytes).is_err());
        assert!(ItemTransaction::decode(&[1, 9]).is_err());
        let good = sample_transaction(TransactionState::Request).encode();
        for cut in 0..good.len() {
            assert!(ItemTransaction::decode(&good[..cut]).is_err(), "cut {cut}");
        }
    }

    #[test]
    fn a_container_request_round_trips() {
        let request = RequestItemsForContainer {
            player: 1,
            container: sample_ids()[4].clone(),
        };
        assert_eq!(
            RequestItemsForContainer::decode(&request.encode()).unwrap(),
            request
        );
    }

    #[test]
    fn add_and_remove_packets_follow_the_container_id() {
        let container = ContainerId::PlayerInventory { player: 4 };
        let add = encode_add_items(&container, &[ItemRecord::plain(5, 9)]);
        assert_eq!(&add[..3], [7, 0, 4]);
        let mut reader = Reader::new(&add[3..]);
        let items = crate::item::read_items(&mut reader).unwrap();
        assert_eq!(items[0].id(), 9);
        assert_eq!(
            encode_remove_items(&container, &[9, 10]),
            [7, 0, 4, 0, 2, 0, 0, 0, 9, 0, 0, 0, 10]
        );
    }

    #[test]
    fn object_change_containers_is_a_reset_with_the_whole_list() {
        let mut first = ItemContainerData::new("counter", 50);
        first.items = vec![ItemRecord::plain(5, 1)];
        let second = ItemContainerData::new("freezer", 15);
        let bytes = encode_object_change_containers(
            ObjectChangeTarget::SquareObject {
                x: 10_745.0,
                y: 9_412.0,
                z: 0.0,
                index: 4,
            },
            &[first.clone(), second.clone()],
        );
        assert_eq!(bytes[0], 0, "selector: square object");
        // selector, three f32, i32 index, change = CONTAINERS (2), count.
        assert_eq!(bytes[1 + 12 + 4], 2);
        assert_eq!(bytes[1 + 12 + 4 + 1], 2);
        let mut reader = Reader::new(&bytes[1 + 12 + 4 + 2..]);
        assert_eq!(ItemContainerData::read(&mut reader).unwrap(), first);
        assert_eq!(ItemContainerData::read(&mut reader).unwrap(), second);
        reader.finish().unwrap();
    }

    #[test]
    fn a_player_target_is_selector_one() {
        let bytes = encode_object_change_containers(ObjectChangeTarget::Player { id: 4 }, &[]);
        assert_eq!(bytes, [1, 0, 4, 2, 0]);
    }

    #[test]
    fn the_object_state_request_counts_shorts() {
        let bytes = encode_chunk_object_state_request(&[(1343, 1176), (1344, 1176)]);
        assert_eq!(&bytes[..4], 4i32.to_be_bytes());
        assert_eq!(
            decode_chunk_object_state_request(&bytes).unwrap(),
            [(1343, 1176), (1344, 1176)]
        );
        assert!(decode_chunk_object_state_request(&[0, 0, 0, 8, 0, 1]).is_err());
    }

    #[test]
    fn an_empty_object_state_response_is_not_sent() {
        assert_eq!(encode_chunk_object_state(1, 2, &[]), None);
        // A record with no payload is the same as no record.
        let empty = ObjectState {
            xyz: 1,
            object_index: 0,
            name_hash: 0,
            state: Vec::new(),
        };
        assert_eq!(encode_chunk_object_state(1, 2, &[empty]), None);
    }

    #[test]
    fn object_state_records_end_with_minus_one() {
        let door = ObjectState {
            xyz: 3 + 4 * 8,
            object_index: 2,
            name_hash: java_string_hash("Door"),
            state: door_state(true, false, false, -1),
        };
        let bytes = encode_chunk_object_state(1343, 1176, &[door]).unwrap();
        assert_eq!(&bytes[..4], [0x05, 0x3f, 0x04, 0x98]);
        // xyz, index, hash, length 7, then 7 state bytes, then -1.
        assert_eq!(bytes.len(), 4 + 2 + 2 + 4 + 2 + 7 + 2);
        assert_eq!(&bytes[bytes.len() - 2..], [0xff, 0xff]);
        assert_eq!(&bytes[12..14], [0, 7]);
    }

    #[test]
    fn java_string_hash_matches_the_jdk() {
        // Values from `"...".hashCode()` on the JDK.
        assert_eq!(java_string_hash(""), 0);
        assert_eq!(java_string_hash("a"), 97);
        assert_eq!(java_string_hash("Door"), 2_136_014);
        assert_eq!(java_string_hash("Window"), -1_703_884_784);
        assert_eq!(java_string_hash("hello world"), 1_794_106_052);
        // Wraps rather than overflowing; non-BMP text is hashed per UTF-16 unit.
        assert_eq!(java_string_hash("\u{1f600}"), 1_772_899);
    }

    #[test]
    fn stock_4223_live_sync_and_chunk_state_have_distinct_class_fields() {
        // 20261217-222900-stock-4223-sync, frames 9419, 12705, 8584 and 950.
        let door = [
            0, 0, 0x29, 0x8b, 0, 0, 0x28, 0x1c, 0, 0, 0, 0, 4, 1, 0, 17,
            1, 0, 0, 0, 0, 0, 0, 1, 0xf4, 0, 0, 0,
        ];
        let window = [
            0, 0, 0x29, 0x90, 0, 0, 0x28, 0x1e, 0, 0, 0, 0, 2, 1, 0, 26,
            1, 0, 0, 0, 0, 0, 0, 0, 50,
        ];
        let light = [0, 0, 0x29, 0x8b, 0, 0, 0x28, 0x1b, 0, 0, 0, 0, 1, 1, 1, 29];
        for (wire, class) in [
            (&door[..], crate::map_object::CLASS_DOOR),
            (&window[..], crate::map_object::CLASS_WINDOW),
            (&light[..], crate::map_object::CLASS_LIGHT_SWITCH),
        ] {
            let sync = SyncIsoObject::decode(wire).unwrap();
            assert_eq!(sync.class_id, class);
            assert_eq!(sync.body, wire[16..]);
            assert_eq!(sync.encode(), wire);
        }
        assert!(DoorSync::parse(&door[16..]).unwrap().open);
        let locked = ObjectState {
            xyz: 17,
            object_index: 2,
            name_hash: java_string_hash("Window"),
            state: vec![1],
        };
        assert_eq!(encode_chunk_object_state(1375, 1213, &[locked]).unwrap(), [
            5, 0x5f, 4, 0xbd, 0, 17, 0, 2, 0x9a, 0x70, 0xc8, 0x10, 0, 1, 1, 255, 255,
        ]);
    }

    #[test]
    fn the_sync_envelope_is_the_same_for_every_class_and_the_body_is_left_alone() {
        let sync = SyncIsoObject {
            x: 10_745,
            y: 9_412,
            z: 0,
            index: 3,
            exist: 1,
            state: 0,
            class_id: crate::map_object::CLASS_DOOR,
            body: vec![9, 9, 9],
        };
        let bytes = sync.encode();
        assert_eq!(&bytes[12..], &[3, 1, 0, 17, 9, 9, 9]);
        assert_eq!(SyncIsoObject::decode(&bytes).unwrap(), sync);
        assert!(SyncIsoObject::decode(&bytes[..15]).is_err());
    }

    #[test]
    fn a_door_body_round_trips_and_a_non_door_body_is_refused() {
        let door = DoorSync {
            open: true,
            locked: false,
            locked_by_key: false,
            was_trying_toggle_locked: false,
            was_trying_toggle_barricaded: true,
            health: 500,
            last_player: 3,
            has_parts: false,
        };
        assert_eq!(DoorSync::parse(&door.encode()), Some(door.clone()));
        assert_eq!(door.encode().len(), 12);
        // A flag byte that is not a boolean, a short body, leftover bytes with no
        // parts announced: none of these is a door.
        let mut bad_flag = door.encode();
        bad_flag[1] = 7;
        assert_eq!(DoorSync::parse(&bad_flag), None);
        assert_eq!(DoorSync::parse(&door.encode()[..11]), None);
        let mut extra = door.encode();
        extra.push(0);
        assert_eq!(DoorSync::parse(&extra), None);
        // With parts announced the rest is not interpreted.
        let mut with_parts = door.clone();
        with_parts.has_parts = true;
        let mut bytes = with_parts.encode();
        bytes.extend_from_slice(&[1, 2, 3]);
        assert_eq!(DoorSync::parse(&bytes), Some(with_parts));
    }

    #[test]
    fn remove_item_from_square_round_trips() {
        let bytes = encode_remove_item_from_square(10_745, 9_412, 1, 6);
        assert_eq!(bytes, [0, 0, 0x29, 0xf9, 0, 0, 0x24, 0xc4, 1, 0, 6]);
        assert_eq!(
            decode_remove_item_from_square(&bytes).unwrap(),
            (10_745, 9_412, 1, 6)
        );
        assert!(decode_remove_item_from_square(&bytes[..10]).is_err());
        let mut long = bytes.clone();
        long.push(0);
        assert!(decode_remove_item_from_square(&long).is_err());
    }

    #[test]
    fn door_and_window_state_match_the_source() {
        assert_eq!(door_state(true, false, true, 5), [1, 0, 1, 0, 0, 0, 5]);
        assert_eq!(window_state(true), [1]);
    }
}
