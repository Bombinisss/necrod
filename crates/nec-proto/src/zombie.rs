//! The zombie packets (`docs/M5-ZOMBIES.md` sections 3 and 4).
//!
//! Every real zombie is simulated by one client; the server arbitrates and relays.
//! These are the bodies: the per-zombie `ZombiePacket`, the lists that carry them
//! (`ZombieSimulation*` from the owner, `ZombieSynchronization*` to the others) and
//! the id lists (`ZombieList`, `ZombieRequest`, `ZombieDeleteOnClient`).
//!
//! `ZombiePacket`'s `update` byte gates optional fields, and the fields are **not**
//! in "header, then gated fields" order: gated and ungated ones alternate. The order
//! here is the table in section 4, which is `codec-spec.csv` `ZombiePacket.write`
//! plus the `REANIMATED` body id the CSV dropped.

use crate::writer::{put_f32, put_i16, put_i32, put_utf};
use crate::{DecodeError, Reader};

/// Zombie health is serialized as the game's float health times this factor.
pub const HEALTH_SCALE: f32 = 1000.0;

/// Server-to-client SlowFactorPacket. ConnectionPlayer uses an online ID
/// in this direction. The dedicated scheduler excludes zombies from AI
/// updates, so owner snapshots must not synthesize a second slowdown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlowFactor {
    pub player: i16,
    pub timer: f32,
    pub factor: f32,
}

impl SlowFactor {
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(payload);
        let update = Self {
            player: r.i16()?,
            timer: r.f32()?,
            factor: r.f32()?,
        };
        r.finish()?;
        if !update.timer.is_finite() || !update.factor.is_finite() {
            return Err(DecodeError::BadItem("SlowFactor timing"));
        }
        Ok(update)
    }

    pub fn encode(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(10);
        put_i16(&mut out, self.player);
        put_f32(&mut out, self.timer);
        put_f32(&mut out, self.factor);
        out
    }
}

/// GameClient.sendEatBody. The owner selects a corpse by its square-local
/// index or a player by online ID. A null target stops the animation.
pub fn eat_body_zombie(payload: &[u8]) -> Result<i16, DecodeError> {
    let mut r = Reader::new(payload);
    let id = r.i16()?;
    match r.u8()? {
        0 => {}
        kind @ (1 | 2) => {
            r.bool()?;
            if !r.f32()?.is_finite() || !r.f32()?.is_finite() {
                return Err(DecodeError::BadItem("EatBody timing"));
            }
            if kind == 1 {
                r.i32()?;
                for _ in 0..3 {
                    if !r.f32()?.is_finite() {
                        return Err(DecodeError::BadItem("EatBody position"));
                    }
                }
            } else {
                r.i16()?;
            }
        }
        _ => return Err(DecodeError::BadItem("EatBody target")),
    }
    r.finish()?;
    Ok(id)
}

/// ThumpPacket carries a ZombieID, a ThumpType ordinal and a MovingObject.
/// ThumpState clears the target on exit, retaining the animation type.
pub fn thump_zombie(payload: &[u8]) -> Result<i16, DecodeError> {
    let mut r = Reader::new(payload);
    let id = r.i16()?;
    if id == -1 || r.u8()? > 3 {
        return Err(DecodeError::BadItem("Thump ID or animation"));
    }
    let kind = r.u8()?;
    let target = r.i16()?;
    match kind {
        0 if target == 0 => {}
        1 if target >= 0 => {
            r.i32()?;
            r.i32()?;
            r.u8()?;
        }
        5 if target != -1 => {}
        _ => return Err(DecodeError::BadItem("Thump target")),
    }
    r.finish()?;
    Ok(id)
}

/// 42.23 ZombieID followed by Fall (Position and direction).
pub fn decode_stagger(payload: &[u8]) -> Result<(i16, [f32; 4]), DecodeError> {
    let mut reader = Reader::new(payload);
    let id = reader.i16()?;
    let fall = [reader.f32()?, reader.f32()?, reader.f32()?, reader.f32()?];
    reader.finish()?;
    if id == -1 || !fall.into_iter().all(f32::is_finite) {
        return Err(DecodeError::BadItem("ZombieStagger ID or fall"));
    }
    Ok((id, fall))
}

pub fn decode_fall(payload: &[u8]) -> Result<(i16, bool), DecodeError> {
    let mut reader = Reader::new(payload);
    let fall = (reader.i16()?, reader.bool()?);
    reader.finish()?;
    if fall.0 == -1 {
        return Err(DecodeError::BadItem("ZombieFall ID"));
    }
    Ok(fall)
}

/// The `update` bits of a `ZombiePacket`.
pub mod update {
    /// `realState` follows.
    pub const REAL_STATE: u8 = 1;
    /// `target`, `timeSinceSeenFlesh`, `smParamTargetAngle`.
    pub const TARGET: u8 = 2;
    /// `speedMod`, `predictionType`, `realX`, `realY`, `realZ`.
    pub const MOVING: u8 = 4;
    /// `booleanVariables`.
    pub const BOOLEAN_VARIABLES: u8 = 8;
    /// `PFBData`.
    pub const PFB: u8 = 16;
    /// A reanimated body's `ObjectID`. **Not in `codec-spec.csv`.**
    pub const REANIMATED: u8 = 32;
    /// `z`.
    pub const Z: u8 = 64;
    /// `grappledBy` and `sharedGrappleType` (`-128` as an `i8`).
    pub const GRAPPLE: u8 = 128;
    /// Every bit has a meaning; a byte with none of the others set is just a plain update.
    pub const ALL: u8 = 255;
}

