//! `Equip` (19) (`M5-ZOMBIES.md` 6c6): the hands.
//!
//! Client to server: `ConnectionPlayer` (`i16`), `i32 primaryHand`, `i32 secondaryHand`, inventory
//! item ids, `-1` for empty. Server to client: `ConnectionPlayer`, then per hand a `u8` status
//! (`0` Nothing, `1` ItemExist, `2` SameItemAsPrimary, the last for the secondary only), and for
//! `ItemExist` the item as `InventoryItem.saveWithSize` and a `u8 hasVisual` (then an `ItemVisual`).

use crate::classes::{ClothingPatch, ClothingTail, ItemVisual};
use crate::inventory::ContainerId;
use crate::item::{ItemAttachment, ItemRecord};
use crate::writer::{put_i16, put_i32, put_utf};
use crate::{DecodeError, Reader};

/// What a client reports its hands hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EquipRequest {
    pub player: i16,
    pub primary: i32,
    pub secondary: i32,
}

/// Client request to drop held items, or throw one towards a target square.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropHeldItems {
    pub player: i16,
    pub position: (i32, i32, i8),
    pub flags: u8,
    pub target: Option<(i32, i32, i8)>,
}

impl DropHeldItems {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i16(&mut out, self.player);
        put_i32(&mut out, self.position.0);
        put_i32(&mut out, self.position.1);
        out.push(self.position.2 as u8);
        out.push(self.flags);
        if let Some((x, y, z)) = self.target {
            put_i32(&mut out, x);
            put_i32(&mut out, y);
            out.push(z as u8);
        }
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(payload);
        let player = r.i16()?;
        let position = (r.i32()?, r.i32()?, r.u8()? as i8);
        let flags = r.u8()?;
        if flags & !7 != 0 || flags & 3 == 0 {
            return Err(DecodeError::BadItem("drop held flags"));
        }
        let target = if flags & 4 != 0 {
            Some((r.i32()?, r.i32()?, r.u8()? as i8))
        } else {
            None
        };
        r.finish()?;
        Ok(Self {
            player,
            position,
            flags,
            target,
        })
    }
}

impl EquipRequest {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let request = Self {
            player: reader.i16()?,
            primary: reader.i32()?,
            secondary: reader.i32()?,
        };
        reader.finish()?;
        Ok(request)
    }
}

/// GameCharacterAttachedItem (25). The moving-object reference in this lane is a player.
pub struct AttachmentRequest {
    pub player: i16,
    pub location: String,
    pub item: Option<(ContainerId, i32)>,
}

impl AttachmentRequest {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        if reader.u8()? != 2 {
            return Err(DecodeError::BadItem("attachment player reference"));
        }
        let player = reader.i16()?;
        let location = reader.utf()?;
        let container = ContainerId::read(&mut reader)?;
        let item = match (container, reader.i32()?) {
            (ContainerId::Undefined, -1) => None,
            (container @ ContainerId::PlayerInventory { .. }, id) if id != -1 => {
                Some((container, id))
            }
            _ => return Err(DecodeError::BadItem("attachment owner or item")),
        };
        reader.finish()?;
        Ok(Self {
            player,
            location,
            item,
        })
    }
}

pub fn encode_attachment(player: i16, location: &str, item: Option<&ItemRecord>) -> Vec<u8> {
    let mut out = vec![2];
    put_i16(&mut out, player);
    put_utf(&mut out, location);
    out.push(u8::from(item.is_some()));
    if let Some(item) = item {
        put_i32(&mut out, item.as_bytes().len() as i32);
        out.extend_from_slice(item.as_bytes());
    }
    out
}

/// Read the hotbar portion of SyncItemFields (149). The class-specific trailer
/// can carry unrelated client state and does not authorize a hotbar mutation.
pub struct HotbarFields<'a> {
    pub player: i16,
    pub container: ContainerId,
    pub item: i32,
    pub condition: i32,
    pub head_condition: i32,
    pub attachment: ItemAttachment,
    pub remote_control_id: i32,
    pub custom_name: Option<String>,
    trailer: &'a [u8],
}

