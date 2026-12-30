//! The player lifecycle packets of `M5-ZOMBIES.md` 6d: what a `CreatePlayer` request
//! describes (worn items, visual, traits), `PlayerDeath` (22) and `AddCorpseToMap` (131).

use crate::classes::ItemVisual;
use crate::writer::{put_f32, put_i32, put_utf};

/// Stock `AddBlood`: impact position, splat type, and the receiving square.
pub fn encode_floor_blood(position: [f32; 3], splat_type: i32) -> Vec<u8> {
    let mut body = Vec::with_capacity(28);
    for coordinate in position {
        put_f32(&mut body, coordinate);
    }
    put_i32(&mut body, splat_type);
    for coordinate in position {
        put_f32(&mut body, coordinate.floor());
    }
    body
}
use crate::{DecodeError, Reader};

mod corpse_hair;
mod grooming;
pub use grooming::Grooming;

/// Stock `AttackCollisionCheck` (173) is sent once at attack impact, including misses.
pub struct AttackCollisionCheck {
    pub slot: i16,
    pub weapon: i32,
    pub hit_count: i32,
    pub aim_at_floor: bool,
    pub shove: bool,
}

impl AttackCollisionCheck {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let slot = reader.i16()?;
        let weapon = reader.i32()?;
        let hit_count = reader.i32()?;
        let flags = reader.i16()?;
        reader.finish()?;
        Ok(Self {
            slot,
            weapon,
            hit_count,
            aim_at_floor: flags & 1 != 0,
            shove: flags & 2 != 0,
        })
    }
}

/// One row of the request's `WornItems.save`: a **description**, not an inventory link.
/// `location` is a resource location such as `base:shirt`.
#[derive(Debug, Clone, PartialEq)]
pub struct WornItemDesc {
    pub location: String,
    pub item_type: String,
    pub texture: String,
    pub color: [f32; 4],
    pub base_texture: i32,
    pub texture_choice: i32,
    pub tint: [f32; 4],
}

impl WornItemDesc {
    fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let location = reader.utf()?;
        let item_type = reader.utf()?;
        let texture = reader.utf()?;
        let mut color = [0.0; 4];
        for value in &mut color {
            *value = reader.f32()?;
        }
        let base_texture = reader.i32()?;
        let texture_choice = reader.i32()?;
        let mut tint = [0.0; 4];
        for value in &mut tint {
            *value = reader.f32()?;
        }
        Ok(Self {
            location,
            item_type,
            texture,
            color,
            base_texture,
            texture_choice,
            tint,
        })
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        put_utf(out, &self.location);
        put_utf(out, &self.item_type);
        put_utf(out, &self.texture);
        for value in self.color {
            put_f32(out, value);
        }
        put_i32(out, self.base_texture);
        put_i32(out, self.texture_choice);
        for value in self.tint {
            put_f32(out, value);
        }
    }

    /// The `ItemVisual` this garment is worn with: the tint (**always**: the client reads
    /// `visu.tint` without a null check, `M5-ZOMBIES.md` 6c7, and its own default is white), the
    /// base texture and the texture choice (when set).
    pub fn visual(&self, full_type: &str, clothing_item: &str) -> ItemVisual {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        ItemVisual {
            full_type: full_type.to_owned(),
            clothing_item_name: clothing_item.to_owned(),
            tint: Some([byte(self.tint[0]), byte(self.tint[1]), byte(self.tint[2])]),
            base_texture: (self.base_texture >= 0).then_some(self.base_texture as i8),
            texture_choice: (self.texture_choice >= 0).then_some(self.texture_choice as i8),
            ..ItemVisual::default()
        }
    }
}

/// `CreatePlayer` request rows 4 to 7, after the `SurvivorDesc`: the worn items, the
/// `HumanVisual` bytes (echoed back verbatim) and the traits.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreatePlayerTail {
    pub worn: Vec<WornItemDesc>,
    pub visual: Vec<u8>,
    pub traits: Vec<String>,
}

impl CreatePlayerTail {
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let count = reader.i16()?;
        if count < 0 {
            return Err(DecodeError::BadItem("worn item count"));
        }
        let mut worn = Vec::new();
        for _ in 0..count {
            worn.push(WornItemDesc::read(&mut reader)?);
        }
        let rest = reader.rest();
        let length = human_visual_length(rest).ok_or(DecodeError::UnexpectedEnd)?;
        let visual = rest[..length].to_vec();
        let mut reader = Reader::new(&rest[length..]);
        let traits_count = reader.i16()?.max(0);
        let mut traits = Vec::new();
        for _ in 0..traits_count {
            traits.push(reader.utf()?);
        }
        Ok(Self {
            worn,
            visual,
            traits,
        })
    }
}

/// Length of the `HumanVisual.save` record at the front of `bytes` (26 rows).
pub fn human_visual_length(bytes: &[u8]) -> Option<usize> {
    let mut r = Reader::new(bytes);
    corpse_hair::HumanVisualHair::read(&mut r).ok()?;
    for _ in 0..3 {
        let count = r.u8().ok()? as usize;
        r.take(count).ok()?;
    }
    let visuals = r.u8().ok()?;
    for _ in 0..visuals {
        ItemVisual::read(&mut r).ok()?;
    }
    r.utf().ok()?; // non-attached hair
    let flags2 = r.u8().ok()?;
    for bit in [4u8, 2] {
        if flags2 & bit != 0 {
            r.take(3).ok()?;
        }
    }
    Some(r.consumed())
}

/// Preserve established hair, colors, wounds and attached visuals. Only
/// washing actions may remove stains that were already saved.
pub fn merge_human_stains(saved: &[u8], reported: &[u8]) -> Option<Vec<u8>> {
    fn layers(bytes: &[u8]) -> Option<(usize, [&[u8]; 2], usize)> {
        if human_visual_length(bytes)? != bytes.len() {
            return None;
        }
        let mut r = Reader::new(bytes);
        corpse_hair::HumanVisualHair::read(&mut r).ok()?;
        let start = r.consumed();
        let mut layers = [&[][..]; 2];
        for layer in &mut layers {
            let count = r.u8().ok()?;
            if count > 18 {
                return None;
            }
            *layer = r.take(count.into()).ok()?;
        }
        Some((start, layers, r.consumed()))
    }
    let (start, old, end) = layers(saved)?;
    let (_, new, rest) = layers(reported)?;
    // HumanVisual resolves unset hair and beard lazily on the client.
    // Adopt its first resolved appearance for a blank profile only, never
    // new holes, body overlays, a replacement skin texture or a rot stage.
    if saved == default_visual() && reported[0] & !0x3e == 0 {
        let colors = (reported[0] & 0x0e).count_ones() as usize;
        let mut tail = Reader::new(&reported[rest..]);
        let holes = tail.u8().ok()?;
        if reported.get(1 + 3 * colors..4 + 3 * colors) == saved.get(1..4)
            && holes <= 18
            && tail.take(holes.into()).ok()?.iter().all(|&b| b == 0)
            && tail.u8().ok()? == 0
        {
            return Some(reported.to_vec());
        }
    }
    let mut out = saved[..start].to_vec();
    for (a, b) in old.into_iter().zip(new) {
        let len = a.len().max(b.len());
        out.push(len as u8);
        for i in 0..len {
            out.push(a.get(i).copied().unwrap_or(0).max(b.get(i).copied().unwrap_or(0)));
        }
    }
    out.extend_from_slice(&saved[end..]);
    Some(out)
}

/// Mark one hole in the packed stock visual without changing the other fields.
pub fn with_human_visual_hole(bytes: &[u8], part: usize) -> Option<Vec<u8>> {
    with_human_visual_mark(bytes, 2, part, |_| u8::MAX)
}

/// Health-panel removal only clears the selected skin mark, never worn items.
pub fn clear_human_visual_stain(bytes: &[u8], part: usize, dirt: bool) -> Option<Vec<u8>> {
    with_human_visual_mark(bytes, usize::from(dirt), part, |_| 0)
}

pub fn with_human_visual_stain(bytes: &[u8], part: usize, dirt: bool) -> Option<Vec<u8>> {
    with_human_visual_mark(bytes, usize::from(dirt), part, |stain| {
        ((f32::from(stain) / 255.0 + 0.05).min(1.0) * 255.0) as u8
    })
}

fn with_human_visual_mark(bytes: &[u8], layer: usize, part: usize, update: impl FnOnce(u8) -> u8) -> Option<Vec<u8>> {
    if part >= 18 || human_visual_length(bytes)? != bytes.len() {
        return None;
    }
    let mut reader = Reader::new(bytes);
    corpse_hair::HumanVisualHair::read(&mut reader).ok()?;
    for _ in 0..layer {
        let count = usize::from(reader.u8().ok()?);
        reader.take(count).ok()?;
    }
    let start = reader.consumed();
    let count = usize::from(reader.u8().ok()?);
    let mut marks = reader.take(count).ok()?.to_vec();
    marks.resize(count.max(18), 0);
    marks[part] = update(marks[part]);
    let mut out = bytes[..start].to_vec();
    out.push(marks.len() as u8);
    out.extend(marks);
    out.extend_from_slice(&bytes[reader.consumed()..]);
    Some(out)
}