/// The smallest a `ZombiePacket` can be: `id`, `update`, `x`, `y`, `outfitId`, `health`,
/// `walkType`, `dirAngleRads`, `skinTextureIndex`.
const MIN_LEN: usize = 2 + 1 + 4 + 4 + 4 + 2 + 1 + 4 + 4;

/// The `ObjectID` of a dead body, in its short variant (`DeadBody` is registered with
/// it): an `i16` id and the `u8` type index. Three bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyId {
    pub id: i16,
    pub type_index: u8,
}

/// `PFBData`: the path-finding goal ordinal, then **what that goal needs**: the target
/// player (`OnlinePlayer`, an `i16`) for `Character`, a `Position` (three `f32`) for
/// `Location` and `Sound`.
///
/// **`codec-spec.csv` lists all three fields with no condition, and real client traffic
/// contradicts it**: a zombie chasing player 0 (`goal` 1) arrives with the goal and the
/// two-byte target and **no position**. The condition is therefore on the goal. Which
/// goals carry a position is known only for 1 (none) here; 2 and 3 are the `Location`
/// and `Sound` goals' obvious need and are not yet seen on the wire, and the vehicle,
/// furniture and corpse goals (4 to 8) are assumed to carry neither.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PfbData {
    pub goal: u8,
    /// Present for `Character` (1).
    pub target: Option<i16>,
    /// Present for `Location` (2) and `Sound` (3).
    pub position: Option<[f32; 3]>,
}

impl PfbData {
    pub const GOAL_CHARACTER: u8 = 1;
    pub const GOAL_LOCATION: u8 = 2;
    pub const GOAL_SOUND: u8 = 3;

    fn has_target(goal: u8) -> bool {
        goal == Self::GOAL_CHARACTER
    }

    fn has_position(goal: u8) -> bool {
        matches!(goal, Self::GOAL_LOCATION | Self::GOAL_SOUND)
    }
}

/// The target block (`update` bit 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetBlock {
    pub target: i16,
    pub time_since_seen_flesh: i16,
    pub sm_param_target_angle: i16,
}

/// The moving block (`update` bit 4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovingBlock {
    pub speed_mod: i16,
    pub prediction_type: i8,
    pub real_x: f32,
    pub real_y: f32,
    pub real_z: i8,
}

/// The grapple block (`update` bit 128): written together, always.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrappleBlock {
    pub grappled_by: i16,
    pub shared_grapple_type: String,
}

/// One zombie's state. The `update` byte is **derived**: it is whatever the `Some`
/// fields say, so a packet cannot claim a field it does not write.
#[derive(Debug, Clone, PartialEq)]
pub struct ZombiePacket {
    pub id: i16,
    pub x: f32,
    pub y: f32,
    pub outfit_id: i32,
    pub health: i16,
    /// `WalkType` ordinal (`enums.md`).
    pub walk_type: u8,
    pub boolean_variables: Option<i16>,
    pub z: Option<i8>,
    pub target: Option<TargetBlock>,
    pub dir_angle_rads: f32,
    pub moving: Option<MovingBlock>,
    /// `RealState` ordinal (`enums.md`).
    pub real_state: Option<u8>,
    pub reanimated_body: Option<BodyId>,
    pub pfb: Option<PfbData>,
    pub grapple: Option<GrappleBlock>,
    pub skin_texture_index: i32,
}

impl ZombiePacket {
    /// NetworkZombiePacker uses realX/Y/Z for simulation. The header can
    /// contain a path goal, including (0, 0) during a path transition.
    pub fn current_position(&self) -> (f32, f32, i8) {
        self.moving.map_or((self.x, self.y, self.z.unwrap_or(0)), |m| {
            (m.real_x, m.real_y, m.real_z)
        })
    }

    /// An ownerless zombie has no client advancing its last prediction.
    pub fn stop_prediction(&mut self) {
        if let Some(m) = self.moving.take() {
            (self.x, self.y) = (m.real_x, m.real_y);
            self.z = (m.real_z != 0).then_some(m.real_z);
        }
    }

    /// A plain zombie: no optional block.
    pub fn new(id: i16, x: f32, y: f32) -> Self {
        Self {
            id,
            x,
            y,
            outfit_id: 0,
            health: 0,
            walk_type: 0,
            boolean_variables: None,
            z: None,
            target: None,
            dir_angle_rads: 0.0,
            moving: None,
            real_state: None,
            reanimated_body: None,
            pfb: None,
            grapple: None,
            skin_texture_index: 0,
        }
    }

