//! In-place stock item updates after authoritative reload and mounting operations.

use crate::inventory::ContainerId;
use crate::item::ItemRecord;
use crate::tails::WeaponTail;
use crate::writer::{put_f32, put_i32, put_utf};

/// Spent fields are sent live but have no fields in the stock weapon save.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SpentRounds {
    pub count: i32,
    pub chambered: bool,
}

/// SyncItemFields (149) for a plain magazine. The 149 packet can overwrite other
/// fields, so verify the represented metadata and publish the original values.
pub fn magazine_fields(
    player: i16,
    container: &ContainerId,
    record: &ItemRecord,
    condition_max: u8,
    shell_weight: f32,
) -> Option<Vec<u8>> {
    let favorite = record.magazine_sync_favorite()?;
    let base = record.base_fields()?;
    let attachment = record.attachment()?;
    let fields = record.item_stats_fields()?;
    let name = if fields.custom_name {
        Some(fields.name?)
    } else {
        None
    };
    let mut out = player.to_be_bytes().to_vec();
    out.extend(container.encode());
    for value in [
        record.id(),
        i32::from(record.condition().unwrap_or(condition_max)),
        0,
        -1,
        base.uses.unwrap_or(1),
        record.current_ammo_count()?,
        0,
    ] {
        put_i32(&mut out, value);
    }
    out.extend([0; 14]); // taint, wetness, dirt, blood and custom color
    out.extend(0xff00_0000u32.to_be_bytes());
    out.extend([0; 8]); // Food hunger and actual weight
    put_f32(&mut out, base.weight.unwrap_or(shell_weight));
    put_i32(&mut out, 0); // pages
    out.push(u8::from(name.is_some()));
    if let Some(name) = name {
        put_utf(&mut out, &name);
    }
    out.push(0); // custom pages
    put_i32(&mut out, attachment.slot);
    put_utf(&mut out, &attachment.slot_type);
    put_utf(&mut out, &attachment.model);
    out.push(0); // fluid
    append_mod_data(&mut out, record);
    out.extend([u8::from(favorite), 0, 0, 0]); // visual, patches, map
    Some(out)
}

/// SyncHandWeaponFields (151). WeaponPart.save(false) is unframed in this
/// packet, unlike the size-framed parts stored in HandWeapon.save.
pub fn weapon_fields(
    player: i16,
    container: &ContainerId,
    record: &ItemRecord,
    tail: &WeaponTail,
    spent: SpentRounds,
) -> Option<Vec<u8>> {
    let mut out = player.to_be_bytes().to_vec();
    out.extend(container.encode());
    put_i32(&mut out, record.id());
    put_i32(&mut out, record.current_ammo_count()?);
    out.extend([u8::from(tail.round_chambered), u8::from(tail.contains_clip)]);
    put_i32(&mut out, spent.count);
    out.extend([u8::from(spent.chambered), u8::from(tail.is_jammed)]);
    put_f32(&mut out, tail.max_range);
    put_f32(&mut out, tail.min_range_ranged);
    for value in [
        tail.clip_size,
        tail.reload_time,
        tail.recoil_delay,
        tail.aiming_time,
        tail.hit_chance,
    ] {
        put_i32(&mut out, value);
    }
    for value in [tail.min_angle, tail.min_damage, tail.max_damage] {
        put_f32(&mut out, value);
    }
    out.push(i8::try_from(tail.attachments.len()).ok()? as u8);
    for part in &tail.attachments {
        out.extend(part.as_bytes());
    }
    append_mod_data(&mut out, record);
    Some(out)
}

fn append_mod_data(out: &mut Vec<u8>, record: &ItemRecord) {
    let data = record.mod_data();
    out.push(u8::from(data.is_some()));
    if let Some(data) = data {
        data.write(out);
    }
}