/// `PlayerDeath` (22), `DeadPlayerPacket`: the client writes eight rows, the extra one
/// being `ObjectID.save` (one byte) after the position. The same bytes are what the
/// server relays.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerDeath {
    pub position: [f32; 3],
    /// The dead body's `ObjectID`: **three bytes**, `i16` id and a `u8` type, like a
    /// `CharacterID` (the client's parser reads it second, as the write rows say; a one-byte
    /// guess made it read the killer's type from the wrong byte: live, index 192 and 238).
    pub object_id: Option<(i16, u8)>,
    pub character: (i16, u8),
    pub killer: (i16, u8),
    pub angle: f32,
    pub fall_on_front: bool,
    pub reanimate_time: f32,
    pub index: i16,
}

impl PlayerDeath {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(payload);
        let position = [r.f32()?, r.f32()?, r.f32()?];
        // 12 + 3 + 3 + 4 + 1 + 4 + 2 = 29 without the object id row, 32 with.
        let object_id = if payload.len() >= 32 {
            Some((r.i16()?, r.u8()?))
        } else {
            None
        };
        let character = (r.i16()?, r.u8()?);
        let killer = (r.i16()?, r.u8()?);
        let angle = r.f32()?;
        let fall_on_front = r.bool()?;
        let reanimate_time = r.f32()?;
        let index = r.i16()?;
        r.finish()?;
        Ok(Self {
            position,
            object_id,
            character,
            killer,
            angle,
            fall_on_front,
            reanimate_time,
            index,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32);
        for v in self.position {
            put_f32(&mut out, v);
        }
        if let Some((id, kind)) = self.object_id {
            out.extend_from_slice(&id.to_be_bytes());
            out.push(kind);
        }
        for (id, kind) in [self.character, self.killer] {
            out.extend_from_slice(&id.to_be_bytes());
            out.push(kind);
        }
        put_f32(&mut out, self.angle);
        out.push(u8::from(self.fall_on_front));
        put_f32(&mut out, self.reanimate_time);
        out.extend_from_slice(&self.index.to_be_bytes());
        out
    }
}

/// `AddCorpseToMap` (131): the header only; the `IsoDeadBody` that follows is relayed
/// as the bytes it arrived in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorpseHeader {
    pub object_id: (i16, u8),
    pub online_id: i16,
    pub x: i32,
    pub y: i32,
    pub z: i8,
}

impl CorpseHeader {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(payload);
        Ok(Self {
            object_id: (r.i16()?, r.u8()?),
            online_id: r.i16()?,
            x: r.i32()?,
            y: r.i32()?,
            z: r.u8()? as i8,
        })
    }
}

/// `ZombieHitPlayer` (159), `ZombieHitPlayerPacket`: a zombie's owner reports a bite on
/// a player. **There is no damage number in it**: the server's `Bite.process` derives
/// the wound, so what a server can read is who bit whom, with what outcome, and where.
#[derive(Debug, Clone, PartialEq)]
pub struct ZombieHit {
    pub zombie: i16,
    pub kind: u8,
    pub character_flags: i16,
    pub character_reaction: String,
    pub player_reaction: String,
    pub zombie_reaction: String,
    pub zombie_flags: i16,
    pub attack_outcome: String,
    pub attack_position: String,
    /// The bitten player (`Player.parse`: its online id).
    pub target: i16,
    pub target_character_flags: i16,
    pub bite_flags: i16,
    pub hit_direction: f32,
    pub hit_reaction: String,
    pub body_part: i8,
}

impl ZombieHit {
    /// `M5-ZOMBIES.md` 6c2: the wielder (`hit.Zombie`: `CharacterID`, `Character`, zombie flags,
    /// outcome, position), the target (`hit.Player`: `CharacterID`, `Character`, `i16` flags, three
    /// `f32`, the attack type, `AttackVars` with its two hit lists, a third hit list) and the
    /// `Bite`. Read forward; the hit lists are skipped (their entries are read to move on, not kept).
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(payload);
        let zombie = r.i16()?;
        let kind = r.u8()?;
        let character_flags = r.i16()?;
        let character_reaction = r.utf()?;
        let player_reaction = r.utf()?;
        let zombie_reaction = r.utf()?;
        let zombie_flags = r.i16()?;
        let attack_outcome = r.utf()?;
        let attack_position = r.utf()?;
        let (target, _, _, target_character_flags) = read_hit_player(&mut r)?;
        // Bite
        let bite_flags = r.i16()?;
        let hit_direction = r.f32()?;
        let hit_reaction = r.utf()?;
        let body_part = r.u8()? as i8;
        r.finish()?;
        Ok(Self {
            zombie,
            kind,
            character_flags,
            character_reaction,
            player_reaction,
            zombie_reaction,
            zombie_flags,
            attack_outcome,
            attack_position,
            target,
            target_character_flags,
            bite_flags,
            hit_direction,
            hit_reaction,
            body_part,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(self.zombie.to_be_bytes());
        out.push(self.kind);
        out.extend(self.character_flags.to_be_bytes());
        for text in [
            &self.character_reaction,
            &self.player_reaction,
            &self.zombie_reaction,
        ] {
            put_utf(&mut out, text);
        }
        out.extend(self.zombie_flags.to_be_bytes());
        put_utf(&mut out, &self.attack_outcome);
        put_utf(&mut out, &self.attack_position);
        write_hit_player_pose(&mut out, self.target, self.target_character_flags);
        out.extend(self.bite_flags.to_be_bytes());
        put_f32(&mut out, self.hit_direction);
        put_utf(&mut out, &self.hit_reaction);
        out.push(self.body_part as u8);
        out
    }
}

/// A hit.Player target with no active attack, used for server-owned hits.
pub fn write_empty_hit_player(out: &mut Vec<u8>, id: i16) {
    write_hit_player_pose(out, id, 0);
}

/// AnimalAttackState serializes the affected player's post-contact reaction.
pub fn write_animal_hit_player(out: &mut Vec<u8>, id: i16, knockdown: bool) {
    write_hit_player_fields(out, id, if knockdown { 16 } else { 0 }, "HitReaction", 1.0, 9);
}

fn write_hit_player_pose(out: &mut Vec<u8>, id: i16, flags: i16) {
    write_hit_player_fields(out, id, flags, "", 0.0, 0);
}

/// VehicleHit.set supplies a neutral player. Player.process applies both
/// fields to the character, and AttackType.NONE is 9 (zero means BITE).
pub(crate) fn write_vehicle_player(out: &mut Vec<u8>, id: i16, flags: i16, reaction: &str) {
    write_hit_player_fields(out, id, flags, reaction, 1.0, 9);
}

fn write_hit_player_fields(
    out: &mut Vec<u8>, id: i16, flags: i16, reaction: &str, speed: f32, attack_type: u8,
) {
    out.extend(id.to_be_bytes());
    out.push(1);
    out.extend(flags.to_be_bytes());
    put_utf(out, reaction);
    for _ in 0..2 {
        put_utf(out, "");
    }
    out.extend(0_i16.to_be_bytes());
    put_f32(out, 0.0); // charge
    put_f32(out, 0.0); // aiming
    put_f32(out, speed);
    out.push(attack_type);
    out.push(0); // AttackVars flags
    out.extend([0, 0, 0]); // no target on ground
    put_f32(out, 0.0);
    put_i32(out, 0);
    out.extend([0, 0, 0]); // empty hit lists
}

/// `PlayerHit` (152): what a player's swing arrives as (`M5-ZOMBIES.md` 6c4). Decoded from real
/// captures, where the spec's field table is short in two places (see `docs/M5-STATUS.md`
/// round 10): the per-entry `i32` is the **wire id** (156 for a zombie, 153 for a square, 154 for
/// an object), not an enum ordinal, and each entry starts with the full `hit.Player` block
/// (`CharacterID`, `Character`, flags, three `f32`, attack type, `AttackVars` with its hit lists),
/// not only `i16` + `Weapon`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerHit {
    /// The header's `ConnectionPlayer`.
    pub player: i16,
    pub weapon: i32,
    pub entries: Vec<PlayerHitEntry>,
}

/// One `Hit` (9 fields): `hitForce`, direction, `hitHead`, legs, ignore-damage, remove-knife,
/// `hitDamage`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwingHit {
    pub force: f32,
    pub direction: (f32, f32),
    pub hit_head: i8,
    pub hit_legs: bool,
    pub ignore_damage: bool,
    pub is_miss: bool,
    pub remove_knife: bool,
    pub damage: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerHitEntry {
    /// This entry's original bytes, including its wire ID.
    pub wire_range: std::ops::Range<usize>,
    wire_hits: std::ops::Range<usize>,
    wire_target_reaction: std::ops::Range<usize>,
    /// The attacker as the entry's `hit.Player` names it.
    pub attacker: i16,
    /// `DoShove` without `AimAtFloor`: a shove rather than a stomp.
    pub standing_shove: bool,
    pub knife_death: bool,
    pub stomp: bool,
    pub aim_at_floor: bool,
    pub critical: bool,
    stomp_animation: bool,
    /// The weapon item id (`Weapon`, one `i32`, after the `hit.Player` block).
    pub weapon: i32,
    pub hits: Vec<SwingHit>,
    pub target: HitTarget,
}

