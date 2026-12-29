//! The tails of the item classes `M4-PERSISTENCE.md` 6d and 6e describe: weapon,
//! key, alarm clock, map, moveable, radio (and its `DeviceData`), and the alarm
//! rows an alarm-clock garment adds to a clothing tail.
//!
//! Every layout is `codec-spec.csv`'s, in row order; the fields' *values* are
//! the caller's (`nec-game` builds them from a script). Where the spec's rows are
//! silent a decoder **refuses** instead of guessing, and the item keeps its bytes.

use crate::item::ItemRecord;
use crate::writer::{put_f32, put_i16, put_i32, put_utf};
use crate::{DecodeError, Reader};

// ---- Key --------------------------------------------------------------------

/// `Key.save` rows 45-46: `i32 keyId` (`-1` is "no lock"; the row is still
/// written) and `i8 numberOfKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyTail {
    pub key_id: i32,
    pub number_of_key: i8,
}

impl KeyTail {
    /// A plain key: no lock, no copies counted.
    pub const PLAIN: Self = Self {
        key_id: -1,
        number_of_key: 0,
    };

    pub fn write(&self, out: &mut Vec<u8>) {
        put_i32(out, self.key_id);
        out.push(self.number_of_key as u8);
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            key_id: reader.i32()?,
            number_of_key: reader.u8()? as i8,
        })
    }
}

// ---- Alarm clock ------------------------------------------------------------

/// The five alarm rows (`AlarmClock.save` 45-49, `AlarmClockClothing.save` 54-58):
/// `i32 alarmHour`, `i32 alarmMinutes`, `i8 alarmSet`, `f32 ringSince`,
/// `i32 forceDontRing`, all written unconditionally.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlarmTail {
    pub hour: i32,
    pub minutes: i32,
    pub set: bool,
    pub ring_since: f32,
    pub force_dont_ring: i32,
}

impl AlarmTail {
    /// A fresh item that was not randomised: `-1` hour and minutes (the client
    /// reads that as "no alarm time"), not set, the class defaults after them.
    pub const UNSET: Self = Self {
        hour: -1,
        minutes: -1,
        set: false,
        ring_since: -1.0,
        force_dont_ring: -1,
    };

    pub fn write(&self, out: &mut Vec<u8>) {
        put_i32(out, self.hour);
        put_i32(out, self.minutes);
        out.push(u8::from(self.set));
        put_f32(out, self.ring_since);
        put_i32(out, self.force_dont_ring);
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            hour: reader.i32()?,
            minutes: reader.i32()?,
            set: reader.bool()?,
            ring_since: reader.f32()?,
            force_dont_ring: reader.i32()?,
        })
    }
}

/// `AlarmClockClothing.save`: the clothing tail, then the five alarm rows.
#[derive(Debug, Clone, PartialEq)]
pub struct AlarmClothingTail {
    pub clothing: crate::classes::ClothingTail,
    pub alarm: AlarmTail,
}

impl AlarmClothingTail {
    pub fn write(&self, out: &mut Vec<u8>) {
        self.clothing.write(out);
        self.alarm.write(out);
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            clothing: crate::classes::ClothingTail::read(reader)?,
            alarm: AlarmTail::read(reader)?,
        })
    }
}

// ---- Map --------------------------------------------------------------------

/// StashSystem.doStashItem uses only texture icons and the note text layer.
pub enum MapMark<'a> {
    Texture(&'a str),
    Text { value: &'a str, translated: bool },
}

pub struct MapStamp<'a> {
    pub mark: MapMark<'a>,
    pub xy: [f32; 2],
    pub rgb: [f32; 3],
}

