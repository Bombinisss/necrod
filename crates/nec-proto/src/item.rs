//! Items and item containers as they are saved: `InventoryItem.save`,
//! `ItemContainer.save` and `CompressIdenticalItems` (`docs/M4-PERSISTENCE.md`
//! sections 2 and 6, `docs/codec-spec.csv`).
//!
//! The server treats an item as the **bytes `InventoryItem.save` wrote**: the
//! registry id, the `-1` save-type byte, the item id, the flag header and
//! whatever its class appends. Only three things are ever read out of those
//! bytes: the id (offset 3), the registry id (offset 0) and, for a bag, the
//! contents that follow the base fields. Everything else is carried verbatim, so
//! an item a client or a save made is written back exactly as it was read.

use crate::tails::{
    AlarmClothingTail, AlarmTail, KeyTail, MapTail, MoveableTail, RadioTail, WeaponTail,
};
use crate::writer::{put_f32, put_i16, put_i32, put_utf};
use crate::DecodeError;

/// `InventoryItem.save` bit for `isInitialised`: no payload.
const IS_INITIALISED: u32 = 0x0200_0000;
const RECORDED_MEDIA: u32 = 4_194_304;
const MAX_CAPACITY: u32 = 0x0020_0000;
const CURRENT_AMMO_COUNT: u32 = 1 << 17;
const ATTACHED_SLOT: u32 = 1 << 18;
const ATTACHED_SLOT_TYPE: u32 = 1 << 19;
const ATTACHED_TO_MODEL: u32 = 1 << 20;
const ATTACHMENT_BITS: u32 = ATTACHED_SLOT | ATTACHED_SLOT_TYPE | ATTACHED_TO_MODEL;
const FAVORITE: u32 = 1 << 14;
const WET_COOLDOWN: u32 = 1 << 13;
const MODEL_INDEX: u32 = 1 << 29;
/// The base `keyId` payload (`bits` flag 256).
const KEY_ID: u32 = 256;

/// Offset of the item id inside a saved item: after the `i16` registry id and the
/// `i8` save type.
const ID_OFFSET: usize = 3;

/// One saved item: `registry_id`, `-1`, `id`, header, ... as
/// `InventoryItem.save` writes it, without the `i32` length that
/// `saveWithSize` puts in front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRecord {
    bytes: Vec<u8>,
}