impl PlayerHitEntry {
    /// A floor shove only damages a prone player when the stomp animation connects.
    pub fn player_reaction_only(&self) -> bool {
        self.standing_shove
            || self.stomp
                && !(self.stomp_animation
                    && matches!(self.target, HitTarget::Player { character_flags, .. }
                        if character_flags & 0x20 != 0))
    }

    fn append_hits(&self, out: &mut Vec<u8>, payload: &[u8], reaction_only: bool) {
        out.extend_from_slice(&payload[self.wire_range.start..self.wire_hits.start - 1]);
        out.push(self.hits.len() as u8);
        for hit in &self.hits {
            put_f32(out, hit.force);
            put_f32(out, hit.direction.0);
            put_f32(out, hit.direction.1);
            out.extend([
                hit.hit_head as u8,
                u8::from(hit.hit_legs),
                u8::from(reaction_only || hit.ignore_damage),
                u8::from(hit.is_miss),
                u8::from(!reaction_only && hit.remove_knife),
            ]);
            put_f32(out, if reaction_only { 0.0 } else { hit.damage });
        }
    }

    /// Keep the native animal id and tracers after replacing the rolled hit list.
    pub fn append_animal_relay(&self, out: &mut Vec<u8>, payload: &[u8]) {
        debug_assert!(matches!(self.target, HitTarget::Animal(_)));
        self.append_hits(out, payload, false);
        out.extend_from_slice(&payload[self.wire_hits.end..self.wire_range.end]);
    }

    /// Write a player-targeted relay using the victim's current server position.
    pub fn append_player_relay(
        &self,
        out: &mut Vec<u8>,
        payload: &[u8],
        position: (f32, f32, f32),
    ) {
        let HitTarget::Player {
            fall: (_, _, _, angle),
            character_flags,
            ..
        } = self.target
        else {
            return;
        };
        let fall_start = self.wire_range.end - 16;
        self.append_hits(out, payload, self.player_reaction_only());
        // PlayerHitPlayerPacket.process refreshes the target after hitConsequences.
        // Echoing the pre-hit reaction clears the animation in postProcess.
        if character_flags & 0x10 == 0 && self.hits.iter().any(|hit| !hit.is_miss) {
            out.extend_from_slice(&payload[self.wire_hits.end..self.wire_target_reaction.start]);
            put_utf(out, "HitReaction");
            out.extend_from_slice(&payload[self.wire_target_reaction.end..fall_start]);
        } else {
            out.extend_from_slice(&payload[self.wire_hits.end..fall_start]);
        }
        put_f32(out, position.0);
        put_f32(out, position.1);
        put_f32(out, position.2.floor());
        put_f32(out, angle);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HitTarget {
    Square([f32; 3]),
    Object {
        position: [f32; 3],
        index: i32,
    },
    Vehicle(i16),
    Animal(i16),
    Zombie {
        id: i16,
        character_flags: i16,
        reaction: String,
        attack_outcome: String,
        attack_position: String,
        fall: (f32, f32, f32, f32),
    },
    Player {
        id: i16,
        fall: (f32, f32, f32, f32),
        character_flags: i16,
    },
    Other,
}

impl PlayerHit {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(payload);
        let player = r.i16()?;
        let weapon = r.i32()?;
        let count = r.u8()? as i8;
        if !(0..=100).contains(&count) {
            return Err(DecodeError::BadItem("PlayerHit entry count"));
        }
        let mut entries = Vec::new();
        for _ in 0..count {
            let entry_start = r.consumed();
            let kind = r.i32()?;
            let (attacker, player_flags, attacker_reaction, _) = read_hit_player(&mut r)?;
            let knife_death = attacker_reaction == "KnifeDeath";
            let weapon = r.i32()?;
            let hit_count = r.u8()? as i8;
            if !(0..=100).contains(&hit_count) {
                return Err(DecodeError::BadItem("PlayerHit hit count"));
            }
            let hits_start = r.consumed();
            let mut hits = Vec::new();
            for _ in 0..hit_count {
                hits.push(SwingHit {
                    force: r.f32()?,
                    direction: (r.f32()?, r.f32()?),
                    hit_head: r.u8()? as i8,
                    hit_legs: r.bool()?,
                    ignore_damage: r.bool()?,
                    is_miss: r.bool()?,
                    remove_knife: r.bool()?,
                    damage: r.f32()?,
                });
            }
            let wire_hits = hits_start..r.consumed();
            let tracers = r.u8()? as i8;
            if !(0..=100).contains(&tracers) {
                return Err(DecodeError::BadItem("PlayerHit tracer count"));
            }
            for _ in 0..tracers {
                let has_end = r.bool()?;
                let has_square = r.bool()?;
                r.f32()?;
                if has_end {
                    r.take(12)?;
                }
                if has_square {
                    r.take(9)?;
                }
            }
            let mut wire_target_reaction = 0..0;
            let target = match kind {
                153 => HitTarget::Square([r.f32()?, r.f32()?, r.f32()?]),
                154 => HitTarget::Object {
                    position: [r.f32()?, r.f32()?, r.f32()?],
                    index: r.i32()?,
                },
                155 => HitTarget::Vehicle(r.i16()?),
                158 => HitTarget::Animal(r.i16()?),
                156 => {
                    let (id, reaction, _, character_flags) = read_hit_character(&mut r, 2)?;
                    r.i16()?; // zombie flags
                    HitTarget::Zombie {
                        id,
                        character_flags,
                        reaction: if reaction.is_empty() {
                            attacker_reaction
                        } else {
                            reaction
                        },
                        attack_outcome: r.utf()?,
                        attack_position: r.utf()?,
                        fall: read_hit_fall(&mut r)?,
                    }
                }
                157 => {
                    // Character writes ID, type and flags before its first UTF field.
                    let start = r.consumed() + 5;
                    let (id, _, _, character_flags) = read_hit_player(&mut r)?;
                    let len = u16::from_be_bytes([payload[start], payload[start + 1]]);
                    wire_target_reaction = start..start + 2 + usize::from(len);
                    HitTarget::Player {
                        id,
                        fall: read_hit_fall(&mut r)?,
                        character_flags,
                    }
                }
                _ => return Err(DecodeError::BadItem("PlayerHit entry type")),
            };
            entries.push(PlayerHitEntry {
                wire_range: entry_start..r.consumed(),
                wire_hits,
                wire_target_reaction,
                attacker,
                knife_death,
                standing_shove: player_flags & 0b11 == 0b10,
                stomp: player_flags & 0b11 == 0b11,
                aim_at_floor: player_flags & 1 != 0,
                critical: player_flags & 8 != 0,
                stomp_animation: player_flags & 0x40 != 0,
                weapon,
                hits,
                target,
            });
        }
        r.finish()?;
        Ok(Self {
            player,
            weapon,
            entries,
        })
    }
}

/// `ChangeSafety` (23) names the local slot on a request and online ID on a reply.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SafetyState {
    pub enabled: bool,
    pub last: bool,
    pub cooldown: f32,
    pub toggle: f32,
}

impl Default for SafetyState {
    fn default() -> Self {
        Self {
            enabled: true,
            last: true,
            cooldown: 0.0,
            toggle: 0.0,
        }
    }
}

impl SafetyState {
    pub fn decode_request(payload: &[u8]) -> Result<i16, DecodeError> {
        let mut r = Reader::new(payload);
        let slot = r.i16()?;
        // The server acts on the toggle request and ignores the client's copy of the state.
        r.take(10)?;
        r.finish()?;
        Ok(slot)
    }

    pub(crate) fn write(self, out: &mut Vec<u8>) {
        out.push(u8::from(self.enabled));
        out.push(u8::from(self.last));
        put_f32(out, self.cooldown);
        put_f32(out, self.toggle);
    }

    pub fn encode_update(self, online_id: i16) -> Vec<u8> {
        let mut out = online_id.to_be_bytes().to_vec();
        self.write(&mut out);
        out
    }
}

pub(crate) fn read_hit_character(
    r: &mut Reader<'_>,
    kind: u8,
) -> Result<(i16, String, String, i16), DecodeError> {
    let id = r.i16()?;
    if r.u8()? != kind {
        return Err(DecodeError::BadItem("PlayerHit character type"));
    }
    let flags = r.i16()?;
    let reaction = r.utf()?;
    r.utf()?; // player reaction
    let zombie_reaction = r.utf()?;
    Ok((id, reaction, zombie_reaction, flags))
}

pub(crate) fn read_hit_player(r: &mut Reader<'_>) -> Result<(i16, i16, String, i16), DecodeError> {
    let (player, flags, zombie_reaction, character_flags, _) = read_hit_player_reaction(r)?;
    Ok((player, flags, zombie_reaction, character_flags))
}

