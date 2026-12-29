//! A world item: an item lying on a square (`IsoWorldInventoryObject`).
//!
//! The layout is `M4-PERSISTENCE.md` section 6b:
//!
//! ```text
//! AddItemToMap (129):
//!       <IsoWorldInventoryObject.save>     # below; it starts with the
//!                                          # `serialized, classId` pair, which is
//!                                          # what the client factory reads
//!   i32 squareX, i32 squareY, i32 squareZ
//!   i32 objectIndex                        # index in the square's object list
//!   u8  isSpecialObject, u8 isWorldObject
//!
//! IsoWorldInventoryObject.save:
//!   u8  serialized = 1
//!   u8  classId = 6
//!   f32 xoff, yoff, zoff, offsetX, offsetY
//!   i32 length, <InventoryItem.save, length bytes>     # saveWithSize
//!   f64 dropTime
//!   u8  bits          # 1 ignoreRemoveSandbox, 2 entity follows, 4 extendedPlacement
//! ```
//!
//! The same payload is what a chunk blob carries for a world object (object entry
//! flag `4`), which is how a dropped item is still there after a restart.
//!
//! **Corrected against the stock client.** `M4-PERSISTENCE.md` 6b lists a leading
//! `u8 classId` *and* the `serialized, classId` pair of the payload. Sent that
//! way (`06 01 06 ...`) the client read `06` as the serialized flag and `01` as
//! the class id and built an `IsoPlayer` (`IsoObject.loadFromRemoteBuffer` ->
//! `IsoPlayer.load`, from its own log). The class id the factory consumes **is**
//! the payload's own second byte, so the packet starts `01 06`.
//!
//! **Not attributed by the spec** (see `M4-STATUS.md`): the unit of `dropTime`;
//! the meaning of `isSpecialObject` / `isWorldObject` for a dropped item beyond
//! "which list". In 42.23 the world object holds the fluid component while
//! the item is on the ground. The inventory record owns it again on pickup.

use crate::item::ItemRecord;
use crate::writer::{put_f32, put_f64, put_i32};
use crate::{DecodeError, Reader};

/// Stock `AddExplosiveTrap` (138), sent to clients when an instant thrown
/// explosive creates a trap. Item bytes use the stock `saveWithSize` framing.
#[derive(Debug, Clone, PartialEq)]
pub struct ExplosiveTrap {
    pub position: (i32, i32, i8),
    pub item: Option<(i16, crate::item::ItemRecord)>,
}

impl ExplosiveTrap {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(self.position.0.to_be_bytes());
        out.extend(self.position.1.to_be_bytes());
        out.push(self.position.2 as u8);
        out.push(u8::from(self.item.is_some()));
        if let Some((player, item)) = &self.item {
            out.extend(player.to_be_bytes());
            out.extend((item.as_bytes().len() as i32).to_be_bytes());
            out.extend(item.as_bytes());
        }
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(payload);
        let position = (r.i32()?, r.i32()?, r.u8()? as i8);
        let item = if r.bool()? {
            let player = r.i16()?;
            let len = usize::try_from(r.i32()?)
                .map_err(|_| DecodeError::BadItem("explosive item length"))?;
            Some((
                player,
                crate::item::ItemRecord::from_bytes(r.take(len)?.to_vec())?,
            ))
        } else {
            None
        };
        r.finish()?;
        Ok(Self { position, item })
    }
}

const PLACED_TRAP_MOD_DATA: &str = "necrodTrapPlacement";
pub const PLACED_TRAP_TAG_HEADER: u8 = 0x40;

/// IsoObject's extended header and mod data, before the ordinary IsoTrap body.
pub fn write_placed_trap_tag(out: &mut Vec<u8>, placement: i32) {
    use crate::classes::{LuaTable, LuaValue};
    out.extend(4_u16.to_be_bytes());
    LuaTable(vec![(
        LuaValue::Str(PLACED_TRAP_MOD_DATA.into()),
        LuaValue::Num(f64::from(placement)),
    )])
    .write(out);
}

