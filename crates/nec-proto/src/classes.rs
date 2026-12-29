//! The fields item classes append to (or carry inside) `InventoryItem.save`:
//! the mod-data Lua table, `ItemVisual`, `Clothing.save` and `Food.save`.
//!
//! Every layout here is the spec's: `wire-formats.md` (the Lua table) and
//! `codec-spec.csv` (`ItemVisual`, `Clothing`, `ClothingPatch`, `Food`). Where the
//! spec's rows leave a case unexplained, the decoder **refuses** it instead of
//! guessing, and the item keeps its bytes verbatim; see the notes on each type.
//! Flag bits that carry no payload are not in the rows (a flag with nothing to
//! write has no row), so they are kept as raw bits and written back unchanged.

use crate::writer::{put_f32, put_f64, put_i16, put_i32, put_utf};
use crate::{DecodeError, Reader};

// ---- the mod-data Lua table -------------------------------------------------

/// A `KahluaTable` value that can be saved: string, double, boolean or a nested
/// table. The spec lists three more value types (an inventory item, an
/// `IsoDirections` ordinal and a dead-body id) without their layouts, so a table
/// holding one is **refused**, not read.
#[derive(Debug, Clone, PartialEq)]
pub enum LuaValue {
    Str(String),
    Num(f64),
    Bool(bool),
    Table(LuaTable),
}

/// `TableNetworkUtils`: `i32 count`, then per entry a key (type byte, value) and a
/// value (type byte, value). Type bytes: `0` string, `1` double, `2` nested table
/// (a count and its entries again), `3` boolean (`u8`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LuaTable(pub Vec<(LuaValue, LuaValue)>);

impl LuaTable {
    /// The string stored under `key`, for the `literatureTitle`-style lookups.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.0.iter().find_map(|(k, v)| match (k, v) {
            (LuaValue::Str(name), LuaValue::Str(value)) if name == key => Some(value.as_str()),
            _ => None,
        })
    }

    pub fn insert_str(&mut self, key: &str, value: &str) {
        self.0
            .retain(|(k, _)| !matches!(k, LuaValue::Str(name) if name == key));
        self.0.push((
            LuaValue::Str(key.to_owned()),
            LuaValue::Str(value.to_owned()),
        ));
    }

    /// The number stored under the string `key`.
    pub fn get_num(&self, key: &str) -> Option<f64> {
        self.0.iter().find_map(|(k, v)| match (k, v) {
            (LuaValue::Str(name), LuaValue::Num(value)) if name == key => Some(*value),
            _ => None,
        })
    }

    pub fn insert_num(&mut self, key: &str, value: f64) {
        self.remove(key);
        self.0.push((LuaValue::Str(key.to_owned()), LuaValue::Num(value)));
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.0.iter().find_map(|(k, v)| match (k, v) {
            (LuaValue::Str(name), LuaValue::Bool(value)) if name == key => Some(*value),
            _ => None,
        })
    }

    pub fn insert_bool(&mut self, key: &str, value: bool) {
        self.remove(key);
        self.0.push((LuaValue::Str(key.to_owned()), LuaValue::Bool(value)));
    }

    /// Drop every entry under the string `key`.
    pub fn remove(&mut self, key: &str) {
        self.0.retain(|(k, _)| !matches!(k, LuaValue::Str(name) if name == key));
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        put_i32(out, self.0.len() as i32);
        for (key, value) in &self.0 {
            write_value(out, key);
            write_value(out, value);
        }
    }

    pub(crate) fn read(reader: &mut Reader<'_>, depth: u32) -> Result<Self, DecodeError> {
        if depth > 16 {
            return Err(DecodeError::BadItem("lua table nests too deeply"));
        }
        let count = reader.i32()?;
        // Each entry is at least two type bytes and a value byte each.
        if count < 0 || count as usize > reader.remaining() / 4 {
            return Err(DecodeError::BadItem("lua table entry count"));
        }
        let mut entries = Vec::new();
        for _ in 0..count {
            let key = read_value(reader, depth)?;
            let value = read_value(reader, depth)?;
            entries.push((key, value));
        }
        Ok(Self(entries))
    }
}

fn write_value(out: &mut Vec<u8>, value: &LuaValue) {
    match value {
        LuaValue::Str(text) => {
            out.push(0);
            put_utf(out, text);
        }
        LuaValue::Num(number) => {
            out.push(1);
            put_f64(out, *number);
        }
        LuaValue::Table(table) => {
            out.push(2);
            table.write(out);
        }
        LuaValue::Bool(flag) => {
            out.push(3);
            out.push(u8::from(*flag));
        }
    }
}

fn read_value(reader: &mut Reader<'_>, depth: u32) -> Result<LuaValue, DecodeError> {
    Ok(match reader.u8()? as i8 {
        0 => LuaValue::Str(reader.utf()?),
        1 => LuaValue::Num(reader.f64()?),
        2 => LuaValue::Table(LuaTable::read(reader, depth + 1)?),
        3 => LuaValue::Bool(reader.u8()? != 0),
        _ => {
            return Err(DecodeError::BadItem(
                "lua value type with no specified layout",
            ))
        }
    })
}