pub(crate) fn read_hit_player_reaction(
    r: &mut Reader<'_>,
) -> Result<(i16, i16, String, i16, String), DecodeError> {
    let (player, reaction, zombie_reaction, character_flags) = read_hit_character(r, 1)?;
    let flags = r.i16()?;
    for _ in 0..3 {
        r.f32()?;
    }
    r.u8()?; // attack type
    r.u8()?; // AttackVars flags
    skip_moving_object(r)?;
    r.f32()?;
    r.i32()?;
    for _ in 0..3 {
        skip_hit_list(r)?;
    }
    Ok((player, flags, zombie_reaction, character_flags, reaction))
}

/// Stock applies the target pose and forces a standing character hit from behind to fall forward.
pub fn combat_fall_on_front(character_flags: i16) -> bool {
    character_flags & 0x08 != 0 || character_flags & 0x24 == 0x04
}

fn read_hit_fall(r: &mut Reader<'_>) -> Result<(f32, f32, f32, f32), DecodeError> {
    Ok((r.f32()?, r.f32()?, r.f32()?, r.f32()?))
}

/// `MovingObject`: `i8` type, `i16` id, and a square for types 1, 6 and 7.
fn skip_moving_object(r: &mut Reader<'_>) -> Result<(), DecodeError> {
    let kind = r.u8()? as i8;
    r.i16()?;
    if matches!(kind, 1 | 6 | 7) {
        r.i32()?;
        r.i32()?;
        r.u8()?;
    }
    Ok(())
}

/// `i8` count then that many `HitInfo` (`MovingObject`, `NetObject`, five `f32`, `i32`).
fn skip_hit_list(r: &mut Reader<'_>) -> Result<(), DecodeError> {
    let count = r.u8()? as i8;
    if !(0..=100).contains(&count) {
        return Err(DecodeError::BadItem("hit list count"));
    }
    for _ in 0..count {
        skip_moving_object(r)?;
        let net = r.u8()?;
        if net == 1 {
            r.i16()?;
            r.i32()?;
            r.i32()?;
            r.u8()?;
        }
        for _ in 0..5 {
            r.f32()?;
        }
        r.i32()?;
    }
    Ok(())
}

impl PlayerDeath {
    /// Both server death packets carry the container followed by worn and attached lists.
    pub fn encode_with_inventory(
        &self,
        inventory: &crate::item::ItemContainerData,
        worn: &[(String, i16)],
        attached: &[(String, i16)],
    ) -> Vec<u8> {
        let mut out = self.encode();
        inventory.write(&mut out);
        write_body_links(&mut out, worn);
        write_body_links(&mut out, attached);
        out
    }

    pub fn decode_with_inventory(payload: &[u8]) -> Result<(Self, CorpseInventory), DecodeError> {
        let (header, inventory) = payload
            .split_at_checked(32)
            .ok_or(DecodeError::UnexpectedEnd)?;
        let death = Self::decode(header)?;
        let mut reader = Reader::new(inventory);
        let container = crate::item::ItemContainerData::read(&mut reader)?;
        let mut read_indices = || -> Result<_, DecodeError> {
            let count = reader.u8()?;
            (0..count)
                .map(|_| Ok((reader.utf()?, reader.i16()?)))
                .collect()
        };
        let worn = read_indices()?;
        let attached = read_indices()?;
        reader.finish()?;
        Ok((
            death,
            CorpseInventory {
                container,
                worn,
                attached,
            },
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct CorpseInventory {
    pub container: crate::item::ItemContainerData,
    pub worn: Vec<(String, i16)>,
    pub attached: Vec<(String, i16)>,
}

/// Worn and attached item links of a body. Their references are slot indices in
/// the stock payload and persistent item IDs in saved records.
pub type CorpseLinks<T> = [Vec<(String, T)>; 2];

/// The IsoDeadBody record that accompanies the server's AddCorpseToMap packet.
pub struct DeadBody<'a> {
    pub position: [f32; 3],
    pub female: bool,
    /// `SurvivorDesc.save` of the dead character; `None` for a zombie, which has none here.
    pub descriptor: Option<&'a [u8]>,
    /// A body that was a zombie (`wasZombie`), and the packed `persistentOutfitId` the client
    /// dresses it from (0 for a player).
    pub was_zombie: bool,
    pub persistent_outfit_id: i32,
    /// `HumanVisual.save` of the dead character (`M5-ZOMBIES.md` 6c3: the block after the
    /// discriminator); [`default_visual`] for an ordinary corpse.
    pub visual: &'a [u8],
    pub object_id: (i16, u8),
    pub container_id: i32,
    pub inventory: &'a crate::item::ItemContainerData,
    pub worn: &'a [(String, i16)],
    pub attached: &'a [(String, i16)],
    pub fall_on_front: bool,
    pub angle: f32,
    pub death_time: f32,
    pub reanimate_time: f32,
}

pub struct SavedHumanCorpse<'a> {
    pub was_zombie: bool,
    pub death_time: f32,
    pub initial_rot: u8,
    pub rot: u8,
    visual_offset: usize,
    posture_offset: usize,
    pub position: [f32; 3],
    pub female: bool,
    pub persistent_outfit_id: i32,
    pub visual: &'a [u8],
    pub skin_texture_index: i8,
    pub fall_on_front: bool,
    pub skeleton: bool,
    pub angle: f32,
    pub fake_dead: bool,
    pub crawling: bool,
}

impl DeadBody<'_> {
    pub fn saved_human(appearance: &[u8]) -> Result<Option<SavedHumanCorpse<'_>>, DecodeError> {
        Ok(Self::read_saved_human(appearance)?.map(|(body, _)| body))
    }

    pub fn set_saved_fall_on_front(appearance: &mut [u8], front: bool) -> Result<(), DecodeError> {
        let (_, angle) = Self::read_saved_human(appearance)?
            .ok_or(DecodeError::BadItem("human corpse required"))?;
        // The flags byte and skeleton boolean immediately precede the angle.
        let flags = &mut appearance[angle - 2];
        *flags = (*flags & !1) | u8::from(front);
        Ok(())
    }

    pub fn set_saved_posture(appearance: &mut [u8], crawling: bool, fake_dead: bool) -> Result<(), DecodeError> {
        let offset = Self::saved_human(appearance)?
            .ok_or(DecodeError::BadItem("human corpse required"))?.posture_offset;
        appearance[offset..offset + 2].copy_from_slice(&[crawling.into(), fake_dead.into()]);
        Ok(())
    }

    pub fn set_saved_human_angle(appearance: &mut [u8], angle: f32) -> Result<(), DecodeError> {
        if !angle.is_finite() {
            return Err(DecodeError::BadItem("invalid landing angle"));
        }
        let (_, offset) = Self::read_saved_human(appearance)?
            .ok_or(DecodeError::BadItem("human corpse required"))?;
        appearance[offset..offset + 4].copy_from_slice(&angle.to_be_bytes());
        Ok(())
    }

    fn read_saved_human(appearance: &[u8]) -> Result<Option<(SavedHumanCorpse<'_>, usize)>, DecodeError> {
        let mut reader = Reader::new(appearance);
        let length = usize::try_from(reader.i32()?).map_err(|_| DecodeError::UnexpectedEnd)?;
        let head_bytes = reader.take(length)?;
        let Some((mut body, _)) = Self::read_human_head(head_bytes)? else {
            return Ok(None);
        };
        for _ in 0..2 {
            for _ in 0..reader.u8()? {
                reader.utf()?;
                reader.i32()?;
            }
        }
        body.death_time = reader.f32()?;
        reader.f32()?; // Scheduled reanimation time.
        body.fall_on_front = reader.u8()? & 1 != 0;
        body.skeleton = reader.bool()?;
        let angle_offset = reader.consumed();
        body.angle = reader.f32()?;
        body.initial_rot = reader.u8()?;
        reader.u8()?; // Animal rot stage.
        reader.utf()?;
        reader.utf()?;
        body.posture_offset = reader.consumed();
        body.crawling = reader.bool()?;
        body.fake_dead = reader.bool()?;
        Ok(Some((body, angle_offset)))
    }