impl ItemRecord {
    /// Wrap saved bytes, checking only that the fixed prefix is there.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, DecodeError> {
        if bytes.len() < ID_OFFSET + 4 + 1 {
            return Err(DecodeError::UnexpectedEnd);
        }
        Ok(Self { bytes })
    }

    /// A plain item with every optional field at its default: no uses, condition,
    /// visual, colour or name override. This is what `InventoryItem.save` writes
    /// for a freshly made item whose class adds nothing of its own.
    pub fn plain(registry_id: i16, id: i32) -> Self {
        let mut bytes = Vec::with_capacity(12);
        put_i16(&mut bytes, registry_id);
        bytes.push(0xff);
        put_i32(&mut bytes, id);
        bytes.push(0); // header: no flags
        Self { bytes }
    }

    /// A freshly created item of a class that adds nothing of its own (or whose
    /// tail the caller appends): what `InventoryItem.save` writes on the server
    /// for an item straight from `InventoryItemFactory`. Every field is at its
    /// default except `isInitialised` (bit 33554432), which
    /// `Item.InstanceItem` sets on the server's main thread.
    pub fn fresh(registry_id: i16, id: i32) -> Self {
        let mut bytes = Vec::with_capacity(16);
        put_i16(&mut bytes, registry_id);
        bytes.push(0xff);
        put_i32(&mut bytes, id);
        bytes.push(0x40); // header: the `bits` word follows
        bytes.extend_from_slice(&IS_INITIALISED.to_be_bytes());
        Self { bytes }
    }

    /// A freshly created item with some of the base fields that differ from their
    /// defaults, in the order `InventoryItem.save` writes them: the use count
    /// (header flag 1, written only when it is not 1), then the `bits` payloads in
    /// ascending flag order, the custom weight (128) and the key id (256).
    pub fn fresh_with(registry_id: i16, id: i32, base: &BaseFields) -> Self {
        let uses = base.uses.filter(|uses| *uses != 1);
        let capacity = base.item_capacity.filter(|capacity| *capacity != -1.0);
        let mut bytes = Vec::with_capacity(24);
        put_i16(&mut bytes, registry_id);
        bytes.push(0xff);
        put_i32(&mut bytes, id);
        bytes.push(0x40 | u8::from(uses.is_some()) | if capacity.is_some() { 32 } else { 0 });
        if let Some(uses) = uses {
            put_i32(&mut bytes, uses);
        }
        // Header flag 32: `itemCapacity`, between the use count and the `bits` word.
        if let Some(capacity) = capacity {
            bytes.extend_from_slice(&capacity.to_be_bytes());
        }
        let key_id = base.key_id.filter(|key| *key != -1);
        let max_capacity = base.max_capacity.filter(|capacity| *capacity != -1);
        let bits = IS_INITIALISED
            | if base.weight.is_some() { 128 } else { 0 }
            | if key_id.is_some() { 256 } else { 0 }
            | if max_capacity.is_some() {
                MAX_CAPACITY
            } else {
                0
            };
        bytes.extend_from_slice(&bits.to_be_bytes());
        if let Some(weight) = base.weight {
            bytes.extend_from_slice(&weight.to_be_bytes());
        }
        if let Some(key_id) = key_id {
            put_i32(&mut bytes, key_id);
        }
        if let Some(max_capacity) = max_capacity {
            put_i32(&mut bytes, max_capacity);
        }
        Self { bytes }
    }

    /// A fresh item of a class with a tail: the base fields, then `write` appends
    /// the class's own rows.
    fn fresh_tail(
        registry_id: i16,
        id: i32,
        base: &BaseFields,
        write: impl FnOnce(&mut Vec<u8>),
    ) -> Self {
        let mut record = Self::fresh_with(registry_id, id, base);
        write(&mut record.bytes);
        record
    }

    /// A fresh drainable (`DrainableComboItem` has no rows of its own): the base
    /// fields with `uses` as the current use count.
    pub fn fresh_drainable(registry_id: i16, id: i32, uses: i32) -> Self {
        Self::fresh_with(
            registry_id,
            id,
            &BaseFields {
                uses: Some(uses),
                ..BaseFields::default()
            },
        )
    }

    pub fn fresh_key(registry_id: i16, id: i32, tail: KeyTail) -> Self {
        let base = BaseFields {
            key_id: Some(tail.key_id),
            ..BaseFields::default()
        };
        Self::fresh_tail(registry_id, id, &base, |out| tail.write(out))
    }

    pub fn fresh_named_key(registry_id: i16, id: i32, tail: KeyTail, name: &str) -> Self {
        let mut result = Self::fresh_key(registry_id, id, tail);
        // A freshly minted key has no fields between the header and the
        // bits word. Its custom name precedes the key ID in that word's payload.
        let bits_at = ID_OFFSET + 4 + 1;
        result.bytes[bits_at + 3] |= 8;
        let mut field = Vec::new();
        put_utf(&mut field, name);
        result.bytes.splice(bits_at + 4..bits_at + 4, field);
        result
    }

    pub fn fresh_alarm_clock(registry_id: i16, id: i32, tail: AlarmTail) -> Self {
        Self::fresh_tail(registry_id, id, &BaseFields::default(), |out| {
            tail.write(out);
        })
    }

    pub fn fresh_alarm_clothing(registry_id: i16, id: i32, tail: &AlarmClothingTail) -> Self {
        Self::fresh_tail(registry_id, id, &BaseFields::default(), |out| {
            tail.write(out);
        })
    }

    pub fn fresh_map(registry_id: i16, id: i32, tail: &MapTail) -> Self {
        Self::fresh_tail(registry_id, id, &BaseFields::default(), |out| {
            tail.write(out);
        })
    }

    /// A fresh weapon: the base fields and the `HandWeapon.save` tail.
    pub fn fresh_weapon(registry_id: i16, id: i32, tail: &WeaponTail) -> Self {
        Self::fresh_tail(registry_id, id, &BaseFields::default(), |out| {
            tail.write(out);
        })
    }

    /// A fresh moveable: `weight` is the pick-up weight, written through the base
    /// weight flag (128) even when it equals the script's `Weight`; `None` leaves
    /// the weight to the script (a radio whose sprite is not a moveable tile).
    pub fn fresh_moveable(
        registry_id: i16,
        id: i32,
        weight: Option<f32>,
        tail: &MoveableTail,
    ) -> Self {
        let base = BaseFields {
            weight,
            ..BaseFields::default()
        };
        Self::fresh_tail(registry_id, id, &base, |out| tail.write(out))
    }

    pub fn fresh_radio(registry_id: i16, id: i32, weight: Option<f32>, tail: &RadioTail) -> Self {
        let base = BaseFields {
            weight,
            ..BaseFields::default()
        };
        Self::fresh_tail(registry_id, id, &base, |out| tail.write(out))
    }

    /// A fresh bag: the base fields, then `i32 container id`, `i32 weightReduction`
    /// and the inner container. The script's `Capacity` is the item's capacity as
    /// well as the container's (`setItemCapacity` and `setCapacity`, 6d), so the base
    /// `itemCapacity` (header flag 32) carries it.
    pub fn fresh_bag(registry_id: i16, id: i32, tail: &BagTail) -> Self {
        let base = BaseFields {
            item_capacity: Some(tail.contents.capacity as f32),
            ..BaseFields::default()
        };
        Self::fresh_tail(registry_id, id, &base, |out| {
            put_i32(out, tail.container_id);
            put_i32(out, tail.weight_reduction);
            tail.contents.write(out);
        })
    }

    /// The base fields that carry a payload this module can read back: the use
    /// count, the custom weight and the key id.
    pub fn base_fields(&self) -> Option<BaseFields> {
        let layout = self.layout()?;
        Some(BaseFields {
            uses: layout.uses,
            item_capacity: layout.item_capacity,
            max_capacity: layout.max_capacity,
            weight: layout.weight,
            key_id: layout.key_id,
        })
    }

    pub fn item_stats_fields(&self) -> Option<ItemStatsFields> {
        let layout = self.layout()?;
        let name = layout.name.and_then(|(start, end)| {
            std::str::from_utf8(self.bytes.get(start..end)?)
                .ok()
                .map(str::to_owned)
        });
        let extra_items = layout.extra_items.map_or_else(Vec::new, |(start, end)| {
            self.bytes[start..end]
                .chunks_exact(2)
                .map(|part| i16::from_be_bytes([part[0], part[1]]))
                .collect()
        });
        Some(ItemStatsFields {
            name,
            custom_name: layout.bits & 64 != 0,
            extra_items,
            wet_cooldown: layout.wet_cooldown,
        })
    }

    /// The saved display name, independent of the custom-name flag.
    pub fn saved_display_name(&self) -> Option<&str> {
        let (start, end) = self.layout()?.name?;
        std::str::from_utf8(self.bytes.get(start..end)?).ok()
    }

    /// Decode the encumbrance inputs of an existing AnimalInventoryItem body.
    pub fn saved_animal_size(&self) -> Option<crate::animal::SavedAnimalSize> {
        crate::animal::SavedAnimalSize::read(self.bytes.get(self.tail_offset()?..)?).ok()
    }

    /// Add the missing size gene without replacing any of the saved animal fields.
    pub fn with_animal_size_gene(&self, gene: crate::animal::AnimalGene) -> Option<Self> {
        let offset = self.tail_offset()?;
        let body = self.bytes.get(offset..)?;
        let saved = crate::animal::SavedAnimalSize::read(body).ok()?;
        let mut bytes = self.bytes[..offset].to_vec();
        saved.write_size_gene(body, gene, &mut bytes)?;
        Some(Self { bytes })
    }

    /// Mark the name custom. Stock omits the name bytes when it equals the
    /// item's original display name, while retaining the custom-name flag.
    pub fn with_custom_name(&self, name: Option<&str>) -> Option<Self> {
        self.with_name(name, true)
    }

    /// Change the display name without marking it as player-customized.
    pub fn with_display_name(&self, name: &str) -> Option<Self> {
        let custom = self.layout()?.bits & 64 != 0;
        self.with_name(Some(name), custom)
    }

    fn with_name(&self, name: Option<&str>, custom: bool) -> Option<Self> {
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        let mut value = Vec::new();
        if let Some(name) = name {
            if name.len() > i16::MAX as usize {
                return None;
            }
            put_utf(&mut value, name);
        }
        let mut flags = (layout.bits & !(64 | 8)) | if custom { 64 } else { 0 };
        if name.is_some() {
            flags |= 8;
        }
        if let Some(at) = layout.bits_at {
            let start = layout.name_at;
            let end = layout.name.map_or(start, |(_, end)| end);
            bytes.splice(start..end, value);
            bytes[at..at + 4].copy_from_slice(&flags.to_be_bytes());
        } else {
            bytes.splice(layout.tail..layout.tail, flags.to_be_bytes().into_iter().chain(value));
            bytes[ID_OFFSET + 4] |= 64;
        }
        Some(Self { bytes })
    }

    pub fn with_appended_extra_items(&self, extra_items: &[i16]) -> Option<Self> {
        if extra_items.is_empty() {
            return Some(self.clone());
        }
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        let (start, end) = layout.extra_items.unwrap_or((layout.extra_items_at, layout.extra_items_at));
        let count = i32::try_from((end - start) / 2 + extra_items.len()).ok()?;
        let entries = extra_items.iter().flat_map(|id| id.to_be_bytes());
        if let Some(at) = layout.bits_at {
            bytes.splice(end..end, entries);
            if layout.extra_items.is_some() {
                bytes[start - 4..start].copy_from_slice(&count.to_be_bytes());
            } else {
                bytes.splice(start..start, count.to_be_bytes());
            }
            bytes[at..at + 4].copy_from_slice(&(layout.bits | 32).to_be_bytes());
        } else {
            bytes.splice(layout.tail..layout.tail, 32u32.to_be_bytes().into_iter()
                .chain(count.to_be_bytes()).chain(entries));
            bytes[ID_OFFSET + 4] |= 64;
        }
        Some(Self { bytes })
    }

    /// The player's hotbar fields in the stock item save.
    pub fn attachment(&self) -> Option<ItemAttachment> {
        self.layout().map(|layout| layout.attachment)
    }

    /// The live ammo count stored in the base item, separate from the weapon chamber.
    pub fn current_ammo_count(&self) -> Option<i32> {
        self.layout().map(|layout| layout.current_ammo_count)
    }

    pub fn with_current_ammo_count(&self, count: i32) -> Option<Self> {
        if count < 0 {
            return None;
        }
        let layout = self.layout()?;
        let present = layout.bits & CURRENT_AMMO_COUNT != 0;
        if !present && count == 0 {
            return Some(self.clone());
        }
        let mut bytes = self.bytes.clone();
        let bits =
            (layout.bits & !CURRENT_AMMO_COUNT) | if count != 0 { CURRENT_AMMO_COUNT } else { 0 };
        if let Some(at) = layout.bits_at {
            let field = layout.ammo_at..layout.attachment_at;
            if count != 0 {
                bytes.splice(field, count.to_be_bytes());
            } else {
                bytes.drain(field);
            }
            if bits == 0 {
                bytes.drain(at..at + 4);
                bytes[ID_OFFSET + 4] &= !64;
            } else {
                bytes[at..at + 4].copy_from_slice(&bits.to_be_bytes());
            }
        } else {
            let mut fields = bits.to_be_bytes().to_vec();
            put_i32(&mut fields, count);
            bytes.splice(layout.max_capacity_at..layout.max_capacity_at, fields);
            bytes[ID_OFFSET + 4] |= 64;
        }
        Some(Self { bytes })
    }

    pub fn with_attachment(&self, attachment: &ItemAttachment) -> Option<Self> {
        let layout = self.layout()?;
        let mut bits = layout.bits & !ATTACHMENT_BITS;
        let mut fields = Vec::new();
        if attachment.slot != -1 {
            bits |= ATTACHED_SLOT;
            put_i32(&mut fields, attachment.slot);
        }
        if !attachment.slot_type.is_empty() {
            bits |= ATTACHED_SLOT_TYPE;
            put_utf(&mut fields, &attachment.slot_type);
        }
        if !attachment.model.is_empty() {
            bits |= ATTACHED_TO_MODEL;
            put_utf(&mut fields, &attachment.model);
        }
        let mut bytes = self.bytes.clone();
        if let Some(bits_at) = layout.bits_at {
            if bits == 0 {
                // The only extended fields were hotbar fields.
                bytes.drain(bits_at..layout.max_capacity_at);
                bytes[ID_OFFSET + 4] &= !64;
            } else {
                bytes[bits_at..bits_at + 4].copy_from_slice(&bits.to_be_bytes());
                bytes.splice(layout.attachment_at..layout.max_capacity_at, fields);
            }
        } else if bits != 0 {
            let at = layout.max_capacity_at;
            bytes.splice(at..at, bits.to_be_bytes().into_iter().chain(fields));
            bytes[ID_OFFSET + 4] |= 64;
        }
        Some(Self { bytes })
    }

    /// `setCustomWeight(true)` with `setActualWeight(weight)`: the saved base weight (`bits`
    /// flag 128), which follows the extra-items payload and precedes the key id.
    pub fn with_custom_weight(&self, weight: f32) -> Option<Self> {
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        if let Some(at) = layout.bits_at {
            let from = layout.extra_items.map_or(layout.extra_items_at, |(_, end)| end);
            let to = from + 4 * usize::from(layout.bits & 128 != 0);
            bytes.splice(from..to, weight.to_be_bytes());
            bytes[at..at + 4].copy_from_slice(&(layout.bits | 128).to_be_bytes());
        } else {
            let fields = 128u32.to_be_bytes().into_iter().chain(weight.to_be_bytes());
            bytes.splice(layout.max_capacity_at..layout.max_capacity_at, fields);
            bytes[ID_OFFSET + 4] |= 64;
        }
        Some(Self { bytes })
    }

    /// Rewrite the base use count, preserving the stock fields and class tail.
    pub fn with_uses(&self, uses: i32) -> Option<Self> {
        let layout = self.layout()?;
        let header = ID_OFFSET + 4;
        let from = header + 1;
        let to = from + 4 * usize::from(layout.header & 1 != 0);
        let mut bytes = self.bytes.clone();
        if uses == 1 {
            bytes.drain(from..to);
            bytes[header] &= !1;
        } else {
            bytes.splice(from..to, uses.to_be_bytes());
            bytes[header] |= 1;
        }
        Some(Self { bytes })
    }

    /// Store a vehicle part's current contents without changing its identity or tail.
    pub fn set_item_capacity(&mut self, capacity: f32) -> Option<()> {
        let layout = self.layout()?;
        let from = layout.capacity_at;
        let to = from + 4 * usize::from(layout.item_capacity.is_some());
        if capacity == -1.0 {
            self.bytes.drain(from..to);
            self.bytes[ID_OFFSET + 4] &= !32;
        } else {
            self.bytes.splice(from..to, capacity.to_be_bytes());
            self.bytes[ID_OFFSET + 4] |= 32;
        }
        Some(())
    }

    /// Store the installed part's maximum capacity separately from its current contents.
    pub fn set_max_capacity(&mut self, max: i32) -> Option<()> {
        let layout = self.layout()?;
        let from = layout.max_capacity_at;
        let to = from + 4 * usize::from(layout.max_capacity.is_some());
        if let Some(bits_at) = layout.bits_at {
            let bits = if max == -1 {
                layout.bits & !MAX_CAPACITY
            } else {
                layout.bits | MAX_CAPACITY
            };
            self.bytes[bits_at..bits_at + 4].copy_from_slice(&bits.to_be_bytes());
            if max == -1 {
                self.bytes.drain(from..to);
            } else {
                self.bytes.splice(from..to, max.to_be_bytes());
            }
        } else if max != -1 {
            self.bytes.splice(
                from..from,
                MAX_CAPACITY
                    .to_be_bytes()
                    .into_iter()
                    .chain(max.to_be_bytes()),
            );
            self.bytes[ID_OFFSET + 4] |= 64;
        }
        Some(())
    }

    pub fn recorded_media(&self) -> Option<i16> {
        self.layout()?.recorded_media
    }

    /// The index refers to the ordered RadioData list sent during join.
    pub fn set_recorded_media(&mut self, index: i16) -> Option<()> {
        if index < 0 {
            return None;
        }
        let layout = self.layout()?;
        let at = layout.max_capacity_at + 4 * usize::from(layout.max_capacity.is_some());
        if let Some(bits_at) = layout.bits_at {
            self.bytes[bits_at..bits_at + 4]
                .copy_from_slice(&(layout.bits | RECORDED_MEDIA).to_be_bytes());
            let end = at + 2 * usize::from(layout.recorded_media.is_some());
            self.bytes.splice(at..end, index.to_be_bytes());
        } else {
            self.bytes.splice(at..at, RECORDED_MEDIA.to_be_bytes().into_iter().chain(index.to_be_bytes()));
            self.bytes[ID_OFFSET + 4] |= 64;
        }
        Some(())
    }

    /// The `Key.save` tail.
    pub fn key(&self) -> Option<KeyTail> {
        self.read_tail(KeyTail::read)
    }

    /// Set the copied lock id in both places stock writes it: the base
    /// `keyId` field and the `Key.save` tail. `-1` clears the lock id.
    pub fn with_key_id(&self, key_id: i32) -> Option<Self> {
        let mut tail = self.key()?;
        tail.key_id = key_id;
        let mut item = self.with_base_key_id(key_id)?;
        item.bytes.truncate(item.layout()?.tail);
        tail.write(&mut item.bytes);
        Some(item)
    }

    /// Set the base inventory key id without changing the item's class tail.
    pub fn with_base_key_id(&self, key_id: i32) -> Option<Self> {
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        let key_at = layout.remote_at - 4 * usize::from(layout.key_id.is_some());
        if key_id == -1 {
            if layout.key_id.is_some() {
                bytes.drain(key_at..key_at + 4);
                let bits_at = layout.bits_at?;
                bytes[bits_at..bits_at + 4]
                    .copy_from_slice(&(layout.bits & !KEY_ID).to_be_bytes());
            }
        } else if layout.key_id.is_some() {
            bytes[key_at..key_at + 4].copy_from_slice(&key_id.to_be_bytes());
        } else if let Some(bits_at) = layout.bits_at {
            bytes.splice(key_at..key_at, key_id.to_be_bytes());
            bytes[bits_at..bits_at + 4]
                .copy_from_slice(&(layout.bits | KEY_ID).to_be_bytes());
        } else {
            let fields = KEY_ID.to_be_bytes().into_iter().chain(key_id.to_be_bytes());
            bytes.splice(layout.max_capacity_at..layout.max_capacity_at, fields);
            bytes[ID_OFFSET + 4] |= 64;
        }
        Some(Self { bytes })
    }

    /// The `AlarmClock.save` tail.
    pub fn alarm_clock(&self) -> Option<AlarmTail> {
        self.read_tail(AlarmTail::read)
    }

    /// The `AlarmClockClothing.save` tail.
    pub fn alarm_clothing(&self) -> Option<AlarmClothingTail> {
        self.read_tail(AlarmClothingTail::read)
    }

    pub fn with_alarm(&self, alarm: AlarmTail, clothing: bool) -> Option<Self> {
        let mut bytes = self.bytes[..self.tail_offset()?].to_vec();
        if clothing {
            let mut tail = self.alarm_clothing()?;
            tail.alarm = alarm;
            tail.write(&mut bytes);
        } else {
            self.alarm_clock()?;
            alarm.write(&mut bytes);
        }
        Some(Self { bytes })
    }

    /// Annotate a fresh map once, retaining its identity and existing base fields.
    pub fn with_stash_map(
        &self,
        stash: &str,
        display: &str,
        stamps: &[crate::tails::MapStamp<'_>],
    ) -> Option<Self> {
        if stash.is_empty() || stash.len() > i16::MAX as usize || self.stash_map().is_some() {
            return None;
        }
        let map = self.map()?;
        let named = self.with_display_name(display)?;
        let layout = named.layout()?;
        let at = layout.bits_at?;
        let mut bytes = named.bytes[..layout.ammo_at].to_vec();
        bytes[at..at + 4].copy_from_slice(&(layout.bits | 32768).to_be_bytes());
        put_utf(&mut bytes, stash);
        bytes.extend_from_slice(&named.bytes[layout.ammo_at..layout.tail]);
        map.write_stash(&mut bytes, stamps)?;
        Some(Self { bytes })
    }

    /// The `MapItem.save` tail of a map with no symbols.
    pub fn map(&self) -> Option<MapTail> {
        self.read_tail(MapTail::read)
    }

    /// For a known map item, read its ID without decoding or rewriting the
    /// variable symbol list. Marked maps count toward bag limits too.
    pub fn map_id(&self) -> Option<String> {
        self.tail_reader()?.utf().ok()
    }

    /// The `HandWeapon.save` tail.
    pub fn weapon(&self) -> Option<WeaponTail> {
        self.read_tail(WeaponTail::read)
    }

    pub fn with_weapon(&self, weapon: &WeaponTail) -> Option<Self> {
        self.weapon()?;
        let mut bytes = self.as_bytes().get(..self.tail_offset()?)?.to_vec();
        weapon.write(&mut bytes);
        Some(Self { bytes })
    }

    /// The `Moveable.save` tail.
    pub fn moveable(&self) -> Option<MoveableTail> {
        self.read_tail(MoveableTail::read)
    }

    pub fn with_moveable_sprite(&self, sprite: String) -> Option<Self> {
        let mut tail = self.moveable()?;
        tail.world_sprite = sprite;
        let mut bytes = self.as_bytes().get(..self.tail_offset()?)?.to_vec();
        tail.write(&mut bytes);
        Some(Self { bytes })
    }

    /// The `Radio.save` tail.
    pub fn radio(&self) -> Option<RadioTail> {
        self.read_tail(RadioTail::read)
    }

    pub fn with_radio(&self, radio: &RadioTail) -> Option<Self> {
        self.radio()?;
        let mut bytes = self.as_bytes().get(..self.tail_offset()?)?.to_vec();
        radio.write(&mut bytes);
        Some(Self { bytes })
    }

    /// Read the class tail with `read`, and only if it ends exactly at the end.
    fn read_tail<T>(
        &self,
        read: impl FnOnce(&mut crate::Reader<'_>) -> Result<T, DecodeError>,
    ) -> Option<T> {
        let mut reader = self.tail_reader()?;
        let tail = read(&mut reader).ok()?;
        reader.finish().ok()?;
        Some(tail)
    }

    /// A fresh food item: the base fields plus the `Food.save` tail.
    pub fn fresh_food(registry_id: i16, id: i32, tail: &crate::classes::FoodTail) -> Self {
        let mut record = Self::fresh(registry_id, id);
        tail.write(&mut record.bytes);
        record
    }

    /// Stock CorpseMale/CorpseFemale have a normal item layout with the body in
    /// byte data. The registry ID selects the item's sex and default weight.
    pub fn fresh_human_corpse(
        registry_id: i16,
        body_id: i16,
        saved_body: &[u8],
        skeleton: bool,
    ) -> Option<Self> {
        let body = saved_body.strip_prefix(&[1, 11])?;
        let id = i32::from(body_id as u16) * 10 + i32::from(crate::lifecycle::DEAD_BODY_TYPE);
        let mut data = b"WVER".to_vec();
        put_i32(&mut data, crate::WORLD_VERSION);
        data.extend_from_slice(body);
        let item = Self::fresh(registry_id, id)
            .with_byte_data(&data)?
            .with_wet_cooldown(0.0)?;
        if skeleton {
            item.with_custom_weight(7.0)
        } else {
            Some(item)
        }
    }

    /// Stock Food item created by IsoDeadBody.getItem. The byte-data field has
    /// the WVER header and saved corpse after the two object factory bytes.
    pub fn fresh_carcass(
        registry_id: i16,
        id: i32,
        name: &str,
        weight: f32,
        saved: &[u8],
        food: &crate::classes::FoodTail,
    ) -> Option<Self> {
        let body = saved.strip_prefix(&[1, 11])?;
        let size = i32::try_from(body.len().checked_add(8)?).ok()?;
        let base = BaseFields {
            weight: Some(weight),
            ..BaseFields::default()
        };
        let mut record = Self::fresh_tail(registry_id, id, &base, |out| {
            food.write(out);
        });
        let bits_at = ID_OFFSET + 4 + 1;
        record.bytes[bits_at + 3] |= 8 | 16;
        let mut fields = Vec::new();
        put_utf(&mut fields, name);
        put_i32(&mut fields, size);
        fields.extend(b"WVER");
        put_i32(&mut fields, crate::WORLD_VERSION);
        fields.extend(body);
        record.bytes.splice(bits_at + 4..bits_at + 4, fields);
        Some(record)
    }

    /// A fresh clothing item: the base fields **with no `ItemVisual`** (the client
    /// derives it from its clothing definitions, `M4-PERSISTENCE.md` 6c) plus the
    /// `Clothing.save` tail.
    pub fn fresh_clothing(registry_id: i16, id: i32, tail: &crate::classes::ClothingTail) -> Self {
        let mut record = Self::fresh(registry_id, id);
        tail.write(&mut record.bytes);
        record
    }

    /// A fresh garment worn with the visual the creation screen chose: the visual
    /// (header flag 8) sits between the use count and the `bits` word.
    pub fn fresh_clothing_visual(
        registry_id: i16,
        id: i32,
        visual: &crate::classes::ItemVisual,
        tail: &crate::classes::ClothingTail,
    ) -> Self {
        let mut bytes = Vec::new();
        put_i16(&mut bytes, registry_id);
        bytes.push(0xff);
        put_i32(&mut bytes, id);
        bytes.push(0x40 | 8);
        visual.write(&mut bytes);
        bytes.extend_from_slice(&IS_INITIALISED.to_be_bytes());
        tail.write(&mut bytes);
        Self { bytes }
    }

    /// A fresh literature item (`ItemType = base:literature`).
    pub fn fresh_literature(registry_id: i16, id: i32, tail: &LiteratureTail) -> Self {
        let mut record = Self::fresh(registry_id, id);
        tail.write(&mut record.bytes);
        record
    }

    /// A generated literature title changes the saved name without setting the player rename flag.
    pub fn fresh_titled_literature(
        registry_id: i16,
        id: i32,
        tail: &LiteratureTail,
        title: &str,
    ) -> Self {
        let mut record = Self::fresh(registry_id, id);
        record.bytes[ID_OFFSET + 5..].copy_from_slice(&(IS_INITIALISED | 8).to_be_bytes());
        put_utf(&mut record.bytes, title);
        tail.write(&mut record.bytes);
        record
    }

    /// The `Literature.save` tail, if the base fields can be sized and a
    /// literature tail follows them.
    pub fn literature(&self) -> Option<LiteratureTail> {
        let at = self.tail_offset()?;
        let mut reader = crate::Reader::new(&self.bytes[at..]);
        let tail = LiteratureTail::read(&mut reader).ok()?;
        reader.finish().ok()?;
        Some(tail)
    }

    pub fn with_read_pages(&self, pages: i32) -> Option<Self> {
        let mut tail = self.literature()?;
        // ISReadABook.complete assigns the page count even for unpaginated
        // literature, where stock stores -1 in both the item and packet 149.
        let valid = match tail.number_of_pages {
            -1 => matches!(pages, -1 | 0),
            total => (0..=total).contains(&pages),
        };
        if !valid {
            return None;
        }
        tail.already_read_pages = pages;
        let mut item = self.clone();
        item.bytes.truncate(self.tail_offset()?);
        tail.write(&mut item.bytes);
        Some(item)
    }

    pub fn registry_id(&self) -> i16 {
        i16::from_be_bytes([self.bytes[0], self.bytes[1]])
    }

    pub fn id(&self) -> i32 {
        i32::from_be_bytes(self.bytes[ID_OFFSET..ID_OFFSET + 4].try_into().unwrap())
    }

    pub fn set_id(&mut self, id: i32) {
        self.bytes[ID_OFFSET..ID_OFFSET + 4].copy_from_slice(&id.to_be_bytes());
    }

    /// The condition saved on a worn item, or the catalog default when absent.
    pub fn condition(&self) -> Option<u8> {
        let header = self.bytes[ID_OFFSET + 4];
        if header & 4 == 0 {
            return None;
        }
        let offset = ID_OFFSET + 5 + if header & 1 != 0 { 4 } else { 0 };
        self.bytes.get(offset).copied()
    }

    pub fn repairs(&self) -> Option<i16> {
        Some(self.layout()?.repaired)
    }

    pub fn with_repairs(&self, repairs: i16) -> Option<Self> {
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        if let Some(at) = layout.bits_at {
            let start = layout.table.map_or(at + 4, |(_, end)| end);
            let end = start + if layout.bits & 4 != 0 { 2 } else { 0 };
            let flags = if repairs == 0 { layout.bits & !4 } else { layout.bits | 4 };
            let repairs_bytes = repairs.to_be_bytes();
            let value = if repairs == 0 { &[][..] } else { &repairs_bytes[..] };
            bytes.splice(start..end, value.iter().copied());
            bytes[at..at + 4].copy_from_slice(&flags.to_be_bytes());
        } else if repairs != 0 {
            let fields = 4u32.to_be_bytes().into_iter().chain(repairs.to_be_bytes());
            bytes.splice(layout.tail..layout.tail, fields);
            bytes[ID_OFFSET + 4] |= 64;
        }
        Some(Self { bytes })
    }

    /// Saved numeric weapon attributes, when the Attributes component is present.
    pub fn weapon_attributes(&self) -> Option<Vec<(u8, [u8; 4])>> {
        let Some(component) = self.components().unwrap_or_default().into_iter()
            .find(|component| component.type_id == 1) else {
            return Some(Vec::new());
        };
        let mut reader = crate::Reader::new(&component.body);
        let mut attributes = Vec::new();
        let mut read_value = |id: u16, reader: &mut crate::Reader<'_>| -> Option<()> {
            if id > 7 || attributes.iter().any(|&(existing, _)| u16::from(existing) == id) {
                return None;
            }
            attributes.push((id as u8, reader.take(4).ok()?.try_into().ok()?));
            Some(())
        };
        match reader.u8().ok()? {
            0 => (),
            1 => {
                if reader.u8().ok()? != 1 {
                    return None;
                }
                let mask = reader.i64().ok()? as u64;
                for id in 0..64 {
                    if mask & (1 << id) != 0 {
                        read_value(id, &mut reader)?;
                    }
                }
            }
            mode @ (8 | 16) => {
                let count = reader.i16().ok()?;
                if !(0..=8).contains(&count) {
                    return None;
                }
                for _ in 0..count {
                    let id = if mode == 8 { u16::from(reader.u8().ok()?) }
                        else { u16::try_from(reader.i16().ok()?).ok()? };
                    read_value(id, &mut reader)?;
                }
            }
            _ => return None,
        }
        reader.finish().ok()?;
        Some(attributes)
    }

    pub fn with_weapon_attributes(&self, attributes: &[(u8, [u8; 4])]) -> Option<Self> {
        let mut components = self.components().unwrap_or_default();
        components.retain(|component| component.type_id != 1);
        let mut body = vec![8];
        put_i16(&mut body, i16::try_from(attributes.len()).ok()?);
        for (id, value) in attributes {
            body.push(*id);
            body.extend_from_slice(value);
        }
        components.push(Component { type_id: 1, body });
        self.with_components(&components)
    }

    /// Packed RGB channels for the item's color, with stock white as the default.
    pub fn packed_rgb(&self) -> Option<[u8; 3]> {
        let layout = self.layout()?;
        let [r, g, b, _] = layout.color.unwrap_or([127; 4]);
        Some(layout.color_channels.unwrap_or([r, g, b]))
    }

    /// Store the opaque custom color and the matching RGB fields used by stock saves.
    pub fn with_packed_rgb(&self, rgb: [u8; 3]) -> Option<Self> {
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        let bits_at = layout.bits_at.unwrap_or(layout.tail);
        let start = layout.remote_at + if layout.bits & 1024 != 0 { 8 } else { 0 };
        let end = start + if layout.color_channels.is_some() { 3 } else { 0 };
        let color_at = layout.capacity_at - if layout.color.is_some() { 4 } else { 0 };
        // Since world 252, explicit white is distinct from an unset tint.
        bytes[ID_OFFSET + 4] |= 2;
        let white = rgb == [127; 3];
        if layout.bits_at.is_some() {
            let channels = if white { &[][..] } else { &rgb[..] };
            bytes.splice(start..end, channels.iter().copied());
            let bits = if white {
                layout.bits & !2048
            } else {
                layout.bits | 2048
            };
            bytes[bits_at..bits_at + 4].copy_from_slice(&bits.to_be_bytes());
        } else if !white {
            let payload = 2048u32.to_be_bytes().into_iter().chain(rgb);
            bytes.splice(bits_at..bits_at, payload);
            bytes[ID_OFFSET + 4] |= 64;
        }
        let rgba = [rgb[0], rgb[1], rgb[2], 127];
        let color = if white { &[][..] } else { &rgba[..] };
        bytes.splice(color_at..layout.capacity_at, color.iter().copied());
        if white {
            bytes[ID_OFFSET + 4] &= !16;
        } else {
            bytes[ID_OFFSET + 4] |= 16;
        }
        Some(Self { bytes })
    }

    /// Store condition before the optional visual and class tail.
    pub fn set_condition(&mut self, condition: u8) -> Option<()> {
        let header = self.bytes[ID_OFFSET + 4];
        let offset = ID_OFFSET + 5 + if header & 1 != 0 { 4 } else { 0 };
        if header & 4 != 0 {
            *self.bytes.get_mut(offset)? = condition;
        } else {
            self.bytes.get(..offset)?;
            self.bytes.insert(offset, condition);
            self.bytes[ID_OFFSET + 4] |= 4;
        }
        Some(())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// A plain fluid item's sync packet can reproduce every represented field.
    /// Use the narrower ItemStats packet if the item has custom base fields.
    pub fn plain_fluid_sync_fields(&self) -> bool {
        self.layout().is_some_and(|layout| {
            layout.header & !(1 | 4 | 64) == 0
                && layout.bits & !(0x0400_0000 | IS_INITIALISED | 128 | WET_COOLDOWN) == 0
                && layout.wet_cooldown.unwrap_or_default() == 0.0
                && layout.tail == self.bytes.len()
        })
    }

    /// Plain magazines can receive an in-place SyncItemFields update without dropping metadata.
    pub(crate) fn magazine_sync_favorite(&self) -> Option<bool> {
        let layout = self.layout()?;
        let supported =
            IS_INITIALISED | CURRENT_AMMO_COUNT | ATTACHMENT_BITS | FAVORITE | WET_COOLDOWN | 1 | 8 | 64 | 128;
        (layout.header & !(1 | 4 | 64) == 0
            && layout.bits & !supported == 0
            && layout.wet_cooldown.unwrap_or_default() == 0.0
            && layout.tail == self.bytes.len())
        .then_some(layout.bits & FAVORITE != 0)
    }

    pub fn favorite(&self) -> bool {
        self.layout()
            .is_some_and(|layout| layout.bits & FAVORITE != 0)
    }

    /// The per-item remote pairing value; stock uses -1 when unpaired.
    pub fn remote_control_id(&self) -> Option<i32> {
        Some(self.layout()?.remote_control_id)
    }

    /// Change pairing while preserving the saved range and all other item data.
    pub fn with_remote_control_id(&self, id: i32) -> Option<Self> {
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        if layout.bits & 1024 != 0 {
            bytes[layout.remote_at..layout.remote_at + 4].copy_from_slice(&id.to_be_bytes());
        } else if let Some(at) = layout.bits_at {
            let mut fields = id.to_be_bytes().to_vec();
            fields.extend(0i32.to_be_bytes());
            bytes.splice(layout.remote_at..layout.remote_at, fields);
            bytes[at..at + 4].copy_from_slice(&(layout.bits | 1024).to_be_bytes());
        } else {
            let mut fields = 1024u32.to_be_bytes().to_vec();
            fields.extend(id.to_be_bytes());
            fields.extend(0i32.to_be_bytes());
            bytes.splice(layout.max_capacity_at..layout.max_capacity_at, fields);
            bytes[ID_OFFSET + 4] |= 64;
        }
        Some(Self { bytes })
    }

    pub fn remote_range(&self) -> Option<i32> {
        let layout = self.layout()?;
        if layout.bits & 1024 == 0 { return Some(0); }
        Some(i32::from_be_bytes(self.bytes.get(layout.remote_at + 4..layout.remote_at + 8)?.try_into().ok()?))
    }

    pub fn with_remote_range(&self, range: i32) -> Option<Self> {
        let mut item = self.with_remote_control_id(self.remote_control_id()?)?;
        let at = item.layout()?.remote_at + 4;
        item.bytes[at..at + 4].copy_from_slice(&range.to_be_bytes());
        Some(item)
    }

    pub fn with_favorite(&self) -> Option<Self> {
        self.with_favorite_state(true)
    }

    pub fn activated(&self) -> bool {
        self.layout().is_some_and(|layout| layout.bits & 2 != 0)
    }

    pub fn with_activated_state(&self, activated: bool) -> Option<Self> {
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        let flags = if activated { layout.bits | 2 } else { layout.bits & !2 };
        let flags = flags.to_be_bytes();
        if let Some(at) = layout.bits_at {
            bytes[at..at + 4].copy_from_slice(&flags);
        } else if activated {
            bytes.splice(layout.max_capacity_at..layout.max_capacity_at, flags);
            bytes[ID_OFFSET + 4] |= 64;
        }
        Some(Self { bytes })
    }

    pub fn with_favorite_state(&self, favorite: bool) -> Option<Self> {
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        let flags = if favorite { layout.bits | FAVORITE } else { layout.bits & !FAVORITE };
        let flags = flags.to_be_bytes();
        if let Some(at) = layout.bits_at {
            bytes[at..at + 4].copy_from_slice(&flags);
        } else if favorite {
            bytes.splice(layout.max_capacity_at..layout.max_capacity_at, flags);
            bytes[ID_OFFSET + 4] |= 64;
        }
        Some(Self { bytes })
    }

    /// Stock SyncItemFields for a Clothing instance, including stain arrays and patches.
    pub fn clothing_field_sync(
        &self,
        player: i16,
        container: &crate::inventory::ContainerId,
        tail: &crate::classes::ClothingTail,
        max_condition: u8,
        script_weight: f32,
    ) -> Option<Vec<u8>> {
        self.item_field_sync(player, container, tail, max_condition, script_weight, 0, None, None, None)
    }

    /// SyncItemFields for an item with no class-specific fields, including its mod data.
    pub fn base_field_sync(
        &self,
        player: i16,
        container: &crate::inventory::ContainerId,
        max_condition: u8,
        script_weight: f32,
    ) -> Option<Vec<u8>> {
        self.item_field_sync(
            player, container, &Default::default(), max_condition, script_weight, 0, None, None, None,
        )
    }

    /// Stock SyncItemFields for a Food instance: its hunger change and actual weight fill the two
    /// slots every other class writes as zero.
    pub fn food_field_sync(
        &self,
        player: i16,
        container: &crate::inventory::ContainerId,
        max_condition: u8,
        script_weight: f32,
        hunger_change: f32,
        actual_weight: f32,
    ) -> Option<Vec<u8>> {
        self.item_field_sync(
            player, container, &Default::default(), max_condition, script_weight, 0, None,
            Some((hunger_change, actual_weight)), None,
        )
    }

    pub fn literature_field_sync(
        &self, player: i16, container: &crate::inventory::ContainerId,
        max_condition: u8, script_weight: f32,
    ) -> Option<Vec<u8>> {
        self.item_field_sync(
            player, container, &Default::default(), max_condition, script_weight, 0,
            None, None, Some(self.literature()?),
        )
    }

    pub fn weapon_field_sync(
        &self,
        player: i16,
        container: &crate::inventory::ContainerId,
        max_condition: u8,
        script_weight: f32,
        head_condition: i32,
        sharpness: Option<f32>,
    ) -> Option<Vec<u8>> {
        let tail = crate::classes::ClothingTail {
            blood_level: self.weapon().map(|weapon| weapon.blood_level),
            ..Default::default()
        };
        self.item_field_sync(player, container, &tail, max_condition, script_weight, head_condition, sharpness, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn item_field_sync(
        &self, player: i16, container: &crate::inventory::ContainerId,
        tail: &crate::classes::ClothingTail, max_condition: u8, script_weight: f32,
        head_condition: i32, sharpness: Option<f32>, food: Option<(f32, f32)>, book: Option<LiteratureTail>,
    ) -> Option<Vec<u8>> {
        let layout = self.layout()?;
        let uses = match food {
            Some((hunger, _)) if self.food()?.base_hunger.unwrap_or_default() != 0.0 => {
                // Food.getCurrentUses reports the remaining hunger in whole units.
                (hunger * 100.0).abs() as i32
            }
            _ => layout.uses.unwrap_or(1),
        };
        let mut out = player.to_be_bytes().to_vec();
        out.extend(container.encode());
        put_i32(&mut out, self.id());
        for field in [
            i32::from(self.condition().unwrap_or(max_condition)),
            head_condition,
            layout.remote_control_id,
            uses,
            layout.current_ammo_count,
            i32::from(layout.repaired),
        ] {
            put_i32(&mut out, field);
        }
        out.push(0); // tainted water
        for value in [tail.wetness, tail.dirtyness, tail.blood_level] {
            put_f32(&mut out, value.unwrap_or(0.0));
        }
        // InventoryItem.load restores explicit white from bit 2 since
        // world 252. A packed RGBA field also implies custom colour on 251.
        if book.is_some() {
            // SyncItemFieldsPacket does not copy cover colors into its clothing fields.
            out.extend([0, 255, 0, 0, 0]);
        } else {
            out.push(u8::from(layout.header & 2 != 0 || layout.color.is_some()));
            let [red, green, blue, alpha] = layout
                .color
                .unwrap_or([127; 4])
                .map(|byte| byte.wrapping_add(128));
            out.extend([alpha, blue, green, red]); // ABGR
        }
        let (hunger, actual_weight) = food.unwrap_or_default();
        put_f32(&mut out, hunger);
        put_f32(&mut out, actual_weight);
        put_f32(&mut out, layout.weight.unwrap_or(script_weight));
        put_i32(&mut out, book.as_ref().map_or(0, |b| b.already_read_pages));
        let custom_name = (layout.bits & 64 != 0)
            .then(|| self.item_stats_fields()?.name)
            .flatten();
        out.push(u8::from(custom_name.is_some()));
        if let Some(custom_name) = custom_name {
            put_utf(&mut out, &custom_name);
        }
        if let Some(book) = book {
            // Literature.getCustomPages lazily creates page 1. The packet
            // reader uses a signed byte count and signed short UTF lengths.
            out.push(i8::try_from(book.custom_pages.len().max(1)).ok()? as u8);
            if book.custom_pages.is_empty() {
                put_utf(&mut out, "");
            }
            for page in book.custom_pages {
                i16::try_from(page.len()).ok()?;
                put_utf(&mut out, &page);
            }
        } else {
            out.push(0);
        }
        put_i32(&mut out, layout.attachment.slot);
        put_utf(&mut out, &layout.attachment.slot_type);
        put_utf(&mut out, &layout.attachment.model);
        let fluid = crate::fluid::FluidContainer::from_item(self);
        out.push(u8::from(fluid.is_some()));
        if let Some(fluid) = fluid {
            out.extend(fluid.encode());
        }
        if let Some(sharpness) = sharpness {
            put_f32(&mut out, sharpness);
        }
        let mod_data = self.mod_data();
        out.push(u8::from(mod_data.is_some()));
        if let Some(mod_data) = mod_data {
            mod_data.write(&mut out);
        }
        out.push(u8::from(layout.bits & FAVORITE != 0));
        let visual = self.visual();
        out.push(u8::from(visual.is_some()));
        if let Some(visual) = visual {
            for part in 0..18 {
                let byte = |array: usize| visual.arrays[array].get(part).copied().unwrap_or(0);
                let flags = u8::from(byte(3) != 0)
                    | (u8::from(byte(4) != 0) << 1)
                    | (u8::from(byte(5) != 0) << 2)
                    | (u8::from(byte(2) != 0) << 3)
                    | (u8::from(byte(1) != 0) << 4)
                    | (u8::from(byte(0) != 0) << 5);
                out.push(flags);
                for mark in [byte(1), byte(0)] {
                    if mark != 0 {
                        put_f32(&mut out, f32::from(mark) / 255.0);
                    }
                }
            }
        }
        let patches = tail.patches.as_deref().unwrap_or_default();
        out.push(patches.len().try_into().ok()?);
        for (part, patch) in patches {
            out.extend([
                *part as u8,
                patch.tailor_level as u8,
                patch.fabric_type as u8,
                u8::from(patch.has_hole),
            ]);
        }
        out.push(0); // map data
        Some(out)
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Where the class-specific tail starts: the end of the base
    /// `InventoryItem.save` fields. `None` when a field this reader cannot size
    /// (an unknown entity block or a Lua table value with no specified
    /// layout) comes first.
    pub fn tail_offset(&self) -> Option<usize> {
        self.layout().map(|layout| layout.tail)
    }

    pub fn stash_map(&self) -> Option<String> {
        self.layout()?.stash_map
    }

    fn layout(&self) -> Option<Layout> {
        let mut layout = Layout::default();
        let mut cursor = Cursor {
            bytes: &self.bytes,
            at: ID_OFFSET + 4,
        };
        let header = cursor.u8()?;
        layout.header = header;
        layout.remote_control_id = -1;
        if header & 1 != 0 {
            layout.uses = Some(cursor.i32()?); // current uses
        }
        if header & 4 != 0 {
            cursor.skip(1)?; // condition
        }
        let visual_start = cursor.at;
        if header & 8 != 0 {
            cursor.item_visual()?;
            layout.visual = Some((visual_start, cursor.at));
        }
        if header & 16 != 0 {
            layout.color = Some(cursor.u32()?.to_be_bytes());
        }
        layout.capacity_at = cursor.at;
        if header & 32 != 0 {
            layout.item_capacity = Some(f32::from_bits(cursor.u32()?));
        }
        layout.max_capacity_at = cursor.at;
        if header & 64 != 0 {
            layout.bits_at = Some(cursor.at);
            let bits = cursor.u32()?;
            layout.bits = bits;
            // `bit` -> bytes that follow, in the order `InventoryItem.save` writes.
            if bits & 1 != 0 {
                // The mod-data table. `codec-spec.csv` has no row for it; it is
                // read first because every other payload follows in ascending
                // flag order and this is flag 1.
                let from = cursor.at;
                cursor.lua_table()?;
                layout.table = Some((from, cursor.at));
            }
            if bits & 4 != 0 {
                layout.repaired = i16::from_be_bytes([cursor.u8()?, cursor.u8()?]);
            }
            layout.name_at = cursor.at;
            if bits & 8 != 0 {
                let from = cursor.at.checked_add(2)?;
                cursor.utf()?;
                layout.name = Some((from, cursor.at));
            }
            if bits & 16 != 0 {
                let size = cursor.i32()?;
                let start = cursor.at;
                cursor.skip(usize::try_from(size).ok()?)?;
                layout.byte_data = Some((start, cursor.at));
            }
            layout.extra_items_at = cursor.at;
            if bits & 32 != 0 {
                let count = cursor.i32()?;
                let start = cursor.at;
                cursor.skip(usize::try_from(count).ok()?.checked_mul(2)?)?;
                layout.extra_items = Some((start, cursor.at));
            }
            if bits & 128 != 0 {
                layout.weight = Some(f32::from_bits(cursor.u32()?));
            }
            if bits & 256 != 0 {
                layout.key_id = Some(cursor.i32()?);
            }
            layout.remote_at = cursor.at;
            if bits & 1024 != 0 {
                layout.remote_control_id = cursor.i32()?;
                cursor.skip(4)?; // remote range
            }
            if bits & 2048 != 0 {
                layout.color_channels = Some([cursor.u8()?, cursor.u8()?, cursor.u8()?]);
            }
            if bits & 4096 != 0 {
                cursor.utf()?;
            }
            layout.wet_cooldown_at = cursor.at;
            if bits & WET_COOLDOWN != 0 {
                layout.wet_cooldown = Some(f32::from_bits(cursor.u32()?));
            }
            if bits & 32768 != 0 {
                layout.stash_map = Some(cursor.utf_value()?);
            }
            layout.ammo_at = cursor.at;
            if bits & CURRENT_AMMO_COUNT != 0 {
                layout.current_ammo_count = cursor.i32()?;
            }
            layout.attachment_at = cursor.at;
            if bits & ATTACHED_SLOT != 0 {
                layout.attachment.slot = cursor.i32()?;
            }
            if bits & ATTACHED_SLOT_TYPE != 0 {
                layout.attachment.slot_type = cursor.utf_value()?;
            }
            if bits & ATTACHED_TO_MODEL != 0 {
                layout.attachment.model = cursor.utf_value()?;
            }
            layout.max_capacity_at = cursor.at;
            if bits & MAX_CAPACITY != 0 {
                layout.max_capacity = Some(cursor.i32()?);
            }
            if bits & RECORDED_MEDIA != 0 {
                layout.recorded_media = Some(i16::from_be_bytes([cursor.u8()?, cursor.u8()?]));
            }
            if bits & 16_777_216 != 0 {
                cursor.skip(4)?;
            }
            // The entity block (flag 67108864) sits here, between the payloads of
            // the lower flags and of 134217728 and above: the ascending order of
            // every other payload. An inference; the spec gives the block and its
            // flag, not its position among the others.
            layout.entity_at = Some(cursor.at);
            if bits & 0x0400_0000 != 0 {
                let from = cursor.at;
                cursor.entity_block()?;
                layout.entity = Some((from, cursor.at));
            }
            layout.track_at = Some(cursor.at);
            if bits & 0x0800_0000 != 0 {
                // AnimalTracks.save: group, type, square, optional direction, timestamp and discovery.
                cursor.utf()?;
                cursor.utf()?;
                cursor.skip(8)?;
                match cursor.u8()? {
                    0 => (),
                    1 => cursor.skip(4)?,
                    _ => return None,
                }
                cursor.skip(9)?;
            }
            if bits & 0x1000_0000 != 0 {
                cursor.utf()?; // texture
            }
            layout.model_index_at = cursor.at;
            if bits & MODEL_INDEX != 0 {
                layout.model_index = Some(cursor.i32()?);
            }
            if bits & 0x4000_0000 != 0 {
                cursor.skip(12)?; // world rotation
            }
        }
        layout.tail = cursor.at;
        Some(layout)
    }

    /// Attach the exact AnimalTracks.save body used by the discovery packet.
    pub fn with_animal_track(&self, body: &[u8]) -> Option<Self> {
        const TRACK: u32 = 0x0800_0000;
        let layout = self.layout()?;
        if layout.bits & TRACK != 0 {
            return None;
        }
        let mut result = self.clone();
        let mut at = layout.track_at.unwrap_or(layout.tail);
        if let Some(bits) = layout.bits_at {
            result.bytes[bits..bits + 4].copy_from_slice(&(layout.bits | TRACK).to_be_bytes());
        } else {
            result.bytes[ID_OFFSET + 4] |= 64;
            result.bytes.splice(at..at, TRACK.to_be_bytes());
            at += 4;
        }
        result.bytes.splice(at..at, body.iter().copied());
        let end = result.tail_offset()?;
        (end == layout.tail + body.len() + if layout.bits_at.is_none() { 4 } else { 0 })
            .then_some(result)
    }

    pub fn model_index(&self) -> Option<i32> {
        self.layout()?.model_index
    }

    /// IsoWorldInventoryObject resets tilt on a normal drop, but only
    /// rolls a new heading if the item did not already have one.
    pub fn reset_drop_rotation(&mut self, random_heading: f32) -> Option<()> {
        let layout = self.layout()?;
        let heading = if layout.bits & 0x4000_0000 != 0 {
            f32::from_be_bytes(self.bytes[layout.tail - 4..layout.tail].try_into().ok()?)
        } else {
            -1.0
        };
        let z = if heading < 0.0 { random_heading } else { heading };
        self.set_world_rotation([0.0, 0.0, z])
    }

    /// InventoryItem saves XYZ together as the last optional base field.
    /// Placing an existing item changes only its Z rotation.
    pub fn set_world_z_rotation(&mut self, angle: f32) -> Option<()> {
        const ROTATION: u32 = 0x4000_0000;
        if !angle.is_finite() {
            return None;
        }
        let layout = self.layout()?;
        if layout.bits & ROTATION != 0 {
            self.bytes[layout.tail - 4..layout.tail].copy_from_slice(&angle.to_be_bytes());
            return Some(());
        }
        if let Some(at) = layout.bits_at {
            self.bytes[at..at + 4].copy_from_slice(&(layout.bits | ROTATION).to_be_bytes());
        } else {
            self.bytes[ID_OFFSET + 4] |= 64;
        }
        let mut field = Vec::new();
        if layout.bits_at.is_none() {
            field.extend(ROTATION.to_be_bytes());
        }
        field.extend([0; 8]);
        field.extend(angle.to_be_bytes());
        self.bytes.splice(layout.tail..layout.tail, field);
        Some(())
    }

    /// IsoWorldInventoryObject.swapItem retains the old scale and all rotations.
    pub fn copy_ground_transform(&mut self, old: &Self) -> Option<()> {
        let source = old.layout()?;
        if source.bits & 0x4000_0000 != 0 {
            let angle = |n: usize| {
                let at = source.tail - n;
                Some(f32::from_be_bytes(old.bytes[at..at + 4].try_into().ok()?))
            };
            self.set_world_rotation([angle(12)?, angle(8)?, angle(4)?])?;
        }
        const SCALE: u32 = 16_777_216;
        if source.bits & SCALE != 0 {
            let end = source.entity_at?;
            let scale = &old.bytes[end - 4..end];
            let dest = self.layout()?;
            if let Some(bits) = dest.bits_at {
                self.bytes[bits..bits + 4].copy_from_slice(&(dest.bits | SCALE).to_be_bytes());
                let at = dest.entity_at?;
                let start = if dest.bits & SCALE != 0 { at - 4 } else { at };
                self.bytes.splice(start..at, scale.iter().copied());
            } else {
                self.bytes[ID_OFFSET + 4] |= 0x40;
                self.bytes.splice(dest.tail..dest.tail, SCALE.to_be_bytes().into_iter().chain(scale.iter().copied()));
            }
        }
        Some(())
    }

    /// Set all three axes for an authored world display, in InventoryItem wire order.
    pub fn set_world_rotation(&mut self, [x, y, z]: [f32; 3]) -> Option<()> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.set_world_z_rotation(z)?;
        let end = self.layout()?.tail;
        self.bytes[end - 12..end - 8].copy_from_slice(&x.to_be_bytes());
        self.bytes[end - 8..end - 4].copy_from_slice(&y.to_be_bytes());
        Some(())
    }

    pub fn set_model_index(&mut self, index: Option<i32>) -> Option<()> {
        let layout = self.layout()?;
        let index = index.filter(|&index| index >= 0);
        if let Some(bits_at) = layout.bits_at {
            let end = layout.model_index_at + if layout.model_index.is_some() { 4 } else { 0 };
            self.bytes.splice(
                layout.model_index_at..end,
                index.into_iter().flat_map(i32::to_be_bytes),
            );
            let bits = if index.is_some() {
                layout.bits | MODEL_INDEX
            } else {
                layout.bits & !MODEL_INDEX
            };
            self.bytes[bits_at..bits_at + 4].copy_from_slice(&bits.to_be_bytes());
        } else if let Some(index) = index {
            self.bytes.splice(
                layout.tail..layout.tail,
                MODEL_INDEX.to_be_bytes().into_iter().chain(index.to_be_bytes()),
            );
            self.bytes[ID_OFFSET + 4] |= 64;
        }
        Some(())
    }

    /// The `ItemVisual` of a clothing-like item, if it has one.
    pub fn visual(&self) -> Option<crate::classes::ItemVisual> {
        let (from, to) = self.layout()?.visual?;
        let mut reader = crate::Reader::new(&self.bytes[from..to]);
        crate::classes::ItemVisual::read(&mut reader).ok()
    }

    /// Set the visual on a newly built item while retaining the rest of its base and class fields.
    pub fn set_visual(&mut self, visual: &crate::classes::ItemVisual) -> Option<()> {
        let layout = self.layout()?;
        let header_at = ID_OFFSET + 4;
        let at = header_at
            + 1
            + 4 * usize::from(layout.header & 1 != 0)
            + usize::from(layout.header & 4 != 0);
        let (from, to) = layout.visual.unwrap_or((at, at));
        let mut bytes = Vec::new();
        visual.write(&mut bytes);
        self.bytes.splice(from..to, bytes);
        self.bytes[header_at] |= 8;
        Some(())
    }

    pub fn byte_data(&self) -> Option<&[u8]> {
        let (start, end) = self.layout()?.byte_data?;
        self.bytes.get(start..end)
    }

    /// Stored corpses from the previous build retain their original WVER.
    /// The 252 and 253 additions do not move any fields in a saved body.
    pub fn stored_corpse_data(&self) -> Option<&[u8]> {
        let data = self.byte_data()?.strip_prefix(b"WVER")?;
        let version = i32::from_be_bytes(data.get(..4)?.try_into().ok()?);
        (251..=crate::WORLD_VERSION).contains(&version).then(|| &data[4..])
    }

    pub fn with_byte_data(&self, data: &[u8]) -> Option<Self> {
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        let mut encoded = i32::try_from(data.len()).ok()?.to_be_bytes().to_vec();
        encoded.extend_from_slice(data);
        if let Some(bits_at) = layout.bits_at {
            let start = layout.byte_data.map_or(layout.extra_items_at, |(start, _)| start - 4);
            bytes.splice(start..layout.extra_items_at, encoded);
            bytes[bits_at..bits_at + 4].copy_from_slice(&(layout.bits | 16).to_be_bytes());
        } else {
            let mut field = 16u32.to_be_bytes().to_vec();
            field.extend(encoded);
            bytes.splice(layout.tail..layout.tail, field);
            bytes[ID_OFFSET + 4] |= 0x40;
        }
        Some(Self { bytes })
    }

    /// The mod-data table (`InventoryItem.table`), if the item has one.
    pub fn mod_data(&self) -> Option<crate::classes::LuaTable> {
        let (from, to) = self.layout()?.table?;
        let mut reader = crate::Reader::new(&self.bytes[from..to]);
        crate::classes::LuaTable::read(&mut reader, 0).ok()
    }

    /// The components of the item entity block, each with its type id and its body
    /// **as bytes**: no component type is interpreted, so an unknown type
    /// round-trips intact. `None` if the item has no entity block (or its base
    /// fields cannot be sized); `Some` of an empty list if the block is present
    /// with no components.
    pub fn components(&self) -> Option<Vec<Component>> {
        let (from, to) = self.layout()?.entity?;
        let mut reader = crate::Reader::new(&self.bytes[from..to]);
        let count = reader.u8().ok()?;
        let mut out = Vec::new();
        for _ in 0..count {
            let length = usize::try_from(reader.i32().ok()?).ok()?;
            let mut block = crate::Reader::new(reader.take(length).ok()?);
            let type_id = block.i16().ok()?;
            out.push(Component {
                type_id,
                body: block.rest().to_vec(),
            });
        }
        Some(out)
    }

    /// The same item with exactly these components (none removes the block and
    /// clears the flag). Each is written as `i32 blockLength` (type id + body),
    /// `i16 type id`, body.
    pub fn with_components(&self, components: &[Component]) -> Option<Self> {
        let layout = self.layout()?;
        let mut block = Vec::new();
        if !components.is_empty() {
            block.push(u8::try_from(components.len()).ok()?);
            for component in components {
                put_i32(&mut block, (2 + component.body.len()) as i32);
                put_i16(&mut block, component.type_id);
                block.extend_from_slice(&component.body);
            }
        }
        let mut bytes = Vec::with_capacity(self.bytes.len() + block.len() + 4);
        match (layout.bits_at, layout.entity_at) {
            (Some(bits_at), Some(at)) => {
                let (cut_from, cut_to) = layout.entity.unwrap_or((at, at));
                let mut bits = layout.bits & !0x0400_0000;
                if !components.is_empty() {
                    bits |= 0x0400_0000;
                }
                bytes.extend_from_slice(&self.bytes[..bits_at]);
                bytes.extend_from_slice(&bits.to_be_bytes());
                bytes.extend_from_slice(&self.bytes[bits_at + 4..cut_from]);
                bytes.extend_from_slice(&block);
                bytes.extend_from_slice(&self.bytes[cut_to..]);
            }
            _ => {
                if components.is_empty() {
                    return Some(self.clone());
                }
                bytes.extend_from_slice(&self.bytes[..layout.tail]);
                bytes[ID_OFFSET + 4] |= 0x40;
                bytes.extend_from_slice(&0x0400_0000u32.to_be_bytes());
                bytes.extend_from_slice(&block);
                bytes.extend_from_slice(&self.bytes[layout.tail..]);
            }
        }
        Some(Self { bytes })
    }

    /// The same item with `table` as its mod data (replacing any it had). The
    /// table is written first among the `bits` payloads, which is an inference
    /// from the ascending order of every other one.
    pub fn with_mod_data(&self, table: &crate::classes::LuaTable) -> Option<Self> {
        let layout = self.layout()?;
        let mut encoded = Vec::new();
        table.write(&mut encoded);
        let mut bytes = Vec::with_capacity(self.bytes.len() + encoded.len() + 4);
        match layout.bits_at {
            Some(bits_at) => {
                bytes.extend_from_slice(&self.bytes[..bits_at]);
                bytes.extend_from_slice(&(layout.bits | 1).to_be_bytes());
                bytes.extend_from_slice(&encoded);
                let rest = match layout.table {
                    Some((_, to)) => to,
                    None => bits_at + 4,
                };
                bytes.extend_from_slice(&self.bytes[rest..]);
            }
            None => {
                bytes.extend_from_slice(&self.bytes[..layout.tail]);
                bytes[ID_OFFSET + 4] |= 0x40;
                bytes.extend_from_slice(&1u32.to_be_bytes());
                bytes.extend_from_slice(&encoded);
                bytes.extend_from_slice(&self.bytes[layout.tail..]);
            }
        }
        Some(Self { bytes })
    }

    /// Stock InventoryItem wet cooldown (base flag 8192).
    pub fn with_wet_cooldown(&self, cooldown: f32) -> Option<Self> {
        let layout = self.layout()?;
        let mut bytes = self.bytes.clone();
        if let Some(bits_at) = layout.bits_at {
            bytes[bits_at..bits_at + 4].copy_from_slice(&(layout.bits | WET_COOLDOWN).to_be_bytes());
            let at = layout.wet_cooldown_at;
            let end = at + if layout.wet_cooldown.is_some() { 4 } else { 0 };
            bytes.splice(at..end, cooldown.to_be_bytes());
        } else {
            bytes[ID_OFFSET + 4] |= 0x40;
            let mut field = WET_COOLDOWN.to_be_bytes().to_vec();
            field.extend(cooldown.to_be_bytes());
            bytes.splice(layout.tail..layout.tail, field);
        }
        Some(Self { bytes })
    }

    /// Remove the mod data table while preserving other saved item fields.
    pub fn without_mod_data(&self) -> Option<Self> {
        let layout = self.layout()?;
        let (Some(bits_at), Some((_, table_end))) = (layout.bits_at, layout.table) else {
            return Some(self.clone());
        };
        let mut bytes = self.bytes[..bits_at].to_vec();
        let bits = layout.bits & !1;
        if bits == 0 {
            bytes[ID_OFFSET + 4] &= !0x40;
        } else {
            bytes.extend_from_slice(&bits.to_be_bytes());
        }
        bytes.extend_from_slice(&self.bytes[table_end..]);
        Some(Self { bytes })
    }

    fn tail_reader(&self) -> Option<crate::Reader<'_>> {
        let at = self.tail_offset()?;
        Some(crate::Reader::new(&self.bytes[at..]))
    }

    /// The `Clothing.save` tail, if the base fields can be sized and a clothing
    /// tail follows them exactly.
    pub fn set_clothing_tail(&mut self, tail: &crate::classes::ClothingTail) -> Option<()> {
        let offset = self.tail_offset()?;
        let alarm = self.alarm_clothing().map(|tail| tail.alarm);
        self.bytes.truncate(offset);
        tail.write(&mut self.bytes);
        if let Some(alarm) = alarm {
            alarm.write(&mut self.bytes);
        }
        Some(())
    }

    pub fn clothing(&self) -> Option<crate::classes::ClothingTail> {
        let mut reader = self.tail_reader()?;
        let tail = crate::classes::ClothingTail::read(&mut reader).ok()?;
        reader.finish().ok()?;
        Some(tail)
    }

    /// The `Food.save` tail, if the base fields can be sized and a food tail
    /// follows them exactly.
    pub fn food(&self) -> Option<crate::classes::FoodTail> {
        let mut reader = self.tail_reader()?;
        let tail = crate::classes::FoodTail::read(&mut reader).ok()?;
        reader.finish().ok()?;
        Some(tail)
    }

    pub fn with_food(&self, food: &crate::classes::FoodTail) -> Option<Self> {
        self.food()?;
        let mut bytes = self.as_bytes().get(..self.tail_offset()?)?.to_vec();
        food.write(&mut bytes);
        Some(Self { bytes })
    }

    /// The contents of a bag (`InventoryContainer.save`): its own container id,
    /// its weight reduction and the nested `ItemContainer.save`. `None` if the
    /// item's base fields cannot be sized or the tail is not a bag's.
    pub fn bag(&self) -> Option<BagTail> {
        let tail = self.tail_offset()?;
        let mut reader = crate::Reader::new(&self.bytes[tail..]);
        let container_id = reader.i32().ok()?;
        let weight_reduction = reader.i32().ok()?;
        let contents = ItemContainerData::read(&mut reader).ok()?;
        reader.finish().ok()?;
        Some(BagTail {
            container_id,
            weight_reduction,
            contents,
        })
    }

    /// Replace a bag's tail with `tail`, keeping the base fields.
    pub fn with_bag(&self, tail: &BagTail) -> Option<Self> {
        let at = self.tail_offset()?;
        let mut bytes = self.bytes[..at].to_vec();
        put_i32(&mut bytes, tail.container_id);
        put_i32(&mut bytes, tail.weight_reduction);
        tail.contents.write(&mut bytes);
        Some(Self { bytes })
    }

    /// Two items are identical for `CompressIdenticalItems` when their bytes match
    /// with the id zeroed. A bag that holds anything is never identical to
    /// another (the reference checks the same).
    fn identical_to(&self, other: &Self) -> bool {
        if self.bytes.len() != other.bytes.len() {
            return false;
        }
        let mut a = self.bytes.clone();
        let mut b = other.bytes.clone();
        a[ID_OFFSET..ID_OFFSET + 4].fill(0);
        b[ID_OFFSET..ID_OFFSET + 4].fill(0);
        a == b
    }
}

/// `Literature.save`: a `u16` flag word, then what the flags name. `-1` pages
/// means the script gave none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiteratureTail {
    pub number_of_pages: i32,
    pub already_read_pages: i32,
    pub can_be_write: bool,
    pub custom_pages: Vec<String>,
    pub locked_by: Option<String>,
    pub learned_recipes: Vec<String>,
}

impl LiteratureTail {
    /// The tail of a new item: `NumberOfPages` and `CanBeWrite` from its script.
    pub fn new(number_of_pages: i32, can_be_write: bool) -> Self {
        Self {
            number_of_pages,
            already_read_pages: 0,
            can_be_write,
            custom_pages: Vec::new(),
            locked_by: None,
            learned_recipes: Vec::new(),
        }
    }

    /// The page counts share one width, which the flag word states (flag 2: a
    /// short, flag 4: an int, neither: a signed byte; `codec-spec.csv`
    /// `Literature.save` rows 46-51). Any width that holds both numbers decodes, so
    /// this uses the smallest.
    pub fn write(&self, out: &mut Vec<u8>) {
        let widest = self.number_of_pages.max(self.already_read_pages);
        let narrowest = self.number_of_pages.min(self.already_read_pages);
        let page_type = if narrowest < i32::from(i16::MIN) || widest > i32::from(i16::MAX) {
            2
        } else if narrowest < i32::from(i8::MIN) || widest > i32::from(i8::MAX) {
            1
        } else {
            0
        };
        let mut flags: u16 = 0;
        let mut body = Vec::new();
        let put_count = |body: &mut Vec<u8>, value: i32| match page_type {
            1 => put_i16(body, value as i16),
            2 => put_i32(body, value),
            _ => body.push(value as u8),
        };
        if self.number_of_pages != -1 {
            flags |= 1;
            match page_type {
                1 => flags |= 2,
                2 => flags |= 4,
                _ => {}
            }
            put_count(&mut body, self.number_of_pages);
        }
        if self.already_read_pages != 0 {
            flags |= 8;
            put_count(&mut body, self.already_read_pages);
        }
        if self.can_be_write {
            flags |= 16;
        }
        if !self.custom_pages.is_empty() {
            flags |= 32;
            put_i32(&mut body, self.custom_pages.len() as i32);
            for page in &self.custom_pages {
                put_utf(&mut body, page);
            }
        }
        if let Some(locked_by) = &self.locked_by {
            flags |= 64;
            put_utf(&mut body, locked_by);
        }
        if !self.learned_recipes.is_empty() {
            flags |= 128;
            put_i16(&mut body, self.learned_recipes.len() as i16);
            for recipe in &self.learned_recipes {
                put_utf(&mut body, recipe);
            }
        }
        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(&body);
    }

    /// `Literature.load` for world version 226 and later.
    pub(crate) fn read(reader: &mut crate::Reader<'_>) -> Result<Self, DecodeError> {
        let flags = reader.i16()? as u16;
        let mut tail = Self::new(-1, false);
        if flags == 0 {
            return Ok(tail);
        }
        let mut page_type = 0;
        let get_count =
            |reader: &mut crate::Reader<'_>, page_type: i32| -> Result<i32, DecodeError> {
                Ok(match page_type {
                    1 => i32::from(reader.i16()?),
                    2 => reader.i32()?,
                    _ => i32::from(reader.u8()? as i8),
                })
            };
        if flags & 1 != 0 {
            if flags & 2 != 0 {
                page_type = 1;
            } else if flags & 4 != 0 {
                page_type = 2;
            }
            tail.number_of_pages = get_count(reader, page_type)?;
        }
        if flags & 8 != 0 {
            tail.already_read_pages = get_count(reader, page_type)?;
        }
        tail.can_be_write = flags & 16 != 0;
        if flags & 32 != 0 {
            let size = reader.i32()?;
            if size < 0 || size as usize > reader.remaining() / 2 {
                return Err(DecodeError::BadItem("custom page count"));
            }
            for _ in 0..size {
                tail.custom_pages.push(reader.utf()?);
            }
        }
        if flags & 64 != 0 {
            tail.locked_by = Some(reader.utf()?);
        }
        if flags & 128 != 0 {
            let count = reader.i16()?;
            for _ in 0..count.max(0) {
                tail.learned_recipes.push(reader.utf()?);
            }
        }
        Ok(tail)
    }
}