pub struct ItemUserFields {
    pub favorite: bool,
    pub mod_data: Option<crate::classes::LuaTable>,
}

impl<'a> HotbarFields<'a> {
    pub fn decode(payload: &'a [u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let player = reader.i16()?;
        let container = ContainerId::read(&mut reader)?;
        let item = reader.i32()?;
        let condition = reader.i32()?;
        let head_condition = reader.i32()?;
        let remote_control_id = reader.i32()?;
        reader.take(3 * 4)?; // uses, ammo, repairs
        reader.bool()?; // tainted water
        reader.take(3 * 4)?; // wetness, dirt and blood
        reader.bool()?; // custom color
        reader.take(5 * 4)?; // color, hunger, actual weight, weight, pages read
        let custom_name = if reader.bool()? { Some(reader.utf()?) } else { None };
        let pages = reader.u8()?;
        for _ in 0..pages {
            reader.utf()?;
        }
        let attachment = ItemAttachment {
            slot: reader.i32()?,
            slot_type: reader.utf()?,
            model: reader.utf()?,
        };
        let trailer = &payload[reader.consumed()..];
        reader.bool()?; // presence of fluid data
        reader.take(5)?; // at least mod data, favorite, visual, patch count, map markers
        Ok(Self {
            player,
            container,
            item,
            condition,
            head_condition,
            attachment,
            remote_control_id,
            custom_name,
            trailer,
        })
    }

    pub fn favorite(&self, has_sharpness: bool) -> Result<bool, DecodeError> {
        Ok(self.user_fields(has_sharpness)?.favorite)
    }

    pub fn user_fields(&self, has_sharpness: bool) -> Result<ItemUserFields, DecodeError> {
        let mut reader = Reader::new(self.trailer);
        if reader.bool()? {
            skip_item_sync_fluid(&mut reader)?;
        }
        if has_sharpness {
            reader.f32()?;
        }
        let mod_data = if reader.bool()? {
            Some(crate::classes::LuaTable::read(&mut reader, 0)?)
        } else {
            None
        };
        let favorite = reader.u8()?;
        if favorite > 1 {
            return Err(DecodeError::BadItem("favorite flag"));
        }
        if reader.bool()? {
            // BloodBodyPartType includes Back, unlike the body damage list.
            for _ in 0..18 {
                let flags = reader.u8()?;
                if flags & !0x3f != 0 {
                    return Err(DecodeError::BadItem("sync item visual flags"));
                }
                reader.take(4 * ((flags & 0x30).count_ones() as usize))?;
            }
        }
        let patches = reader.u8()? as usize;
        reader.take(4 * patches)?;
        if !reader.bool()? {
            reader.finish()?;
        }
        Ok(ItemUserFields {
            favorite: favorite != 0,
            mod_data,
        })
    }
}

fn skip_item_sync_fluid(reader: &mut Reader<'_>) -> Result<(), DecodeError> {
    let flags = reader.i16()? as u16;
    if flags & !0x03ff != 0 || (flags & 4 != 0 && flags & 2 == 0) {
        return Err(DecodeError::BadItem("sync item fluid container flags"));
    }
    if flags & 1 != 0 {
        reader.f32()?;
    }
    if flags & 2 != 0 {
        let count = if flags & 4 != 0 { 1 } else { reader.u8()? };
        for _ in 0..count {
            let kind = reader.u8()?;
            match kind {
                1 | 5 => {
                    reader.u8()?;
                }
                2 | 6 => {
                    reader.utf()?;
                }
                _ => return Err(DecodeError::BadItem("sync item fluid type")),
            }
            if kind & 4 != 0 {
                reader.take(3)?;
            }
            reader.f32()?;
        }
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            reader.bool()?;
            let enums = reader.u8()?;
            reader.take(usize::from(enums))?;
            let names = reader.u8()?;
            for _ in 0..names {
                reader.utf()?;
            }
            let categories = reader.u8()?;
            reader.take(usize::from(categories))?;
        }
    }
    if flags & 128 != 0 {
        reader.utf()?;
    }
    if flags & 512 != 0 {
        reader.f32()?;
    }
    Ok(())
}