    fn read_human_head(head_bytes: &[u8]) -> Result<Option<(SavedHumanCorpse<'_>, usize)>, DecodeError> {
        let mut head = Reader::new(head_bytes);
        if head.take(2)? != [1, 11] {
            return Err(DecodeError::BadItem("corpse class"));
        }
        head.take(8)?;
        let position = [head.f32()?, head.f32()?, head.f32()?];
        head.i32()?;
        if head.bool()? {
            crate::table::read(&mut head)?;
        }
        let female = head.bool()?;
        let was_zombie = head.bool()?;
        if head.bool()? {
            return Ok(None);
        }
        head.take(4)?; // Object ID and server flag.
        let persistent_outfit_id = head.i32()?;
        if head.bool()? {
            let length = crate::player::survivor_desc_length(&head_bytes[head.consumed()..])
                .ok_or(DecodeError::UnexpectedEnd)?;
            head.take(length)?;
        }
        if head.u8()? != 0 {
            return Err(DecodeError::BadItem("corpse visual type"));
        }
        let length = human_visual_length(&head_bytes[head.consumed()..])
            .ok_or(DecodeError::UnexpectedEnd)?;
        let visual = head.take(length)?;
        let flags = visual[0];
        let skin_offset = 2 + 3 * (flags & (4 | 2 | 8)).count_ones() as usize;
        let skin_texture_index = visual[skin_offset] as i8;
        Ok(Some((SavedHumanCorpse {
            was_zombie,
            death_time: 0.0,
            initial_rot: 0,
            rot: visual[skin_offset + 1],
            visual_offset: head.consumed() - visual.len(),
            posture_offset: 0,
            position,
            female,
            persistent_outfit_id,
            visual,
            skin_texture_index,
            fall_on_front: false,
            skeleton: false,
            angle: 0.0,
            fake_dead: false,
            crawling: false,
        }, head.consumed())))
    }

    /// Edit only the stock human decay fields. The inventory is a separate
    /// store row and must be cleared in the same commit as skeletonization.
    pub fn decay_human(
        appearance: &mut Vec<u8>,
        death_time: f32,
        stage: u8,
        skeleton_skin: Option<u8>,
    ) -> Result<(), DecodeError> {
        let (body, angle) = Self::read_saved_human(appearance)?
            .ok_or(DecodeError::BadItem("human corpse required"))?;
        let flags = body.visual[0];
        let visual = 4 + body.visual_offset;
        let skin = visual + 2 + 3 * (flags & 14).count_ones() as usize;
        let head_len = i32::from_be_bytes(appearance[..4].try_into().unwrap()) as usize;
        let tail = angle - 10;
        appearance[tail..tail + 4].copy_from_slice(&death_time.to_be_bytes());
        appearance[skin + 1] = stage;
        if let Some(texture) = skeleton_skin {
            // Drop worn/attached links and the optional beard and hair strings.
            let mut reader = Reader::new(&appearance[skin + 2..]);
            if flags & 64 != 0 { reader.utf()?; }
            let start = skin + 2 + reader.consumed();
            for bit in [16, 32] {
                if flags & bit != 0 { reader.utf()?; }
            }
            let end = skin + 2 + reader.consumed();
            appearance[angle - 1] = 1;
            appearance[skin] = texture;
            appearance[visual] &= !(16 | 32);
            appearance.splice(4 + head_len..tail, [0, 0]);
            appearance.drain(start..end);
            appearance[..4].copy_from_slice(&((head_len - (end - start)) as i32).to_be_bytes());
        }
        Ok(())
    }

    /// Decode the body embedded in a stored human corpse item. The durable
    /// ground representation keeps the inventory separate from its appearance.
    pub fn from_human_corpse_item(
        item: &crate::item::ItemRecord,
    ) -> Result<(Vec<u8>, crate::item::ItemContainerData), DecodeError> {
        let data = item.stored_corpse_data()
            .ok_or(DecodeError::BadItem("missing stored corpse data"))?;
        let mut saved = vec![1, 11];
        saved.extend_from_slice(data);
        let (_, visual_end) = Self::read_human_head(&saved)?
            .ok_or(DecodeError::BadItem("human corpse required"))?;
        let mut reader = Reader::new(&saved[visual_end..]);
        if !reader.bool()? {
            return Err(DecodeError::BadItem("stored corpse inventory missing"));
        }
        reader.i32()?;
        let head_len = visual_end + reader.consumed();
        let inventory = crate::item::ItemContainerData::read(&mut reader)?;
        let mut appearance = Vec::new();
        put_i32(&mut appearance, head_len as i32);
        appearance.extend_from_slice(&saved[..head_len]);
        for _ in 0..2 {
            let count = reader.u8()?;
            let mut links = Vec::new();
            for _ in 0..count {
                let location = reader.utf()?;
                let index = reader.i16()?;
                if let Some(record) = usize::try_from(index).ok().and_then(|index| inventory.items.get(index)) {
                    links.push((location, record.id()));
                }
            }
            appearance.push(links.len() as u8);
            for (location, id) in links {
                put_utf(&mut appearance, &location);
                put_i32(&mut appearance, id);
            }
        }
        appearance.extend_from_slice(reader.rest());
        Self::saved_human(&appearance)?.ok_or(DecodeError::BadItem("invalid human corpse"))?;
        Ok((appearance, inventory))
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.encode_head();
        self.inventory.write(&mut out);
        write_body_links(&mut out, self.worn);
        write_body_links(&mut out, self.attached);
        self.write_tail(&mut out, false, false);
        out
    }

    /// The body data around the mutable inventory. Worn and attached links name
    /// item IDs so they can be resolved against the remaining inventory on load.
    pub fn encode_appearance(&self) -> Vec<u8> {
        self.encode_appearance_with_pose(false, false)
    }

    pub fn encode_appearance_with_pose(&self, crawling: bool, fake_dead: bool) -> Vec<u8> {
        let head = self.encode_head();
        let mut out = Vec::new();
        put_i32(&mut out, head.len() as i32);
        out.extend(head);
        let saved = crate::item::saved_order(&self.inventory.items);
        for links in [self.worn, self.attached] {
            let entries: Vec<_> = links
                .iter()
                .filter_map(|(location, index)| {
                    let item = saved.get(usize::try_from(*index).ok()?)?;
                    Some((location, item.id()))
                })
                .collect();
            out.push(entries.len() as u8);
            for (location, id) in entries {
                put_utf(&mut out, location);
                put_i32(&mut out, id);
            }
        }
        self.write_tail(&mut out, crawling, fake_dead);
        out
    }

    pub fn saved_id(appearance: &[u8]) -> Result<(i16, u8), DecodeError> {
        let (_, mut head) = Self::saved_identity_reader(appearance)?;
        Ok((head.i16()?, head.u8()?))
    }

    /// Static moving object coordinates shared by animal and human bodies.
    pub fn saved_position(appearance: &[u8]) -> Result<[f32; 3], DecodeError> {
        let mut reader = Reader::new(appearance);
        let length = usize::try_from(reader.i32()?).map_err(|_| DecodeError::UnexpectedEnd)?;
        let mut head = Reader::new(reader.take(length)?);
        head.take(10)?;
        Ok([head.f32()?, head.f32()?, head.f32()?])
    }

    /// Move a saved human corpse without rebuilding its visual or item links.
    pub fn relocate_saved_human(
        mut appearance: Vec<u8>,
        position: [f32; 3],
        id: i16,
    ) -> Result<Vec<u8>, DecodeError> {
        if Self::saved_human(&appearance)?.is_none() {
            return Err(DecodeError::BadItem("human corpse required"));
        }
        let (head_start, mut head) = Self::saved_identity_reader(&appearance)?;
        let id_start = head_start + head.consumed();
        head.i16()?;
        if head.u8()? != DEAD_BODY_TYPE {
            return Err(DecodeError::BadItem("corpse object type"));
        }
        appearance[id_start..id_start + 2].copy_from_slice(&id.to_be_bytes());
        let position_start = head_start + 10; // Class header and render offsets.
        for (coordinate, field) in position
            .into_iter()
            .zip(appearance[position_start..position_start + 12].chunks_exact_mut(4))
        {
            field.copy_from_slice(&coordinate.to_be_bytes());
        }
        Ok(appearance)
    }

    fn saved_identity_reader(appearance: &[u8]) -> Result<(usize, Reader<'_>), DecodeError> {
        let mut reader = Reader::new(appearance);
        let head_len = usize::try_from(reader.i32()?).map_err(|_| DecodeError::UnexpectedEnd)?;
        let head_start = reader.consumed();
        let mut head = Reader::new(reader.take(head_len)?);
        head.take(26)?;
        if head.bool()? {
            crate::table::read(&mut head)?;
        }
        head.take(2)?; // female, zombie
        if head.bool()? {
            head.utf()?;
            head.f32()?;
            for _ in 0..head.u8()? {
                head.i32()?;
                head.utf()?;
                for _ in 0..2 {
                    head.utf()?;
                    head.take(9)?; // current value, ratio and dominant flag
                    head.utf()?; // genetic disorder
                }
            }
            for _ in 0..head.u8()? {
                head.utf()?;
            }
            head.utf()?;
            head.utf()?;
            head.f32()?;
            head.utf()?;
            head.take(12)?;
        }
        Ok((head_start, head))
    }

    pub fn saved_links(appearance: &[u8]) -> Result<CorpseLinks<i32>, DecodeError> {
        let mut reader = Reader::new(appearance);
        let head_len = usize::try_from(reader.i32()?).map_err(|_| DecodeError::UnexpectedEnd)?;
        reader.take(head_len)?;
        let mut links = [Vec::new(), Vec::new()];
        for entries in &mut links {
            let count = reader.u8()?;
            for _ in 0..count {
                entries.push((reader.utf()?, reader.i32()?));
            }
        }
        Ok(links)
    }