/// Where the parts of an item's base fields are.
#[derive(Debug, Default)]
struct Layout {
    stash_map: Option<String>,
    header: u8,
    visual: Option<(usize, usize)>,
    track_at: Option<usize>,
    bits_at: Option<usize>,
    bits: u32,
    byte_data: Option<(usize, usize)>,
    table: Option<(usize, usize)>,
    name: Option<(usize, usize)>,
    name_at: usize,
    extra_items: Option<(usize, usize)>,
    extra_items_at: usize,
    wet_cooldown: Option<f32>,
    wet_cooldown_at: usize,
    /// Where the entity block is, if the item has one.
    entity: Option<(usize, usize)>,
    /// Where an entity block belongs (after the payloads of the lower flags).
    entity_at: Option<usize>,
    uses: Option<i32>,
    color: Option<[u8; 4]>,
    color_channels: Option<[u8; 3]>,
    repaired: i16,
    remote_control_id: i32,
    remote_at: usize,
    capacity_at: usize,
    item_capacity: Option<f32>,
    ammo_at: usize,
    current_ammo_count: i32,
    attachment_at: usize,
    attachment: ItemAttachment,
    recorded_media: Option<i16>,
    max_capacity_at: usize,
    max_capacity: Option<i32>,
    weight: Option<f32>,
    key_id: Option<i32>,
    model_index_at: usize,
    model_index: Option<i32>,
    tail: usize,
}

