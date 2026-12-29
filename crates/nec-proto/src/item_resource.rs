//! Item resource snapshots for an entity's named resource slots.
use crate::{
    item::{write_items, ItemRecord},
    writer::{put_f32, put_f64, put_i16, put_i32, put_i64, put_utf},
    DecodeError, Reader,
};

pub const DRYING_COMPONENT: i16 = 22;
const START: i16 = 1005;
const STOP: i16 = 1006;
const CRAFT_SYNC: i16 = 1003;

#[derive(Debug, PartialEq, Eq)]
pub struct DryingRequest {
    pub entity: i64,
    pub slot: i16,
    /// The stock start packet names the selected recipe. Stop omits it.
    pub operation: DryingOperation,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DryingOperation {
    Start(String),
    Stop,
}

impl DryingRequest {
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let entity = reader.i64()?;
        if reader.i16()? != -1 || reader.i16()? != DRYING_COMPONENT {
            return Err(DecodeError::BadEntityRequest(
                "not a drying processor packet",
            ));
        }
        let operation = reader.i16()?;
        if !reader.bool()? {
            return Err(DecodeError::BadEntityRequest(
                "processor request has no player",
            ));
        }
        let slot = reader.i16()?;
        let operation = match operation {
            START => DryingOperation::Start(reader.utf()?),
            STOP => DryingOperation::Stop,
            _ => {
                return Err(DecodeError::BadEntityRequest(
                    "unexpected drying processor operation",
                ))
            }
        };
        reader.finish()?;
        Ok(Self {
            entity,
            slot,
            operation,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Io {
    Input = 1,
    Output = 2,
}

pub fn snapshot(
    entity: i64,
    resource: &str,
    io: Io,
    capacity: u16,
    stack_any: bool,
    items: &[ItemRecord],
) -> Vec<u8> {
    let mut out = Vec::new();
    put_i64(&mut out, entity);
    put_utf(&mut out, resource);
    write_slot(&mut out, resource, io, capacity, stack_any, items);
    out
}

fn write_slot(
    out: &mut Vec<u8>,
    resource: &str,
    io: Io,
    capacity: u16,
    stack_any: bool,
    items: &[ItemRecord],
) {
    // Resource.save includes its ID again, after the optional-field header.
    out.push(0);
    put_utf(out, resource);
    out.extend_from_slice(&[1, io as u8]);
    put_f32(out, f32::from(capacity));
    out.push(u8::from(stack_any));
    write_items(out, items);
}

pub fn empty_drying_resources(capacity: u16) -> Vec<u8> {
    let mut out = Vec::new();
    put_i32(&mut out, 2);
    for (group, id, io, stack_any) in [
        ("craft_inputs", "craft_inputs_0", Io::Input, false),
        ("craft_outputs", "craft_outputs_0", Io::Output, true),
    ] {
        put_utf(&mut out, group);
        put_i32(&mut out, 1);
        out.push(1); // Item resource factory type.
        write_slot(&mut out, id, io, capacity, stack_any, &[]);
    }
    out
}

/// The saved CraftRecipeData for one active variable-count item batch.
pub struct DryingBatch<'a> {
    pub recipe: &'a str,
    pub script_version: i64,
    pub consumed: &'a [ItemRecord],
    pub elapsed: f64,
    pub wetness: f64,
    pub ratio: f32,
}

pub fn drying_progress(
    entity: i64,
    tag: &str,
    anim: &str,
    recipe_name: &str,
    active: &[DryingBatch<'_>],
) -> Vec<u8> {
    let mut out = Vec::new();
    put_i64(&mut out, entity);
    put_i16(&mut out, -1);
    put_i16(&mut out, DRYING_COMPONENT);
    put_i16(&mut out, CRAFT_SYNC);
    write_drying_logic(&mut out, tag, anim, active);
    put_utf(&mut out, recipe_name);
    out
}

pub fn empty_drying_logic(tag: &str, anim: &str) -> Vec<u8> {
    let mut out = Vec::new();
    write_drying_logic(&mut out, tag, anim, &[]);
    out
}

fn write_drying_logic(
    mut out: &mut Vec<u8>,
    tag: &str,
    anim: &str,
    active: &[DryingBatch<'_>],
) {
    // Recipe tag, group names, active batches in start order, and action animation.
    out.push(1 | 4 | 8 | if active.is_empty() { 0 } else { 16 } | 32);
    put_utf(&mut out, tag);
    put_utf(&mut out, "craft_inputs");
    put_utf(&mut out, "craft_outputs");
    if !active.is_empty() {
        put_i32(&mut out, active.len() as i32);
    }
    for batch in active {
        let mut record = vec![1];
        put_utf(&mut record, batch.recipe);
        put_i64(&mut record, batch.script_version);
        put_f64(&mut record, batch.elapsed);
        put_i32(&mut record, 1); // one recipe input row
        record.push(0); // input is consumed, so it will not move to outputs
        put_f32(&mut record, batch.consumed.len() as f32);
        record.extend_from_slice(&[0; 8]); // fluid and energy consumption totals
        record.extend_from_slice(&[0; 9]); // empty FluidSample
        record.extend_from_slice(&[0; 12]); // empty FluidConsume with poison level 0
        write_items(&mut record, batch.consumed);
        write_items(
            &mut record,
            batch.consumed.last().map_or(&[], std::slice::from_ref),
        );
        record.extend_from_slice(&[1, 0, 1]); // can consume, no mod data, consumed inputs
        put_f32(&mut record, batch.ratio);
        put_i32(&mut out, record.len() as i32);
        out.extend(record);
    }
    put_utf(&mut out, anim);
    put_i32(&mut out, active.len() as i32);
    for batch in active {
        put_f64(&mut out, batch.wetness);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{item::read_items, writer::put_i16, PacketType};

    #[test]
    fn item_slot_snapshot_includes_resource_id_and_saved_records() {
        let item = ItemRecord::plain(7, 108);
        let bytes = snapshot(42, "craft_outputs_0", Io::Output, 20, true, &[item.clone()]);
        assert_eq!(
            PacketType::from_id(302),
            Some(PacketType::SyncEntityResource)
        );
        let mut read = Reader::new(&bytes);
        assert_eq!(read.i64().unwrap(), 42);
        assert_eq!(read.utf().unwrap(), "craft_outputs_0");
        assert_eq!(read.u8().unwrap(), 0);
        assert_eq!(read.utf().unwrap(), "craft_outputs_0");
        assert_eq!(read.u8().unwrap(), 1);
        assert_eq!(read.u8().unwrap(), 2);
        assert_eq!(read.f32().unwrap(), 20.0);
        assert!(read.bool().unwrap());
        assert_eq!(read_items(&mut read).unwrap(), vec![item]);
        read.finish().unwrap();
    }

    #[test]
    fn processor_start_and_stop_use_connection_player_and_component_header() {
        let mut bytes = Vec::new();
        put_i64(&mut bytes, 42);
        put_i16(&mut bytes, -1);
        put_i16(&mut bytes, DRYING_COMPONENT);
        put_i16(&mut bytes, START);
        bytes.push(1);
        put_i16(&mut bytes, 0);
        put_utf(&mut bytes, "DryCorn");
        assert_eq!(
            DryingRequest::decode(&bytes).unwrap(),
            DryingRequest {
                entity: 42,
                slot: 0,
                operation: DryingOperation::Start("DryCorn".into())
            }
        );
        bytes[12..14].copy_from_slice(&STOP.to_be_bytes());
        bytes.truncate(17);
        assert_eq!(
            DryingRequest::decode(&bytes).unwrap(),
            DryingRequest {
                entity: 42,
                slot: 0,
                operation: DryingOperation::Stop
            }
        );
    }

    #[test]
    fn progress_keeps_stock_recipe_version_and_consumed_items_in_the_batch_block() {
        let item = ItemRecord::plain(7, 108);
        let bytes = drying_progress(
            42,
            "DryingRackGrain",
            "Untie_High",
            "DryCorn",
            &[DryingBatch {
                recipe: "Base.DryCorn",
                script_version: 4_813_959_536_840_478_387,
                consumed: std::slice::from_ref(&item),
                elapsed: 800.0,
                wetness: 0.2,
                ratio: 1.0,
            }],
        );
        let mut read = Reader::new(&bytes);
        assert_eq!(read.i64().unwrap(), 42);
        assert_eq!(read.i16().unwrap(), -1);
        assert_eq!(read.i16().unwrap(), DRYING_COMPONENT);
        assert_eq!(read.i16().unwrap(), CRAFT_SYNC);
        assert_eq!(read.u8().unwrap(), 61);
        assert_eq!(read.utf().unwrap(), "DryingRackGrain");
        assert_eq!(read.utf().unwrap(), "craft_inputs");
        assert_eq!(read.utf().unwrap(), "craft_outputs");
        assert_eq!(read.i32().unwrap(), 1);
        let length = read.i32().unwrap() as usize;
        let mut batch = Reader::new(read.take(length).unwrap());
        assert!(batch.bool().unwrap());
        assert_eq!(batch.utf().unwrap(), "Base.DryCorn");
        assert_eq!(batch.i64().unwrap(), 4_813_959_536_840_478_387);
        assert_eq!(batch.f64().unwrap(), 800.0);
        assert_eq!(batch.i32().unwrap(), 1);
        assert!(!batch.bool().unwrap());
        assert_eq!(batch.f32().unwrap(), 1.0);
        assert_eq!(batch.take(29).unwrap(), &[0; 29]);
        assert_eq!(read_items(&mut batch).unwrap(), vec![item.clone()]);
        assert_eq!(read_items(&mut batch).unwrap(), vec![item]);
        assert_eq!(batch.take(3).unwrap(), &[1, 0, 1]);
        assert_eq!(batch.f32().unwrap(), 1.0);
        batch.finish().unwrap();
        assert_eq!(read.utf().unwrap(), "Untie_High");
        assert_eq!(read.i32().unwrap(), 1);
        assert_eq!(read.f64().unwrap(), 0.2);
        assert_eq!(read.utf().unwrap(), "DryCorn");
        read.finish().unwrap();
    }

    #[test]
    fn progress_serializes_count_each_record_in_order_then_count_and_each_wetness() {
        let item = ItemRecord::plain(7, 108);
        let make = |recipe, elapsed, wetness| DryingBatch {
            recipe,
            script_version: 9,
            consumed: std::slice::from_ref(&item),
            elapsed,
            wetness,
            ratio: 1.0,
        };
        let batches = [make("Base.DryRoses", 10.0, 0.25), make("Base.DryBasil", 20.0, 0.5)];
        let bytes = drying_progress(42, "DryingRackHerb", "Untie_Low", "DryBasil", &batches);
        let mut read = Reader::new(&bytes);
        read.take(8 + 6).unwrap();
        assert_eq!(read.u8().unwrap(), 61);
        for _ in 0..3 {
            read.utf().unwrap();
        }
        assert_eq!(read.i32().unwrap(), 2);
        for (recipe, elapsed) in [("Base.DryRoses", 10.0), ("Base.DryBasil", 20.0)] {
            let length = read.i32().unwrap() as usize;
            let mut batch = Reader::new(read.take(length).unwrap());
            assert!(batch.bool().unwrap());
            assert_eq!(batch.utf().unwrap(), recipe);
            batch.i64().unwrap();
            assert_eq!(batch.f64().unwrap(), elapsed);
        }
        assert_eq!(read.utf().unwrap(), "Untie_Low");
        assert_eq!(read.i32().unwrap(), 2);
        assert_eq!((read.f64().unwrap(), read.f64().unwrap()), (0.25, 0.5));
        assert_eq!(read.utf().unwrap(), "DryBasil");
        read.finish().unwrap();
        // No batches: no flag, no list, and a zero wetness count.
        let empty = drying_progress(42, "T", "A", "", &[]);
        let mut read = Reader::new(&empty);
        read.take(14).unwrap();
        assert_eq!(read.u8().unwrap(), 45);
    }
}