    /// Rebuild `IsoDeadBody.save` with the current contents, as used in a chunk.
    pub fn encode_saved(
        appearance: &[u8],
        inventory: &crate::item::ItemContainerData,
    ) -> Result<Vec<u8>, DecodeError> {
        let mut reader = Reader::new(appearance);
        let head_len = usize::try_from(reader.i32()?).map_err(|_| DecodeError::UnexpectedEnd)?;
        let head = reader.take(head_len)?;
        let mut out = head.to_vec();
        inventory.write(&mut out);
        let saved = crate::item::saved_order(&inventory.items);
        for _ in 0..2 {
            let count = reader.u8()?;
            let mut links = Vec::new();
            for _ in 0..count {
                let location = reader.utf()?;
                let id = reader.i32()?;
                if let Some(index) = saved.iter().position(|item| item.id() == id) {
                    if let Ok(index) = i16::try_from(index) {
                        links.push((location, index));
                    }
                }
            }
            write_body_links(&mut out, &links);
        }
        out.extend_from_slice(reader.rest());
        Ok(out)
    }

    fn encode_head(&self) -> Vec<u8> {
        let mut out = vec![1, 11]; // Serialize, class id of `DeadBody`
        for v in [
            0.0,
            0.0,
            self.position[0],
            self.position[1],
            self.position[2],
        ] {
            put_f32(&mut out, v);
        }
        put_i32(&mut out, 4); // forward direction: south
        out.extend([0, u8::from(self.female), u8::from(self.was_zombie), 0]); // table, female, wasZombie, isAnimal
        out.extend_from_slice(&self.object_id.0.to_be_bytes());
        out.push(self.object_id.1);
        out.push(1); // server
        put_i32(&mut out, self.persistent_outfit_id);
        match self.descriptor {
            Some(descriptor) => {
                out.push(1); // has a descriptor
                out.extend_from_slice(descriptor);
            }
            None => out.push(0),
        }
        out.push(0); // baseVisual is a HumanVisual
        out.extend_from_slice(self.visual);
        out.push(1); // has a container
        put_i32(&mut out, self.container_id);
        out
    }

    fn write_tail(&self, out: &mut Vec<u8>, crawling: bool, fake_dead: bool) {
        put_f32(out, self.death_time);
        put_f32(out, self.reanimate_time);
        out.push(u8::from(self.fall_on_front)); // flags bit 0
        out.push(0); // skeleton
        put_f32(out, self.angle);
        // IsoDeadBody records the visual's stage at death for subsequent aging.
        let initial = self.visual.first().and_then(|flags| {
            self.visual.get(3 + 3 * (flags & 14).count_ones() as usize)
        }).copied().filter(|stage| self.was_zombie && (1..=3).contains(stage)).unwrap_or(0);
        out.extend([initial, 0]);
        put_utf(out, "");
        put_utf(out, "");
        out.extend([u8::from(crawling), u8::from(fake_dead), 0]); // ragdollFall
    }
}

fn write_body_links(out: &mut Vec<u8>, links: &[(String, i16)]) {
    out.push(links.len() as u8);
    for (location, index) in links {
        put_utf(out, location);
        out.extend(index.to_be_bytes());
    }
}

/// `ObjectIDType.DeadBody` in the short form used by all three corpse packets.
pub const DEAD_BODY_TYPE: u8 = 4;

/// The all-default `HumanVisual.save` 6c3 gives for an ordinary corpse: `flags1 = 0`,
/// `bodyHair = skinTexture = zombieRotStage = 0`, the blood, dirt and holes arrays (18 bytes
/// each, with their length byte), no body visuals, an empty non-attached hair, `flags2 = 0`.
pub fn default_visual() -> Vec<u8> {
    visual_with_skin(0)
}

/// The corpse's skin texture is the index reported on the live zombie. Worn garments
/// are rendered from the inventory, independently of the human visual's body overlays.
pub fn visual_with_skin(skin_index: i8) -> Vec<u8> {
    visual_with_outfit(skin_index, &OutfitHair::default())
}

/// The hair and beard chosen by the persistent outfit's variant seed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct OutfitHair {
    pub color: Option<[u8; 3]>,
    pub model: Option<String>,
    pub beard: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct HumanVisualMarks {
    pub skin: [[u8; 18]; 3],
    pub overlays: Vec<ItemVisual>,
}

pub fn visual_with_outfit(skin_index: i8, hair: &OutfitHair) -> Vec<u8> {
    visual_with_marks(skin_index, hair, &HumanVisualMarks::default())
}

pub fn visual_with_marks(skin_index: i8, hair: &OutfitHair, marks: &HumanVisualMarks) -> Vec<u8> {
    visual_with_rot(skin_index, hair, marks, 0)
}

pub fn visual_with_rot(skin_index: i8, hair: &OutfitHair, marks: &HumanVisualMarks, stage: u8) -> Vec<u8> {
    let mut flags = 0;
    if hair.color.is_some() {
        flags |= 4 | 2;
    }
    if hair.beard.is_some() {
        flags |= 16;
    }
    if hair.model.is_some() {
        flags |= 32;
    }
    let mut out = vec![flags];
    if let Some(color) = hair.color {
        out.extend(color);
        out.extend(color);
    }
    out.extend([0, skin_index as u8, stage]);
    if let Some(beard) = &hair.beard {
        put_utf(&mut out, beard);
    }
    if let Some(model) = &hair.model {
        put_utf(&mut out, model);
    }
    for array in marks.skin {
        out.push(18);
        out.extend(array);
    }
    let overlays = &marks.overlays[..marks.overlays.len().min(127)];
    out.push(overlays.len() as u8);
    for overlay in overlays {
        overlay.write(&mut out);
    }
    out.extend([0, 0]); // nonAttachedHair ""
    out.push(0); // flags2
    out
}

/// Clear up to `limit` stained skin parts in stock BloodBodyPartType order.
/// Returns the updated visual, total parts washed, and those that had blood.
pub fn wash_human_visual(bytes: &[u8], limit: usize) -> Option<(Vec<u8>, usize, usize)> {
    if human_visual_length(bytes)? != bytes.len() {
        return None;
    }
    let mut reader = Reader::new(bytes);
    corpse_hair::HumanVisualHair::read(&mut reader).ok()?;
    let mut read_marks = || {
        let len = usize::from(reader.u8().ok()?);
        let start = reader.consumed();
        reader.take(len).ok()?;
        Some(start..reader.consumed())
    };
    let blood = read_marks()?;
    let dirt = read_marks()?;
    let mut washed = 0;
    let mut bloody = 0;
    let mut out = bytes.to_vec();
    for part in 0..blood.len().max(dirt.len()) {
        if washed == limit {
            break;
        }
        let blood_at = (part < blood.len()).then_some(blood.start + part);
        let dirt_at = (part < dirt.len()).then_some(dirt.start + part);
        let has_blood = blood_at.is_some_and(|idx| out[idx] != 0);
        let has_dirt = dirt_at.is_some_and(|idx| out[idx] != 0);
        if has_blood || has_dirt {
            washed += 1;
            bloody += usize::from(has_blood);
            for index in [blood_at, dirt_at].into_iter().flatten() {
                out[index] = 0;
            }
        }
    }
    Some((out, washed, bloody))
}

/// `AddCorpseToMap` as the server sends it: `ObjectID`, the dead player's online id, the
/// square and the body.
pub fn corpse_packet(
    object_id: (i16, u8),
    online_id: i16,
    x: i32,
    y: i32,
    z: i8,
    body: &[u8],
) -> Vec<u8> {
    let mut out = object_id.0.to_be_bytes().to_vec();
    out.push(object_id.1);
    out.extend(online_id.to_be_bytes());
    put_i32(&mut out, x);
    put_i32(&mut out, y);
    out.push(z as u8);
    out.extend_from_slice(body);
    // `IsoObject.writeToRemoteBuffer`'s tail (`M5-ZOMBIES.md` 6c3): the square, the object's
    // index in its regular object list, and whether it is also in the special or world list.
    // A corpse belongs to the static moving object list, so stock records end with -1, 0, 0.
    put_i32(&mut out, x);
    put_i32(&mut out, y);
    put_i32(&mut out, i32::from(z));
    put_i32(&mut out, -1);
    out.extend([0, 0]);
    out
}

#[cfg(test)]
mod death_tests {
    use super::*;

    #[test]
    fn a_zombie_hit_round_trips() {
        let hit = ZombieHit {
            zombie: 7,
            kind: 2,
            character_flags: 1,
            character_reaction: "a".into(),
            player_reaction: "b".into(),
            zombie_reaction: "c".into(),
            zombie_flags: 2,
            attack_outcome: "success".into(),
            attack_position: "front".into(),
            target: 0,
            target_character_flags: 0x08,
            bite_flags: 3,
            hit_direction: 1.5,
            hit_reaction: "Bite".into(),
            body_part: 4,
        };
        assert_eq!(ZombieHit::decode(&hit.encode()).unwrap(), hit);
        assert!(ZombieHit::decode(&hit.encode()[..10]).is_err());
    }