    /// The `update` byte these fields make.
    pub fn update(&self) -> u8 {
        let bit = |present: bool, flag: u8| if present { flag } else { 0 };
        bit(self.real_state.is_some(), update::REAL_STATE)
            | bit(self.target.is_some(), update::TARGET)
            | bit(self.moving.is_some(), update::MOVING)
            | bit(self.boolean_variables.is_some(), update::BOOLEAN_VARIABLES)
            | bit(self.pfb.is_some(), update::PFB)
            | bit(self.reanimated_body.is_some(), update::REANIMATED)
            | bit(self.z.is_some(), update::Z)
            | bit(self.grapple.is_some(), update::GRAPPLE)
    }

    /// The body, in the order of section 4's table.
    pub fn write(&self, out: &mut Vec<u8>) {
        put_i16(out, self.id);
        out.push(self.update());
        put_f32(out, self.x);
        put_f32(out, self.y);
        put_i32(out, self.outfit_id);
        put_i16(out, self.health);
        out.push(self.walk_type);
        if let Some(variables) = self.boolean_variables {
            put_i16(out, variables);
        }
        if let Some(z) = self.z {
            out.push(z as u8);
        }
        if let Some(target) = &self.target {
            put_i16(out, target.target);
            put_i16(out, target.time_since_seen_flesh);
            put_i16(out, target.sm_param_target_angle);
        }
        put_f32(out, self.dir_angle_rads);
        if let Some(moving) = &self.moving {
            put_i16(out, moving.speed_mod);
            out.push(moving.prediction_type as u8);
            put_f32(out, moving.real_x);
            put_f32(out, moving.real_y);
            out.push(moving.real_z as u8);
        }
        if let Some(state) = self.real_state {
            out.push(state);
        }
        if let Some(body) = &self.reanimated_body {
            put_i16(out, body.id);
            out.push(body.type_index);
        }
        if let Some(pfb) = &self.pfb {
            out.push(pfb.goal);
            if PfbData::has_target(pfb.goal) {
                put_i16(out, pfb.target.unwrap_or(-1));
            }
            if PfbData::has_position(pfb.goal) {
                for coordinate in pfb.position.unwrap_or([0.0; 3]) {
                    put_f32(out, coordinate);
                }
            }
        }
        if let Some(grapple) = &self.grapple {
            put_i16(out, grapple.grappled_by);
            put_utf(out, &grapple.shared_grapple_type);
        }
        put_i32(out, self.skin_texture_index);
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write(&mut out);
        out
    }

    pub(crate) fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let id = reader.i16()?;
        let update = reader.u8()?;
        let x = reader.f32()?;
        let y = reader.f32()?;
        let outfit_id = reader.i32()?;
        let health = reader.i16()?;
        let walk_type = reader.u8()?;
        let boolean_variables = (update & update::BOOLEAN_VARIABLES != 0)
            .then(|| reader.i16())
            .transpose()?;
        let z = (update & update::Z != 0)
            .then(|| reader.u8().map(|byte| byte as i8))
            .transpose()?;
        let target = if update & update::TARGET != 0 {
            Some(TargetBlock {
                target: reader.i16()?,
                time_since_seen_flesh: reader.i16()?,
                sm_param_target_angle: reader.i16()?,
            })
        } else {
            None
        };
        let dir_angle_rads = reader.f32()?;
        let moving = if update & update::MOVING != 0 {
            Some(MovingBlock {
                speed_mod: reader.i16()?,
                prediction_type: reader.u8()? as i8,
                real_x: reader.f32()?,
                real_y: reader.f32()?,
                real_z: reader.u8()? as i8,
            })
        } else {
            None
        };
        let real_state = (update & update::REAL_STATE != 0)
            .then(|| reader.u8())
            .transpose()?;
        let reanimated_body = if update & update::REANIMATED != 0 {
            Some(BodyId {
                id: reader.i16()?,
                type_index: reader.u8()?,
            })
        } else {
            None
        };
        let pfb = if update & update::PFB != 0 {
            let goal = reader.u8()?;
            let target = PfbData::has_target(goal)
                .then(|| reader.i16())
                .transpose()?;
            let position = if PfbData::has_position(goal) {
                Some([reader.f32()?, reader.f32()?, reader.f32()?])
            } else {
                None
            };
            Some(PfbData {
                goal,
                target,
                position,
            })
        } else {
            None
        };
        let grapple = if update & update::GRAPPLE != 0 {
            Some(GrappleBlock {
                grappled_by: reader.i16()?,
                shared_grapple_type: reader.utf()?,
            })
        } else {
            None
        };
        let skin_texture_index = reader.i32()?;
        Ok(Self {
            id,
            x,
            y,
            outfit_id,
            health,
            walk_type,
            boolean_variables,
            z,
            target,
            dir_angle_rads,
            moving,
            real_state,
            reanimated_body,
            pfb,
            grapple,
            skin_texture_index,
        })
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let packet = Self::read(&mut reader)?;
        reader.finish()?;
        Ok(packet)
    }
}

/// `i16 count`, then that many `i16` ids: `ZombieList` (S to C), `ZombieRequest`
/// (C to S) and `ZombieDeleteOnClient` (S to C) share this body.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IdList(pub Vec<i16>);