/// Saved InventoryItem fields needed for the Food form of ItemStats.
pub struct ItemStatsFields {
    pub name: Option<String>,
    pub custom_name: bool,
    pub extra_items: Vec<i16>,
    pub wet_cooldown: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemAttachment {
    /// One-based index in the owner's currently available hotbar, or -1.
    pub slot: i32,
    pub slot_type: String,
    pub model: String,
}

impl Default for ItemAttachment {
    fn default() -> Self {
        Self {
            slot: -1,
            slot_type: String::new(),
            model: String::new(),
        }
    }
}

/// The base fields a new item sets that are not at their defaults and carry a
/// payload (`InventoryItem.save` rows 5, 20 and 21).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BaseFields {
    /// `currentUses`: written (header flag 1) only when it is not 1.
    pub uses: Option<i32>,
    /// `itemCapacity` (header flag 32): written only when it is not `-1`.
    pub item_capacity: Option<f32>,
    /// `maxCapacity` (`bits` flag `0x00200000`): an unscaled script capacity.
    pub max_capacity: Option<i32>,
    /// A custom weight (`bits` flag 128): `isCustomWeight() ? actualWeight : -1`.
    pub weight: Option<f32>,
    /// `keyId` (`bits` flag 256): written only when it is not `-1`.
    pub key_id: Option<i32>,
}