/// The ordinary or generation-tagged `IsoTrap` sent by `AddItemToMap` (129).
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedTrap {
    pub sprite_id: i32,
    pub placement: Option<i32>,
    pub sensor_range: i32,
    pub fire_starting_chance: i32,
    pub fire_starting_energy: i32,
    pub fire_range: i32,
    pub explosion_power: i32,
    pub explosion_range: i32,
    pub explosion_duration: i32,
    pub explosion_start: f32,
    pub smoke_range: i32,
    pub noise_range: i32,
    pub noise_duration: i32,
    pub noise_start: f32,
    pub extra_damage: f32,
    pub remote_control_id: i32,
    pub timer: i32,
    pub countdown_sound: String,
    pub explosion_sound: String,
    pub item: Option<ItemRecord>,
    pub position: (i32, i32, i32),
    pub object_index: i32,
    pub is_special_object: bool,
    pub is_world_object: bool,
}

impl PlacedTrap {
    /// IsoTrap's own bytes, without the common IsoObject header or mod data.
    pub fn object_body(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_trap_body(&mut out);
        out
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![1, 19]; // serialized IsoTrap
        put_i32(&mut out, self.sprite_id);
        out.push(if self.placement.is_some() { PLACED_TRAP_TAG_HEADER } else { 0 });
        if let Some(placement) = self.placement {
            write_placed_trap_tag(&mut out, placement);
        }
        self.write_trap_body(&mut out);
        for value in [self.position.0, self.position.1, self.position.2, self.object_index] { put_i32(&mut out, value); }
        out.push(u8::from(self.is_special_object));
        out.push(u8::from(self.is_world_object));
        out
    }

    fn write_trap_body(&self, out: &mut Vec<u8>) {
        for value in [self.sensor_range, self.fire_starting_chance, self.fire_starting_energy,
            self.fire_range, self.explosion_power, self.explosion_range, self.explosion_duration] {
            put_i32(out, value);
        }
        put_f32(out, self.explosion_start);
        for value in [self.smoke_range, self.noise_range, self.noise_duration] { put_i32(out, value); }
        put_f32(out, self.noise_start);
        put_f32(out, self.extra_damage);
        put_i32(out, self.remote_control_id);
        put_i32(out, self.timer);
        crate::write_utf(out, &self.countdown_sound);
        crate::write_utf(out, &self.explosion_sound);
        out.push(u8::from(self.item.is_some()));
        if let Some(item) = &self.item {
            put_i32(out, item.as_bytes().len() as i32);
            out.extend_from_slice(item.as_bytes());
        }
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(payload);
        if r.u8()? != 1 || r.u8()? != 19 { return Err(DecodeError::BadItem("not a serialized IsoTrap")); }
        let sprite_id = r.i32()?;
        let placement = match r.u8()? {
            0 => None,
            PLACED_TRAP_TAG_HEADER if r.i16()? == 4 => {
                use crate::classes::{LuaTable, LuaValue};
                let table = LuaTable::read(&mut r, 0)?;
                match table.0.as_slice() {
                    [(LuaValue::Str(key), LuaValue::Num(id))]
                        if key == PLACED_TRAP_MOD_DATA
                            && (1.0..=f64::from(i32::MAX)).contains(id)
                            && id.fract() == 0.0 => Some(*id as i32),
                    _ => return Err(DecodeError::BadItem("invalid IsoTrap placement tag")),
                }
            }
            _ => return Err(DecodeError::BadItem("unsupported IsoTrap base header")),
        };
        let sensor_range = r.i32()?;
        let fire_starting_chance = r.i32()?;
        let fire_starting_energy = r.i32()?;
        let fire_range = r.i32()?;
        let explosion_power = r.i32()?;
        let explosion_range = r.i32()?;
        let explosion_duration = r.i32()?;
        let explosion_start = r.f32()?;
        let smoke_range = r.i32()?;
        let noise_range = r.i32()?;
        let noise_duration = r.i32()?;
        let noise_start = r.f32()?;
        let extra_damage = r.f32()?;
        let remote_control_id = r.i32()?;
        let timer = r.i32()?;
        let countdown_sound = r.utf()?;
        let explosion_sound = r.utf()?;
        let item = if r.bool()? {
            let size = usize::try_from(r.i32()?).map_err(|_| DecodeError::BadItem("trap item length"))?;
            Some(ItemRecord::from_bytes(r.take(size)?.to_vec())?)
        } else { None };
        let position = (r.i32()?, r.i32()?, r.i32()?);
        let object_index = r.i32()?;
        let is_special_object = r.bool()?;
        let is_world_object = r.bool()?;
        r.finish()?;
        Ok(Self { sprite_id, placement, sensor_range, fire_starting_chance, fire_starting_energy,
            fire_range, explosion_power, explosion_range, explosion_duration, explosion_start,
            smoke_range, noise_range, noise_duration, noise_start, extra_damage, remote_control_id,
            timer, countdown_sound, explosion_sound, item, position, object_index,
            is_special_object, is_world_object })
    }
}