impl IdList {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(2 + 2 * self.0.len());
        put_i16(&mut out, self.0.len() as i16);
        for id in &self.0 {
            put_i16(&mut out, *id);
        }
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let count = count(&mut reader, 2)?;
        let mut ids = Vec::with_capacity(count);
        for _ in 0..count {
            ids.push(reader.i16()?);
        }
        reader.finish()?;
        Ok(Self(ids))
    }
}

/// `ZombieSimulationReliable` / `Unreliable` (C to S): `i16 count`, then that many
/// `ZombiePacket` bodies, the owner's authoritative update.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ZombieSimulation(pub Vec<ZombiePacket>);

impl ZombieSimulation {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_i16(&mut out, self.0.len() as i16);
        for zombie in &self.0 {
            zombie.write(&mut out);
        }
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let zombies = read_zombies(&mut reader)?;
        reader.finish()?;
        Ok(Self(zombies))
    }
}

/// `ZombieSynchronizationReliable` / `Unreliable` (S to C): `u8 hasNeighborPlayer`, then
/// `i16 count` and that many `ZombiePacket` bodies. The client turns the flag into its
/// own send period: `true` is 200 ms, `false` 4000 ms.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ZombieSynchronization {
    pub has_neighbor_player: bool,
    pub zombies: Vec<ZombiePacket>,
}

impl ZombieSynchronization {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![u8::from(self.has_neighbor_player)];
        put_i16(&mut out, self.zombies.len() as i16);
        for zombie in &self.zombies {
            zombie.write(&mut out);
        }
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let has_neighbor_player = reader.bool()?;
        let zombies = read_zombies(&mut reader)?;
        reader.finish()?;
        Ok(Self {
            has_neighbor_player,
            zombies,
        })
    }
}

/// `ZombieControl` (S to C): a *player target* for a zombie (`ZombieID`, then
/// `ConnectionPlayer`), not an ownership change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZombieControl {
    pub zombie_id: i16,
    pub player: i16,
}

impl ZombieControl {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4);
        put_i16(&mut out, self.zombie_id);
        put_i16(&mut out, self.player);
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let packet = Self {
            zombie_id: reader.i16()?,
            player: reader.i16()?,
        };
        reader.finish()?;
        Ok(packet)
    }
}

/// A count a payload can hold at `element` bytes each.
fn count(reader: &mut Reader<'_>, element: usize) -> Result<usize, DecodeError> {
    let count = reader.i16()?;
    if count < 0 || count as usize > reader.remaining() / element {
        return Err(DecodeError::BadItem("zombie list count"));
    }
    Ok(count as usize)
}

fn read_zombies(reader: &mut Reader<'_>) -> Result<Vec<ZombiePacket>, DecodeError> {
    let count = count(reader, MIN_LEN)?;
    let mut zombies = Vec::with_capacity(count);
    for _ in 0..count {
        zombies.push(ZombiePacket::read(reader)?);
    }
    Ok(zombies)
}

/// For a `ZombieSimulation*` body that does not decode: which zombie failed and where its
/// bytes start, as `(index, offset, update byte, stats of those read before it)`. For
/// diagnosing a body the codec cannot read (a reader that went wrong at zombie `index`
/// consumed the `update` bits of that one wrongly or the ones before it).
pub fn first_bad_zombie(payload: &[u8]) -> Option<(usize, usize, u8)> {
    let mut reader = Reader::new(payload);
    let count = reader.i16().ok()?.max(0) as usize;
    for index in 0..count {
        let start = reader.consumed();
        let update = payload.get(start + 2).copied().unwrap_or(0);
        if ZombiePacket::read(&mut reader).is_err() {
            return Some((index, start, update));
        }
    }
    None
}