// ---- ItemVisual -------------------------------------------------------------

/// `ItemVisual.save`: a flag byte, three strings, then what the flags name, then
/// six counted byte arrays. An array of length zero and an absent one are the same
/// bytes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ItemVisual {
    pub full_type: String,
    pub alternate_model_name: String,
    pub clothing_item_name: String,
    pub tint: Option<[u8; 3]>,
    pub base_texture: Option<i8>,
    pub texture_choice: Option<i8>,
    pub hue: Option<f32>,
    pub decal: Option<String>,
    /// `blood`, `dirt`, `holes`, `basicPatches`, `denimPatches`, `leatherPatches`.
    pub arrays: [Vec<u8>; 6],
}

impl ItemVisual {
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let visual = Self::read(&mut reader)?;
        reader.finish()?;
        Ok(visual)
    }
    pub fn write(&self, out: &mut Vec<u8>) {
        let flags = u8::from(self.tint.is_some())
            | u8::from(self.base_texture.is_some()) << 1
            | u8::from(self.texture_choice.is_some()) << 2
            | u8::from(self.hue.is_some()) << 3
            | u8::from(self.decal.is_some()) << 4;
        out.push(flags);
        put_utf(out, &self.full_type);
        put_utf(out, &self.alternate_model_name);
        put_utf(out, &self.clothing_item_name);
        if let Some(tint) = self.tint {
            out.extend_from_slice(&tint);
        }
        if let Some(texture) = self.base_texture {
            out.push(texture as u8);
        }
        if let Some(choice) = self.texture_choice {
            out.push(choice as u8);
        }
        if let Some(hue) = self.hue {
            put_f32(out, hue);
        }
        if let Some(decal) = &self.decal {
            put_utf(out, decal);
        }
        for array in &self.arrays {
            out.push(array.len() as u8);
            out.extend_from_slice(array);
        }
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let flags = reader.u8()?;
        let mut visual = Self {
            full_type: reader.utf()?,
            alternate_model_name: reader.utf()?,
            clothing_item_name: reader.utf()?,
            ..Self::default()
        };
        if flags & 1 != 0 {
            visual.tint = Some([reader.u8()?, reader.u8()?, reader.u8()?]);
        }
        if flags & 2 != 0 {
            visual.base_texture = Some(reader.u8()? as i8);
        }
        if flags & 4 != 0 {
            visual.texture_choice = Some(reader.u8()? as i8);
        }
        if flags & 8 != 0 {
            visual.hue = Some(reader.f32()?);
        }
        if flags & 16 != 0 {
            visual.decal = Some(reader.utf()?);
        }
        for array in &mut visual.arrays {
            let count = reader.u8()?;
            array.extend_from_slice(reader.take(usize::from(count))?);
        }
        Ok(visual)
    }
}

// ---- Clothing ---------------------------------------------------------------

/// `ClothingPatch.save`: six fields, seven bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClothingPatch {
    pub tailor_level: i8,
    pub fabric_type: i8,
    pub scratch_defense: i8,
    pub bite_defense: i8,
    pub has_hole: bool,
    pub condition_gain: i16,
}

/// `Clothing.save` after the base fields: a `u8` flag word, then what it names.
/// Each patch is its body-part index then the patch (the rows show the two
/// repeated; I read them interleaved).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClothingTail {
    pub sprite_name: Option<String>,
    pub dirtyness: Option<f32>,
    pub blood_level: Option<f32>,
    pub wetness: Option<f32>,
    pub last_wetness_update: Option<f32>,
    pub patches: Option<Vec<(i8, ClothingPatch)>>,
    /// Flag bits the spec rows give no payload for, kept as read.
    pub other_bits: u8,
}

impl ClothingTail {
    const NAMED: u8 = 1 | 2 | 4 | 8 | 16 | 32;