/// `WorldInventoryItem` in the class-id registry.
pub const WORLD_INVENTORY_ITEM: u8 = 6;

/// One item on the ground and where in its square it sits.
#[derive(Debug, Clone, PartialEq)]
pub struct WorldItemObject {
    pub xoff: f32,
    pub yoff: f32,
    pub zoff: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub item: ItemRecord,
    pub drop_time: f64,
    pub bits: u8,
}

impl WorldItemObject {
    /// An item dropped at `offset` inside its square, with everything else at its
    /// default.
    pub fn dropped(item: ItemRecord, offset: (f32, f32, f32)) -> Self {
        Self {
            xoff: offset.0,
            yoff: offset.1,
            zoff: offset.2,
            offset_x: 0.0,
            offset_y: 0.0,
            item,
            drop_time: 0.0,
            bits: 0,
        }
    }

    /// `IsoWorldInventoryObject.save`.
    pub fn write_payload(&self, out: &mut Vec<u8>) {
        out.push(1); // serialized
        out.push(WORLD_INVENTORY_ITEM);
        for value in [
            self.xoff,
            self.yoff,
            self.zoff,
            self.offset_x,
            self.offset_y,
        ] {
            put_f32(out, value);
        }
        // IsoWorldInventoryObject transfers just the fluid component. Keep the
        // persisted inventory record intact so picking it up reverses this step.
        let split = self.item.components().and_then(|mut components| {
            let at = components.iter().position(|c| c.type_id == crate::fluid::FLUID_COMPONENT)?;
            let fluid = components.remove(at);
            Some((self.item.with_components(&components)?, fluid))
        });
        let item = split.as_ref().map_or(&self.item, |(item, _)| item);
        put_i32(out, item.as_bytes().len() as i32);
        out.extend_from_slice(item.as_bytes());
        put_f64(out, self.drop_time);
        if let Some((_, fluid)) = split {
            out.extend([self.bits | 2, 1]);
            put_i32(out, (2 + fluid.body.len()) as i32);
            out.extend(fluid.type_id.to_be_bytes());
            out.extend(fluid.body);
        } else {
            out.push(self.bits);
        }
    }

    pub fn payload(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_payload(&mut out);
        out
    }

    pub(crate) fn read_payload(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        if reader.u8()? != 1 {
            return Err(DecodeError::BadItem("a world item that is not serialized"));
        }
        if reader.u8()? != WORLD_INVENTORY_ITEM {
            return Err(DecodeError::BadItem("not a WorldInventoryItem class id"));
        }
        let xoff = reader.f32()?;
        let yoff = reader.f32()?;
        let zoff = reader.f32()?;
        let offset_x = reader.f32()?;
        let offset_y = reader.f32()?;
        let length = reader.i32()?;
        let length = usize::try_from(length)
            .ok()
            .filter(|length| *length > 0 && *length <= reader.remaining())
            .ok_or(DecodeError::BadItem("world item length prefix"))?;
        let item = ItemRecord::from_bytes(reader.take(length)?.to_vec())?;
        // The prefix must be the item's own length: an item whose base fields
        // run past it was cut short by a wrong prefix.
        if item.tail_offset().is_some_and(|tail| tail > length) {
            return Err(DecodeError::BadItem("world item length prefix"));
        }
        let drop_time = reader.f64()?;
        let bits = reader.u8()?;
        let item = if bits & 2 != 0 {
            let bad = DecodeError::BadItem("invalid world item fluid component");
            if reader.u8()? != 1 {
                return Err(bad);
            }
            let length = reader.i32()?;
            if length < 2 || reader.i16()? != crate::fluid::FLUID_COMPONENT {
                return Err(bad);
            }
            let body = reader.take((length - 2) as usize)?;
            let mut components = item.components().unwrap_or_default();
            if components.iter().any(|c| c.type_id == crate::fluid::FLUID_COMPONENT)
                || crate::fluid::FluidContainer::from_encoded(body).is_none()
            {
                return Err(bad);
            }
            components.push(crate::item::Component {
                type_id: crate::fluid::FLUID_COMPONENT,
                body: body.to_vec(),
            });
            item.with_components(&components).ok_or(bad)?
        } else {
            item
        };
        let bits = bits & !2;
        Ok(Self {
            xoff,
            yoff,
            zoff,
            offset_x,
            offset_y,
            item,
            drop_time,
            bits,
        })
    }