/// One component of an item entity: its type id (`ComponentType.GetID()`) and its
/// body, uninterpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub type_id: i16,
    pub body: Vec<u8>,
}

/// What follows a bag's base fields in its saved bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BagTail {
    /// `ItemContainer.id` of the bag's inner container: another random id.
    pub container_id: i32,
    pub weight_reduction: i32,
    pub contents: ItemContainerData,
}

/// `ItemContainer.save`: a container's type, flags, capacity and items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemContainerData {
    /// `counter`, `crate`, `none` (a player's inventory), `floor`, ...
    pub kind: String,
    pub explored: bool,
    pub items: Vec<ItemRecord>,
    pub has_been_looted: bool,
    pub capacity: i32,
}

impl ItemContainerData {
    pub fn new(kind: &str, capacity: i32) -> Self {
        Self {
            kind: kind.to_owned(),
            explored: false,
            items: Vec::new(),
            has_been_looted: false,
            capacity,
        }
    }

    /// `ItemContainer.save`, with `CompressIdenticalItems` for the item list.
    pub fn write(&self, out: &mut Vec<u8>) {
        put_utf(out, &self.kind);
        out.push(u8::from(self.explored));
        write_items(out, &self.items);
        out.push(u8::from(self.has_been_looted));
        put_i32(out, self.capacity);
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write(&mut out);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = crate::Reader::new(bytes);
        let container = Self::read(&mut reader)?;
        reader.finish()?;
        Ok(container)
    }