    pub fn write(&self, out: &mut Vec<u8>) {
        let flags = (self.other_bits & !Self::NAMED)
            | u8::from(self.sprite_name.is_some())
            | u8::from(self.dirtyness.is_some()) << 1
            | u8::from(self.blood_level.is_some()) << 2
            | u8::from(self.wetness.is_some()) << 3
            | u8::from(self.last_wetness_update.is_some()) << 4
            | u8::from(self.patches.is_some()) << 5;
        out.push(flags);
        if let Some(name) = &self.sprite_name {
            put_utf(out, name);
        }
        for value in [
            self.dirtyness,
            self.blood_level,
            self.wetness,
            self.last_wetness_update,
        ]
        .into_iter()
        .flatten()
        {
            put_f32(out, value);
        }
        if let Some(patches) = &self.patches {
            out.push(patches.len() as u8);
            for (part, patch) in patches {
                out.push(*part as u8);
                out.push(patch.tailor_level as u8);
                out.push(patch.fabric_type as u8);
                out.push(patch.scratch_defense as u8);
                out.push(patch.bite_defense as u8);
                out.push(u8::from(patch.has_hole));
                put_i16(out, patch.condition_gain);
            }
        }
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let flags = reader.u8()?;
        let mut tail = Self {
            other_bits: flags & !Self::NAMED,
            ..Self::default()
        };
        if flags & 1 != 0 {
            tail.sprite_name = Some(reader.utf()?);
        }
        if flags & 2 != 0 {
            tail.dirtyness = Some(reader.f32()?);
        }
        if flags & 4 != 0 {
            tail.blood_level = Some(reader.f32()?);
        }
        if flags & 8 != 0 {
            tail.wetness = Some(reader.f32()?);
        }
        if flags & 16 != 0 {
            tail.last_wetness_update = Some(reader.f32()?);
        }
        if flags & 32 != 0 {
            let count = reader.u8()? as i8;
            let mut patches = Vec::new();
            for _ in 0..count.max(0) {
                let part = reader.u8()? as i8;
                patches.push((
                    part,
                    ClothingPatch {
                        tailor_level: reader.u8()? as i8,
                        fabric_type: reader.u8()? as i8,
                        scratch_defense: reader.u8()? as i8,
                        bite_defense: reader.u8()? as i8,
                        has_hole: reader.u8()? != 0,
                        condition_gain: reader.i16()?,
                    },
                ));
            }
            tail.patches = Some(patches);
        }
        Ok(tail)
    }
}

// ---- Food -------------------------------------------------------------------

/// `Food.save` after the base fields (`codec-spec.csv` `Food,save` rows 45-88):
/// `age`, `lastAged`, a `u8` flag word with its fields, a `u32` flag word with its
/// fields. A field is present exactly when its flag is set; flags the rows give no
/// payload for are kept in `other_header_bits` / `other_bits` and written back.
///
/// **Not attributed:** the rows write the *size* of `eggGenome` and nothing after
/// it, so a food item with a non-empty genome cannot be read and is refused.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FoodTail {
    pub age: f32,
    pub last_aged: f32,
    pub nutrition: Option<[f32; 4]>, // calories, proteins, lipids, carbohydrates
    pub hunger_change: Option<f32>,
    pub base_hunger: Option<f32>,
    pub unhappy_change: Option<f32>,
    pub boredom_change: Option<f32>,
    pub thirst_change: Option<f32>,
    pub other_header_bits: u8,
    pub heat: Option<f32>,
    pub last_cook_minute: Option<i32>,
    pub cooking_time: Option<f32>,
    pub poison_detection_level: Option<i8>,
    pub spices: Option<Vec<String>>,
    pub poison_power: Option<i8>,
    pub chef: Option<String>,
    pub off_age: Option<i32>,
    pub off_age_max: Option<i32>,
    pub pain_reduction: Option<f32>,
    pub flu_reduction: Option<i32>,
    pub food_sickness_change: Option<i32>,
    pub use_for_poison: Option<i16>,
    pub freezing_time: Option<f32>,
    pub last_frozen_update: Option<f32>,
    pub rotten_time: Option<f32>,
    pub compost_time: Option<f32>,
    pub fatigue_change: Option<f32>,
    pub end_change: Option<f32>,
    pub milk: Option<(i32, String)>,
    pub fertilized: Option<Fertilized>,
    pub stress_change: Option<f32>,
    /// The `u32` flags that carry **no payload** (`M4-PERSISTENCE.md` 6c): the bit
    /// is set and nothing follows it, which is why they have no row in
    /// `codec-spec.csv`.
    pub cooked: bool,
    pub burnt: bool,
    pub is_cookable: bool,
    pub dangerous_uncooked: bool,
    pub poison: bool,
    pub is_frozen: bool,
    pub cooked_in_microwave: bool,
    pub other_bits: u32,
}

/// `Food.save` flags with no payload (`M4-PERSISTENCE.md` 6c).
pub mod food_flag {
    pub const COOKED: u32 = 8;
    pub const BURNT: u32 = 16;
    pub const IS_COOKABLE: u32 = 32;
    pub const DANGEROUS_UNCOOKED: u32 = 64;
    pub const POISON: u32 = 65_536;
    pub const IS_FROZEN: u32 = 524_288;
    pub const COOKED_IN_MICROWAVE: u32 = 8_388_608;
    pub const ALL: u32 = COOKED
        | BURNT
        | IS_COOKABLE
        | DANGEROUS_UNCOOKED
        | POISON
        | IS_FROZEN
        | COOKED_IN_MICROWAVE;
}

/// The fields of a fertile Food egg, including native AnimalGene rows.
#[derive(Debug, Clone, PartialEq)]
pub struct Fertilized {
    pub time_to_hatch: i32,
    pub fertilized_time: i32,
    pub animal_hatch: String,
    pub animal_hatch_breed: String,
    pub genome: Vec<crate::animal::AnimalGene>,
    pub mother_id: i32,
}