impl MapTail {
    pub(crate) fn write_stash(&self, out: &mut Vec<u8>, stamps: &[MapStamp<'_>]) -> Option<()> {
        put_utf(out, &self.map_id);
        put_i16(out, 2);
        let text = stamps.iter().any(|s| matches!(s.mark, MapMark::Text { .. }));
        out.push(u8::from(text));
        if text {
            put_utf(out, "note");
        }
        put_i32(out, stamps.len().try_into().ok()?);
        for stamp in stamps {
            let (value, translated) = match stamp.mark {
                MapMark::Texture(id) => (id, None),
                MapMark::Text { value, translated } => (value, Some(translated)),
            };
            if value.len() > i16::MAX as usize {
                return None;
            }
            let texture = translated.is_none();
            out.push(u8::from(texture));
            let anchor = if texture { 0.5 } else { 0.0 };
            let [x, y] = stamp.xy;
            for v in [x, y, anchor, anchor, 0.666, 0.0] {
                put_f32(out, v);
            }
            // Java narrows float to int and then byte, even for out-of-range stock colors.
            out.extend(stamp.rgb.map(|v| (v * 255.0) as i32 as u8));
            out.extend([255, 0, 2]); // opaque, no collision, apply zoom
            put_utf(out, value);
            if let Some(flag) = translated {
                out.extend([u8::from(flag), 0]); // note font index
            }
        }
        Some(())
    }
}

/// `MapItem.save` rows 45-46: `utf16 mapId`, then `WorldMapSymbols.save`.
///
/// The plain decoder accepts only empty symbols. Stash creation writes the
/// annotated variant separately and leaves existing player annotations intact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapTail {
    pub map_id: String,
}

impl MapTail {
    pub fn write(&self, out: &mut Vec<u8>) {
        put_utf(out, &self.map_id);
        // `i16 2`, `i8 0`, `i32 0`: version, no fonts, no symbols.
        put_i16(out, 2);
        out.push(0);
        put_i32(out, 0);
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let map_id = reader.utf()?;
        if reader.i16()? != 2 || reader.u8()? != 0 || reader.i32()? != 0 {
            return Err(DecodeError::BadItem("map symbols"));
        }
        Ok(Self { map_id })
    }
}

// ---- Weapon -----------------------------------------------------------------

/// A flag word and the payload bytes it names, built field by field in row order.
struct FlagBody {
    bits: u32,
    body: Vec<u8>,
}

impl FlagBody {
    fn float(&mut self, flag: u32, value: f32, default: f32) {
        if value != default {
            self.bits |= flag;
            put_f32(&mut self.body, value);
        }
    }

    fn int(&mut self, flag: u32, value: i32, default: i32) {
        if value != default {
            self.bits |= flag;
            put_i32(&mut self.body, value);
        }
    }
}

/// `HandWeapon.save` rows 45-65. Each field holds the class's own default when the
/// item has not changed it, and `write` leaves out a field that equals its default
/// (the rows' conditions), so a weapon whose script omits a key and one whose script
/// states the default write the same bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct WeaponTail {
    pub max_range: f32,
    pub min_range_ranged: f32,
    pub clip_size: i32,
    pub min_damage: f32,
    pub max_damage: f32,
    pub recoil_delay: i32,
    pub aiming_time: i32,
    pub reload_time: i32,
    pub hit_chance: i32,
    pub min_angle: f32,
    /// Mounted attachments: complete items (`WeaponPart`), written after a count.
    pub attachments: Vec<ItemRecord>,
    pub fire_mode: Option<String>,
    pub cyclic_rate_multiplier: f32,
    pub explosion_timer: i32,
    pub max_angle: f32,
    pub blood_level: f32,
    /// Present only when the weapon's sprite is not the script's `WeaponSprite`.
    pub weapon_sprite: Option<String>,
    pub min_sight_range: f32,
    pub max_sight_range: f32,
    pub contains_clip: bool,
    pub round_chambered: bool,
    pub is_jammed: bool,
    /// Flag bits that name nothing (8192, 16384, 32768 and any unknown), kept.
    pub other_bits: u32,
}