/// The off hand in a server-written `Equip`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Secondary<'a> {
    Nothing,
    /// The same item as the main hand (a two-handed item, or one id in both).
    SameAsPrimary,
    /// A saved item (`InventoryItem.save`, without its length).
    Item(&'a [u8]),
}

/// The server's `Equip`: `player` is the `ConnectionPlayer` value the receiving client reads.
/// `hasVisual` is always written 0: an item's visual is not carried.
pub fn encode_equip(player: i16, primary: Option<&[u8]>, secondary: Secondary<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    put_i16(&mut out, player);
    let item = |out: &mut Vec<u8>, bytes: &[u8]| {
        out.push(1);
        put_i32(out, bytes.len() as i32);
        out.extend_from_slice(bytes);
        out.push(0);
    };
    match primary {
        None => out.push(0),
        Some(bytes) => item(&mut out, bytes),
    }
    match secondary {
        Secondary::Nothing => out.push(0),
        Secondary::SameAsPrimary => out.push(2),
        Secondary::Item(bytes) => item(&mut out, bytes),
    }
    out
}

/// One garment of a `SyncClothing` (17), 6c8.
#[derive(Debug, Clone, PartialEq)]
pub struct WornGarment {
    pub item_id: i32,
    /// The live slot still displays an instance removed by the item editor.
    /// Session-only: never encoded in SyncClothing or rebound on next load.
    pub detached: bool,
    /// The item's full type, `Base.Belt`.
    pub item_type: String,
    pub location: String,
    pub texture_choice: i32,
    pub base_texture: i32,
    pub tint: [f32; 4],
}

/// The client supplies a complete worn list. Consume the appearance data
/// but let the server resolve each ID and visual from its own inventory.
pub fn decode_clothing_request(payload: &[u8]) -> Result<(i16, Vec<(i32, String)>), DecodeError> {
    let mut r = Reader::new(payload);
    let player = r.i16()?;
    let count = r.u8()?;
    if count > i8::MAX as u8 {
        return Err(DecodeError::BadItem("negative worn count"));
    }
    let mut items = Vec::with_capacity(count.into());
    for _ in 0..count {
        let id = r.i32()?;
        let _item_type = r.utf()?;
        let location = r.utf()?;
        r.take(24)?; // texture choice, base texture and RGBA
        let patches = r.u8()?;
        if patches > i8::MAX as u8 {
            return Err(DecodeError::BadItem("negative clothing patch count"));
        }
        r.take(usize::from(patches) * 4)?;
        items.push((id, location));
    }
    r.finish()?;
    Ok((player, items))
}

/// `SyncClothing` (17): `ConnectionPlayer`, `u8 count`, per garment `i32 itemId`, `utf16 itemType`,
/// `utf16 location`, `i32 textureChoice`, `i32 baseTexture`, four `f32`, then the patch list
/// (`u8 patchCount`, each `u8 bodyPartIndex, u8 tailorLvl, u8 fabricType, u8 hasHole`).
/// A **full replacement**: the client
/// un-wears every item not in the list.
pub fn encode_sync_clothing(player: i16, worn: &[WornGarment]) -> Vec<u8> {
    encode_sync_clothing_with_patches(player, worn, |_| None)
}

pub fn encode_sync_clothing_with_patches(
    player: i16,
    worn: &[WornGarment],
    mut patches: impl FnMut(i32) -> Option<Vec<(i8, ClothingPatch)>>,
) -> Vec<u8> {
    use crate::writer::put_f32;
    let mut out = Vec::new();
    put_i16(&mut out, player);
    out.push(worn.len() as u8);
    for garment in worn {
        put_i32(&mut out, garment.item_id);
        put_utf(&mut out, &garment.item_type);
        put_utf(&mut out, &garment.location);
        put_i32(&mut out, garment.texture_choice);
        put_i32(&mut out, garment.base_texture);
        for component in garment.tint {
            put_f32(&mut out, component);
        }
        write_patches(
            &mut out,
            patches(garment.item_id).as_deref().unwrap_or_default(),
        );
    }
    out
}