    pub(crate) fn read(reader: &mut crate::Reader<'_>) -> Result<Self, DecodeError> {
        let kind = reader.utf()?;
        let explored = reader.bool()?;
        let items = read_items(reader)?;
        let has_been_looted = reader.bool()?;
        let capacity = reader.i32()?;
        Ok(Self {
            kind,
            explored,
            items,
            has_been_looted,
            capacity,
        })
    }
}

/// `CompressIdenticalItems.save`. Items are grouped by full type in first-seen
/// order, as the reference does; the registry id stands in for the type because
/// the two are one to one. Within a type, a run of identical neighbours is one
/// entry with a count and the extra ids listed after it.
pub fn write_items(out: &mut Vec<u8>, items: &[ItemRecord]) {
    let entries = group_runs(items);
    put_i16(out, entries.len() as i16);
    for run in entries {
        put_i32(out, run.len() as i32);
        put_i32(out, run[0].bytes.len() as i32);
        out.extend_from_slice(&run[0].bytes);
        if run.len() > 1 {
            for item in &run[1..] {
                put_i32(out, item.id());
            }
        }
    }
}

/// The order a client reads a saved container's items in, which is what a worn-item
/// index counts in: the items of [`write_items`]'s runs, one after the other.
pub fn saved_order(items: &[ItemRecord]) -> Vec<&ItemRecord> {
    group_runs(items).into_iter().flatten().collect()
}

fn group_runs(items: &[ItemRecord]) -> Vec<Vec<&ItemRecord>> {
    let mut types: Vec<i16> = Vec::new();
    for item in items {
        if !types.contains(&item.registry_id()) {
            types.push(item.registry_id());
        }
    }
    let mut entries: Vec<Vec<&ItemRecord>> = Vec::new();
    for registry_id in types {
        let of_type: Vec<&ItemRecord> = items
            .iter()
            .filter(|item| item.registry_id() == registry_id)
            .collect();
        let mut index = 0;
        while index < of_type.len() {
            let mut run = vec![of_type[index]];
            // A bag with contents is never merged: it is not identical to
            // anything, itself included, once its contents differ in the id list.
            let mergeable = of_type[index]
                .bag()
                .is_none_or(|bag| bag.contents.items.is_empty());
            while mergeable
                && index + run.len() < of_type.len()
                && run[0].identical_to(of_type[index + run.len()])
                && of_type[index + run.len()]
                    .bag()
                    .is_none_or(|bag| bag.contents.items.is_empty())
            {
                run.push(of_type[index + run.len()]);
            }
            index += run.len();
            entries.push(run);
        }
    }
    entries
}

/// `CompressIdenticalItems.load`: the copies of a repeated item are the first
/// one with their own id.
pub(crate) fn read_items(reader: &mut crate::Reader<'_>) -> Result<Vec<ItemRecord>, DecodeError> {
    let entries = reader.i16()?;
    if entries < 0 {
        return Err(DecodeError::BadItem("negative entry count"));
    }
    let mut items = Vec::new();
    for _ in 0..entries {
        let identical = reader.i32()?;
        if identical < 1 || (identical as usize - 1) > reader.remaining() / 4 {
            return Err(DecodeError::BadItem("identical item count"));
        }
        let length = reader.i32()?;
        let length = usize::try_from(length).map_err(|_| DecodeError::BadItem("item length"))?;
        let first = ItemRecord::from_bytes(reader.take(length)?.to_vec())?;
        let mut copies = vec![first.clone()];
        for _ in 1..identical {
            let mut copy = first.clone();
            copy.set_id(reader.i32()?);
            copies.push(copy);
        }
        items.extend(copies);
    }
    Ok(items)
}