/// The `HandWeapon.save` flag bits.
pub mod weapon_flag {
    pub const MAX_RANGE: u32 = 1;
    pub const MIN_RANGE_RANGED: u32 = 2;
    pub const CLIP_SIZE: u32 = 4;
    pub const MIN_DAMAGE: u32 = 8;
    pub const MAX_DAMAGE: u32 = 16;
    pub const RECOIL_DELAY: u32 = 32;
    pub const AIMING_TIME: u32 = 64;
    pub const RELOAD_TIME: u32 = 128;
    pub const HIT_CHANCE: u32 = 256;
    pub const MIN_ANGLE: u32 = 512;
    pub const ATTACHMENTS: u32 = 1024;
    pub const FIRE_MODE: u32 = 2048;
    pub const CYCLIC_RATE: u32 = 4096;
    pub const EXPLOSION_TIMER: u32 = 65_536;
    pub const MAX_ANGLE: u32 = 131_072;
    pub const BLOOD_LEVEL: u32 = 262_144;
    /// Carries no payload.
    pub const CONTAINS_CLIP: u32 = 524_288;
    /// Carries no payload.
    pub const ROUND_CHAMBERED: u32 = 1_048_576;
    /// Carries no payload.
    pub const IS_JAMMED: u32 = 2_097_152;
    pub const WEAPON_SPRITE: u32 = 4_194_304;
    pub const MIN_SIGHT_RANGE: u32 = 8_388_608;
    pub const MAX_SIGHT_RANGE: u32 = 16_777_216;
    pub const NAMED: u32 = MAX_RANGE
        | MIN_RANGE_RANGED
        | CLIP_SIZE
        | MIN_DAMAGE
        | MAX_DAMAGE
        | RECOIL_DELAY
        | AIMING_TIME
        | RELOAD_TIME
        | HIT_CHANCE
        | MIN_ANGLE
        | ATTACHMENTS
        | FIRE_MODE
        | CYCLIC_RATE
        | EXPLOSION_TIMER
        | MAX_ANGLE
        | BLOOD_LEVEL
        | CONTAINS_CLIP
        | ROUND_CHAMBERED
        | IS_JAMMED
        | WEAPON_SPRITE
        | MIN_SIGHT_RANGE
        | MAX_SIGHT_RANGE;
}

impl Default for WeaponTail {
    /// The class's field initialisers: what a weapon holds before a script sets it.
    fn default() -> Self {
        Self {
            max_range: 1.0,
            min_range_ranged: 0.0,
            clip_size: 0,
            min_damage: 0.4,
            max_damage: 1.5,
            recoil_delay: 0,
            aiming_time: 0,
            reload_time: 0,
            hit_chance: 0,
            min_angle: 0.5,
            attachments: Vec::new(),
            fire_mode: None,
            cyclic_rate_multiplier: 0.0,
            explosion_timer: 0,
            max_angle: 1.0,
            blood_level: 0.0,
            weapon_sprite: None,
            min_sight_range: 2.0,
            max_sight_range: 6.0,
            contains_clip: false,
            round_chambered: false,
            is_jammed: false,
            other_bits: 0,
        }
    }
}