    /// A `ZombieHitPlayer` body the stock client really sent (zombie 2078 biting player 0).
    #[test]
    fn a_real_bite_decodes_to_its_zombie_target_outcome_and_bite() {
        let hex = "081e0200000000000442697465000000000007737563636573730000000001000000044269746500000000000000000000000000003f8000000900000000000000000000000000000000123f490fdc00044269746500";
        let hex: String = hex.split_whitespace().collect();
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let hit = ZombieHit::decode(&bytes).unwrap();
        assert_eq!((hit.zombie, hit.kind, hit.target), (2078, 2, 0));
        assert_eq!(hit.attack_outcome, "success");
        assert_eq!(hit.hit_reaction, "Bite");
        assert_eq!(hit.bite_flags, 0x12);
        assert!((hit.hit_direction - std::f32::consts::FRAC_PI_4).abs() < 1e-5);
    }

    #[test]
    fn a_death_carries_the_inventory_after_its_eight_rows() {
        let mut inventory = crate::item::ItemContainerData::new("none", 50);
        inventory.items.push(crate::item::ItemRecord::plain(5, 77));
        let death = PlayerDeath {
            position: [1.0, 2.0, 0.0],
            object_id: Some((6, DEAD_BODY_TYPE)),
            character: (0, 1),
            killer: (9, 2),
            angle: 0.0,
            fall_on_front: false,
            reanimate_time: 0.0,
            index: 0,
        };
        let plain = death.encode();
        let attachment = [("Blade On Back".into(), 0)];
        let with = death.encode_with_inventory(&inventory, &[], &attachment);
        assert_eq!(&with[..plain.len()], &plain[..]);
        assert_eq!(
            &with[plain.len() + inventory.encode().len()..],
            b"\x00\x01\x00\x0dBlade On Back\x00\x00"
        );
        let (_, decoded) = PlayerDeath::decode_with_inventory(&with).unwrap();
        assert_eq!(decoded.attached, attachment);
        let corpse = DeadBody {
            was_zombie: false,
            persistent_outfit_id: 0,
            position: [1.0, 2.0, 0.0],
            female: true,
            descriptor: Some(&[0, 0, 0, 1]),
            visual: &default_visual(),
            object_id: (4, DEAD_BODY_TYPE),
            container_id: 5,
            inventory: &inventory,
            worn: &[],
            attached: &[],
            fall_on_front: false,
            angle: 0.0,
            death_time: 1.0,
            reanimate_time: -1.0,
        }
        .encode();
        assert_eq!(&corpse[..2], [1, 11]);
        let packet = corpse_packet((4, DEAD_BODY_TYPE), 3, 10, 20, 0, &corpse);
        assert_eq!(CorpseHeader::decode(&packet).unwrap().x, 10);
        assert_eq!(packet[packet.len() - 6..], [255, 255, 255, 255, 0, 0]);
    }

    #[test]
    fn the_captured_zombie_death_contains_its_worn_item_and_no_padding() {
        // In-world frame 7284, ending at the attached count.
        let hex = "45c8d2f545abf48a00000000006d045c1702000001bf947cad00bf8000000000000d696e76656e746f72796d616c65000001000000010000006209dcff6dcebf7c480b001d426173652e4272696566735f536d616c6c5472756e6b735f426c61636b0000001b556e646572776561725f536d616c6c5472756e6b735f426c61636bffffff000000000000000000000002002000000000001040a76dee000000000c010014626173653a756e64657277656172626f74746f6d000000";
        let payload: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        let (death, body) = PlayerDeath::decode_with_inventory(&payload).unwrap();
        assert_eq!(death.object_id, Some((109, DEAD_BODY_TYPE)));
        assert_eq!(death.reanimate_time, -1.0);
        assert_eq!(body.container.kind, "inventorymale");
        assert_eq!(body.container.capacity, 12);
        assert_eq!(body.container.items.len(), 1);
        assert_eq!(body.worn, [("base:underwearbottom".to_owned(), 0)]);
        assert!(body.attached.is_empty());
        assert_eq!(
            death.encode_with_inventory(&body.container, &body.worn, &body.attached),
            payload
        );
    }