/// A bounds-checked cursor for sizing the base fields.
struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn skip(&mut self, count: usize) -> Option<()> {
        let end = self.at.checked_add(count)?;
        (end <= self.bytes.len()).then(|| self.at = end)
    }

    fn u8(&mut self) -> Option<u8> {
        let byte = *self.bytes.get(self.at)?;
        self.at += 1;
        Some(byte)
    }

    fn u32(&mut self) -> Option<u32> {
        let slice = self.bytes.get(self.at..self.at.checked_add(4)?)?;
        self.at += 4;
        Some(u32::from_be_bytes(slice.try_into().ok()?))
    }

    fn i32(&mut self) -> Option<i32> {
        self.u32().map(|value| value as i32)
    }

    fn utf(&mut self) -> Option<()> {
        let slice = self.bytes.get(self.at..self.at.checked_add(2)?)?;
        let length = i16::from_be_bytes(slice.try_into().ok()?);
        self.at += 2;
        self.skip(usize::try_from(length).ok()?)
    }

    fn utf_value(&mut self) -> Option<String> {
        let start = self.at;
        self.utf()?;
        std::str::from_utf8(self.bytes.get(start + 2..self.at)?)
            .ok()
            .map(str::to_owned)
    }

    /// `GameEntity.saveEntity` (`M4-PERSISTENCE.md` 6c): `u8 count`, then per
    /// component `i32 blockLength`, `i16 componentTypeId`, the component body. The
    /// length covers the type id and the body, so a component this reader knows
    /// nothing about is **stepped over by its length**, as the reference does.
    fn entity_block(&mut self) -> Option<()> {
        let count = self.u8()?;
        for _ in 0..count {
            let length = usize::try_from(self.i32()?).ok()?;
            if length < 2 {
                return None;
            }
            self.skip(length)?;
        }
        Some(())
    }

    /// A mod-data table: `i32 count` and entries (`classes::LuaTable`).
    fn lua_table(&mut self) -> Option<()> {
        let mut reader = crate::Reader::new(self.bytes.get(self.at..)?);
        crate::classes::LuaTable::read(&mut reader, 0).ok()?;
        self.at += reader.consumed();
        Some(())
    }

    /// `ItemVisual.save`: a flag byte, three strings, optional tint, texture,
    /// hue and decal, then six counted byte arrays.
    fn item_visual(&mut self) -> Option<()> {
        let flags = self.u8()?;
        self.utf()?;
        self.utf()?;
        self.utf()?;
        if flags & 1 != 0 {
            self.skip(3)?;
        }
        if flags & 2 != 0 {
            self.skip(1)?;
        }
        if flags & 4 != 0 {
            self.skip(1)?;
        }
        if flags & 8 != 0 {
            self.skip(4)?;
        }
        if flags & 16 != 0 {
            self.utf()?;
        }
        for _ in 0..6 {
            let count = self.u8()?;
            self.skip(usize::from(count))?;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dry_timer_keeps_plain_item_sync_and_custom_timers_stay_protected() {
        let item = ItemRecord::fresh(5, 12);
        for dry in [&item, &item.with_wet_cooldown(0.).unwrap()] {
            assert!(dry.plain_fluid_sync_fields());
            assert_eq!(dry.magazine_sync_favorite(), Some(false));
            let wet = dry.with_wet_cooldown(8000.).unwrap();
            assert!(!wet.plain_fluid_sync_fields());
            assert_eq!(wet.magazine_sync_favorite(), None);
        }
    }

    #[test]
    fn ground_swap_copies_scale_and_rotation_without_copying_the_wet_timer() {
        let mut wet = ItemRecord::plain(5, 12).with_wet_cooldown(100.0).unwrap();
        let layout = wet.layout().unwrap();
        let bits = layout.bits_at.unwrap();
        wet.bytes[bits..bits + 4].copy_from_slice(&(layout.bits | 16_777_216).to_be_bytes());
        let at = layout.entity_at.unwrap();
        wet.bytes.splice(at..at, 1.25_f32.to_be_bytes());
        wet.set_world_rotation([10.0, 20.0, 30.0]).unwrap();
        let mut dry = ItemRecord::plain(6, 12);
        dry.copy_ground_transform(&wet).unwrap();
        let saved = dry.clone();
        dry.copy_ground_transform(&wet).unwrap();
        assert_eq!(dry, saved);
        let end = dry.layout().unwrap().tail;
        let source = wet.layout().unwrap().tail;
        assert_eq!(dry.bytes[end - 16..end], wet.bytes[source - 16..source]);
        assert_eq!(dry.item_stats_fields().unwrap().wet_cooldown, None);
    }

    #[test]
    fn ordinary_drop_rotation_resets_tilt_and_only_rolls_an_unset_heading() {
        let mut item = ItemRecord::plain(5, 12).with_custom_weight(2.0).unwrap();
        item.reset_drop_rotation(78.0).unwrap();
        let end = item.layout().unwrap().tail;
        assert_eq!(item.bytes[end-12..end-4], [0; 8]);
        assert_eq!(item.bytes[end-4..end], 78f32.to_be_bytes());
        item.set_world_rotation([30.0, 60.0, 0.0]).unwrap();
        item.reset_drop_rotation(11.0).unwrap();
        assert_eq!(item.bytes[end-12..end], [0; 12]);
        item.set_world_rotation([30.0, 60.0, 180.0]).unwrap();
        item.reset_drop_rotation(11.0).unwrap();
        assert_eq!(item.bytes[end-12..end-4], [0; 8]);
        assert_eq!(item.bytes[end-4..end], 180f32.to_be_bytes());
        assert_eq!(item.base_fields().unwrap().weight, Some(2.0));
    }

    #[test]
    fn world_z_rotation_preserves_other_fields_and_replaces_the_existing_angle() {
        for mut item in [ItemRecord::plain(5, 12), ItemRecord::plain(5, 12).with_custom_weight(2.0).unwrap()] {
            let weight = item.base_fields().unwrap().weight;
            item.set_world_z_rotation(0.0).unwrap();
            let end = item.layout().unwrap().tail;
            assert_eq!(item.bytes[end-12..end], [0; 12]);
            item.bytes[end-12..end-8].copy_from_slice(&35f32.to_be_bytes());
            item.set_world_z_rotation(270.0).unwrap();
            assert_eq!(item.layout().unwrap().tail, end);
            assert_eq!(item.bytes[end-12..end-8], 35f32.to_be_bytes());
            assert_eq!(item.bytes[end-4..end], 270f32.to_be_bytes());
            assert_eq!(item.base_fields().unwrap().weight, weight);
            assert!(item.set_world_z_rotation(f32::NAN).is_none());
            item.set_world_rotation([90., 45., 180.]).unwrap();
            let saved = item.clone();
            assert!(item.set_world_rotation([90., f32::NAN, 0.]).is_none());
            assert_eq!(item, saved);
            assert_eq!(item.bytes[end-12..end], [90f32, 45., 180.].map(f32::to_be_bytes).concat());
        }
    }

    #[test]
    fn packed_rgb_writes_stock_header_and_channel_fields() {
        let item = ItemRecord::plain(5, 12);
        let rgb = [4, 193, 70];
        let colored = item.with_packed_rgb(rgb).unwrap();
        let layout = colored.layout().unwrap();
        assert_eq!(layout.header & 18, 18);
        assert_eq!(layout.color, Some([4, 193, 70, 127]));
        assert_eq!(layout.color_channels, Some(rgb));
        assert_eq!(colored.packed_rgb(), Some(rgb));
        let white = colored.with_packed_rgb([127; 3]).unwrap();
        let layout = white.layout().unwrap();
        assert_eq!(layout.color, None);
        assert_eq!(layout.color_channels, None);
        assert_eq!(layout.header & 18, 2);
        assert_eq!(white.packed_rgb(), Some([127; 3]));
        assert_eq!(item.layout().unwrap().header & 2, 0);
    }

    #[test]
    fn sync_item_fields_preserves_explicit_white_and_legacy_rgba() {
        let root = crate::inventory::ContainerId::PlayerInventory { player: 3 };
        let sync = |item: &ItemRecord| {
            let bytes = item.base_field_sync(3, &root, 10, 0.1).unwrap();
            // Player, container, item ID and six stats, tainted, three floats.
            let offset = 2 + root.encode().len() + 7 * 4 + 1 + 3 * 4;
            bytes[offset..offset + 5].to_vec()
        };
        let plain = ItemRecord::plain(5, 12);
        assert_eq!(sync(&plain), [0, 255, 255, 255, 255]);
        let mut tinted = plain.with_packed_rgb([4, 193, 70]).unwrap();
        assert_eq!(sync(&tinted), [1, 255, 198, 65, 132]);
        // World 251 has the packed colour without the new explicit flag.
        tinted.bytes[ID_OFFSET + 4] &= !2;
        assert_eq!(sync(&tinted), [1, 255, 198, 65, 132]);
        for source in [plain, tinted] {
            let white = source.with_packed_rgb([127; 3]).unwrap();
            assert_eq!(sync(&white), [1, 255, 255, 255, 255]);
        }
    }

    #[test]
    fn carry_ammo_count_edits_only_the_optional_base_field() {
        for item in [ItemRecord::plain(12, 345), ItemRecord::fresh(12, 345)] {
            assert_eq!(item.current_ammo_count(), Some(0));
            let loaded = item.with_current_ammo_count(7).unwrap();
            assert_eq!(loaded.id(), 345);
            assert_eq!(loaded.current_ammo_count(), Some(7));
            assert_eq!(loaded.with_current_ammo_count(0).unwrap(), item);
            assert!(loaded.with_current_ammo_count(-1).is_none());
        }
        let tail = WeaponTail {
            contains_clip: true,
            round_chambered: true,
            ..WeaponTail::default()
        };
        let weapon = ItemRecord::fresh_weapon(12, 789, &tail)
            .with_attachment(&ItemAttachment {
                slot: 1,
                slot_type: "Holster".into(),
                model: "Holster Left".into(),
            })
            .unwrap();
        let loaded = weapon.with_current_ammo_count(6).unwrap();
        assert_eq!(loaded.attachment(), weapon.attachment());
        assert_eq!(loaded.weapon(), Some(tail));
        assert_eq!(
            loaded.with_current_ammo_count(0).unwrap().as_bytes(),
            weapon.as_bytes()
        );
    }

    fn bag(id: i32, contents: ItemContainerData) -> ItemRecord {
        // A plain base (header 0) followed by an InventoryContainer tail.
        let base = ItemRecord::plain(7, id);
        let mut bytes = base.into_bytes();
        put_i32(&mut bytes, 111);
        put_i32(&mut bytes, 25);
        contents.write(&mut bytes);
        ItemRecord::from_bytes(bytes).unwrap()
    }

    /// A literature item from the reference capture's `CreatePlayer` (frame 1004):
    /// a player's ID card. Header `0x40`; bits name | wet cooldown | initialised;
    /// then the `Literature.save` tail, flag 64 (`lockedBy`) only.
    const CAPTURED_ID_CARD: &str = "0210ff1014cd6240020020080023446f77c3b36420746fc5bc73616d6fc59b63693a20416e67656c69636120477265656e0000000000400006383539313633";

    fn captured_id_card() -> ItemRecord {
        let hex = CAPTURED_ID_CARD;
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        ItemRecord::from_bytes(bytes).unwrap()
    }

    #[test]
    fn the_captured_literature_item_decodes_to_its_tail() {
        let card = captured_id_card();
        assert_eq!(card.registry_id(), 528);
        assert_eq!(card.id(), 269_798_754);
        assert_eq!(card.tail_offset(), Some(card.as_bytes().len() - 10));
        let tail = card.literature().unwrap();
        assert_eq!(tail.locked_by.as_deref(), Some("859163"));
        assert_eq!(tail.number_of_pages, -1);
        // Encoding the decoded tail reproduces the captured bytes exactly.
        let mut again = Vec::new();
        tail.write(&mut again);
        assert_eq!(again, card.as_bytes()[card.as_bytes().len() - 10..]);
    }

    #[test]
    fn a_fresh_literature_item_is_the_base_plus_the_tail() {
        let item = ItemRecord::fresh_literature(528, 77, &LiteratureTail::new(-1, false));
        // reg, -1, id, header 0x40, bits 0x02000000, flags 0.
        assert_eq!(
            item.as_bytes(),
            [2, 16, 0xff, 0, 0, 0, 77, 0x40, 2, 0, 0, 0, 0, 0]
        );
        assert_eq!(item.literature(), Some(LiteratureTail::new(-1, false)));
    }

    #[test]
    fn unpaginated_read_completion_preserves_the_stock_sentinel() {
        let fresh = ItemRecord::fresh_literature(528, 77, &LiteratureTail::new(-1, false));
        let read = fresh.with_read_pages(-1).unwrap();
        assert_eq!(read.literature().unwrap().already_read_pages, -1);
        assert_eq!(read.with_read_pages(0).unwrap(), fresh);
        assert!(fresh.with_read_pages(-2).is_none());
        assert!(fresh.with_read_pages(1).is_none());
        let paged = ItemRecord::fresh_literature(528, 77, &LiteratureTail::new(220, false));
        assert!(paged.with_read_pages(-1).is_none());
        // Stock 42.23.0 stock115-reading, book1 frame 240, SyncItemFields.
        let player = crate::inventory::ContainerId::PlayerInventory { player: 0 };
        let fields = read.literature_field_sync(0, &player, 10, 1.0).unwrap();
        assert_eq!(&fields[63..67], &(-1_i32).to_be_bytes());
    }

    #[test]
    fn literature_field_sync_matches_stock_page_110_and_retains_written_pages() {
        let container = crate::inventory::ContainerId::PlayerInventory { player: 0 };
        let sync = |tail: &LiteratureTail| {
            ItemRecord::fresh_literature(528, 0x49758125, tail)
                .literature_field_sync(0, &container, 10, 1.0)
        };
        let mut book = LiteratureTail::new(220, false);
        book.already_read_pages = 110;
        // Stock 42.23.0 read88 frame 2341, packet 149 payload.
        let captured = [
            0, 0, 7, 0, 0, 73, 117, 129, 37, 0, 0, 0, 10, 0, 0, 0,
            0, 255, 255, 255, 255, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 63, 128, 0, 0, 0,
            0, 0, 110, 0, 1, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0,
        ];
        assert_eq!(sync(&book).unwrap(), captured);
        book.custom_pages = vec!["first".into(), "żółć".into()];
        let mut expected = captured.to_vec();
        let mut pages = vec![2];
        crate::writer::put_utf(&mut pages, "first");
        crate::writer::put_utf(&mut pages, "żółć");
        expected.splice(68..71, pages);
        assert_eq!(sync(&book).unwrap(), expected);
        book.custom_pages = vec![String::new(); 128];
        assert!(sync(&book).is_none());
    }

    #[test]
    fn literature_tails_round_trip_at_every_page_width() {
        let mut cases = vec![
            LiteratureTail::new(-1, false),
            LiteratureTail::new(0, true),
            LiteratureTail::new(127, false),
            LiteratureTail::new(128, false),
            LiteratureTail::new(32_767, true),
            LiteratureTail::new(32_768, false),
            LiteratureTail::new(100_000, false),
        ];
        let mut busy = LiteratureTail::new(200, true);
        busy.already_read_pages = 55;
        busy.custom_pages = vec!["page one".into(), "page two".into()];
        busy.locked_by = Some("owner".into());
        busy.learned_recipes = vec!["Make Bandage".into()];
        cases.push(busy);
        for tail in cases {
            let item = ItemRecord::fresh_literature(9, 1, &tail);
            assert_eq!(item.literature(), Some(tail.clone()), "{tail:?}");
        }
    }

    #[test]
    fn the_page_width_is_chosen_by_the_count() {
        let size = |pages| {
            let mut out = Vec::new();
            LiteratureTail::new(pages, false).write(&mut out);
            out.len()
        };
        assert_eq!(size(-1), 2, "just the flag word");
        assert_eq!(size(100), 3, "a byte");
        assert_eq!(size(127), 3, "the largest signed byte");
        assert_eq!(size(128), 4, "a short");
        assert_eq!(size(40_000), 6, "an int");
    }

    #[test]
    fn a_fresh_item_is_initialised_and_otherwise_default() {
        let item = ItemRecord::fresh(3, 5);
        assert_eq!(item.as_bytes()[7], 0x40);
        assert_eq!(&item.as_bytes()[8..12], 0x0200_0000u32.to_be_bytes());
        assert_eq!(item.tail_offset(), Some(12));
    }

    fn title_table(title: &str) -> crate::classes::LuaTable {
        let mut table = crate::classes::LuaTable::default();
        table.insert_str("literatureTitle", title);
        table
    }

    #[test]
    fn mod_data_is_added_replaced_and_read_back_without_disturbing_the_tail() {
        let book = ItemRecord::fresh_literature(528, 9, &LiteratureTail::new(40, true));
        assert_eq!(book.mod_data(), None);
        let titled = book.with_mod_data(&title_table("Fishing Weekly")).unwrap();
        assert_eq!(
            titled.mod_data().unwrap().get_str("literatureTitle"),
            Some("Fishing Weekly")
        );
        // The class tail after the table is still found and unchanged.
        assert_eq!(titled.literature(), Some(LiteratureTail::new(40, true)));
        assert_eq!(titled.id(), 9);
        // Replacing the table keeps everything else.
        let renamed = titled.with_mod_data(&title_table("Other")).unwrap();
        assert_eq!(
            renamed.mod_data().unwrap().get_str("literatureTitle"),
            Some("Other")
        );
        assert_eq!(renamed.literature(), Some(LiteratureTail::new(40, true)));
        // An item with no `bits` word at all gets one.
        let plain = ItemRecord::plain(3, 4);
        let with = plain.with_mod_data(&title_table("x")).unwrap();
        assert_eq!(
            with.mod_data().unwrap().get_str("literatureTitle"),
            Some("x")
        );
        assert_eq!(with.tail_offset(), Some(with.as_bytes().len()));
        assert_eq!(with.without_mod_data(), Some(plain));

        // Removing the table also preserves the other bits and the class tail.
        let favorite = book.with_favorite().unwrap();
        let titled_favorite = favorite.with_mod_data(&title_table("Other")).unwrap();
        assert_eq!(titled_favorite.without_mod_data(), Some(favorite));
    }

    #[test]
    fn a_book_keeps_its_title_through_a_container_round_trip_and_is_not_merged() {
        let tail = LiteratureTail::new(40, false);
        let a = ItemRecord::fresh_literature(528, 1, &tail)
            .with_mod_data(&title_table("Fishing Weekly"))
            .unwrap();
        let b = ItemRecord::fresh_literature(528, 2, &tail)
            .with_mod_data(&title_table("Fishing Weekly"))
            .unwrap();
        let c = ItemRecord::fresh_literature(528, 3, &tail)
            .with_mod_data(&title_table("Cooking Monthly"))
            .unwrap();
        let mut container = ItemContainerData::new("shelves", 50);
        container.items = vec![a, b, c];
        let back = ItemContainerData::decode(&container.encode()).unwrap();
        let titles: Vec<_> = back
            .items
            .iter()
            .map(|item| {
                (
                    item.id(),
                    item.mod_data()
                        .unwrap()
                        .get_str("literatureTitle")
                        .unwrap()
                        .to_owned(),
                )
            })
            .collect();
        assert_eq!(
            titles,
            [
                (1, "Fishing Weekly".to_owned()),
                (2, "Fishing Weekly".to_owned()),
                (3, "Cooking Monthly".to_owned())
            ],
            "the two identical books are one entry with two ids; the third differs"
        );
        // The first two were compressed into one entry: 2 entries for 3 items.
        assert_eq!(
            i16::from_be_bytes([container.encode()[2 + 7 + 1], container.encode()[2 + 7 + 2]]),
            2
        );
    }

    #[test]
    fn a_bag_with_mod_data_still_exposes_its_contents() {
        let mut inner = ItemContainerData::new("bag", 10);
        inner.items = vec![ItemRecord::plain(3, 900)];
        let base = ItemRecord::plain(7, 55)
            .with_mod_data(&title_table("t"))
            .unwrap();
        let mut bytes = base.into_bytes();
        put_i32(&mut bytes, 111);
        put_i32(&mut bytes, 25);
        inner.write(&mut bytes);
        let bag = ItemRecord::from_bytes(bytes).unwrap();
        assert_eq!(bag.bag().unwrap().contents, inner);
    }

    #[test]
    fn an_item_with_one_component_has_a_block_whose_length_is_what_was_written() {
        let book = ItemRecord::fresh_literature(528, 9, &LiteratureTail::new(40, true));
        let part = Component {
            type_id: 7,
            body: vec![1, 2, 3],
        };
        let item = book.with_components(std::slice::from_ref(&part)).unwrap();
        assert_eq!(item.components(), Some(vec![part.clone()]));
        // The block: count 1, then i32 length = type id (2) + body (3) = 5.
        let at = item.tail_offset().unwrap() - (1 + 4 + 5);
        assert_eq!(&item.as_bytes()[at..at + 5], [1, 0, 0, 0, 5]);
        assert_eq!(item.as_bytes().len(), book.as_bytes().len() + 1 + 4 + 5);
        // The class tail after the block is still found and unchanged.
        assert_eq!(item.literature(), Some(LiteratureTail::new(40, true)));
        // The flag is set in the bits word, and removing the components clears it.
        assert_ne!(
            u32::from_be_bytes(item.as_bytes()[8..12].try_into().unwrap()) & 0x0400_0000,
            0
        );
        let removed = item.with_components(&[]).unwrap();
        assert_eq!(removed, book);
    }

    #[test]
    fn a_decoder_that_skips_by_length_lands_exactly_on_the_next_component_and_the_tail() {
        let book = ItemRecord::fresh_literature(528, 9, &LiteratureTail::new(40, true));
        let parts = [
            Component {
                type_id: 3,
                body: vec![9; 40],
            },
            Component {
                type_id: 12,
                body: Vec::new(),
            },
            Component {
                type_id: -5,
                body: vec![0xab, 0xcd],
            },
        ];
        let item = book.with_components(&parts).unwrap();
        assert_eq!(item.components().unwrap(), parts);
        // The walker (which only steps over blocks) ends at the same place as the
        // reader that parses them: the class tail starts right after the block.
        assert_eq!(item.literature(), Some(LiteratureTail::new(40, true)));
        let block = 1 + (4 + 2 + 40) + (4 + 2) + (4 + 2 + 2);
        assert_eq!(
            item.tail_offset().unwrap(),
            book.tail_offset().unwrap() + block
        );
    }

    #[test]
    fn a_component_type_the_server_does_not_know_round_trips_with_its_block_intact() {
        let unknown = Component {
            type_id: 0x7ffe,
            body: (0..=255).collect(),
        };
        let item = ItemRecord::fresh(7, 1)
            .with_components(std::slice::from_ref(&unknown))
            .unwrap();
        // Through a container encode/decode, byte for byte.
        let mut container = ItemContainerData::new("crate", 50);
        container.items = vec![item.clone()];
        let back = ItemContainerData::decode(&container.encode()).unwrap();
        assert_eq!(back.items[0].as_bytes(), item.as_bytes());
        assert_eq!(back.items[0].components(), Some(vec![unknown]));
    }

    #[test]
    fn a_component_block_that_lies_about_its_length_is_refused() {
        let mut bytes = ItemRecord::fresh(7, 1)
            .with_components(&[Component {
                type_id: 1,
                body: vec![1],
            }])
            .unwrap()
            .into_bytes();
        // Make the block length run past the end of the item.
        let at = 12 + 1;
        bytes[at..at + 4].copy_from_slice(&1000i32.to_be_bytes());
        let item = ItemRecord::from_bytes(bytes).unwrap();
        assert_eq!(item.tail_offset(), None);
        assert_eq!(item.components(), None);
        // A length too small to hold the type id is refused too.
        let mut bytes = ItemRecord::fresh(7, 1)
            .with_components(&[Component {
                type_id: 1,
                body: vec![],
            }])
            .unwrap()
            .into_bytes();
        bytes[at..at + 4].copy_from_slice(&1i32.to_be_bytes());
        assert_eq!(ItemRecord::from_bytes(bytes).unwrap().tail_offset(), None);
    }

    #[test]
    fn animal_tracks_precede_rotation_and_preserve_the_item_tail() {
        for directional in [false, true] {
            let mut body = Vec::from(b"\x00\x04deer\x00\x04poop" as &[u8]);
            body.extend(11842_i32.to_be_bytes());
            body.extend(9436_i32.to_be_bytes());
            body.push(u8::from(directional));
            if directional {
                body.extend(2_i32.to_be_bytes());
            }
            body.extend(123456_i64.to_be_bytes());
            body.push(1);
            let mut item = ItemRecord::plain(17, 44);
            item.bytes.extend([0x11, 0x22]);
            for rotated in [false, true] {
                if rotated {
                    item.set_world_z_rotation(42.0).unwrap();
                }
                let marked = item.with_animal_track(&body).unwrap();
                assert_eq!(&marked.as_bytes()[marked.tail_offset().unwrap()..], &[0x11, 0x22]);
                assert_eq!(&marked.as_bytes()[12..12 + body.len()], &body);
                assert!(marked.with_animal_track(&body).is_none());
                assert!(item.with_animal_track(&body[..body.len() - 1]).is_none());
                assert_eq!(marked.id(), 44);
            }
        }
    }

    #[test]
    fn a_plain_item_has_the_documented_prefix() {
        let item = ItemRecord::plain(0x0102, 0x0a0b0c0d);
        assert_eq!(item.as_bytes(), [1, 2, 0xff, 0x0a, 0x0b, 0x0c, 0x0d, 0]);
        assert_eq!(item.registry_id(), 0x0102);
        assert_eq!(item.id(), 0x0a0b0c0d);
        assert_eq!(item.tail_offset(), Some(8));
    }

    #[test]
    fn an_empty_container_is_the_five_rows() {
        // type "none", explored 0, i16 0 items, looted 0, capacity 50: the
        // block `nec-proto::player` already writes for a character's inventory.
        let mut empty = ItemContainerData::new("none", 50);
        empty.explored = false;
        assert_eq!(
            empty.encode(),
            [0, 4, b'n', b'o', b'n', b'e', 0, 0, 0, 0, 0, 0, 0, 50]
        );
    }

    #[test]
    fn a_container_round_trips_with_repeated_items_compressed() {
        let mut container = ItemContainerData::new("crate", 80);
        container.explored = true;
        container.has_been_looted = true;
        container.items = vec![
            ItemRecord::plain(5, 100),
            ItemRecord::plain(9, 101),
            ItemRecord::plain(5, 102),
            ItemRecord::plain(5, 103),
        ];
        let bytes = container.encode();
        let back = ItemContainerData::decode(&bytes).unwrap();
        // Same items, grouped by type: the three of type 5 come first.
        let ids: Vec<i32> = back.items.iter().map(ItemRecord::id).collect();
        assert_eq!(ids, [100, 102, 103, 101]);
        assert_eq!(back.kind, "crate");
        assert!(back.explored && back.has_been_looted);
        assert_eq!(back.capacity, 80);
        // Two entries, not four: three identical items share one record.
        assert_eq!(i16::from_be_bytes([bytes[2 + 5 + 1], bytes[2 + 5 + 2]]), 2);
        // Encoding the result again is stable.
        assert_eq!(back.encode(), bytes);
    }

    #[test]
    fn items_that_differ_are_not_merged() {
        let mut other = ItemRecord::plain(5, 2).into_bytes();
        let last = other.len() - 1;
        other[last] = 4; // header flag: condition
        other.push(3);
        let mut container = ItemContainerData::new("crate", 10);
        container.items = vec![
            ItemRecord::plain(5, 1),
            ItemRecord::from_bytes(other).unwrap(),
        ];
        let back = ItemContainerData::decode(&container.encode()).unwrap();
        assert_eq!(back.items.len(), 2);
    }

    #[test]
    fn a_bag_exposes_and_replaces_its_contents() {
        let mut inner = ItemContainerData::new("backpack", 20);
        inner.items = vec![ItemRecord::plain(3, 900)];
        let record = bag(55, inner.clone());
        let tail = record.bag().unwrap();
        assert_eq!(tail.container_id, 111);
        assert_eq!(tail.weight_reduction, 25);
        assert_eq!(tail.contents, inner);

        let mut changed = tail.clone();
        changed.contents.items.clear();
        let emptied = record.with_bag(&changed).unwrap();
        assert!(emptied.bag().unwrap().contents.items.is_empty());
        assert_eq!(emptied.id(), 55, "the base fields are kept");
    }

    #[test]
    fn a_bag_inside_a_bag_round_trips() {
        let mut innermost = ItemContainerData::new("pouch", 5);
        innermost.items = vec![ItemRecord::plain(4, 1)];
        let mut middle = ItemContainerData::new("backpack", 20);
        middle.items = vec![bag(2, innermost.clone())];
        let outer = bag(3, middle);
        let found = outer.bag().unwrap().contents.items[0].bag().unwrap();
        assert_eq!(found.contents, innermost);
    }

    #[test]
    fn bags_with_contents_are_never_merged() {
        let mut full = ItemContainerData::new("backpack", 20);
        full.items = vec![ItemRecord::plain(3, 900)];
        let mut container = ItemContainerData::new("crate", 100);
        container.items = vec![bag(1, full.clone()), bag(2, full)];
        let back = ItemContainerData::decode(&container.encode()).unwrap();
        assert_eq!(back.items.len(), 2);
        assert_eq!(
            back.items.iter().map(ItemRecord::id).collect::<Vec<_>>(),
            [1, 2]
        );
    }

    #[test]
    fn a_visual_and_flags_are_sized() {
        // header 1|4|8: uses, condition, a visual with three empty strings.
        let mut bytes = ItemRecord::plain(1, 7).into_bytes();
        *bytes.last_mut().unwrap() = 1 | 4 | 8;
        put_i32(&mut bytes, 3); // uses
        bytes.push(9); // condition
        bytes.push(0); // visual flags
        put_utf(&mut bytes, "Base.Bag");
        put_utf(&mut bytes, "");
        put_utf(&mut bytes, "Bag_Schoolbag");
        bytes.extend_from_slice(&[0; 6]); // six empty arrays
        let record = ItemRecord::from_bytes(bytes.clone()).unwrap();
        assert_eq!(record.tail_offset(), Some(bytes.len()));
    }

    #[test]
    fn a_lua_table_makes_the_tail_unknowable() {
        let mut bytes = ItemRecord::plain(1, 7).into_bytes();
        *bytes.last_mut().unwrap() = 64;
        bytes.extend_from_slice(&1u32.to_be_bytes());
        let record = ItemRecord::from_bytes(bytes).unwrap();
        assert_eq!(record.tail_offset(), None);
        assert!(record.bag().is_none());
    }

    #[test]
    fn truncated_or_corrupt_input_is_an_error_not_a_panic() {
        let mut container = ItemContainerData::new("crate", 10);
        container.items = vec![ItemRecord::plain(5, 1), ItemRecord::plain(5, 2)];
        let bytes = container.encode();
        for cut in 0..bytes.len() {
            assert!(
                ItemContainerData::decode(&bytes[..cut]).is_err(),
                "cut {cut}"
            );
        }
        let mut huge = bytes.clone();
        huge[10..14].copy_from_slice(&i32::MAX.to_be_bytes());
        assert!(ItemContainerData::decode(&huge).is_err());
    }
}

#[cfg(test)]
mod remote_pairing_tests {
    use super::*;
    #[test]
    fn pairing_preserves_identity_and_can_be_reset() {
        let item = ItemRecord::plain(1, 123);
        let paired = item.with_remote_control_id(765).unwrap();
        assert_eq!(paired.id(), 123);
        assert_eq!(paired.remote_control_id(), Some(765));
        let reset = paired.with_remote_control_id(-1).unwrap();
        assert_eq!(reset.remote_control_id(), Some(-1));
        assert_eq!(reset.tail_offset().unwrap(), reset.as_bytes().len());
    }
}