impl WeaponTail {
    pub fn write(&self, out: &mut Vec<u8>) {
        use weapon_flag as f;
        let default = Self::default();
        let mut w = FlagBody {
            bits: self.other_bits & !f::NAMED,
            body: Vec::new(),
        };
        // Row order, 46 to 64.
        w.float(f::MAX_RANGE, self.max_range, default.max_range);
        w.float(
            f::MIN_RANGE_RANGED,
            self.min_range_ranged,
            default.min_range_ranged,
        );
        w.int(f::CLIP_SIZE, self.clip_size, default.clip_size);
        w.float(f::MIN_DAMAGE, self.min_damage, default.min_damage);
        w.float(f::MAX_DAMAGE, self.max_damage, default.max_damage);
        w.int(f::RECOIL_DELAY, self.recoil_delay, default.recoil_delay);
        w.int(f::AIMING_TIME, self.aiming_time, default.aiming_time);
        w.int(f::RELOAD_TIME, self.reload_time, default.reload_time);
        w.int(f::HIT_CHANCE, self.hit_chance, default.hit_chance);
        w.float(f::MIN_ANGLE, self.min_angle, default.min_angle);
        if !self.attachments.is_empty() {
            w.bits |= f::ATTACHMENTS;
            w.body.push(self.attachments.len() as u8);
            for part in &self.attachments {
                w.body.extend_from_slice(part.as_bytes());
            }
        }
        if let Some(mode) = &self.fire_mode {
            w.bits |= f::FIRE_MODE;
            put_utf(&mut w.body, mode);
        }
        // `cyclicRateMultiplier > 0.0F`: a test against zero, not a default.
        if self.cyclic_rate_multiplier > 0.0 {
            w.bits |= f::CYCLIC_RATE;
            put_f32(&mut w.body, self.cyclic_rate_multiplier);
        }
        w.int(
            f::EXPLOSION_TIMER,
            self.explosion_timer,
            default.explosion_timer,
        );
        w.float(f::MAX_ANGLE, self.max_angle, default.max_angle);
        w.float(f::BLOOD_LEVEL, self.blood_level, default.blood_level);
        if let Some(sprite) = &self.weapon_sprite {
            w.bits |= f::WEAPON_SPRITE;
            put_utf(&mut w.body, sprite);
        }
        w.float(
            f::MIN_SIGHT_RANGE,
            self.min_sight_range,
            default.min_sight_range,
        );
        w.float(
            f::MAX_SIGHT_RANGE,
            self.max_sight_range,
            default.max_sight_range,
        );
        // Three flags carry no payload: the bit is the whole field.
        for (set, flag) in [
            (self.contains_clip, f::CONTAINS_CLIP),
            (self.round_chambered, f::ROUND_CHAMBERED),
            (self.is_jammed, f::IS_JAMMED),
        ] {
            if set {
                w.bits |= flag;
            }
        }
        out.extend_from_slice(&w.bits.to_be_bytes());
        out.extend_from_slice(&w.body);
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        use weapon_flag as f;
        let bits = reader.i32()? as u32;
        let mut tail = Self {
            other_bits: bits & !f::NAMED,
            contains_clip: bits & f::CONTAINS_CLIP != 0,
            round_chambered: bits & f::ROUND_CHAMBERED != 0,
            is_jammed: bits & f::IS_JAMMED != 0,
            ..Self::default()
        };
        if bits & f::MAX_RANGE != 0 {
            tail.max_range = reader.f32()?;
        }
        if bits & f::MIN_RANGE_RANGED != 0 {
            tail.min_range_ranged = reader.f32()?;
        }
        if bits & f::CLIP_SIZE != 0 {
            tail.clip_size = reader.i32()?;
        }
        if bits & f::MIN_DAMAGE != 0 {
            tail.min_damage = reader.f32()?;
        }
        if bits & f::MAX_DAMAGE != 0 {
            tail.max_damage = reader.f32()?;
        }
        if bits & f::RECOIL_DELAY != 0 {
            tail.recoil_delay = reader.i32()?;
        }
        if bits & f::AIMING_TIME != 0 {
            tail.aiming_time = reader.i32()?;
        }
        if bits & f::RELOAD_TIME != 0 {
            tail.reload_time = reader.i32()?;
        }
        if bits & f::HIT_CHANCE != 0 {
            tail.hit_chance = reader.i32()?;
        }
        if bits & f::MIN_ANGLE != 0 {
            tail.min_angle = reader.f32()?;
        }
        if bits & f::ATTACHMENTS != 0 {
            let count = reader.u8()? as i8;
            for _ in 0..count.max(0) {
                // A part is a complete item and has no tail of its own, so its
                // length is where its base fields end.
                let probe = ItemRecord::from_bytes(reader.bytes[reader.cursor..].to_vec())?;
                let length = probe
                    .tail_offset()
                    .ok_or(DecodeError::BadItem("attachment"))?;
                tail.attachments
                    .push(ItemRecord::from_bytes(reader.take(length)?.to_vec())?);
            }
        }
        if bits & f::FIRE_MODE != 0 {
            tail.fire_mode = Some(reader.utf()?);
        }
        if bits & f::CYCLIC_RATE != 0 {
            tail.cyclic_rate_multiplier = reader.f32()?;
        }
        if bits & f::EXPLOSION_TIMER != 0 {
            tail.explosion_timer = reader.i32()?;
        }
        if bits & f::MAX_ANGLE != 0 {
            tail.max_angle = reader.f32()?;
        }
        if bits & f::BLOOD_LEVEL != 0 {
            tail.blood_level = reader.f32()?;
        }
        if bits & f::WEAPON_SPRITE != 0 {
            tail.weapon_sprite = Some(reader.utf()?);
        }
        if bits & f::MIN_SIGHT_RANGE != 0 {
            tail.min_sight_range = reader.f32()?;
        }
        if bits & f::MAX_SIGHT_RANGE != 0 {
            tail.max_sight_range = reader.f32()?;
        }
        Ok(tail)
    }
}