fn write_patches(out: &mut Vec<u8>, patches: &[(i8, ClothingPatch)]) {
    out.push(patches.len() as u8);
    for (part, patch) in patches {
        out.extend([
            *part as u8,
            patch.tailor_level as u8,
            patch.fabric_type as u8,
            u8::from(patch.has_hole),
        ]);
    }
}

pub struct WornVisual {
    pub visual: ItemVisual,
    pub clothing: Option<(ClothingTail, u8)>,
}

/// Owner-side stains from SyncVisuals. Holes, patches and durability are
/// consumed for framing only. The server already has those item records.
pub struct Stains {
    pub dirt: [u8; 18],
    pub blood: [u8; 18],
    pub levels: Option<(f32, f32)>,
}

pub struct VisualReport {
    pub worn: Vec<Stains>,
    pub primary: Option<(i32, f32)>,
}

impl VisualReport {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        fn level(r: &mut Reader<'_>, max: f32) -> Result<f32, DecodeError> {
            let value = r.f32()?;
            if !(0.0..=max).contains(&value) {
                return Err(DecodeError::BadItem("invalid stain level"));
            }
            Ok(value)
        }
        let mut r = Reader::new(payload);
        r.i16()?; // Local slot resolved by the connection dispatcher.
        let count = r.u8()?;
        if count > 127 || r.remaining() < usize::from(count) * 218 + 1 {
            return Err(DecodeError::BadItem("invalid visual count"));
        }
        let mut worn = Vec::with_capacity(count.into());
        for _ in 0..count {
            let mut dirt = [0; 18];
            let mut blood = [0; 18];
            for part in 0..18 {
                r.take(4)?;
                dirt[part] = (level(&mut r, 1.)? * 255.) as u8;
                blood[part] = (level(&mut r, 1.)? * 255.) as u8;
            }
            let patches = r.u8()?;
            if patches > 18 {
                return Err(DecodeError::BadItem("invalid visual patches"));
            }
            r.take(usize::from(patches) * 4)?;
            let levels = if r.bool()? {
                let pair = (level(&mut r, 100.)?, level(&mut r, 100.)?);
                r.i32()?;
                Some(pair)
            } else {
                None
            };
            worn.push(Stains { dirt, blood, levels });
        }
        let primary = if r.bool()? {
            Some((r.i32()?, level(&mut r, 1.)?))
        } else {
            None
        };
        r.finish()?;
        Ok(Self { worn, primary })
    }
}