    pub fn decode_payload(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let object = Self::read_payload(&mut reader)?;
        reader.finish()?;
        Ok(object)
    }
}

/// `AddItemToMap` (129).
#[derive(Debug, Clone, PartialEq)]
pub struct AddItemToMap {
    pub object: WorldItemObject,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub object_index: i32,
    pub is_special_object: bool,
    pub is_world_object: bool,
}

impl AddItemToMap {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.object.write_payload(&mut out);
        put_i32(&mut out, self.x);
        put_i32(&mut out, self.y);
        put_i32(&mut out, self.z);
        put_i32(&mut out, self.object_index);
        out.push(u8::from(self.is_special_object));
        out.push(u8::from(self.is_world_object));
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let object = WorldItemObject::read_payload(&mut reader)?;
        let packet = Self {
            object,
            x: reader.i32()?,
            y: reader.i32()?,
            z: reader.i32()?,
            object_index: reader.i32()?,
            is_special_object: reader.u8()? != 0,
            is_world_object: reader.u8()? != 0,
        };
        reader.finish()?;
        Ok(packet)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn captured_stock_timed_trap_round_trips() {
        // Stock 42.22.2, mod-loaded non-admin, PipeBombTriggered placement.
        let hex = concat!(
            "01130002782000000000000000000000000000000000000000005a0000000700000000",
            "000000000000000000000000000000000000000000000000ffffffff0000000a0000",
            "000f50697065426f6d624578706c6f6465010000003004f7ff0c750167400200200000",
            "000000018102194120000000000000000000003f8000000000000a0000000000000000",
            "00002af5000025e500000000000000020000"
        );
        let bytes: Vec<u8> = hex.as_bytes().chunks_exact(2).map(|pair| {
            u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()
        }).collect();
        let trap = super::PlacedTrap::decode(&bytes).unwrap();
        assert_eq!(trap.position, (10997, 9701, 0));
        assert_eq!((trap.explosion_power, trap.explosion_range, trap.timer), (90, 7, 10));
        assert_eq!((trap.sensor_range, trap.remote_control_id), (0, -1));
        assert_eq!(trap.explosion_sound, "PipeBombExplode");
        assert_eq!(trap.item.as_ref().unwrap().id(), 0x0c750167);
        assert_eq!(trap.placement, None);
        assert_eq!(trap.encode(), bytes);
        for end in 0..bytes.len() { assert!(super::PlacedTrap::decode(&bytes[..end]).is_err()); }
        let mut unsupported = bytes.clone();
        unsupported[6] = 1;
        assert!(super::PlacedTrap::decode(&unsupported).is_err());
        let raw_body = trap.object_body();
        let mut tagged = trap;
        tagged.placement = Some(i32::MAX);
        let encoded = tagged.encode();
        assert_eq!(&encoded[6..9], &[0x40, 0, 4]);
        assert_eq!(super::PlacedTrap::decode(&encoded).unwrap(), tagged);
        assert_eq!(tagged.object_body(), raw_body);
        for end in 0..encoded.len() { assert!(super::PlacedTrap::decode(&encoded[..end]).is_err()); }
    }