// ---- Moveable and radio -----------------------------------------------------

/// The light block of a moveable (`Moveable.save` rows 47-55), written in full
/// whenever `isLight` is set.
#[derive(Debug, Clone, PartialEq)]
pub struct LightBlock {
    pub use_battery: bool,
    pub has_battery: bool,
    pub bulb: Option<String>,
    pub power: f32,
    pub delta: f32,
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

impl LightBlock {
    /// What a freshly built moveable holds (6e): bulb `Base.LightBulb`, power 0,
    /// delta `2.5e-4`, colour 1/1/1. **Not** the tile's colour. The two battery
    /// flags are not given by the spec; `false` is assumed.
    pub fn fresh() -> Self {
        Self {
            use_battery: false,
            has_battery: false,
            bulb: Some("Base.LightBulb".to_owned()),
            power: 0.0,
            delta: 2.5e-4,
            r: 1.0,
            g: 1.0,
            b: 1.0,
        }
    }
}

/// `Moveable.save` rows 45-55: `utf16 worldSprite`, `i8 isLight`, and when it is
/// set, the light block.
#[derive(Debug, Clone, PartialEq)]
pub struct MoveableTail {
    pub world_sprite: String,
    pub light: Option<LightBlock>,
}

impl MoveableTail {
    pub fn write(&self, out: &mut Vec<u8>) {
        put_utf(out, &self.world_sprite);
        out.push(u8::from(self.light.is_some()));
        if let Some(light) = &self.light {
            out.push(u8::from(light.use_battery));
            out.push(u8::from(light.has_battery));
            out.push(u8::from(light.bulb.is_some()));
            if let Some(bulb) = &light.bulb {
                put_utf(out, bulb);
            }
            for value in [light.power, light.delta, light.r, light.g, light.b] {
                put_f32(out, value);
            }
        }
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let world_sprite = reader.utf()?;
        let light = if reader.bool()? {
            let use_battery = reader.bool()?;
            let has_battery = reader.bool()?;
            let bulb = if reader.bool()? {
                Some(reader.utf()?)
            } else {
                None
            };
            Some(LightBlock {
                use_battery,
                has_battery,
                bulb,
                power: reader.f32()?,
                delta: reader.f32()?,
                r: reader.f32()?,
                g: reader.f32()?,
                b: reader.f32()?,
            })
        } else {
            None
        };
        Ok(Self {
            world_sprite,
            light,
        })
    }
}

/// `DevicePresets.save`: `i32 maxPresets`, `i32 count`, then `utf16 name`,
/// `i32 frequency` per entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePresets {
    pub max_presets: i32,
    pub entries: Vec<(String, i32)>,
}

/// `DeviceData.save`, 27 rows (`M4-PERSISTENCE.md` 6e).
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceData {
    pub device_name: String,
    pub two_way: bool,
    pub transmit_range: i32,
    pub mic_range: i32,
    pub mic_is_muted: bool,
    pub base_volume_range: f32,
    pub device_volume: f32,
    pub is_portable: bool,
    pub is_television: bool,
    pub is_high_tier: bool,
    pub is_turned_on: bool,
    pub channel: i32,
    pub min_channel_range: i32,
    pub max_channel_range: i32,
    pub is_battery_powered: bool,
    pub has_battery: bool,
    pub power_delta: f32,
    pub use_delta: f32,
    pub headphone_type: i32,
    /// Rows 20-22: `1` and the presets when present, `0` otherwise.
    pub presets: Option<DevicePresets>,
    pub media_index: i16,
    pub media_type: u8,
    pub media_item: Option<String>,
    pub no_transmit: bool,
}

