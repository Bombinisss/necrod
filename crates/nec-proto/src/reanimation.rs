//! Persistence and descriptor codecs for a player who returns as a zombie.

use crate::{
    classes::ItemVisual,
    item::{ItemContainerData, ItemRecord},
    write_utf,
    zombie::ZombiePacket,
    DecodeError, Reader,
};
const FIRST_DESCRIPTOR: i32 = 1_000;

use std::collections::BTreeMap;

#[derive(Clone)]
pub struct Origin {
    pub position: [f32; 3],
    pub angle: f32,
    pub deadline: f32,
    pub female: bool,
    pub visual: Vec<u8>,
}

#[derive(Clone)]
pub struct Entity {
    pub outfit_slot: u16,
    pub packet: ZombiePacket,
    pub inventory: ItemContainerData,
    pub links: [Vec<(String, i32)>; 2],
}

#[derive(Clone)]
pub enum Phase {
    Waiting,
    Raised(Box<Entity>),
}

#[derive(Clone)]
pub struct Entry {
    pub origin: Origin,
    pub phase: Phase,
}

pub fn encode(entries: &BTreeMap<i16, Entry>) -> Vec<u8> {
    let mut bytes = vec![1];
    bytes.extend((entries.len() as u32).to_be_bytes());
    for (&id, entry) in entries {
        let origin = &entry.origin;
        bytes.extend(id.to_be_bytes());
        for value in origin.position {
            bytes.extend(value.to_be_bytes());
        }
        bytes.extend(origin.angle.to_be_bytes());
        bytes.extend(origin.deadline.to_be_bytes());
        bytes.push(u8::from(origin.female));
        write_record(&mut bytes, &origin.visual);
        match &entry.phase {
            Phase::Waiting => bytes.push(0),
            Phase::Raised(entity) => {
                bytes.push(1);
                bytes.extend(entity.outfit_slot.to_be_bytes());
                write_record(&mut bytes, &entity.packet.encode());
                write_record(&mut bytes, &entity.inventory.encode());
                for links in &entity.links {
                    bytes.push(links.len() as u8);
                    for (location, id) in links {
                        write_utf(&mut bytes, location);
                        bytes.extend(id.to_be_bytes());
                    }
                }
            }
        }
    }
    bytes
}

pub fn decode(bytes: &[u8]) -> Result<BTreeMap<i16, Entry>, DecodeError> {
    let mut reader = Reader::new(bytes);
    if reader.u8()? != 1 {
        return Err(DecodeError::BadItem(
            "unsupported reanimated player record version",
        ));
    }
    let count = reader.i32()?;
    if !(0..=65534).contains(&count) {
        return Err(DecodeError::BadItem("invalid reanimated player count"));
    }
    let mut entries = BTreeMap::new();
    for _ in 0..count {
        let id = reader.i16()?;
        let origin = Origin {
            position: [reader.f32()?, reader.f32()?, reader.f32()?],
            angle: reader.f32()?,
            deadline: reader.f32()?,
            female: reader.bool()?,
            visual: read_record(&mut reader)?.to_vec(),
        };
        let phase = if reader.bool()? {
            let outfit_slot = reader.i16()? as u16;
            let packet = ZombiePacket::decode(read_record(&mut reader)?)?;
            let inventory = ItemContainerData::decode(read_record(&mut reader)?)?;
            let mut links = [Vec::new(), Vec::new()];
            for entries in &mut links {
                let count = reader.u8()?;
                for _ in 0..count {
                    entries.push((reader.utf()?, reader.i32()?));
                }
            }
            Phase::Raised(Box::new(Entity {
                outfit_slot,
                packet,
                inventory,
                links,
            }))
        } else {
            Phase::Waiting
        };
        entries.insert(id, Entry { origin, phase });
    }
    reader.finish()?;
    Ok(entries)
}

pub fn descriptor(
    entry: &Entry,
    entity: &Entity,
    item_visual: impl Fn(&ItemRecord) -> Option<ItemVisual>,
) -> Vec<u8> {
    let mut bytes = vec![u8::from(entry.origin.female)];
    let descriptor = FIRST_DESCRIPTOR + i32::from(entity.outfit_slot) - 1;
    bytes.extend(descriptor.to_be_bytes());
    bytes.extend(entity.packet.outfit_id.to_be_bytes());
    write_utf(&mut bytes, "");
    bytes.extend(&entry.origin.visual);
    let visuals: Vec<_> = entity.links[0]
        .iter()
        .filter_map(|(_, id)| entity.inventory.items.iter().find(|item| item.id() == *id))
        .filter_map(item_visual)
        .collect();
    bytes.extend((visuals.len() as i16).to_be_bytes());
    for visual in visuals {
        visual.write(&mut bytes);
    }
    bytes
}

fn write_record(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as i32).to_be_bytes());
    out.extend(bytes);
}

fn read_record<'a>(reader: &mut Reader<'a>) -> Result<&'a [u8], DecodeError> {
    let length = reader
        .i32()?
        .try_into()
        .map_err(|_| DecodeError::UnexpectedEnd)?;
    reader.take(length)
}