/// SyncVisuals (18) addresses the recipient's existing worn visuals by order.
pub fn encode_sync_visuals(
    player: i16,
    worn: &[WornVisual],
    primary_blood: Option<(i32, f32)>,
) -> Vec<u8> {
    use crate::writer::put_f32;
    let mut out = player.to_be_bytes().to_vec();
    out.push(worn.len() as u8);
    for item in worn {
        let bytes = |array: usize, part| item.visual.arrays[array].get(part).copied().unwrap_or(0);
        // The visual type adds Back beyond the health body's 17 regions.
        for part in 0..18 {
            out.extend([3, 4, 5, 2].map(|array| u8::from(bytes(array, part) != 0)));
            put_f32(&mut out, f32::from(bytes(1, part)) / 255.0);
            put_f32(&mut out, f32::from(bytes(0, part)) / 255.0);
        }
        let patches = item
            .clothing
            .as_ref()
            .and_then(|(tail, _)| tail.patches.as_deref());
        write_patches(&mut out, patches.unwrap_or_default());
        out.push(u8::from(item.clothing.is_some()));
        if let Some((tail, condition)) = &item.clothing {
            put_f32(&mut out, tail.dirtyness.unwrap_or(0.0));
            put_f32(&mut out, tail.blood_level.unwrap_or(0.0));
            put_i32(&mut out, i32::from(*condition));
        }
    }
    out.push(u8::from(primary_blood.is_some()));
    if let Some((item, blood)) = primary_blood {
        put_i32(&mut out, item);
        put_f32(&mut out, blood);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn visual_report_reads_back_stains_and_weapon_and_checks_bounds() {
        let mut visual = super::ItemVisual::default();
        visual.arrays[0] = vec![0; 18];
        visual.arrays[0][17] = 217;
        visual.arrays[1] = vec![50];
        let item = super::WornVisual { visual, clothing: None };
        let mut body = super::encode_sync_visuals(0, &[item], Some((98, 0.02)));
        let report = super::VisualReport::decode(&body).unwrap();
        assert_eq!(report.worn[0].blood[17], 217);
        assert_eq!(report.worn[0].dirt[0], 50);
        assert_eq!(report.primary, Some((98, 0.02)));
        for n in 0..body.len() {
            assert!(super::VisualReport::decode(&body[..n]).is_err());
        }
        body[7..11].copy_from_slice(&f32::NAN.to_be_bytes());
        assert!(super::VisualReport::decode(&body).is_err());
    }

    fn item_fields_packet(trailer: &[u8]) -> Vec<u8> {
        let mut data = vec![0, 0]; // Player slot.
        super::ContainerId::PlayerInventory { player: 0 }.write(&mut data);
        super::put_i32(&mut data, 111);
        data.extend([0; 60]); // Base fields through custom pages.
        super::put_i32(&mut data, -1);
        super::put_utf(&mut data, "");
        super::put_utf(&mut data, "");
        data.extend(trailer);
        data
    }

    #[test]
    fn item_favorite_with_back_visual_and_patches() {
        let mut trailer = vec![0, 0, 1, 1]; // Fluid, mod data, favorite, visual.
        trailer.extend([0; 17]);
        trailer.push(0x38); // Back hole, dirt and blood.
        trailer.extend(0.4f32.to_be_bytes());
        trailer.extend(0.6f32.to_be_bytes());
        trailer.extend([1, 17, 2, 1, 1, 0]); // One Back patch, no map.
        let packet = item_fields_packet(&trailer);
        assert!(super::HotbarFields::decode(&packet).unwrap().favorite(false).unwrap());
        let packet = item_fields_packet(&trailer[..trailer.len() - 2]);
        assert!(super::HotbarFields::decode(&packet).unwrap().favorite(false).is_err());
    }

    #[test]
    fn item_favorite_after_custom_colored_builtin_and_modded_fluids() {
        let mut trailer = vec![1, 0, 3]; // Fluid present, custom capacity, multiple fluids.
        trailer.extend(2.0f32.to_be_bytes());
        trailer.extend([2, 5, 1, 10, 20, 30]); // Two fluids, built-in with RGB.
        trailer.extend(0.5f32.to_be_bytes());
        trailer.push(6); // Modded fluid with RGB.
        super::put_utf(&mut trailer, "sample:juice");
        trailer.extend([40, 50, 60]);
        trailer.extend(0.75f32.to_be_bytes());
        trailer.extend([0, 1, 0, 0, 0]); // No mod data, favorite, visual, patches, map.
        let packet = item_fields_packet(&trailer);
        assert!(super::HotbarFields::decode(&packet).unwrap().favorite(false).unwrap());
        trailer[8] = 7; // Both fluid identifier bits set is never written by stock.
        let packet = item_fields_packet(&trailer);
        assert!(super::HotbarFields::decode(&packet).unwrap().favorite(false).is_err());
    }

    #[test]
    fn captured_stock_throw_request_decodes() {
        let packet = [0,0,0,0,0x2a,0x12,0,0,0x28,0x1f,0,5,0,0,0x2a,0x13,0,0,0x28,0x27,0];
        let decoded = super::DropHeldItems::decode(&packet).unwrap();
        assert_eq!(decoded.position, (10770,10271,0));
        assert_eq!(decoded.flags, 5);
        assert_eq!(decoded.target, Some((10771,10279,0)));
        assert_eq!(decoded.encode(), packet);
    }

    #[test]
    fn captured_drop_held_packet_validates_flags_and_target() {
        use super::DropHeldItems;
        let packet = [0, 0, 0, 0, 0x1f, 0xca, 0, 0, 0x2d, 0xea, 0, 1];
        let request = DropHeldItems::decode(&packet).unwrap();
        assert_eq!(request.position, (8138, 11754, 0));
        assert_eq!(request.flags, 1);
        assert!(request.target.is_none());
        assert_eq!(request.encode(), packet);
        let mut invalid = packet;
        invalid[11] = 8;
        assert!(DropHeldItems::decode(&invalid).is_err());
        invalid[11] = 5;
        assert!(DropHeldItems::decode(&invalid).is_err());
    }
    use super::*;

    #[test]
    fn a_clients_equip_is_a_player_and_two_item_ids() {
        let mut body = vec![0, 0];
        body.extend_from_slice(&(-1i32).to_be_bytes());
        body.extend_from_slice(&7i32.to_be_bytes());
        assert_eq!(
            EquipRequest::decode(&body).unwrap(),
            EquipRequest {
                player: 0,
                primary: -1,
                secondary: 7
            }
        );
        // The capture: player 0, nothing in either hand.
        assert!(EquipRequest::decode(&[0, 0, 255, 255, 255, 255, 255, 255, 255, 255]).is_ok());
    }

    #[test]
    fn sync_clothing_is_a_counted_list_of_garments_each_ending_in_a_zero_patch_count() {
        let garment = WornGarment {
            item_id: 5,
            detached: false,
            item_type: "Base.Belt".to_owned(),
            location: "Belt".to_owned(),
            texture_choice: 1,
            base_texture: 2,
            tint: [1.0, 0.5, 0.25, 1.0],
        };
        let body = encode_sync_clothing(3, std::slice::from_ref(&garment));
        assert_eq!(decode_clothing_request(&body).unwrap(), (3, vec![(5, "Belt".into())]));
        let mut patched = body.clone();
        *patched.last_mut().unwrap() = 1;
        patched.extend([1, 4, 2, 0]);
        assert_eq!(decode_clothing_request(&patched), decode_clothing_request(&body));
        for end in 0..patched.len() {
            assert!(decode_clothing_request(&patched[..end]).is_err());
        }
        patched.push(0);
        assert!(decode_clothing_request(&patched).is_err());
        assert!(decode_clothing_request(&[0, 0, 255]).is_err());
        // player 3, count 1, id 5, two strings, two i32, four f32, patch count 0
        assert_eq!(body.len(), 2 + 1 + 4 + (2 + 9) + (2 + 4) + 4 + 4 + 16 + 1);
        assert_eq!(&body[..3], [0, 3, 1]);
        assert_eq!(*body.last().unwrap(), 0);
        assert_eq!(encode_sync_clothing(3, &[]), [0, 3, 0], "nothing worn");
    }

    #[test]
    fn the_servers_equip_has_statuses_and_sized_items() {
        let item = [1u8, 2, 3];
        let body = encode_equip(4, Some(&item), Secondary::SameAsPrimary);
        assert_eq!(body, [0, 4, 1, 0, 0, 0, 3, 1, 2, 3, 0, 2]);
        assert_eq!(encode_equip(4, None, Secondary::Nothing), [0, 4, 0, 0]);
        assert_eq!(
            encode_equip(4, None, Secondary::Item(&item)),
            [0, 4, 0, 1, 0, 0, 0, 3, 1, 2, 3, 0]
        );

        // In-world frame 9719. The bottle has a component block inside its
        // framed item, followed by hasVisual and the secondary status.
        let hex = "0000010000003c0580ff435596cb4006002000000000000200000011000200c0000b426f74746c65476c6173730000001200090101000c426173652e4375726163616f0000";
        let captured: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect();
        assert_eq!(
            encode_equip(0, Some(&captured[7..67]), Secondary::Nothing),
            captured
        );
    }
}
