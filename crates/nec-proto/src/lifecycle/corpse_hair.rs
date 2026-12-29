use std::{borrow::Cow, ops::Range};

use super::DeadBody;
use crate::writer::{put_i32, put_utf};
use crate::{DecodeError, Reader};

pub(super) struct HumanVisualHair {
    flags_at: usize,
    field: Range<usize>,
    model: Option<String>,
}

impl HumanVisualHair {
    pub(super) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let flags_at = reader.consumed();
        let flags = reader.u8()?;
        for bit in [4, 2, 8] {
            if flags & bit != 0 {
                reader.take(3)?;
            }
        }
        reader.take(3)?; // bodyHair, skinTexture, zombieRotStage
        for bit in [64, 16] {
            if flags & bit != 0 {
                reader.utf()?;
            }
        }
        let start = reader.consumed();
        let model = (flags & 32 != 0).then(|| reader.utf()).transpose()?;
        let field = start..reader.consumed();
        Ok(Self {
            flags_at,
            field,
            model,
        })
    }
}

fn zombie_hair(head: &[u8]) -> Option<(bool, HumanVisualHair)> {
    let mut reader = Reader::new(head);
    if reader.take(2).ok()? != [1, 11] {
        return None;
    }
    reader.take(24).ok()?; // offsets, position, direction
    if reader.bool().ok()? {
        crate::table::read(&mut reader).ok()?;
    }
    let female = reader.bool().ok()?;
    if !reader.bool().ok()? || reader.bool().ok()? {
        return None; // wasZombie, isAnimal
    }
    reader.take(8).ok()?; // object ID, server flag, outfit ID
    if reader.bool().ok()? {
        let length = crate::player::survivor_desc_length(&head[reader.consumed()..])?;
        reader.take(length).ok()?;
    }
    if reader.u8().ok()? != 0 {
        return None;
    }
    Some((female, HumanVisualHair::read(&mut reader).ok()?))
}

impl DeadBody<'_> {
    /// Replace an unresolved corpse hair model only in the outgoing saved appearance.
    /// The resolver's `None` preserves valid names and unavailable registries.
    pub fn resolve_saved_zombie_hair<'a, 'model>(
        appearance: &'a [u8],
        resolve: impl FnOnce(bool, Option<&str>) -> Option<&'model str>,
    ) -> Cow<'a, [u8]> {
        let mut reader = Reader::new(appearance);
        let head = reader
            .i32()
            .ok()
            .and_then(|length| usize::try_from(length).ok())
            .and_then(|length| reader.take(length).ok());
        let Some(head) = head else {
            return Cow::Borrowed(appearance);
        };
        let Some((female, hair)) = zombie_hair(head) else {
            return Cow::Borrowed(appearance);
        };
        let Some(model) = resolve(female, hair.model.as_deref()) else {
            return Cow::Borrowed(appearance);
        };
        if super::human_visual_length(&head[hair.flags_at..]).is_none() {
            return Cow::Borrowed(appearance);
        }
        if i16::try_from(model.len()).is_err() {
            return Cow::Borrowed(appearance);
        }
        let new_head_size = head.len() - hair.field.len() + 2 + model.len();
        let Ok(new_head_length) = i32::try_from(new_head_size) else {
            return Cow::Borrowed(appearance);
        };

        let rest = reader.rest();
        let mut out = Vec::with_capacity(4 + new_head_size + rest.len());
        put_i32(&mut out, new_head_length);
        out.extend_from_slice(&head[..hair.flags_at]);
        out.push(head[hair.flags_at] | 32); // hair name present
        out.extend_from_slice(&head[hair.flags_at + 1..hair.field.start]);
        put_utf(&mut out, model);
        out.extend_from_slice(&head[hair.field.end..]);
        out.extend_from_slice(rest);
        Cow::Owned(out)
    }
}