impl FoodTail {
    const HEADER_NAMED: u8 = 1 | 2 | 4 | 8 | 16 | 32 | 64;
    const BITS_NAMED: u32 = food_flag::ALL
        | 1
        | 2
        | 4
        | 128
        | 256
        | 512
        | 1024
        | 2048
        | 4096
        | 8192
        | 16384
        | 32768
        | 131_072
        | 262_144
        | 1_048_576
        | 2_097_152
        | 4_194_304
        | 16_777_216
        | 33_554_432
        | 67_108_864
        | 134_217_728
        | 268_435_456;

    /// Stock Food.getThirstChange applies cooking to the stored thirst value.
    pub fn effective_thirst(&self) -> f32 {
        let thirst = self.thirst_change.unwrap_or(0.0);
        if self.burnt {
            thirst / 5.0
        } else if self.cooked {
            thirst / 2.0
        } else {
            thirst
        }
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        put_f32(out, self.age);
        put_f32(out, self.last_aged);
        let header = (self.other_header_bits & !Self::HEADER_NAMED)
            | u8::from(self.nutrition.is_some())
            | u8::from(self.hunger_change.is_some()) << 1
            | u8::from(self.base_hunger.is_some()) << 2
            | u8::from(self.unhappy_change.is_some()) << 3
            | u8::from(self.boredom_change.is_some()) << 4
            | u8::from(self.thirst_change.is_some()) << 5;
        let header_at = out.len();
        out.push(header);
        if let Some(values) = self.nutrition {
            for value in values {
                put_f32(out, value);
            }
        }
        for value in [
            self.hunger_change,
            self.base_hunger,
            self.unhappy_change,
            self.boredom_change,
            self.thirst_change,
        ]
        .into_iter()
        .flatten()
        {
            put_f32(out, value);
        }
        let bit = |present: bool, flag: u32| if present { flag } else { 0 };
        let bits = (self.other_bits & !Self::BITS_NAMED)
            | bit(self.heat.is_some(), 1)
            | bit(self.last_cook_minute.is_some(), 2)
            | bit(self.cooking_time.is_some(), 4)
            | bit(self.poison_detection_level.is_some(), 128)
            | bit(self.spices.is_some(), 256)
            | bit(self.poison_power.is_some(), 512)
            | bit(self.chef.is_some(), 1024)
            | bit(self.off_age.is_some(), 2048)
            | bit(self.off_age_max.is_some(), 4096)
            | bit(self.pain_reduction.is_some(), 8192)
            | bit(self.flu_reduction.is_some(), 16_384)
            | bit(self.food_sickness_change.is_some(), 32_768)
            | bit(self.use_for_poison.is_some(), 131_072)
            | bit(self.freezing_time.is_some(), 262_144)
            | bit(self.last_frozen_update.is_some(), 1_048_576)
            | bit(self.rotten_time.is_some(), 2_097_152)
            | bit(self.compost_time.is_some(), 4_194_304)
            | bit(self.fatigue_change.is_some(), 16_777_216)
            | bit(self.end_change.is_some(), 33_554_432)
            | bit(self.milk.is_some(), 67_108_864)
            | bit(self.fertilized.is_some(), 134_217_728)
            | bit(self.stress_change.is_some(), 268_435_456)
            | bit(self.cooked, food_flag::COOKED)
            | bit(self.burnt, food_flag::BURNT)
            | bit(self.is_cookable, food_flag::IS_COOKABLE)
            | bit(self.dangerous_uncooked, food_flag::DANGEROUS_UNCOOKED)
            | bit(self.poison, food_flag::POISON)
            | bit(self.is_frozen, food_flag::IS_FROZEN)
            | bit(self.cooked_in_microwave, food_flag::COOKED_IN_MICROWAVE);
        if bits == 0 {
            return;
        }
        out[header_at] |= 64;
        out.extend_from_slice(&bits.to_be_bytes());
        if let Some(value) = self.heat {
            put_f32(out, value);
        }
        if let Some(value) = self.last_cook_minute {
            put_i32(out, value);
        }
        if let Some(value) = self.cooking_time {
            put_f32(out, value);
        }
        if let Some(value) = self.poison_detection_level {
            out.push(value as u8);
        }
        if let Some(spices) = &self.spices {
            out.push(spices.len() as u8);
            for spice in spices {
                put_utf(out, spice);
            }
        }
        if let Some(value) = self.poison_power {
            out.push(value as u8);
        }
        if let Some(chef) = &self.chef {
            put_utf(out, chef);
        }
        for value in [self.off_age, self.off_age_max].into_iter().flatten() {
            put_i32(out, value);
        }
        if let Some(value) = self.pain_reduction {
            put_f32(out, value);
        }
        for value in [self.flu_reduction, self.food_sickness_change]
            .into_iter()
            .flatten()
        {
            put_i32(out, value);
        }
        if let Some(value) = self.use_for_poison {
            put_i16(out, value);
        }
        for value in [
            self.freezing_time,
            self.last_frozen_update,
            self.rotten_time,
            self.compost_time,
            self.fatigue_change,
            self.end_change,
        ]
        .into_iter()
        .flatten()
        {
            put_f32(out, value);
        }
        if let Some((quantity, kind)) = &self.milk {
            put_i32(out, *quantity);
            put_utf(out, kind);
        }
        if let Some(egg) = &self.fertilized {
            put_i32(out, egg.time_to_hatch);
            put_i32(out, egg.fertilized_time);
            put_utf(out, &egg.animal_hatch);
            put_utf(out, &egg.animal_hatch_breed);
            put_i32(out, egg.genome.len() as i32);
            for gene in &egg.genome {
                gene.write(out);
            }
            put_i32(out, egg.mother_id);
        }
        if let Some(value) = self.stress_change {
            put_f32(out, value);
        }
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let mut food = Self {
            age: reader.f32()?,
            last_aged: reader.f32()?,
            ..Self::default()
        };
        let header = reader.u8()?;
        food.other_header_bits = header & !Self::HEADER_NAMED;
        if header & 1 != 0 {
            food.nutrition = Some([reader.f32()?, reader.f32()?, reader.f32()?, reader.f32()?]);
        }
        if header & 2 != 0 {
            food.hunger_change = Some(reader.f32()?);
        }
        if header & 4 != 0 {
            food.base_hunger = Some(reader.f32()?);
        }
        if header & 8 != 0 {
            food.unhappy_change = Some(reader.f32()?);
        }
        if header & 16 != 0 {
            food.boredom_change = Some(reader.f32()?);
        }
        if header & 32 != 0 {
            food.thirst_change = Some(reader.f32()?);
        }
        if header & 64 == 0 && reader.remaining() == 0 {
            return Ok(food);
        }
        // Earlier Necrod saves wrote the second header and its fields without
        // setting the first header's presence bit.
        let bits = reader.i32()? as u32;
        food.other_bits = bits & !Self::BITS_NAMED;
        food.cooked = bits & food_flag::COOKED != 0;
        food.burnt = bits & food_flag::BURNT != 0;
        food.is_cookable = bits & food_flag::IS_COOKABLE != 0;
        food.dangerous_uncooked = bits & food_flag::DANGEROUS_UNCOOKED != 0;
        food.poison = bits & food_flag::POISON != 0;
        food.is_frozen = bits & food_flag::IS_FROZEN != 0;
        food.cooked_in_microwave = bits & food_flag::COOKED_IN_MICROWAVE != 0;
        if bits & 1 != 0 {
            food.heat = Some(reader.f32()?);
        }
        if bits & 2 != 0 {
            food.last_cook_minute = Some(reader.i32()?);
        }
        if bits & 4 != 0 {
            food.cooking_time = Some(reader.f32()?);
        }
        if bits & 128 != 0 {
            food.poison_detection_level = Some(reader.u8()? as i8);
        }
        if bits & 256 != 0 {
            let count = reader.u8()? as i8;
            let mut spices = Vec::new();
            for _ in 0..count.max(0) {
                spices.push(reader.utf()?);
            }
            food.spices = Some(spices);
        }
        if bits & 512 != 0 {
            food.poison_power = Some(reader.u8()? as i8);
        }
        if bits & 1024 != 0 {
            food.chef = Some(reader.utf()?);
        }
        if bits & 2048 != 0 {
            food.off_age = Some(reader.i32()?);
        }
        if bits & 4096 != 0 {
            food.off_age_max = Some(reader.i32()?);
        }
        if bits & 8192 != 0 {
            food.pain_reduction = Some(reader.f32()?);
        }
        if bits & 16_384 != 0 {
            food.flu_reduction = Some(reader.i32()?);
        }
        if bits & 32_768 != 0 {
            food.food_sickness_change = Some(reader.i32()?);
        }
        if bits & 131_072 != 0 {
            food.use_for_poison = Some(reader.i16()?);
        }
        if bits & 262_144 != 0 {
            food.freezing_time = Some(reader.f32()?);
        }
        if bits & 1_048_576 != 0 {
            food.last_frozen_update = Some(reader.f32()?);
        }
        if bits & 2_097_152 != 0 {
            food.rotten_time = Some(reader.f32()?);
        }
        if bits & 4_194_304 != 0 {
            food.compost_time = Some(reader.f32()?);
        }
        if bits & 16_777_216 != 0 {
            food.fatigue_change = Some(reader.f32()?);
        }
        if bits & 33_554_432 != 0 {
            food.end_change = Some(reader.f32()?);
        }
        if bits & 67_108_864 != 0 {
            food.milk = Some((reader.i32()?, reader.utf()?));
        }
        if bits & 134_217_728 != 0 {
            let time_to_hatch = reader.i32()?;
            let fertilized_time = reader.i32()?;
            let animal_hatch = reader.utf()?;
            let animal_hatch_breed = reader.utf()?;
            let count = reader.i32()?;
            if !(0..=crate::animal::MAX_ANIMAL_GENES as i32).contains(&count) {
                return Err(DecodeError::BadItem("invalid egg genome count"));
            }
            let mut genome = Vec::with_capacity(count as usize);
            for _ in 0..count {
                genome.push(crate::animal::AnimalGene::read(reader)?);
            }
            food.fertilized = Some(Fertilized {
                time_to_hatch,
                fertilized_time,
                animal_hatch,
                animal_hatch_breed,
                genome,
                mother_id: reader.i32()?,
            });
        }
        if bits & 268_435_456 != 0 {
            food.stress_change = Some(reader.f32()?);
        }
        Ok(food)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_table(bytes: &[u8]) -> Result<LuaTable, DecodeError> {
        let mut reader = Reader::new(bytes);
        let table = LuaTable::read(&mut reader, 0)?;
        reader.finish()?;
        Ok(table)
    }

    #[test]
    fn a_lua_table_round_trips_with_every_value_type_and_nesting() {
        let table = LuaTable(vec![
            (
                LuaValue::Str("literatureTitle".into()),
                LuaValue::Str("Fishing Weekly".into()),
            ),
            (LuaValue::Num(1.0), LuaValue::Bool(true)),
            (
                LuaValue::Str("inner".into()),
                LuaValue::Table(LuaTable(vec![(
                    LuaValue::Str("n".into()),
                    LuaValue::Num(2.5),
                )])),
            ),
        ]);
        let mut bytes = Vec::new();
        table.write(&mut bytes);
        assert_eq!(read_table(&bytes).unwrap(), table);
        assert_eq!(table.get_str("literatureTitle"), Some("Fishing Weekly"));
        // The layout: count, then type byte and value for key and for value.
        assert_eq!(&bytes[..4], [0, 0, 0, 3]);
        assert_eq!(&bytes[4..6], [0, 0], "first key: type 0 (string)");
    }

    #[test]
    fn a_lua_value_type_without_a_specified_layout_is_refused_not_guessed() {
        // count 1, key type 0 "a", value type 4 (an inventory item).
        let bytes = [0, 0, 0, 1, 0, 0, 1, b'a', 4, 0, 0, 0, 0];
        assert!(read_table(&bytes).is_err());
        // Type -1 (no-save) is not read either.
        let bytes = [0, 0, 0, 1, 0, 0, 1, b'a', 0xff, 0];
        assert!(read_table(&bytes).is_err());
    }

    #[test]
    fn a_lua_table_with_a_hostile_count_or_depth_is_an_error() {
        assert!(read_table(&[0x7f, 0xff, 0xff, 0xff]).is_err());
        assert!(read_table(&[0xff, 0xff, 0xff, 0xff]).is_err());
        // 40 tables nested in each other.
        let mut bytes = Vec::new();
        for _ in 0..40 {
            bytes.extend_from_slice(&[0, 0, 0, 1, 0, 0, 1, b'k', 2]);
        }
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        assert!(read_table(&bytes).is_err());
        let mut table = Vec::new();
        LuaTable(vec![(LuaValue::Num(1.0), LuaValue::Num(2.0))]).write(&mut table);
        for cut in 0..table.len() {
            assert!(read_table(&table[..cut]).is_err(), "cut {cut}");
        }
    }

    #[test]
    fn an_item_visual_round_trips_with_every_optional_part() {
        let visual = ItemVisual {
            full_type: "Base.Jumper".into(),
            alternate_model_name: "alt".into(),
            clothing_item_name: "Jumper".into(),
            tint: Some([10, 20, 30]),
            base_texture: Some(2),
            texture_choice: Some(-1),
            hue: Some(0.5),
            decal: Some("Logo".into()),
            arrays: [vec![1, 2], vec![], vec![3], vec![], vec![4, 5, 6], vec![7]],
        };
        let mut bytes = Vec::new();
        visual.write(&mut bytes);
        let mut reader = Reader::new(&bytes);
        assert_eq!(ItemVisual::read(&mut reader).unwrap(), visual);
        reader.finish().unwrap();
        assert_eq!(
            bytes[0],
            1 | 2 | 4 | 8 | 16,
            "the flag byte names what follows"
        );
    }

    #[test]
    fn a_clothing_tail_round_trips_with_patches_and_keeps_unnamed_bits() {
        let tail = ClothingTail {
            sprite_name: Some("jumper_01".into()),
            dirtyness: Some(0.25),
            blood_level: None,
            wetness: Some(0.5),
            last_wetness_update: Some(12.0),
            patches: Some(vec![
                (
                    3,
                    ClothingPatch {
                        tailor_level: 1,
                        fabric_type: 2,
                        scratch_defense: 3,
                        bite_defense: 4,
                        has_hole: true,
                        condition_gain: -2,
                    },
                ),
                (
                    5,
                    ClothingPatch {
                        tailor_level: 0,
                        fabric_type: 1,
                        scratch_defense: 0,
                        bite_defense: 0,
                        has_hole: false,
                        condition_gain: 300,
                    },
                ),
            ]),
            other_bits: 0x40,
        };
        let mut bytes = Vec::new();
        tail.write(&mut bytes);
        let mut reader = Reader::new(&bytes);
        assert_eq!(ClothingTail::read(&mut reader).unwrap(), tail);
        reader.finish().unwrap();
        // An empty tail is one byte: the flag word.
        let mut empty = Vec::new();
        ClothingTail::default().write(&mut empty);
        assert_eq!(empty, [0]);
    }

    fn busy_food() -> FoodTail {
        FoodTail {
            age: 1.5,
            last_aged: 2.5,
            nutrition: Some([170.0, 7.0, 1.0, 33.0]),
            hunger_change: Some(-0.2),
            base_hunger: Some(-0.2),
            unhappy_change: Some(0.1),
            boredom_change: Some(0.2),
            thirst_change: Some(0.3),
            other_header_bits: 0,
            heat: Some(0.9),
            last_cook_minute: Some(10),
            cooking_time: Some(3.0),
            poison_detection_level: Some(-1),
            spices: Some(vec!["Salt".into(), "Pepper".into()]),
            poison_power: Some(2),
            chef: Some("bob".into()),
            off_age: Some(5),
            off_age_max: Some(9),
            pain_reduction: Some(1.0),
            flu_reduction: Some(2),
            food_sickness_change: Some(-3),
            use_for_poison: Some(4),
            freezing_time: Some(0.5),
            last_frozen_update: Some(0.25),
            rotten_time: Some(6.0),
            compost_time: Some(7.0),
            fatigue_change: Some(0.1),
            end_change: Some(0.2),
            milk: Some((3, "Cow".into())),
            fertilized: Some(Fertilized {
                time_to_hatch: 1,
                fertilized_time: 2,
                animal_hatch: "Chicken".into(),
                animal_hatch_breed: "Leghorn".into(),
                genome: Vec::new(),
                mother_id: 77,
            }),
            stress_change: Some(-0.4),
            cooked: true,
            burnt: true,
            is_cookable: true,
            dangerous_uncooked: true,
            poison: true,
            is_frozen: true,
            cooked_in_microwave: true,
            other_bits: 0x4000_0000,
        }
    }

    #[test]
    fn a_food_tail_with_every_field_round_trips() {
        let food = busy_food();
        let mut bytes = Vec::new();
        food.write(&mut bytes);
        let mut reader = Reader::new(&bytes);
        assert_eq!(FoodTail::read(&mut reader).unwrap(), food);
        reader.finish().unwrap();
        for cut in 0..bytes.len() {
            let mut reader = Reader::new(&bytes[..cut]);
            assert!(FoodTail::read(&mut reader).is_err(), "cut {cut}");
        }
    }

    #[test]
    fn fertile_food_rows_keep_the_native_gene_and_allele_shape() {
        use crate::animal::{AnimalAllele, AnimalGene, MAX_ANIMAL_GENES};

        let allele = |value, dominant, disorder: &str| AnimalAllele {
            used: dominant,
            name: "maxsize".into(),
            value,
            ratio: 0.875,
            dominant,
            disorder: disorder.to_owned(),
        };
        let gene = AnimalGene {
            id: 21_431,
            name: "maxsize".into(),
            alleles: [allele(1.25, true, ""), allele(0.75, false, "dwarf")],
        };
        let mut food = busy_food();
        food.fertilized.as_mut().unwrap().genome.push(gene.clone());
        let mut encoded = Vec::new();
        food.write(&mut encoded);
        let mut native = Vec::new();
        put_i32(&mut native, gene.id);
        put_utf(&mut native, "maxsize");
        for (value, dominant, disorder) in [(1.25, 3, ""), (0.75, 0, "dwarf")] {
            put_utf(&mut native, "maxsize");
            put_f32(&mut native, value);
            put_f32(&mut native, 0.875);
            native.push(dominant);
            put_utf(&mut native, disorder);
        }
        let offset = encoded
            .windows(native.len())
            .position(|part| part == native)
            .unwrap();
        assert_eq!(&encoded[offset - 4..offset], &1_i32.to_be_bytes());
        assert_eq!(
            &encoded[offset + native.len()..offset + native.len() + 4],
            &77_i32.to_be_bytes()
        );
        let mut read = Reader::new(&encoded);
        assert_eq!(FoodTail::read(&mut read).unwrap(), food);
        read.finish().unwrap();
        for count in [-1, MAX_ANIMAL_GENES as i32 + 1] {
            encoded[offset - 4..offset].copy_from_slice(&count.to_be_bytes());
            assert!(FoodTail::read(&mut Reader::new(&encoded)).is_err());
        }
    }

    /// The `u32` flag word of a food tail with nothing before it but `age`,
    /// `lastAged` and an empty `u8` flag word.
    fn bits_of(food: &FoodTail) -> (u32, usize) {
        let mut bytes = Vec::new();
        food.write(&mut bytes);
        (
            bytes
                .get(9..13)
                .map_or(0, |word| u32::from_be_bytes(word.try_into().unwrap())),
            bytes.len(),
        )
    }

    #[test]
    fn a_cookable_food_sets_bit_32_and_writes_nothing_after_it() {
        let plain = FoodTail::default();
        let cookable = FoodTail {
            is_cookable: true,
            ..FoodTail::default()
        };
        let (plain_bits, plain_len) = bits_of(&plain);
        let (bits, len) = bits_of(&cookable);
        assert_eq!(plain_bits, 0);
        assert_eq!(bits, 32, "IsCookable is bit 32");
        assert_eq!(len, plain_len + 4, "only the second flag word is needed");
        // Decoding restores the flag and the reader ends exactly at the end.
        let mut bytes = Vec::new();
        cookable.write(&mut bytes);
        let mut reader = Reader::new(&bytes);
        let back = FoodTail::read(&mut reader).unwrap();
        reader.finish().unwrap();
        assert!(back.is_cookable && !back.dangerous_uncooked);
        assert_eq!(back, cookable);
    }

    #[test]
    fn dangerous_uncooked_and_the_other_payload_free_bits_have_the_documented_values() {
        let one = |food: FoodTail| bits_of(&food).0;
        assert_eq!(
            one(FoodTail {
                dangerous_uncooked: true,
                ..FoodTail::default()
            }),
            64
        );
        assert_eq!(
            one(FoodTail {
                cooked: true,
                ..FoodTail::default()
            }),
            8
        );
        assert_eq!(
            one(FoodTail {
                burnt: true,
                ..FoodTail::default()
            }),
            16
        );
        assert_eq!(
            one(FoodTail {
                poison: true,
                ..FoodTail::default()
            }),
            65_536
        );
        assert_eq!(
            one(FoodTail {
                is_frozen: true,
                ..FoodTail::default()
            }),
            524_288
        );
        assert_eq!(
            one(FoodTail {
                cooked_in_microwave: true,
                ..FoodTail::default()
            }),
            8_388_608
        );
        // With a payload field after them the stream stays aligned: flag bits do not
        // shift the fields that follow.
        let food = FoodTail {
            is_cookable: true,
            dangerous_uncooked: true,
            heat: Some(0.5),
            stress_change: Some(-0.2),
            ..FoodTail::default()
        };
        let mut bytes = Vec::new();
        food.write(&mut bytes);
        let mut reader = Reader::new(&bytes);
        assert_eq!(FoodTail::read(&mut reader).unwrap(), food);
        reader.finish().unwrap();
    }

    #[test]
    fn a_minimal_food_tail_omits_the_empty_secondary_header() {
        let mut bytes = Vec::new();
        FoodTail {
            age: 0.0,
            last_aged: 0.0,
            ..FoodTail::default()
        }
        .write(&mut bytes);
        assert_eq!(bytes.len(), 4 + 4 + 1);
        assert_eq!(&bytes[8..], [0]);
    }

    #[test]
    fn a_stock_apple_tail_and_a_legacy_necrod_tail_normalize_to_the_stock_header() {
        let original = "00000000401e5e346742be00003ef0a3d73e9eb85241c90a3dbe23d70abe23d70abd8f5c29001018000000000500000008401e5e34";
        let bytes: Vec<_> = original
            .as_bytes()
            .chunks_exact(2)
            .map(|hex| u8::from_str_radix(std::str::from_utf8(hex).unwrap(), 16).unwrap())
            .collect();
        let mut legacy = bytes.clone();
        legacy[8] &= !64;
        for payload in [bytes.as_slice(), legacy.as_slice()] {
            let mut reader = Reader::new(payload);
            let decoded = FoodTail::read(&mut reader).unwrap();
            reader.finish().unwrap();
            assert_eq!(decoded.off_age, Some(5));
            assert_eq!(decoded.off_age_max, Some(8));
            let mut emitted = Vec::new();
            decoded.write(&mut emitted);
            assert_eq!(emitted, bytes);
        }
    }

    #[test]
    fn a_fertile_food_with_truncated_gene_rows_is_refused() {
        let mut bytes = Vec::new();
        busy_food().write(&mut bytes);
        // The genome size sits before the final f32 (stress change) and `i32
        // motherId`: set it to 1.
        let at = bytes.len() - 4 - 4 - 4;
        bytes[at..at + 4].copy_from_slice(&1i32.to_be_bytes());
        let mut reader = Reader::new(&bytes);
        assert!(FoodTail::read(&mut reader).is_err());
    }
}