/// What a client's `PlayerUpdate*` (13 and 14) says about where it is: the
/// `ConnectionPlayer` and the first fields of `Prediction` (`i8 type`, then `f32 x, y,
/// z`). The rest of the packet is not read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerPosition {
    pub player: i16,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl PlayerPosition {
    pub const SNEAKING: i16 = 1 << 0;
    pub const ON_FIRE: i16 = 0x0002;
    pub const ASLEEP: i16 = 1 << 2;
    pub const RUNNING: i16 = 0x0008;
    pub const SPRINTING: i16 = 1 << 4;
    pub const DEFERRED_MOVEMENT: i16 = 1 << 8;
    pub const ON_FLOOR: i16 = 1 << 9;

    /// Dedicated PlayerPacket for an avatar retained after its socket closed.
    /// Preserve facing and posture, but never replay a path or movement target.
    pub fn disconnected_snapshot(self, previous: &[u8]) -> Vec<u8> {
        let (_, flags, angle, _) = Self::decode_animation(previous)
            .unwrap_or((self, 0, 0.0, 0.0));
        let still = flags & (Self::SNEAKING | Self::ON_FIRE | Self::ASLEEP | Self::ON_FLOOR | (1 << 14));
        let mut out = Vec::with_capacity(39);
        out.extend(self.player.to_be_bytes());
        out.push(0); // static prediction
        for value in [self.x, self.y, self.z, angle, 0.0, 0.0] {
            out.extend(value.to_be_bytes());
        }
        out.push(0);
        out.extend(still.to_be_bytes());
        out.extend([1, 0]); // idle animation variable
        out.extend(0.01f32.to_be_bytes());
        out.push(1); // disconnected
        out.extend((-1i16).to_be_bytes());
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(payload);
        let player = reader.i16()?;
        let _prediction_type = reader.u8()?;
        Ok(Self {
            player,
            x: reader.f32()?,
            y: reader.f32()?,
            z: reader.f32()?,
        })
    }

    /// Validate the complete player motion before forwarding its raw prediction
    /// and animation data to another stock client.
    pub fn decode_update(payload: &[u8]) -> Result<Self, DecodeError> {
        Self::decode_update_with_sneaking(payload).map(|(position, _)| position)
    }

    /// Facing angle from a validated stock movement update's Prediction block.
    pub fn facing_angle(payload: &[u8]) -> Result<f32, DecodeError> {
        Self::decode_motion(payload).map(|(_, _, _, facing, _)| facing)
    }

    /// Position, animation flags, facing and speed from the same validated Prediction.
    pub fn decode_animation(payload: &[u8]) -> Result<(Self, i16, f32, f32), DecodeError> {
        Self::decode_motion(payload).map(|(pos, flags, _, facing, speed)| (pos, flags, facing, speed))
    }

    pub fn decode_update_with_sneaking(payload: &[u8]) -> Result<(Self, bool), DecodeError> {
        let (position, flags) = Self::decode_update_with_flags(payload)?;
        Ok((position, flags & 1 != 0))
    }

    pub fn movement_flags(payload: &[u8]) -> Result<i16, DecodeError> {
        Self::decode_update_with_flags(payload).map(|(_, flags)| flags)
    }

    pub fn decode_update_with_flags(payload: &[u8]) -> Result<(Self, i16), DecodeError> {
        Self::decode_motion(payload).map(|(position, flags, ..)| (position, flags))
    }

    pub fn set_motion_fire(payload: &mut [u8], on_fire: bool) -> Result<(), DecodeError> {
        Self::set_motion_flag(payload, Self::ON_FIRE, on_fire).map(|_| ())
    }

    pub fn clear_motion_asleep(payload: &mut [u8]) -> Result<bool, DecodeError> {
        Self::set_motion_flag(payload, Self::ASLEEP, false)
    }

    fn set_motion_flag(payload: &mut [u8], flag: i16, set: bool) -> Result<bool, DecodeError> {
        let (_, previous, offset, ..) = Self::decode_motion(payload)?;
        let flags = if set {
            previous | flag
        } else {
            previous & !flag
        };
        payload[offset..offset + 2].copy_from_slice(&flags.to_be_bytes());
        Ok(flags != previous)
    }

    fn decode_motion(payload: &[u8]) -> Result<(Self, i16, usize, f32, f32), DecodeError> {
        let position = Self::decode(payload)?;
        let mut reader = Reader::new(payload);
        reader.i16()?; // ConnectionPlayer
        let prediction = reader.u8()?;
        let mut prediction_fields = [0.0; 6];
        for field in &mut prediction_fields {
            *field = reader.f32()?;
            if !field.is_finite() {
                return Err(DecodeError::BadItem("player prediction coordinate"));
            }
        }
        reader.u8()?; // distance
        if prediction == 2 {
            for _ in 0..2 {
                if !reader.f32()?.is_finite() {
                    return Err(DecodeError::BadItem("player pathfinding coordinate"));
                }
            }
        }
        let offset = reader.consumed();
        let flags = reader.i16()?; // NetworkPlayerVariables.Flags.
        let count = reader.u8()?;
        for _ in 0..count {
            if reader.u8()? > 13 || !reader.f32()?.is_finite() {
                return Err(DecodeError::BadItem("player animation variable"));
            }
        }
        reader.bool()?; // disconnected
        reader.i16()?; // hitVehicleId
        reader.finish()?;
        Ok((position, flags, offset, prediction_fields[3], prediction_fields[5]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_factor_uses_online_id_then_timer_and_factor() {
        // Source-derived vector, not an observed dedicated-server send.
        let bytes = [1, 2, 0x42, 0x70, 0, 0, 0x3f, 0, 0, 0];
        let update = SlowFactor { player: 258, timer: 60., factor: 0.5 };
        assert_eq!(SlowFactor::decode(&bytes).unwrap(), update);
        assert_eq!(update.encode(), bytes);
        for n in 0..bytes.len() {
            assert!(SlowFactor::decode(&bytes[..n]).is_err());
        }
        let mut extra = bytes.to_vec();
        extra.push(0);
        assert!(SlowFactor::decode(&extra).is_err());
        for offset in [2, 6] {
            let mut invalid = bytes;
            invalid[offset..offset + 4].copy_from_slice(&f32::NAN.to_be_bytes());
            assert!(SlowFactor::decode(&invalid).is_err());
        }
    }

    #[test]
    fn disconnected_snapshot_matches_stock_and_stops_a_running_player() {
        // Stock 42.22.2, p19-exit pending, frames 124 and 173.
        let mut idle = [
            0, 4, 0, 0x46, 0x26, 0x42, 0, 0x46, 0x13, 0xde, 0, 0, 0, 0, 0,
            0x3f, 0x49, 0x0f, 0xdc, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0,
            1, 0, 0x3c, 0x23, 0xd7, 0x0a, 0, 0xff, 0xff,
        ];
        let pos = PlayerPosition::decode_update(&idle).unwrap();
        let mut expected = idle;
        expected[36] = 1;
        assert_eq!(pos.disconnected_snapshot(&idle), expected);
        idle[29] |= PlayerPosition::RUNNING as u8;
        idle[23..27].copy_from_slice(&2.0f32.to_be_bytes());
        assert_eq!(pos.disconnected_snapshot(&idle), expected);
    }

    #[test]
    fn stock_corpse_grab_snapshot_links_the_body_and_player() {
        let captured = [
            0x00, 0x00, 0x01, 0x3a, 0xcd, 0xa8, 0x46, 0x28, 0x62, 0x00, 0x46, 0x13, 0x6e,
            0x00, 0x82, 0x61, 0x00, 0x01, 0x07, 0x68, 0x0a, 0x07, 0x20, 0x40, 0x49, 0x0f,
            0xd9, 0x00, 0x01, 0x04, 0x00, 0x00, 0x00, 0x07, b'B', b'w', b'd', b'D', b'r',
            b'a', b'g', 0x00, 0x00, 0x00, 0x04,
        ];
        let sync = ZombieSynchronization::decode(&captured).unwrap();
        let [zombie] = sync.zombies.as_slice() else {
            panic!("expected one grapple-only zombie");
        };
        assert_eq!(zombie.id, 0x3acd);
        assert_eq!(zombie.boolean_variables, Some(0x0720));
        assert_eq!(
            zombie.reanimated_body,
            Some(BodyId {
                id: 1,
                type_index: crate::lifecycle::DEAD_BODY_TYPE,
            })
        );
        assert_eq!(
            zombie.grapple,
            Some(GrappleBlock {
                grappled_by: 0,
                shared_grapple_type: "BwdDrag".into(),
            })
        );
        assert_eq!(sync.encode(), captured);
    }

    /// A packet with every optional block present.
    fn full() -> ZombiePacket {
        ZombiePacket {
            id: 4_242,
            x: 10_745.5,
            y: 9_412.25,
            outfit_id: 123_456,
            health: 90,
            walk_type: 3,
            boolean_variables: Some(0x1234),
            z: Some(-2),
            target: Some(TargetBlock {
                target: 7,
                time_since_seen_flesh: 120,
                sm_param_target_angle: -30,
            }),
            dir_angle_rads: 1.5,
            moving: Some(MovingBlock {
                speed_mod: 55,
                prediction_type: 2,
                real_x: 10_746.0,
                real_y: 9_413.0,
                real_z: 1,
            }),
            real_state: Some(4),
            reanimated_body: Some(BodyId {
                id: 99,
                type_index: 3,
            }),
            pfb: Some(PfbData {
                goal: 1,
                target: Some(5),
                position: None,
            }),
            grapple: Some(GrappleBlock {
                grappled_by: 6,
                shared_grapple_type: "Bite".to_owned(),
            }),
            skin_texture_index: 17,
        }
    }

    #[test]
    fn a_plain_zombie_is_the_fixed_fields_and_nothing_else() {
        let zombie = ZombiePacket::new(1, 2.0, 3.0);
        let bytes = zombie.encode();
        assert_eq!(bytes.len(), MIN_LEN);
        assert_eq!(zombie.update(), 0);
        assert_eq!(bytes[2], 0, "update");
        assert_eq!(ZombiePacket::decode(&bytes).unwrap(), zombie);
    }

    #[test]
    fn the_update_byte_is_the_or_of_the_blocks_present_and_each_bit_is_its_documented_value() {
        assert_eq!(
            [
                update::REAL_STATE,
                update::TARGET,
                update::MOVING,
                update::BOOLEAN_VARIABLES,
                update::PFB,
                update::REANIMATED,
                update::Z,
                update::GRAPPLE
            ],
            [1, 2, 4, 8, 16, 32, 64, 128]
        );
        assert_eq!(full().update(), 255);
        let one = |build: fn(&mut ZombiePacket)| {
            let mut zombie = ZombiePacket::new(1, 0.0, 0.0);
            build(&mut zombie);
            zombie.update()
        };
        assert_eq!(one(|z| z.real_state = Some(0)), 1);
        assert_eq!(one(|z| z.z = Some(0)), 64);
        assert_eq!(one(|z| z.boolean_variables = Some(0)), 8);
        // 128 is `-128` as the signed byte the CSV writes.
        let grapple = one(|z| {
            z.grapple = Some(GrappleBlock {
                grappled_by: 0,
                shared_grapple_type: String::new(),
            })
        });
        assert_eq!(grapple as i8, -128);
    }

    #[test]
    fn every_block_round_trips_and_the_body_is_read_to_its_end() {
        let zombie = full();
        let bytes = zombie.encode();
        assert_eq!(ZombiePacket::decode(&bytes).unwrap(), zombie);
        // The length is the sum of what the table says, in order.
        let expected = MIN_LEN
            + 2 // booleanVariables
            + 1 // z
            + 6 // target, timeSinceSeenFlesh, smParamTargetAngle
            + (2 + 1 + 4 + 4 + 1) // moving block
            + 1 // realState
            + 3 // the reanimated body id
            + (1 + 2) // PFBData for the `Character` goal: the goal and a target, no position
            + (2 + 2 + 4); // grappledBy, sharedGrappleType "Bite"
        assert_eq!(bytes.len(), expected);
    }

    #[test]
    fn the_fields_are_in_the_documented_order_not_gated_ones_last() {
        let bytes = full().encode();
        let at = |offset: usize, length: usize| &bytes[offset..offset + length];
        assert_eq!(at(0, 2), 4_242i16.to_be_bytes());
        assert_eq!(bytes[2], 255);
        assert_eq!(at(3, 4), 10_745.5f32.to_be_bytes(), "x");
        assert_eq!(at(7, 4), 9_412.25f32.to_be_bytes(), "y");
        assert_eq!(at(11, 4), 123_456i32.to_be_bytes(), "outfitId");
        assert_eq!(at(15, 2), 90i16.to_be_bytes(), "health");
        assert_eq!(bytes[17], 3, "walkType");
        assert_eq!(at(18, 2), 0x1234i16.to_be_bytes(), "booleanVariables (8)");
        assert_eq!(bytes[20] as i8, -2, "z (64)");
        assert_eq!(at(21, 2), 7i16.to_be_bytes(), "target (2)");
        assert_eq!(at(23, 2), 120i16.to_be_bytes(), "timeSinceSeenFlesh");
        assert_eq!(at(25, 2), (-30i16).to_be_bytes(), "smParamTargetAngle");
        // The ungated `dirAngleRads` sits **between** the target block and the moving one.
        assert_eq!(at(27, 4), 1.5f32.to_be_bytes(), "dirAngleRads");
        assert_eq!(at(31, 2), 55i16.to_be_bytes(), "speedMod (4)");
        assert_eq!(bytes[33], 2, "predictionType");
        assert_eq!(at(34, 4), 10_746.0f32.to_be_bytes(), "realX");
        assert_eq!(at(38, 4), 9_413.0f32.to_be_bytes(), "realY");
        assert_eq!(bytes[42], 1, "realZ");
        assert_eq!(bytes[43], 4, "realState (1)");
        // The reanimated body id comes between realState and PFBData.
        assert_eq!(at(44, 2), 99i16.to_be_bytes(), "body id (32)");
        assert_eq!(bytes[46], 3, "body type index");
        assert_eq!(bytes[47], 1, "PFB goal (16)");
        assert_eq!(at(48, 2), 5i16.to_be_bytes(), "PFB target, goal 1 only");
        assert_eq!(at(50, 2), 6i16.to_be_bytes(), "grappledBy (128)");
        assert_eq!(at(52, 2), 4i16.to_be_bytes(), "sharedGrappleType length");
        assert_eq!(at(54, 4), b"Bite");
        // `skinTextureIndex` is last, after the grapple block.
        assert_eq!(at(58, 4), 17i32.to_be_bytes(), "skinTextureIndex");
        assert_eq!(bytes.len(), 62);
    }

    #[test]
    fn the_reanimated_bit_costs_three_bytes_and_a_reader_that_skips_it_loses_the_rest() {
        let mut with = ZombiePacket::new(1, 0.0, 0.0);
        with.reanimated_body = Some(BodyId {
            id: -5,
            type_index: 3,
        });
        with.pfb = Some(PfbData {
            goal: 1,
            target: Some(2),
            position: None,
        });
        let without = ZombiePacket {
            reanimated_body: None,
            ..with.clone()
        };
        assert_eq!(with.encode().len(), without.encode().len() + 3);
        assert_eq!(ZombiePacket::decode(&with.encode()).unwrap(), with);
        // A body built from the CSV alone (no row for bit 32) would read the 3 bytes as
        // the start of the PFB block: the goal would be the low byte of the body id.
        let bytes = with.encode();
        let pfb_at = 2 + 1 + 4 + 4 + 4 + 2 + 1 + 4;
        assert_eq!(&bytes[pfb_at..pfb_at + 3], [0xff, 0xfb, 3]);
        assert_eq!(bytes[pfb_at + 3], 1, "the real goal is three bytes later");
    }

    #[test]
    fn the_pfb_block_carries_only_what_its_goal_needs() {
        let with = |goal, target, position| {
            let mut zombie = ZombiePacket::new(1, 0.0, 0.0);
            zombie.pfb = Some(PfbData {
                goal,
                target,
                position,
            });
            zombie
        };
        let plain = ZombiePacket::new(1, 0.0, 0.0).encode().len();
        // Character: goal + target. Location and Sound: goal + a position. Any other: goal.
        let character = with(1, Some(3), None);
        assert_eq!(character.encode().len(), plain + 3);
        let location = with(2, None, Some([1.0, 2.0, 3.0]));
        assert_eq!(location.encode().len(), plain + 13);
        let other = with(5, None, None);
        assert_eq!(other.encode().len(), plain + 1);
        for zombie in [character, location, other] {
            assert_eq!(ZombiePacket::decode(&zombie.encode()).unwrap(), zombie);
        }
    }

    /// A `ZombieSimulationUnreliable` body the stock client really sent (captured live,
    /// two zombies chasing player 0). Before the PFB fix the 3-byte block (goal, target)
    /// was read as 15 bytes and the second zombie ran off the end.
    #[test]
    fn a_real_client_body_with_chasing_zombies_decodes_to_its_end() {
        let hex = "000205ad174627de00461316000043000f0064020000000000000000000003e8024627c4f946131600000301000000000002059c174627ec0046132400004200b50064000000002c0000bfc90fdb03e8034627ee41461325b1000701000000000000";
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let simulation = ZombieSimulation::decode(&bytes).expect("a real body decodes");
        assert_eq!(simulation.0.len(), 2);
        assert_eq!(simulation.0[0].id, 0x05ad);
        assert_eq!(simulation.0[1].id, 0x059c);
        for zombie in &simulation.0 {
            let pfb = zombie.pfb.expect("both are chasing");
            assert_eq!(pfb.goal, PfbData::GOAL_CHARACTER);
            assert_eq!(pfb.target, Some(0));
            assert_eq!(pfb.position, None);
        }
        assert_eq!(simulation.0[0].skin_texture_index, 2);
        assert_eq!(first_bad_zombie(&bytes), None);
    }

    #[test]
    fn truncations_and_trailing_bytes_are_errors() {
        let bytes = full().encode();
        for cut in [0, 1, 2, 10, 17, 30, 50, bytes.len() - 1] {
            assert!(ZombiePacket::decode(&bytes[..cut]).is_err(), "cut {cut}");
        }
        let mut long = bytes;
        long.push(0);
        assert!(ZombiePacket::decode(&long).is_err());
    }

    #[test]
    fn the_id_lists_are_a_count_and_the_ids() {
        let list = IdList(vec![1, 300, -2]);
        let bytes = list.encode();
        assert_eq!(bytes, [0, 3, 0, 1, 1, 44, 255, 254]);
        assert_eq!(IdList::decode(&bytes).unwrap(), list);
        assert_eq!(IdList::decode(&[0, 0]).unwrap(), IdList(vec![]));
        // A count the payload cannot hold, a negative count, and trailing bytes.
        assert!(IdList::decode(&[0, 9, 0, 1]).is_err());
        assert!(IdList::decode(&[0xff, 0xff]).is_err());
        assert!(IdList::decode(&[0, 1, 0, 1, 7]).is_err());
    }

    #[test]
    fn a_simulation_packet_is_a_count_then_zombies_and_a_synchronization_adds_the_neighbour_flag() {
        let zombies = vec![ZombiePacket::new(1, 1.0, 2.0), full()];
        let simulation = ZombieSimulation(zombies.clone());
        let bytes = simulation.encode();
        assert_eq!(&bytes[..2], [0, 2]);
        assert_eq!(bytes.len(), 2 + MIN_LEN + 62);
        assert_eq!(ZombieSimulation::decode(&bytes).unwrap(), simulation);
        for flag in [false, true] {
            let sync = ZombieSynchronization {
                has_neighbor_player: flag,
                zombies: zombies.clone(),
            };
            let bytes = sync.encode();
            assert_eq!(bytes[0], u8::from(flag));
            assert_eq!(&bytes[1..3], [0, 2]);
            assert_eq!(ZombieSynchronization::decode(&bytes).unwrap(), sync);
        }
        // An empty list is a valid packet (the client may send one).
        assert_eq!(ZombieSimulation::decode(&[0, 0]).unwrap().0.len(), 0);
        // A count larger than the bytes can hold is refused, not allocated.
        assert!(ZombieSimulation::decode(&[0x7f, 0xff, 1, 2, 3]).is_err());
        assert!(ZombieSynchronization::decode(&[1]).is_err());
    }

    #[test]
    fn zombie_control_is_a_zombie_and_a_player() {
        let control = ZombieControl {
            zombie_id: 12,
            player: 1,
        };
        assert_eq!(control.encode(), [0, 12, 0, 1]);
        assert_eq!(ZombieControl::decode(&control.encode()).unwrap(), control);
        assert!(ZombieControl::decode(&[0, 12, 0]).is_err());
    }

    #[test]
    fn a_player_update_gives_its_position_from_the_captured_bytes() {
        // From the proxy capture of a stock client at the spawn: player 0, prediction
        // type 0, z 0 and a position inside the spawn square.
        let bytes = [
            0x00, 0x00, 0x00, 0x46, 0x27, 0xe1, 0x95, 0x46, 0x13, 0x12, 0x87, 0, 0, 0, 0, 0xc0,
            0x49, 0x0f, 0xdb,
        ];
        let position = PlayerPosition::decode(&bytes).unwrap();
        assert_eq!(position.player, 0);
        assert_eq!(position.x, f32::from_be_bytes([0x46, 0x27, 0xe1, 0x95]));
        assert_eq!(position.y, f32::from_be_bytes([0x46, 0x13, 0x12, 0x87]));
        // ... which is the spawn square (10745, 9412) within a square.
        assert_eq!(
            (position.x.floor(), position.y.floor()),
            (10_744.0, 9_412.0)
        );
        assert_eq!(position.z, 0.0);
        assert!(PlayerPosition::decode(&bytes[..10]).is_err());
    }
}