    #[test]
    fn captured_stock_molotov_trap_round_trips() {
        let hex = concat!(
            "00002a120000281f000100000000002c0c85ff3dcc2c6f4002002000000000000180021941",
            "00000000000000000000003f8000000000000000000000",
        );
        let bytes: Vec<u8> = hex.as_bytes().chunks_exact(2).map(|pair|
            u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect();
        let decoded = super::ExplosiveTrap::decode(&bytes).unwrap();
        assert_eq!(decoded.position, (10770, 10271, 0));
        assert_eq!(decoded.item.as_ref().unwrap().0, 0);
        assert_eq!(decoded.item.as_ref().unwrap().1.id(), 1036790895);
        assert_eq!(decoded.encode(), bytes);
    }

    #[test]
    fn explosive_trap_packet_preserves_owner_and_item_framing() {
        use super::ExplosiveTrap;
        use crate::item::ItemRecord;
        let packet = ExplosiveTrap {
            position: (8137, 11754, 0),
            item: Some((7, ItemRecord::plain(42, 1234))),
        };
        let bytes = packet.encode();
        assert_eq!(crate::PacketType::AddExplosiveTrap.id(), 138);
        assert_eq!(crate::PacketType::from_id(138), Some(crate::PacketType::AddExplosiveTrap));
        assert_eq!(&bytes[..12], &[0, 0, 31, 201, 0, 0, 45, 234, 0, 1, 0, 7]);
        assert_eq!(ExplosiveTrap::decode(&bytes).unwrap(), packet);
        assert!(ExplosiveTrap::decode(&bytes[..bytes.len() - 1]).is_err());
        let empty = ExplosiveTrap {
            position: (1, 2, -1),
            item: None,
        };
        assert_eq!(ExplosiveTrap::decode(&empty.encode()).unwrap(), empty);
    }
    use super::*;
    use crate::classes::LuaTable;

    fn sample(item: ItemRecord) -> AddItemToMap {
        AddItemToMap {
            object: WorldItemObject::dropped(item, (0.25, 0.75, 0.0)),
            x: 10_745,
            y: 9_412,
            z: 0,
            object_index: 4,
            is_special_object: false,
            is_world_object: true,
        }
    }

    #[test]
    fn stock_ground_fluid_moves_between_item_and_object_without_losing_other_components() {
        // 42.23.0 AddItemToMap frames 882 and 1554, empty mug and partially filled bottle.
        for (hex, amount) in [
            (concat!(
                "01063da44fd03e36ec48000000000000000000000000000000601347ff155ba7a440460020010000",
                "0001000007546f6f6c74697000001b546f6f6c7469705f6974656d5f5261696e46726f6d47726f75",
                "6e6400000000010000001300090101000d426173652e4d7567576869746500000000000000004320",
                "00004000a8ec00000000020100000011000202c13e4ccccd00034d75673e4ccccd0000298b000024",
                "fa00000000000000020001",
            ), 0.0),
            (concat!(
                "01063eb30da43e230048000000000000000000000000000000680653ff61e113e940460020010000",
                "0001000007546f6f6c746970000020546f6f6c7469705f6974656d5f4f6e6c795075726966794d69",
                "63726f77617665000000000100000016000901010010426173652e5761746572426f74746c650000",
                "000000000000438f80004002a76100000000020100000019000200c601013f666666000d426f7474",
                "6c65506c61737469630000298b000024fa00000000000000030001",
            ), 0.9),
        ] {
            let bytes: Vec<u8> = hex.as_bytes().chunks_exact(2).map(|pair|
                u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect();
            let packet = AddItemToMap::decode(&bytes).unwrap();
            let item = &packet.object.item;
            let fluid = crate::fluid::FluidContainer::from_item(item).unwrap();
            assert_eq!(fluid.amount(), amount);
            assert_eq!(item.components().unwrap().len(), 2);
            assert_eq!(packet.encode(), bytes);
        }
    }

    #[test]
    fn a_dropped_item_encodes_to_the_documented_bytes() {
        let item = ItemRecord::fresh(7, 0x0102_0304);
        let bytes = sample(item.clone()).encode();
        let length = item.as_bytes().len();
        let mut expected = vec![1, 6];
        for value in [0.25f32, 0.75, 0.0, 0.0, 0.0] {
            expected.extend_from_slice(&value.to_be_bytes());
        }
        expected.extend_from_slice(&(length as i32).to_be_bytes());
        expected.extend_from_slice(item.as_bytes());
        expected.extend_from_slice(&0f64.to_be_bytes());
        expected.push(0);
        for value in [10_745i32, 9_412, 0, 4] {
            expected.extend_from_slice(&value.to_be_bytes());
        }
        expected.extend_from_slice(&[0, 1]);
        assert_eq!(bytes, expected);
    }

    #[test]
    fn a_dropped_item_round_trips_with_its_exact_item_bytes() {
        // The item is exactly what the M4 `InventoryItem.save` encoder made: a
        // book with a literature tail and mod data.
        let mut table = LuaTable::default();
        table.insert_str("literatureTitle", "Fishing Weekly");
        let book =
            ItemRecord::fresh_literature(528, 99, &crate::item::LiteratureTail::new(40, true))
                .with_mod_data(&table)
                .unwrap();
        let packet = sample(book.clone());
        let back = AddItemToMap::decode(&packet.encode()).unwrap();
        assert_eq!(back, packet);
        assert_eq!(back.object.item.as_bytes(), book.as_bytes());
        assert_eq!(
            back.object
                .item
                .mod_data()
                .unwrap()
                .get_str("literatureTitle"),
            Some("Fishing Weekly")
        );
    }

    #[test]
    fn a_length_prefix_that_does_not_match_the_item_is_rejected_cleanly() {
        let item = ItemRecord::fresh(7, 1);
        let good = sample(item.clone()).encode();
        let prefix_at = 2 + 5 * 4;
        // Too long: it swallows the drop time and more, and what follows no longer
        // parses.
        for wrong in [
            item.as_bytes().len() + 1,
            item.as_bytes().len() + 9,
            100_000,
        ] {
            let mut bytes = good.clone();
            bytes[prefix_at..prefix_at + 4].copy_from_slice(&(wrong as i32).to_be_bytes());
            assert!(AddItemToMap::decode(&bytes).is_err(), "prefix {wrong}");
        }
        // Too short: the item is cut and the rest is leftover or misread.
        for wrong in [0usize, 1, 5, item.as_bytes().len() - 1] {
            let mut bytes = good.clone();
            bytes[prefix_at..prefix_at + 4].copy_from_slice(&(wrong as i32).to_be_bytes());
            assert!(AddItemToMap::decode(&bytes).is_err(), "prefix {wrong}");
        }
        let mut negative = good.clone();
        negative[prefix_at..prefix_at + 4].copy_from_slice(&(-1i32).to_be_bytes());
        assert!(AddItemToMap::decode(&negative).is_err());
        // It is never read as a second item: a good packet decodes to one.
        assert_eq!(AddItemToMap::decode(&good).unwrap().object.item, item);
    }

    #[test]
    fn truncation_a_wrong_class_and_a_missing_entity_are_errors() {
        let good = sample(ItemRecord::fresh(7, 1)).encode();
        for cut in 0..good.len() {
            assert!(AddItemToMap::decode(&good[..cut]).is_err(), "cut {cut}");
        }
        let mut wrong_class = good.clone();
        wrong_class[1] = 17; // Door
        assert!(AddItemToMap::decode(&wrong_class).is_err());
        let mut not_serialized = good.clone();
        not_serialized[0] = 0;
        assert!(AddItemToMap::decode(&not_serialized).is_err());
        // The first version of the layout (a leading class id before the pair) is
        // not accepted: the client read it as an IsoPlayer.
        let mut doubled = vec![6];
        doubled.extend_from_slice(&good);
        assert!(AddItemToMap::decode(&doubled).is_err());
        // Bit 2 requires an entity before the square coordinates.
        let bits_at = good.len() - 16 - 2 - 1;
        let mut entity = good.clone();
        entity[bits_at] = 2;
        assert!(AddItemToMap::decode(&entity).is_err());
        let mut trailing = good;
        trailing.push(0);
        assert!(AddItemToMap::decode(&trailing).is_err());
    }
}