impl DeviceData {
    pub fn write(&self, out: &mut Vec<u8>) {
        put_utf(out, &self.device_name);
        out.push(u8::from(self.two_way));
        put_i32(out, self.transmit_range);
        put_i32(out, self.mic_range);
        out.push(u8::from(self.mic_is_muted));
        put_f32(out, self.base_volume_range);
        put_f32(out, self.device_volume);
        out.push(u8::from(self.is_portable));
        out.push(u8::from(self.is_television));
        out.push(u8::from(self.is_high_tier));
        out.push(u8::from(self.is_turned_on));
        put_i32(out, self.channel);
        put_i32(out, self.min_channel_range);
        put_i32(out, self.max_channel_range);
        out.push(u8::from(self.is_battery_powered));
        out.push(u8::from(self.has_battery));
        put_f32(out, self.power_delta);
        put_f32(out, self.use_delta);
        put_i32(out, self.headphone_type);
        match &self.presets {
            Some(presets) => {
                out.push(1);
                put_i32(out, presets.max_presets);
                put_i32(out, presets.entries.len() as i32);
                for (name, frequency) in &presets.entries {
                    put_utf(out, name);
                    put_i32(out, *frequency);
                }
            }
            None => out.push(0),
        }
        put_i16(out, self.media_index);
        out.push(self.media_type);
        out.push(u8::from(self.media_item.is_some()));
        if let Some(item) = &self.media_item {
            put_utf(out, item);
        }
        out.push(u8::from(self.no_transmit));
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let device_name = reader.utf()?;
        let two_way = reader.bool()?;
        let transmit_range = reader.i32()?;
        let mic_range = reader.i32()?;
        let mic_is_muted = reader.bool()?;
        let base_volume_range = reader.f32()?;
        let device_volume = reader.f32()?;
        let is_portable = reader.bool()?;
        let is_television = reader.bool()?;
        let is_high_tier = reader.bool()?;
        let is_turned_on = reader.bool()?;
        let channel = reader.i32()?;
        let min_channel_range = reader.i32()?;
        let max_channel_range = reader.i32()?;
        let is_battery_powered = reader.bool()?;
        let has_battery = reader.bool()?;
        let power_delta = reader.f32()?;
        let use_delta = reader.f32()?;
        let headphone_type = reader.i32()?;
        let presets = if reader.bool()? {
            let max_presets = reader.i32()?;
            let count = reader.i32()?;
            if count < 0 || count as usize > reader.remaining() / 6 {
                return Err(DecodeError::BadItem("preset count"));
            }
            let mut entries = Vec::new();
            for _ in 0..count {
                entries.push((reader.utf()?, reader.i32()?));
            }
            Some(DevicePresets {
                max_presets,
                entries,
            })
        } else {
            None
        };
        let media_index = reader.i16()?;
        let media_type = reader.u8()?;
        let media_item = if reader.bool()? {
            Some(reader.utf()?)
        } else {
            None
        };
        let no_transmit = reader.bool()?;
        Ok(Self {
            device_name,
            two_way,
            transmit_range,
            mic_range,
            mic_is_muted,
            base_volume_range,
            device_volume,
            is_portable,
            is_television,
            is_high_tier,
            is_turned_on,
            channel,
            min_channel_range,
            max_channel_range,
            is_battery_powered,
            has_battery,
            power_delta,
            use_delta,
            headphone_type,
            presets,
            media_index,
            media_type,
            media_item,
            no_transmit,
        })
    }
}

/// `Radio.save` rows 45-58: the moveable body, then `i8 1` and the `DeviceData`
/// (or `i8 0` and nothing, the branch a built radio never takes).
#[derive(Debug, Clone, PartialEq)]
pub struct RadioTail {
    pub moveable: MoveableTail,
    pub device: Option<DeviceData>,
}

impl RadioTail {
    pub fn write(&self, out: &mut Vec<u8>) {
        self.moveable.write(out);
        match &self.device {
            Some(device) => {
                out.push(1);
                device.write(out);
            }
            None => out.push(0),
        }
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let moveable = MoveableTail::read(reader)?;
        let device = if reader.bool()? {
            Some(DeviceData::read(reader)?)
        } else {
            None
        };
        Ok(Self { moveable, device })
    }
}
