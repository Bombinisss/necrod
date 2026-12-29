//! Stock Search Mode zone requests and saved Lua icon tables.

use crate::classes::{LuaTable, LuaValue};
use crate::writer::{put_i16, put_utf};
use crate::{DecodeError, Reader};

pub struct ZoneRequest {
    pub slot: i16,
    pub focus: String,
}

impl ZoneRequest {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        Ok(Self {
            slot: reader.i16()?,
            focus: reader.utf()?,
        })
    }
}

/// Alternate Lua sendIconFound notification. Unlike ForageSpot it supplies
/// a type and the distance travelled, never an icon identifier.
pub struct ItemFound {
    pub slot: i16,
    pub full_type: String,
    pub distance: f32,
}

impl ItemFound {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let slot = reader.i16()?;
        let full_type = reader.utf()?;
        let distance = reader.f32()?;
        reader.finish()?;
        Ok(Self {
            slot,
            full_type,
            distance,
        })
    }
}

pub struct Spot {
    pub slot: i16,
    pub icon_id: String,
}

impl Spot {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let slot = reader.i16()?;
        let icon_id = reader.utf()?;
        reader.finish()?;
        Ok(Self { slot, icon_id })
    }
}

#[derive(Clone, Debug)]
pub struct Icon {
    pub id: String,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub full_type: String,
    pub category: String,
    pub count: u32,
}

pub fn encode_pool(player: i16, zone_id: &str, icons: &[Icon]) -> Vec<u8> {
    let mut payload = Vec::new();
    put_i16(&mut payload, player);
    put_utf(&mut payload, zone_id);
    let entries = icons
        .iter()
        .map(|icon| {
            let mut fields = LuaTable::default();
            fields.insert_num("x", f64::from(icon.x));
            fields.insert_num("y", f64::from(icon.y));
            fields.insert_num("z", f64::from(icon.z));
            fields.insert_str("itemType", &icon.full_type);
            fields.insert_str("catName", &icon.category);
            fields.insert_num("count", f64::from(icon.count));
            (LuaValue::Str(icon.id.clone()), LuaValue::Table(fields))
        })
        .collect();
    LuaTable(entries).write(&mut payload);
    payload
}