    #[test]
    fn a_saved_body_keeps_its_pose_and_links_to_remaining_items() {
        use crate::item::{ItemContainerData, ItemRecord};
        let mut inventory = ItemContainerData::new("inventoryfemale", 50);
        let shirt = ItemRecord::plain(41, 4_123_456);
        let pants = ItemRecord::plain(41, 4_123_457);
        let blade = ItemRecord::plain(42, 4_123_458);
        inventory.items = vec![shirt, pants.clone(), blade.clone()];
        let visual = visual_with_outfit(
            3,
            &OutfitHair {
                color: Some([156, 130, 86]),
                model: Some("RachelCurly".into()),
                beard: None,
            },
        );
        assert_eq!(
            &visual[..12],
            &[0x26, 156, 130, 86, 156, 130, 86, 0, 3, 0, 0, 11]
        );
        assert_eq!(human_visual_length(&visual), Some(visual.len()));
        let body = DeadBody {
            position: [10.4, 21.5, 1.0],
            female: true,
            descriptor: None,
            was_zombie: true,
            persistent_outfit_id: 0x123456,
            visual: &visual,
            object_id: (21, DEAD_BODY_TYPE),
            container_id: 91,
            inventory: &inventory,
            worn: &[("base:shirt".into(), 0), ("base:pants".into(), 1)],
            attached: &[("Blade On Back".into(), 2)],
            fall_on_front: true,
            angle: 0.75,
            death_time: 10.0,
            reanimate_time: -1.0,
        };
        let appearance = body.encode_appearance();
        assert_eq!(
            DeadBody::encode_saved(&appearance, &inventory).unwrap(),
            body.encode()
        );
        let mut looted = inventory.clone();
        looted.items = vec![pants.clone(), blade];
        let expected = DeadBody {
            inventory: &looted,
            worn: &[("base:pants".into(), 0)],
            attached: &[("Blade On Back".into(), 1)],
            ..body
        };
        assert_eq!(
            DeadBody::encode_saved(&appearance, &looted).unwrap(),
            expected.encode()
        );
        let mut blade_taken = looted.clone();
        blade_taken.items = vec![pants];
        let expected = DeadBody {
            inventory: &blade_taken,
            attached: &[],
            ..expected
        };
        assert_eq!(
            DeadBody::encode_saved(&appearance, &blade_taken).unwrap(),
            expected.encode()
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn visual_report_resolves_blank_hair_once_without_accepting_holes() {
        let blank = super::default_visual();
        let hair = super::OutfitHair {
            color: Some([88, 53, 34]),
            model: Some("MohawkShort".into()),
            beard: Some("Moustache".into()),
        };
        let resolved = super::visual_with_outfit(0, &hair);
        let with_hole = super::with_human_visual_hole(&resolved, 2).unwrap();
        assert_eq!(super::merge_human_stains(&blank, &with_hole).unwrap(), blank);
        assert_eq!(super::merge_human_stains(&blank, &resolved).unwrap(), resolved);
        assert_eq!(super::merge_human_stains(&resolved, &blank).unwrap(), resolved);
        assert!(super::merge_human_stains(&blank, &resolved[..5]).is_none());
    }

    #[test]
    fn saved_human_corpse_retains_drag_appearance() {
        let descriptor = crate::player::default_survivor_desc("A", "B");
        let visual = super::visual_with_skin(2);
        let mut inventory = crate::item::ItemContainerData::new("inventory", 20);
        inventory.items.push(crate::item::ItemRecord::plain(7, 42));
        let body = super::DeadBody {
            position: [10.5, 20.25, 1.0],
            female: true,
            descriptor: Some(&descriptor),
            was_zombie: false,
            persistent_outfit_id: 123,
            visual: &visual,
            object_id: (1, super::DEAD_BODY_TYPE),
            container_id: 2,
            inventory: &inventory,
            worn: &[("base:shirt".into(), 0)],
            attached: &[],
            fall_on_front: true,
            angle: 1.25,
            death_time: 10.0,
            reanimate_time: -1.0,
        };
        let mut appearance = body.encode_appearance();
        let saved = super::DeadBody::encode_saved(&appearance, &inventory).unwrap();
        let stored = crate::item::ItemRecord::fresh_human_corpse(0x130c, 2, &saved, false)
            .unwrap();
        assert_eq!(
            &stored.as_bytes()[..12],
            &[0x13, 0x0c, 0xff, 0, 0, 0, 24, 0x40, 0x02, 0, 0x20, 0x10]
        );
        let encoded_body = stored.byte_data().unwrap();
        assert_eq!(&encoded_body[..8], b"WVER\0\0\0\xfd");
        for version in [250_i32, 251, 252, 253, 254] {
            let mut payload = encoded_body.to_vec();
            payload[4..8].copy_from_slice(&version.to_be_bytes());
            let item = stored.with_byte_data(&payload).unwrap();
            let result = super::DeadBody::from_human_corpse_item(&item);
            if (251..=253).contains(&version) {
                assert_eq!(result.unwrap(), (appearance.clone(), inventory.clone()));
            } else {
                assert!(result.is_err());
            }
        }
        assert_eq!(&encoded_body[8..], &saved[2..]);
        let (stored_appearance, stored_inventory) = super::DeadBody::from_human_corpse_item(&stored)
            .unwrap();
        assert_eq!(stored_appearance, appearance);
        assert_eq!(stored_inventory, inventory);
        let skeleton = crate::item::ItemRecord::fresh_human_corpse(0x130c, 2, &saved, true)
            .unwrap();
        assert_eq!(skeleton.base_fields().unwrap().weight, Some(7.0));
        let corpse = super::DeadBody::saved_human(&appearance).unwrap().unwrap();
        assert_eq!(corpse.position, body.position);
        assert_eq!(corpse.visual, visual);
        assert_eq!(corpse.angle, body.angle);
        assert_eq!(corpse.persistent_outfit_id, body.persistent_outfit_id);
        assert!(corpse.female && corpse.fall_on_front && !corpse.skeleton && !corpse.fake_dead);

        let destination = [15.25, 30.5, 0.0];
        let moved =
            super::DeadBody::relocate_saved_human(appearance.clone(), destination, 9).unwrap();
        let moved_corpse = super::DeadBody::saved_human(&moved).unwrap().unwrap();
        assert_eq!(moved_corpse.position, destination);
        assert_eq!(moved_corpse.visual, visual);
        assert_eq!(moved_corpse.angle, body.angle);
        let mut turned = moved.clone();
        assert!(super::DeadBody::set_saved_human_angle(&mut turned, f32::NAN).is_err());
        assert_eq!(turned, moved);
        super::DeadBody::set_saved_human_angle(&mut turned, -0.75).unwrap();
        assert_eq!(super::DeadBody::saved_human(&turned).unwrap().unwrap().angle, -0.75);
        super::DeadBody::set_saved_human_angle(&mut turned, body.angle).unwrap();
        assert_eq!(turned, moved);
        assert_eq!(
            super::DeadBody::saved_id(&moved),
            Ok((9, super::DEAD_BODY_TYPE))
        );
        assert_eq!(
            super::DeadBody::saved_links(&moved),
            super::DeadBody::saved_links(&appearance),
        );

        let fake_dead = appearance.len() - 2;
        appearance[fake_dead] = 1;
        assert!(
            super::DeadBody::saved_human(&appearance)
                .unwrap()
                .unwrap()
                .fake_dead
        );
        assert!(super::DeadBody::saved_human(&appearance[..fake_dead]).is_err());
    }

    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// The tail of a `CreatePlayer` request the stock client really sent (worn items,
    /// visual and traits, trimmed to the belt and the hat).
    #[test]
    fn a_real_request_tail_decodes_worn_items_visual_and_traits() {
        let mut bytes = vec![0, 2];
        bytes.extend(hex("0009626173653a62656c74000542656c743200094974656d5f42656c743f8000003f8000003f8000003f80000000000000ffffffff3f8000003f8000003f8000003f800000"));
        bytes.extend(hex("0008626173653a68617400134861745f4261736562616c6c43617054494e54001a4974656d5f4261736562616c6c4861745f43616d6f477265656e3ea0a0a13ed0d0d13eb8b8b93f800000ffffffff000000003ea0a0a13ed0d0d13eb8b8b93f800000"));
        bytes.extend(hex("2c954040ffffffff02ff000e506f6e795461696c4272616964731200000000000000000000000000000000000012000000000000000000000000000000000000120000000000000000000000000000000000000000000695404095404000010009626173653a64656166"));
        let tail = CreatePlayerTail::decode(&bytes).unwrap();
        assert_eq!(tail.worn.len(), 2);
        assert_eq!(tail.worn[0].location, "base:belt");
        assert_eq!(tail.worn[0].item_type, "Belt2");
        assert_eq!(tail.worn[1].texture_choice, 0);
        assert!(tail.worn[1].tint[0] < 0.4);
        assert_eq!(tail.visual.len(), 93);
        assert_eq!(tail.traits, ["base:deaf"]);
        let visual = tail.worn[1].visual("Base.Hat", "Hat");
        assert_eq!(visual.tint, Some([80, 104, 92]));
        // A white garment still carries its tint: the client throws without one.
        assert_eq!(
            tail.worn[0].visual("Base.Belt2", "Belt").tint,
            Some([255, 255, 255])
        );
    }

    #[test]
    fn player_death_round_trips_with_and_without_the_object_id_row() {
        let death = PlayerDeath {
            position: [1.0, 2.0, 0.0],
            object_id: Some((7, 3)),
            character: (3, 1),
            killer: (-1, 0),
            angle: 0.5,
            fall_on_front: true,
            reanimate_time: 0.0,
            index: 2,
        };
        let bytes = death.encode();
        assert_eq!(bytes.len(), 32);
        assert_eq!(PlayerDeath::decode(&bytes).unwrap(), death);
        let mut short = bytes.clone();
        short.drain(12..15);
        let decoded = PlayerDeath::decode(&short).unwrap();
        assert_eq!(decoded.object_id, None);
        assert_eq!(decoded.character, (3, 1));
    }

    #[test]
    fn a_corpse_header_is_object_id_online_id_and_square() {
        let mut bytes = vec![0, 2, 0, 0, 5];
        bytes.extend(10_745i32.to_be_bytes());
        bytes.extend(9_412i32.to_be_bytes());
        bytes.push(0);
        bytes.extend([1, 2, 3]);
        let header = CorpseHeader::decode(&bytes).unwrap();
        assert_eq!(
            (header.online_id, header.x, header.y, header.z),
            (5, 10_745, 9_412, 0)
        );
    }
}

#[cfg(test)]
mod swing_tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len() / 2)
            .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    }

    /// A real swing: a punch that hit zombie 3355 (a `PlayerHitZombie` entry, wire id 156) and
    /// then one at a square (153), adapted from the 42.22 capture to 42.23.
    const ZOMBIE_THEN_SQUARE: &str = "000000000000020000009c0000010000000000000000000200000000000000003f615e9309090000000000000000000000000001030d1b004627833f461f4c333e9d96543f4040de3e9b8d200000006400000000013e400384beffe8c9bc5a033a00000100003e9b87f8000d1b020000000000044269746500000001000773756363657373000546524f4e54462780cd461f4ccd000000003cda0a00000000990000010000000000000000000200000000000000003f615e9309090000000000000000000000000001030d1b004627833f461f4c333e9d96543f4040de3e9b8d200000006400000000010000000000000000000000000000000000000000000046277c00461f480000000000";
    /// A real swing at an empty square.
    const SQUARE: &str = "0000098670d301000000990000010000000000000008486561644c656674000000000000000000003f879b9308000000000000000000000000000000098670d30100000000000000000000000000000000000000000000462630004614080000000000";

    #[test]
    fn a_captured_punch_names_the_zombie_and_its_damage() {
        let hit = PlayerHit::decode(&hex(ZOMBIE_THEN_SQUARE)).unwrap();
        assert_eq!(hit.player, 0);
        let [swing, square] = hit.entries.as_slice() else {
            panic!("expected zombie and square hits");
        };
        let HitTarget::Zombie {
            id,
            attack_outcome,
            attack_position,
            fall,
            ..
        } = &swing.target
        else {
            panic!("expected a zombie hit");
        };
        assert_eq!(*id, 3355);
        assert!(matches!(square.target, HitTarget::Square(_)));
        assert_eq!(swing.hits.len(), 1);
        assert!(
            (swing.hits[0].damage - 0.304).abs() < 0.001,
            "{:?}",
            swing.hits[0]
        );
        assert_eq!(attack_outcome, "success");
        assert_eq!(attack_position, "FRONT");
        assert!((fall.0 - 10720.4).abs() < 1.0);
    }

    #[test]
    fn native_4223_zombie_contact_has_miss_flag_and_float_floor() {
        let bytes = hex("0000098670d3010000009c0000010000000000000008486561644c656674000800000000000000003f9509650200000000000000000000000001030005004626334d4613e4883e9f5c183f7f83ce3fb07880000000640001030005004626334d4613e4883e9f5c183f7f83ce3fb0788000000064098670d301400000003e09a447bef69371000000000040b5dcc70000050200110008486561644c65667400000000000000000006424548494e44462633334613e4cd000000003e6147b0");
        let swing = PlayerHit::decode(&bytes).unwrap();
        let entry = &swing.entries[0];
        assert!(!entry.hits[0].is_miss);
        assert!(entry.hits[0].damage > 5.0);
        assert!(matches!(entry.target, HitTarget::Zombie { id: 5, fall: (_, _, 0.0, _), .. }));
        assert!(PlayerHit::decode(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn a_swing_at_a_square_has_no_zombie() {
        let hit = PlayerHit::decode(&hex(SQUARE)).unwrap();
        assert_eq!(hit.entries.len(), 1);
        assert!(matches!(hit.entries[0].target, HitTarget::Square(_)));
    }
}
