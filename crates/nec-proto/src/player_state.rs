//! Root locomotion state transitions sent by a stock player (packet 87).

use crate::{DecodeError, Reader};
use crate::timed_action::ObjectRef;
use crate::inventory::ContainerId;

const ACTIONS: &str = "zombie.ai.states.PlayerActionsState";
const EXT: &str = "zombie.ai.states.PlayerExtState";
const FISHING: &str = "zombie.ai.states.FishingState";
const MOVEMENT: &str = "zombie.ai.states.player.PlayerMovementState";
const IDLE: &str = "zombie.ai.states.IdleState";
const GROUND: &str = "zombie.ai.states.PlayerSitOnGroundState";
const FURNITURE: &str = "zombie.ai.states.PlayerSitOnFurnitureState";
const WALL: &str = "zombie.ai.states.ClimbOverWallState";
const FENCE: &str = "zombie.ai.states.ClimbOverFenceState";
const WINDOW: &str = "zombie.ai.states.ClimbThroughWindowState";
const OPEN_WINDOW: &str = "zombie.ai.states.OpenWindowState";
const CLOSE_WINDOW: &str = "zombie.ai.states.CloseWindowState";
const SWIPE: &str = "zombie.ai.states.SwipeStatePlayer";
const CLIMB_UP: &str = "zombie.ai.states.ClimbState";
const CLIMB_DOWN: &str = "zombie.ai.states.ClimbDownState";
const FALLING: &str = "zombie.ai.states.PlayerFallingState";
const GET_UP: &str = "zombie.ai.states.PlayerGetUpState";
const FITNESS: &str = "zombie.ai.states.FitnessState";
const AIM: &str = "zombie.ai.states.PlayerAimState";
const STRAFE: &str = "zombie.ai.states.PlayerStrafeState";
const CORPSE_DRAG: &str = "zombie.ai.states.PlayerDraggingCorpse";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seating {
    Ground,
    Furniture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClimbEdge {
    pub start: [i32; 2],
    pub end: [i32; 2],
    pub z: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Climb {
    Wall { struggle: bool, strain: f32 },
    Fence { run: bool, sprint: bool, sheet_rope: bool },
}

pub struct WindowClimb {
    pub edge: ClimbEdge,
    pub window: ObjectRef,
    pub scratched: bool,
    pub sheet_rope: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowAction {
    pub window: ObjectRef,
    pub opening: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerticalClimb {
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Falling {
    pub climbing: bool,
    pub landing_impact: Option<f32>,
}

pub struct PlayerLocomotionState {
    pub player: i16,
    pub position: [f32; 3],
    pub action_animation: bool,
    pub seating: Option<Seating>,
    pub entering: bool,
    pub climb: Option<(ClimbEdge, Climb)>,
    pub window_climb: Option<WindowClimb>,
    pub window_action: Option<WindowAction>,
    pub idle: bool,
    pub getting_up: bool,
    pub swiping: bool,
    pub vertical_climb: Option<VerticalClimb>,
    pub falling: Option<Falling>,
    pub fitness: Option<FitnessTransition>,
    pub aiming: Option<bool>,
    pub corpse_drag_release: bool,
    pub corpse_drag_target: Option<i16>,
    pub corpse_drag_fence: Option<u8>,
    pub corpse_drag_window: Option<ObjectRef>,
    pub corpse_drag_storage: Option<ContainerId>,
}

pub struct FitnessTransition {
    pub exercise: usize,
    pub ended: bool,
    pub executing: bool,
}

/// Stock's empty root IdleState entry immediately following a fall exit.
pub fn idle_entry(player: i16, position: [f32; 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity(56);
    for coordinate in position {
        out.extend(coordinate.to_be_bytes());
    }
    out.extend(player.to_be_bytes());
    out.push(1);
    crate::writer::put_utf(&mut out, IDLE);
    out.extend([0; 13]); // root, empty parameters and events, stage Enter
    out
}

impl PlayerLocomotionState {
    /// Validate the stock locomotion or seating root transition before forwarding it.
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let bad = || DecodeError::BadItem("player locomotion State");
        let mut r = Reader::new(payload);
        let position = [r.f32()?, r.f32()?, r.f32()?];
        let player = r.i16()?;
        if !position.into_iter().all(f32::is_finite) || r.u8()? != 1 {
            return Err(bad());
        }
        let state = r.utf()?;
        let substate = read_bool(&mut r)?;
        // 42.23 also sends SwipeStatePlayer over an existing root state.
        // Relay that animation without replacing the player's locomotion.
        let action_animation = matches!(state.as_str(), ACTIONS | EXT)
            || (substate && state == SWIPE) || (!substate && state == FISHING);
        if substate && !action_animation {
            return Err(bad());
        }
        let seating = match state.as_str() {
            GROUND => Some(Seating::Ground),
            FURNITURE => Some(Seating::Furniture),
            _ => None,
        };
        let mut climb = None;
        let mut window_climb = None;
        let mut window_action = None;
        let mut vertical_climb = None;
        let mut falling = None;
        let mut fitness = None;
        let mut aiming = None;
        let mut corpse_drag_release = false;
        let mut corpse_drag_target = None;
        let mut corpse_drag_fence = None;
        let mut corpse_drag_window = None;
        let mut corpse_drag_storage = None;
        let mut animation = None;
        match (state.as_str(), r.i32()?) {
            (ACTIONS, count @ 5..=7) => animation = Some(decode_action_animation(&mut r, count, substate)?),
            (EXT, 2) => animation = Some(decode_gesture(&mut r)?),
            (FISHING, 5) => decode_fishing_pose(&mut r)?,
            (CORPSE_DRAG, count @ 9..=10) => {
                let (target, fence, window, storage, release) = decode_corpse_drag(&mut r, count)?;
                corpse_drag_target = Some(target);
                corpse_drag_fence = fence;
                corpse_drag_window = window;
                corpse_drag_storage = storage;
                corpse_drag_release = release;
            }
            (AIM, 3) | (STRAFE, 2) => {
                let mut seen = 0;
                let count = if state == AIM { 3 } else { 2 };
                for _ in 0..count {
                    if r.u8()? != 1 {
                        return Err(bad());
                    }
                    let flag = match (state.as_str(), r.utf()?.as_str(), r.u8()?) {
                        (_, "aim", 5) => {
                            aiming = Some(read_bool(&mut r)?);
                            1
                        }
                        (AIM, "aim_floor", 5) => {
                            read_bool(&mut r)?;
                            2
                        }
                        (AIM, "aim_floor_distance", 28) | (STRAFE, "strafe_speed", 28)
                            if r.f32()?.is_finite() =>
                        {
                            4
                        }
                        _ => return Err(bad()),
                    };
                    if seen & flag != 0 {
                        return Err(bad());
                    }
                    seen |= flag;
                }
            }
            (WALL, 9) | (FENCE, 16) => {
                climb = Some(decode_climb(&mut r, state == WALL)?);
            }
            (CLIMB_UP | CLIMB_DOWN, count @ 2..=4) => {
                let direction = if state == CLIMB_UP {
                    VerticalClimb::Up
                } else {
                    VerticalClimb::Down
                };
                let climbing = decode_vertical_climb(&mut r, count, position, direction)?;
                vertical_climb = Some((direction, climbing));
            }
            (FALLING, count @ 1..=2) => {
                let mut climbing = None;
                let mut impact = None;
                for _ in 0..count {
                    if r.u8()? != 1 {
                        return Err(bad());
                    }
                    match (r.utf()?.as_str(), r.u8()?) {
                        ("climbing", 5) if climbing.is_none() => {
                            climbing = Some(read_bool(&mut r)?)
                        }
                        ("landing_impact", 28) if impact.is_none() => {
                            let value = r.f32()?;
                            if !value.is_finite() || value < 0.0 {
                                return Err(bad());
                            }
                            impact = Some(value);
                        }
                        _ => return Err(bad()),
                    }
                }
                falling = Some(Falling {
                    climbing: climbing.ok_or_else(bad)?,
                    landing_impact: impact,
                });
            }
            (IDLE, 0) => {}
            (GET_UP, 3) => {
                let mut seen = 0;
                for _ in 0..3 {
                    if r.u8()? != 1 {
                        return Err(bad());
                    }
                    let flag = match (r.utf()?.as_str(), r.u8()?) {
                        ("force", 5) => {
                            read_bool(&mut r)?;
                            1
                        }
                        ("moving", 5) => {
                            read_bool(&mut r)?;
                            2
                        }
                        ("iso_direction", 32) if (0..8).contains(&r.i32()?) => 4,
                        _ => return Err(bad()),
                    };
                    if seen & flag != 0 {
                        return Err(bad());
                    }
                    seen |= flag;
                }
                if seen != 7 {
                    return Err(bad());
                }
            }
            (FITNESS, 6) => fitness = Some(decode_fitness(&mut r)?),
            (WINDOW, 5) => window_climb = Some(decode_window_climb(&mut r, player)?),
            (OPEN_WINDOW | CLOSE_WINDOW, 1) => {
                let opening = state == OPEN_WINDOW;
                let key = if opening { "window" } else { "iso_window" };
                if r.u8()? != 1 || r.utf()? != key || r.u8()? != 7 || r.u8()? != 1 {
                    return Err(bad());
                }
                let window = ObjectRef {
                    index: r.i16()?,
                    x: r.i32()?,
                    y: r.i32()?,
                    z: r.u8()? as i8,
                };
                if window.index < 0 {
                    return Err(bad());
                }
                window_action = Some(WindowAction { window, opening });
            }
            (SWIPE, 7) => decode_swipe(&mut r)?,
            (MOVEMENT, 2) => {
                let mut seen = 0;
                for _ in 0..2 {
                    if r.u8()? != 1 {
                        return Err(bad()); // Network Kahlua string key.
                    }
                    let flag = match r.utf()?.as_str() {
                        "run" => 1,
                        "sprint" => 2,
                        _ => return Err(bad()),
                    };
                    if seen & flag != 0 || r.u8()? != 5 || r.u8()? > 1 {
                        return Err(bad()); // A unique boolean parameter.
                    }
                    seen |= flag;
                }
            }
            (GROUND | FURNITURE, count @ 0..=4) => {
                let mut seen = 0;
                for _ in 0..count {
                    if r.u8()? != 1 {
                        return Err(bad());
                    }
                    let flag = match (state.as_str(), r.utf()?.as_str(), r.u8()?) {
                        (GROUND, "fire", 5) if r.u8()? <= 1 => 1,
                        (GROUND, "sitgroundanim", 1) | (FURNITURE, "before_sit_dir", 1)
                            if r.utf()?.len() <= 128 =>
                        {
                            2
                        }
                        (GROUND, "check_fire", 29) => {
                            r.i64()?;
                            4
                        }
                        (GROUND, "change_anim", 29) => {
                            r.i64()?;
                            8
                        }
                        (FURNITURE, "dir", 32) if (0..8).contains(&r.i32()?) => 4,
                        (FURNITURE, "sit_object", 7) => {
                            match r.u8()? {
                                0 => {}
                                1 => {
                                    let index = r.i16()?;
                                    let target = [
                                        r.i32()? as f32,
                                        r.i32()? as f32,
                                        f32::from(r.u8()? as i8),
                                    ];
                                    if index < 0
                                        || (target[0] - position[0]).abs() > 8.0
                                        || (target[1] - position[1]).abs() > 8.0
                                        || (target[2] - position[2]).abs() > 1.0
                                    {
                                        return Err(bad());
                                    }
                                }
                                _ => return Err(bad()),
                            }
                            8
                        }
                        _ => return Err(bad()),
                    };
                    if seen & flag != 0 {
                        return Err(bad());
                    }
                    seen |= flag;
                }
            }
            _ => return Err(bad()),
        }
        let expected_event = animation.and_then(|a| a.event);
        match r.i32()? {
            1 if state == FISHING => {
                if r.utf()? != "EventFishing" || !r.utf()?.is_empty() {
                    return Err(bad());
                }
            }
            1 if expected_event.is_some() => {
                if Some(r.utf()?.as_str()) != expected_event || !r.utf()?.is_empty() {
                    return Err(bad());
                }
            }
            0 if animation.is_some_and(|a| a.optional_event) => {}
            _ if expected_event.is_some() => return Err(bad()),
            0 => {}
            1 if corpse_drag_fence.is_some()
                && r.utf()? == "GrappleThrowOverFence"
                && r.utf()?.is_empty() => {}
            count @ 1..=2 if corpse_drag_window.is_some() || corpse_drag_storage.is_some() => {
                let event = if corpse_drag_window.is_some() {
                    "GrappleThrowOutWindow"
                } else {
                    "GrappleThrowIntoContainer"
                };
                if r.utf()? != event || !r.utf()?.is_empty()
                    || (count == 2 && (r.utf()? != "Turn180Started" || !r.utf()?.is_empty()))
                {
                    return Err(bad());
                }
            }
            1 if state == GET_UP && r.utf()? == "washit" && r.utf()?.is_empty() => {}
            // A fast aim reversal carries the same empty event as a walking turn.
            1 if matches!(state.as_str(), MOVEMENT | AIM | STRAFE)
                && r.utf()? == "Turn180Started" && r.utf()?.is_empty() => {}
            1 if state == OPEN_WINDOW && r.utf()? == "EventOpenWindow" && r.utf()?.is_empty() => {}
            1 if state == CLOSE_WINDOW && r.utf()? == "EventCloseWindow" && r.utf()?.is_empty() => {}
            1 if state == WINDOW && r.utf()? == "EventClimbWindow" && r.utf()?.is_empty() => {}
            2 if state == WINDOW => {
                let first = r.utf()?;
                if !r.utf()?.is_empty() {
                    return Err(bad());
                }
                let second = r.utf()?;
                if !matches!(
                    (first.as_str(), second.as_str()),
                    ("EventClimbWindow", "Turn180Started") | ("Turn180Started", "EventClimbWindow")
                ) || !r.utf()?.is_empty()
                {
                    return Err(bad());
                }
            }
            2 if fitness.is_some()
                && r.utf()? == "EventUpdateFitness"
                && r.utf()?.is_empty()
                && r.utf()? == "EventFitness"
                && r.utf()?.is_empty() => {}
            count @ 1..=2 if climb.is_some() => {
                if count == 2
                    && (state != FENCE || r.utf()? != "Turn180Started" || !r.utf()?.is_empty())
                {
                    return Err(bad());
                }
                let event = if state == WALL { "EventClimbWall" } else { "EventClimbFence" };
                if r.utf()? != event || !r.utf()?.is_empty() {
                    return Err(bad());
                }
            }
            // At a blocked rope top the automatic descent request can
            // still be queued when the player reverses manually.
            2 if matches!(
                vertical_climb,
                Some((VerticalClimb::Up, false) | (VerticalClimb::Down, true))
            ) && r.utf()? == "EventClimbDownRope"
                && r.utf()?.is_empty()
                && r.utf()? == "EventClimbDown"
                && r.utf()?.is_empty() => {}
            1 if vertical_climb.is_some() => {
                let event = r.utf()?;
                let valid = match vertical_climb {
                    Some((VerticalClimb::Up, true)) => {
                        matches!(
                            event.as_str(),
                            "EventClimbLadder" | "EventClimbRope" | "EventClimb"
                        )
                    }
                    Some((VerticalClimb::Down, true)) => matches!(
                        event.as_str(),
                        "EventClimbDownLadder" | "EventClimbDownRope" | "EventClimbDown" | "Turn180Started"
                    ),
                    Some((VerticalClimb::Up, false)) => matches!(
                        event.as_str(), "EventClimbDown" | "EventClimbWindow" | "EventClimbFence"
                    ),
                    Some((VerticalClimb::Down, false)) => event == "EventClimb",
                    None => false,
                };
                if !valid || !r.utf()?.is_empty() {
                    return Err(bad());
                }
            }
            count @ 1..=16 if seating.is_some() => {
                for _ in 0..count {
                    let name = r.utf()?;
                    let value = r.utf()?;
                    if name.is_empty()
                        || name.len() > 128
                        || value.len() > 128
                        || name.chars().chain(value.chars()).any(char::is_control)
                    {
                        return Err(bad());
                    }
                }
            }
            _ => return Err(bad()),
        }
        let entering = match r.i32()? {
            0 => true,
            1 if fitness.is_some() => {
                fitness.as_mut().unwrap().executing = true;
                false
            }
            2 if state != FENCE => false,
            _ => return Err(bad()),
        };
        if animation.is_some_and(|a| a.entering != entering) {
            return Err(bad());
        }
        if vertical_climb.is_some_and(|(_, climbing)| climbing != entering) {
            return Err(bad());
        }
        // Stock retains the previous impact in the delegate when entering a
        // later fall. It is meaningful only on exit, where it is required.
        if falling.is_some_and(|fall| !entering && fall.landing_impact.is_none()) {
            return Err(bad());
        }
        r.finish()?;
        Ok(Self {
            player,
            position,
            action_animation,
            seating,
            entering,
            climb,
            window_climb,
            window_action,
            idle: state == IDLE,
            getting_up: state == GET_UP,
            swiping: state == SWIPE,
            vertical_climb: vertical_climb.map(|(direction, _)| direction),
            falling,
            fitness,
            aiming,
            corpse_drag_target,
            corpse_drag_fence,
            corpse_drag_window,
            corpse_drag_storage,
            corpse_drag_release,
        })
    }
}

#[derive(Clone, Copy)]
struct Animation {
    entering: bool,
    event: Option<&'static str>,
    optional_event: bool,
}

// FishingState.setParams sends animation variables independently of the
// angler's FishingAction. No catch or inventory data comes from this state.
fn decode_fishing_pose(r: &mut Reader<'_>) -> Result<(), DecodeError> {
    let bad = || DecodeError::BadItem("fishing pose");
    let mut seen = 0;
    for _ in 0..5 {
        if r.u8()? != 1 { return Err(bad()); }
        let key = r.utf()?;
        let bit = match (key.as_str(), r.u8()?) {
            ("aim", 5) => { read_bool(r)?; 1 }
            ("fishing_finished", 5) => { read_bool(r)?; 2 }
            ("fishing_x" | "fishing_y", 1) => {
                let value = r.utf()?;
                if !value.is_empty() && (value.len() > 32 || !value.parse::<f64>().is_ok_and(f64::is_finite)) {
                    return Err(bad());
                }
                if key == "fishing_x" { 4 } else { 8 }
            }
            ("fishing_stage", 1) => {
                if !matches!(r.utf()?.as_str(), "" | "Idle" | "Cast" | "Strike"
                    | "StrikeMedium" | "StrikeHard" | "PickUp" | "PickUpTrash") {
                    return Err(bad());
                }
                16
            }
            _ => return Err(bad()),
        };
        if seen & bit != 0 { return Err(bad()); }
        seen |= bit;
    }
    Ok(())
}

// IsoPlayer.onIdlePerformFidgets and the cough/sneeze paths choose the
// gesture locally. PlayerExtState sends both parameters in either order.
fn decode_gesture(r: &mut Reader<'_>) -> Result<Animation, DecodeError> {
    let bad = || DecodeError::BadItem("player gesture");
    let mut playing = None;
    let mut has_name = false;
    for _ in 0..2 {
        if r.u8()? != 1 {
            return Err(bad());
        }
        match (r.utf()?.as_str(), r.u8()?) {
            ("ext_playing", 5) if playing.is_none() => playing = Some(read_bool(r)?),
            ("ext", 1) if !has_name => {
                if !matches!(r.utf()?.as_str(),
                    "1" | "2" | "3" | "4" | "5" | "BentDouble" | "BridgeNose" | "ChewNails"
                    | "Cough" | "PainHead1" | "PainHead2" | "PainStomach1" | "PainStomach2"
                    | "PainArmL" | "PainArmR" | "PainHandL" | "PainHandR" | "PainLegL"
                    | "PainLegR" | "PainTorso" | "PullAtColar" | "ShiftWeight" | "Shiver"
                    | "Sneeze1" | "Sneeze2" | "Sway" | "TiredStretch" | "WipeArmL"
                    | "WipeArmR" | "WipeBrow" | "WipeHead" | "WipeLeftArm" | "WipeLegL"
                    | "WipeLegR" | "WipeTorso1" | "WipeTorso2" | "Yawn"
                ) {
                    return Err(bad());
                }
                has_name = true;
            }
            _ => return Err(bad()),
        }
    }
    let entering = playing.ok_or_else(bad)?;
    Ok(Animation { entering, event: entering.then_some("EventDoExt"), optional_event: false })
}

// The recipient applies these variables to the remote character. Keep the
// accepted variable names, values and events tied to the action that sent them.
fn decode_action_animation(r: &mut Reader<'_>, count: i32, substate: bool) -> Result<Animation, DecodeError> {
    let bad = || DecodeError::BadItem("player action animation");
    let mut seen = 0;
    let mut entering = false;
    let mut action = None;
    let mut loot = None;
    let mut bandage = None;
    let mut food = None;
    let mut attach = None;
    let mut wear = None;
    let mut zero_speed = false;
    let (mut reload, mut loading, mut racking, mut rack_aim) = (None, None, None, None);
    for _ in 0..count {
        if r.u8()? != 1 {
            return Err(bad());
        }
        let bit = match (r.utf()?.as_str(), r.u8()?) {
            ("variables", 38) => {
                let n = r.i32()?;
                if !(0..=5).contains(&n) {
                    return Err(bad());
                }
                for _ in 0..n {
                    let field = match r.utf()?.as_str() {
                        "PerformingAction" => &mut action,
                        "LootPosition" => &mut loot,
                        "BandageType" => &mut bandage,
                        "FoodType" => &mut food,
                        "AttachAnim" => &mut attach,
                        "WearClothingLocation" => &mut wear,
                        "WeaponReloadType" => &mut reload,
                        "isLoading" => &mut loading,
                        "isRacking" => &mut racking,
                        "RackAiming" => &mut rack_aim,
                        _ => return Err(bad()),
                    };
                    if field.replace(r.utf()?).is_some() {
                        return Err(bad());
                    }
                }
                1
            }
            ("stage", 37) => {
                entering = match r.i32()? {
                    0 => true,
                    2 => false,
                    _ => return Err(bad()),
                };
                2
            }
            ("override", 5) => {
                read_bool(r)?;
                4
            }
            ("sitonground", 5) if !read_bool(r)? => 8,
            // Stock retains this animation variable across subsequent actions.
            // ISReloadWeaponAction accounts for skill, panic, strap and driving.
            ("reload_speed", 28) => {
                let speed = r.f32()?;
                // PlayerActionsState includes this field even when no reload
                // is playing. Stock can clear it to zero after racking.
                zero_speed = speed == 0.0;
                if !zero_speed && !(0.47..=2.08).contains(&speed) {
                    return Err(bad());
                }
                16
            }
            (hand @ ("primary" | "secondary"), 1) => {
                // Stock sends static model identifiers or a qualified item
                // name, including on exit. Never accept a path or free text.
                let model = r.utf()?;
                if model.len() > 128 || model.split('.').count() > 2
                    || model.split('.').any(|part| part.is_empty()
                        || !part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
                {
                    return Err(bad());
                }
                if hand == "primary" { 32 } else { 64 }
            }
            _ => return Err(bad()),
        };
        if seen & bit != 0 {
            return Err(bad());
        }
        seen |= bit;
    }
    if seen & 31 != 31 {
        return Err(bad());
    }
    if reload.is_some() || loading.is_some() || racking.is_some() || rack_aim.is_some() {
        if (entering && zero_speed) || food.is_some() || wear.is_some() || attach.is_some()
            || loot.is_some() || bandage.is_some() || (loading.is_none() && racking.is_none())
            || (rack_aim.is_some() && racking.is_none())
        {
            return Err(bad());
        }
        let flags = [loading.as_deref(), racking.as_deref(), rack_aim.as_deref()];
        if entering {
            if action.as_deref() != Some("Reload")
                || !matches!(reload.as_deref(), Some("boltaction" | "boltactionnomag" | "doublebarrelshotgun"
                    | "doublebarrelshotgunsawn" | "handgun" | "leveraction" | "revolver" | "shotgun"))
                || !flags.iter().flatten().all(|v| matches!(*v, "true" | "false"))
                || !flags[..2].contains(&Some("true"))
            {
                return Err(bad());
            }
        } else if action.as_deref() != Some("") || reload.as_deref() != Some("")
            || !flags.iter().flatten().all(|v| v.is_empty())
        {
            return Err(bad());
        }
        // The same rack can enter as a substate after its event was consumed.
        // Both forms occur in the paired 42.23 spectator capture.
        let optional_event = entering && substate && racking.as_deref() == Some("true");
        return Ok(Animation { entering, event: entering.then_some("EventReloading"), optional_event });
    }
    // PlayerActionsState adds AttachAnim on entry only. The hotbar and
    // clothing locations come from the stock Lua animation tables.
    if attach.is_some() || wear.is_some() {
        if loot.is_some() || bandage.is_some() || food.is_some() {
            return Err(bad());
        }
        let (event, optional_event) = match (entering, action.as_deref(), attach.as_deref(), wear.as_deref()) {
            (true, Some("AttachItem" | "DetachItem"),
                Some("belt left" | "belt right" | "holster left" | "holster right" | "back"), None)
                => (Some("EventAttachItem"), false),
            // ISUnequipAction omits EventWearClothing when removing a bag.
            (true, Some("WearClothing"), None,
                Some(location @ ("" | "Face" | "Feet" | "Jacket" | "Legs" | "Pullover" | "Waist")))
                => (Some("EventWearClothing"), location.is_empty()),
            (false, Some(""), None, Some("")) => (None, false),
            _ => return Err(bad()),
        };
        return Ok(Animation { entering, event, optional_event });
    }
    if food.is_some() || matches!(action.as_deref(), Some("Eat" | "Drink")) {
        if loot.is_some() || bandage.is_some() {
            return Err(bad());
        }
        // ISEatFoodAction and ISDrinkFluidAction use the same event. Limit
        // animation selectors to the 42.23 scripts and their Lua aliases.
        let valid = match (entering, action.as_deref(), food.as_deref()) {
            (true, Some("Eat" | "Drink"), None | Some(
                "2hand" | "2handbowl" | "2handforced" | "BleachBottle" | "Bottle"
                | "Bourbon" | "Bucket" | "Candrink" | "Cigarettes" | "EatBox"
                | "EatOffStick" | "EatSmall" | "GlugFood" | "Pipe" | "Pizza" | "Plate"
                | "Popcan" | "Pot" | "PotForged" | "Saucepan" | "Sniff" | "Teacup"
                | "bottle" | "bowl" | "plate" | "NoSpoon" | "can" | "drink" | "eatBox"
            )) => true,
            (false, Some(""), Some("")) => true,
            _ => false,
        };
        if !valid {
            return Err(bad());
        }
        return Ok(Animation { entering, event: entering.then_some("EventEating"), optional_event: false });
    }
    let mut optional_event = false;
    let event = match (entering, action.as_deref(), loot.as_deref(), bandage.as_deref()) {
        (false, None, None, None)
        | (false, Some(""), None | Some(""), None | Some("")) => None,
        (true, Some("EquipItem"), None, None) => Some("EventAttachItem"),
        (true, Some("UnequipItem" | "TransferItemOnSelf" | "DropWhileMoving"), None, None) => None,
        // A bag removal queued during unpacking can enter the substate
        // before ISUnequipAction adds the empty WearClothingLocation.
        (true, Some("WearClothing"), None, None) if substate => None,
        (true, Some("Loot"), Some("" | "Low" | "Mid" | "High"), None) => Some("EventLootItem"),
        (true, Some("Bandage"), None, part) => {
            if !matches!(part, None | Some("Head" | "LowerBody" | "UpperBody"
                | "LeftArm" | "RightArm" | "LeftLeg" | "RightLeg")) {
                return Err(bad());
            }
            // EventBandage can precede the body-part update on a separate frame.
            optional_event = part.is_some();
            Some("EventBandage")
        }
        (true, Some("BuildLow" | "DigTrowel"), None, None) => {
            optional_event = true;
            Some("Turn180Started")
        }
        (true, Some("VehicleWorkOnMid" | "VehicleWorkOnTire" | "TakeGasFromVehicle"
            | "fill_container_tap" | "refuelgascan" | "TakeGasFromPump"
            | "Making" | "SlicingFood_Surface" | "Disassemble"), None, None) => None,
        _ => return Err(bad()),
    };
    Ok(Animation { entering, event, optional_event })
}

fn decode_corpse_drag(r: &mut Reader<'_>, count: i32) -> Result<(i16, Option<u8>, Option<ObjectRef>, Option<ContainerId>, bool), DecodeError> {
    let bad = || DecodeError::BadItem("player corpse drag State");
    let mut seen = 0u16;
    let mut target = None;
    let mut over_fence = false;
    let mut fence = None;
    let mut out_window = false;
    let mut window = None;
    let mut into_storage = false;
    let mut storage = None;
    let mut retrieving = false;
    let mut active = false;
    for _ in 0..count {
        if r.u8()? != 1 {
            return Err(bad());
        }
        let flag = match (r.utf()?.as_str(), r.u8()?) {
            ("grunt_counter", 0) if r.i32()? == 0 => 1,
            ("grappling_type", 1) => {
                let kind = r.utf()?;
                retrieving = kind == "PickUpCorpseItem";
                if !retrieving && !matches!(kind.as_str(), "BwdDrag" | "BwdDragHead" | "BwdDragLegs"
                    | "BwdDragHeadOnFront" | "BwdDragLegsOnFront")
                {
                    return Err(bad());
                }
                2
            }
            ("do_continue_grapple", 5) => {
                active |= read_bool(r)?;
                4
            }
            ("do_grapple", 5) => {
                active |= read_bool(r)?;
                8
            }
            ("is_throw_out_window", 5) => {
                out_window = read_bool(r)?;
                16
            }
            ("is_throw_over_fence", 5) => {
                over_fence = read_bool(r)?;
                32
            }
            ("is_throw_into_container", 5) => {
                into_storage = read_bool(r)?;
                64
            }
            ("bearing_from_grapple_target", 28) if r.f32()?.is_finite() => 128,
            ("grappling_target", 35) => {
                let id = r.i16()?;
                if id < 0 {
                    return Err(bad());
                }
                target = Some(id);
                256
            }
            ("thrown_over_fence_dir", 32) => {
                let direction = r.i32()?;
                if !matches!(direction, 0 | 2 | 4 | 6) {
                    return Err(bad());
                }
                fence = Some(direction as u8);
                512
            }
            ("thrown_out_window_obj", 7) if r.u8()? == 1 => {
                let index = r.i16()?;
                if index < 0 {
                    return Err(bad());
                }
                window = Some(ObjectRef { index, x: r.i32()?, y: r.i32()?, z: r.u8()? as i8 });
                1024
            }
            ("thrown_into_container_obj", 9) => {
                storage = Some(ContainerId::read(r)?);
                2048
            }
            _ => return Err(bad()),
        };
        if seen & flag != 0 {
            return Err(bad());
        }
        seen |= flag;
    }
    if seen & 511 != 511 || over_fence != fence.is_some() || out_window != window.is_some()
        || (into_storage && storage.is_none())
    {
        return Err(bad());
    }
    // BwdDrag retains the source container after PickUpCorpseItem.
    // The server checks its identity against the active drag.
    let release = !active && !retrieving && !into_storage && !over_fence && !out_window;
    Ok((target.ok_or_else(bad)?, fence, window, storage, release))
}

fn decode_vertical_climb(
    r: &mut Reader<'_>,
    count: i32,
    position: [f32; 3],
    direction: VerticalClimb,
) -> Result<bool, DecodeError> {
    let bad = || DecodeError::BadItem("player vertical climb State");
    let mut seen = 0;
    let mut climbing = false;
    let expected_direction = match direction {
        VerticalClimb::Up => 0,
        VerticalClimb::Down => 1,
    };
    for _ in 0..count {
        if r.u8()? != 1 {
            return Err(bad());
        }
        let flag = match (r.utf()?.as_str(), r.u8()?) {
            ("speed", 28) if (0.0..=1.0).contains(&r.f32()?) => 1,
            ("climb", 5) => {
                climbing = read_bool(r)?;
                2
            }
            ("direction", 39) if r.i32()? == expected_direction => 4,
            ("climbingLadder", 7) => {
                match r.u8()? {
                    0 => {}
                    1 => {
                        let index = r.i16()?;
                        let ladder = [r.i32()? as f32, r.i32()? as f32, f32::from(r.u8()? as i8)];
                        if index < 0
                            || ladder
                                .into_iter()
                                .zip(position)
                                .any(|(a, b)| (a - b).abs() > 2.0)
                        {
                            return Err(bad());
                        }
                    }
                    _ => return Err(bad()),
                }
                8
            }
            _ => return Err(bad()),
        };
        if seen & flag != 0 {
            return Err(bad());
        }
        seen |= flag;
    }
    // 42.23 derives direction from the state class. Validate the
    // redundant direction when present in older captured transitions.
    if seen & 3 != 3 {
        return Err(bad());
    }
    Ok(climbing)
}

fn decode_fitness(r: &mut Reader<'_>) -> Result<FitnessTransition, DecodeError> {
    let bad = || DecodeError::BadItem("player fitness State");
    let mut seen = 0u8;
    let mut exercise = None;
    let mut ended = false;
    for _ in 0..6 {
        if r.u8()? != 1 {
            return Err(bad());
        }
        let key = match (r.utf()?.as_str(), r.u8()?) {
            ("exercise_ended", 5) => {
                ended |= r.bool()?;
                1
            }
            ("fitness_finished", 5) => {
                ended |= r.bool()?;
                2
            }
            ("fitness_struggle", 5) => {
                r.bool()?;
                4
            }
            ("exercise_type", 1) => {
                let name = r.utf()?;
                exercise = crate::health::fitness::EXERCISES
                    .iter()
                    .position(|kind| *kind == name);
                8
            }
            ("exercise_hand", 1) if matches!(r.utf()?.as_str(), "" | "left" | "right") => 16,
            ("fitness_speed", 28) if (0.0..=4.0).contains(&r.f32()?) => 32,
            _ => return Err(bad()),
        };
        if seen & key != 0 {
            return Err(bad());
        }
        seen |= key;
    }
    Ok(FitnessTransition {
        exercise: exercise.ok_or_else(bad)?,
        ended,
        executing: false,
    })
}

fn decode_swipe(r: &mut Reader<'_>) -> Result<(), DecodeError> {
    let bad = || DecodeError::BadItem("player swipe State");
    let mut seen = 0;
    for _ in 0..7 {
        if r.u8()? != 1 {
            return Err(bad());
        }
        let field = match (r.utf()?.as_str(), r.u8()?) {
            ("attacked", 5) => {
                read_bool(r)?;
                1
            }
            ("lower_condition", 5) => {
                read_bool(r)?;
                2
            }
            ("is_throwing", 5) => {
                read_bool(r)?;
                4
            }
            ("is_grapple_window", 5) if !read_bool(r)? => 8,
            ("do_continue_grapple", 5) if !read_bool(r)? => 16,
            ("do_grapple", 5) if !read_bool(r)? => 32,
            ("grappling_type", 1) if r.utf()?.is_empty() => 64,
            _ => return Err(bad()),
        };
        if seen & field != 0 {
            return Err(bad());
        }
        seen |= field;
    }
    Ok(())
}

fn decode_window_climb(r: &mut Reader<'_>, player: i16) -> Result<WindowClimb, DecodeError> {
    let bad = || DecodeError::BadItem("window climb State");
    let mut result = None;
    let mut scratched = false;
    let mut seen = 0;
    for _ in 0..5 {
        if r.u8()? != 1 {
            return Err(bad());
        }
        let field = match (r.utf()?.as_str(), r.u8()?) {
            ("zombie_on_floor", 5) if !read_bool(r)? => 1,
            ("scratched", 5) => {
                scratched = read_bool(r)?;
                2
            }
            ("prev_state", 33)
                if matches!(r.utf()?.as_str(), IDLE | MOVEMENT | CLIMB_UP | "zombie.ai.states.PlayerActionsState") => 4,
            ("outcome", 1) if r.utf()?.len() <= 64 => 8,
            ("params", 34) => {
                let start = [r.i32()?, r.i32()?];
                let end = [r.i32()?, r.i32()?];
                let z = r.u8()? as i8;
                let opposite = [r.i32()?, r.i32()?];
                let [dx, dy] = match r.u8()? {
                    0 => [0, -1],
                    2 => [-1, 0],
                    4 => [0, 1],
                    6 => [1, 0],
                    _ => return Err(bad()),
                };
                if r.i16()? != player || r.u8()? != 1 || r.u8()? != 1 {
                    return Err(bad());
                }
                let window = ObjectRef { index: r.i16()?, x: r.i32()?, y: r.i32()?, z: r.u8()? as i8 };
                let flags = r.u8()?;
                let along = (i64::from(end[0]) - i64::from(opposite[0])) * i64::from(dx)
                    + (i64::from(end[1]) - i64::from(opposite[1])) * i64::from(dy);
                if window.index < 0 || window.z != z || flags & !31 != 0 || flags & 1 == 0
                    || start[0].checked_add(dx) != Some(opposite[0])
                    || start[1].checked_add(dy) != Some(opposite[1])
                    || (flags & 4 == 0 && end != opposite)
                    || !(0..=8).contains(&along)
                    || i64::from(end[0]) != i64::from(opposite[0]) + along * i64::from(dx)
                    || i64::from(end[1]) != i64::from(opposite[1]) + along * i64::from(dy)
                {
                    return Err(bad());
                }
                result = Some(WindowClimb {
                    edge: ClimbEdge { start, end: opposite, z: i32::from(z) },
                    window,
                    scratched: flags & 2 != 0,
                    sheet_rope: flags & 16 != 0,
                });
                16
            }
            _ => return Err(bad()),
        };
        if seen & field != 0 {
            return Err(bad());
        }
        seen |= field;
    }
    result.filter(|climb| climb.scratched == scratched).ok_or_else(bad)
}

fn decode_climb(r: &mut Reader<'_>, wall: bool) -> Result<(ClimbEdge, Climb), DecodeError> {
    let bad = || DecodeError::BadItem("player climb State");
    let mut edge = ClimbEdge {
        start: [0; 2],
        end: [0; 2],
        z: 0,
    };
    let mut direction = -1;
    let mut struggle = false;
    let mut strain = 0.0;
    let mut run = false;
    let mut sprint = false;
    let mut sheet_rope = false;
    let mut seen = 0u32;
    for _ in 0..if wall { 9 } else { 16 } {
        if r.u8()? != 1 {
            return Err(bad());
        }
        let key = r.utf()?;
        let tag = r.u8()?;
        let field = match (key.as_str(), tag) {
            ("start_x", 0) => {
                edge.start[0] = r.i32()?;
                0
            }
            ("start_y", 0) => {
                edge.start[1] = r.i32()?;
                1
            }
            ("end_x", 0) => {
                edge.end[0] = r.i32()?;
                2
            }
            ("end_y", 0) => {
                edge.end[1] = r.i32()?;
                3
            }
            ("z", 0) => {
                edge.z = r.i32()?;
                4
            }
            ("dir", 32) => {
                direction = r.i32()?;
                5
            }
            ("struggle", 5) if wall => {
                struggle = read_bool(r)?;
                6
            }
            ("success", 5) if wall => {
                read_bool(r)?;
                7
            }
            ("strain", 28) if wall => {
                strain = r.f32()?;
                8
            }
            ("run", 5) if !wall => {
                run = read_bool(r)?;
                6
            }
            ("sprint", 5) if !wall => {
                sprint = read_bool(r)?;
                7
            }
            ("solid_floor", 5) if !wall => {
                read_bool(r)?;
                8
            }
            ("collidable", 5) if !wall => {
                read_bool(r)?;
                9
            }
            ("counter", 5) if !wall => {
                read_bool(r)?;
                10
            }
            ("scratch", 5) if !wall => {
                read_bool(r)?;
                11
            }
            ("zombie_on_floor", 5) if !wall => {
                read_bool(r)?;
                12
            }
            ("sheet_rope", 5) if !wall => {
                sheet_rope = read_bool(r)?;
                13
            }
            ("prev_state", 33) if !wall => {
                if !matches!(
                    r.utf()?.as_str(),
                    IDLE | MOVEMENT | CLIMB_UP | "zombie.ai.states.PlayerActionsState"
                ) {
                    return Err(bad());
                }
                14
            }
            ("outcome", 1) if !wall => {
                if r.utf()?.len() > 64 {
                    return Err(bad());
                }
                15
            }
            _ => return Err(bad()),
        };
        let mask = 1 << field;
        if seen & mask != 0 {
            return Err(bad());
        }
        seen |= mask;
    }
    let [dx, dy] = match direction {
        0 => [0, -1],
        2 => [-1, 0],
        4 => [0, 1],
        6 => [1, 0],
        _ => return Err(bad()),
    };
    if edge.start[0].checked_add(dx) != Some(edge.end[0])
        || edge.start[1].checked_add(dy) != Some(edge.end[1])
        || !(0.0..=100.0).contains(&strain)
    {
        return Err(bad());
    }
    let climb = if wall {
        Climb::Wall { struggle, strain }
    } else {
        Climb::Fence { run, sprint, sheet_rope }
    };
    Ok((edge, climb))
}

fn read_bool(r: &mut Reader<'_>) -> Result<bool, DecodeError> {
    match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DecodeError::BadItem("player climb boolean")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn captured_corpse_retrieval_state_carries_the_source_container() {
        let hex = concat!(
            "462874e4461333780000000000000100257a6f6d6269652e61692e7374617465732e506c617965724472616767",
            "696e67436f72707365000000000a010013646f5f636f6e74696e75655f67726170706c65050101001b6265617269",
            "6e675f66726f6d5f67726170706c655f7461726765741c0000000001001369735f7468726f775f6f75745f7769",
            "6e646f77050001000e67726170706c696e675f747970650100105069636b5570436f727073654974656d01001369",
            "735f7468726f775f6f7665725f66656e6365050001000d6772756e745f636f756e746572000000000001001974",
            "68726f776e5f696e746f5f636f6e7461696e65725f6f626a090400002a1e000024cc0000010000010010677261",
            "70706c696e675f74617267657423155901000a646f5f67726170706c65050001001769735f7468726f775f696e",
            "746f5f636f6e7461696e657205000000000000000000",
        );
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect::<Vec<_>>();
        let state = super::PlayerLocomotionState::decode(&bytes).unwrap();
        assert!(state.entering);
        assert_eq!(state.corpse_drag_target, Some(5465));
        assert_eq!(
            state.corpse_drag_storage,
            Some(super::ContainerId::ObjectContainer {
                x: 10782, y: 9420, z: 0, index: 1, container_index: 0,
            })
        );
    }

    #[test]
    fn captured_corpse_drag_release_retains_the_retrieval_container() {
        // Stock 42.23 frame 10031. The movement state differs by one flag.
        let hex = concat!(
            "4627f6bb46130e7b0000000000040100257a6f6d6269652e61692e7374617465732e506c61796572447261676769",
            "6e67436f72707365000000000a01000a646f5f67726170706c65050001001067726170706c696e675f7461726765",
            "742305a901001b62656172696e675f66726f6d5f67726170706c655f7461726765741c0000000001000e67726170",
            "706c696e675f7479706501000b427764447261674865616401001369735f7468726f775f6f7665725f66656e6365",
            "050001001769735f7468726f775f696e746f5f636f6e7461696e657205000100197468726f776e5f696e746f5f63",
            "6f6e7461696e65725f6f626a0904000029fc000024c2000002000001001369735f7468726f775f6f75745f77696e",
            "646f770500010013646f5f636f6e74696e75655f67726170706c65050001000d6772756e745f636f756e74657200",
            "000000000000000000000000",
        );
        let mut bytes = (0..hex.len()).step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i+2], 16).unwrap()).collect::<Vec<_>>();
        let state = super::PlayerLocomotionState::decode(&bytes).unwrap();
        assert_eq!(state.corpse_drag_target, Some(1449));
        assert!(state.entering && state.corpse_drag_release);
        assert!(state.corpse_drag_storage.is_some());
        let key = b"do_continue_grapple";
        let index = bytes.windows(key.len()).position(|v| v == key).unwrap() + key.len() + 1;
        bytes[index] = 1;
        assert!(!super::PlayerLocomotionState::decode(&bytes).unwrap().corpse_drag_release);
    }

    #[test]
    fn captured_corpse_storage_state_names_the_deposit_container() {
        let hex = concat!(
            "462876f5461332a60000000000000100257a6f6d6269652e61692e7374617465732e506c617965724472616767",
            "696e67436f72707365000000000a010013646f5f636f6e74696e75655f67726170706c65050001001b6265617269",
            "6e675f66726f6d5f67726170706c655f7461726765741c0000000001001369735f7468726f775f6f75745f7769",
            "6e646f77050001000e67726170706c696e675f7479706501000b427764447261674c65677301001369735f746872",
            "6f775f6f7665725f66656e6365050001000d6772756e745f636f756e74657200000000000100197468726f776e",
            "5f696e746f5f636f6e7461696e65725f6f626a090400002a1e000024cc000001000001001067726170706c696e",
            "675f74617267657423155801000a646f5f67726170706c65050001001769735f7468726f775f696e746f5f636f",
            "6e7461696e6572050100000002001947726170706c655468726f77496e746f436f6e7461696e65720000000e54",
            "75726e31383053746172746564000000000002",
        );
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect::<Vec<_>>();
        let state = super::PlayerLocomotionState::decode(&bytes).unwrap();
        assert_eq!(state.corpse_drag_target, Some(5464));
        assert!(!state.corpse_drag_release);
        assert!(!state.entering);
        assert_eq!(
            state.corpse_drag_storage,
            Some(super::ContainerId::ObjectContainer {
                x: 10782,
                y: 9420,
                z: 0,
                index: 1,
                container_index: 0,
            })
        );
    }

    #[test]
    fn captured_corpse_window_state_names_the_opening() {
        let hex = concat!(
            "4628640046134aa70000000000000100257a6f6d6269652e61692e7374617465732e506c617965724472616767",
            "696e67436f72707365000000000a01000e67726170706c696e675f7479706501000b427764447261674c656773",
            "01000a646f5f67726170706c65050001001067726170706c696e675f7461726765742317ee01001369735f7468",
            "726f775f6f7665725f66656e6365050001001b62656172696e675f66726f6d5f67726170706c655f7461726765",
            "741c0000000001001369735f7468726f775f6f75745f77696e646f77050101000d6772756e745f636f756e7465",
            "7200000000000100157468726f776e5f6f75745f77696e646f775f6f626a0701000300002a18000024d2000100",
            "1769735f7468726f775f696e746f5f636f6e7461696e65720500010013646f5f636f6e74696e75655f67726170",
            "706c65050000000002001547726170706c655468726f774f757457696e646f770000000e5475726e3138305374",
            "6172746564000000000000",
        );
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect::<Vec<_>>();
        let state = super::PlayerLocomotionState::decode(&bytes).unwrap();
        assert!(state.entering);
        assert_eq!(state.corpse_drag_target, Some(6126));
        assert_eq!(state.corpse_drag_fence, None);
        assert_eq!(state.corpse_drag_window, Some(super::ObjectRef { index: 3, x: 10776, y: 9426, z: 0 }));
    }

    #[test]
    fn vehicle_get_up_relays_washit_on_entry_and_exit() {
        // Stock packet 87, frame 863 after a nonfatal knockdown.
        let hex = concat!(
            "462645c94614af9d0000000000000100217a6f6d6269652e61692e7374617465732e506c61796572",
            "476574557053746174650000000003010005666f726365050001000d69736f5f646972656374696f",
            "6e20000000070100066d6f76696e670500000000010006776173686974000000000000",
        );
        let mut bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect::<Vec<_>>();
        let decode = super::PlayerLocomotionState::decode;
        assert!(decode(&bytes).unwrap().entering);
        *bytes.last_mut().unwrap() = 2;
        assert!(!decode(&bytes).unwrap().entering);
        let event = bytes.windows(6).position(|s| s == b"washit").unwrap();
        bytes[event] = b'x';
        assert!(decode(&bytes).is_err());
    }

    #[test]
    fn captured_corpse_fence_state_matches_the_throw_event() {
        let hex = concat!(
            "46285eb3461371020000000000000100257a6f6d6269652e61692e7374617465732e506c617965724472616767",
            "696e67436f72707365000000000a01001369735f7468726f775f6f7665725f66656e6365050101001769735f74",
            "68726f775f696e746f5f636f6e7461696e6572050001000d6772756e745f636f756e7465720000000000010013",
            "69735f7468726f775f6f75745f77696e646f77050001000a646f5f67726170706c65050001001067726170706c",
            "696e675f74617267657423344901000e67726170706c696e675f7479706501000b427764447261674c65677301",
            "0013646f5f636f6e74696e75655f67726170706c65050001001b62656172696e675f66726f6d5f67726170706c",
            "655f7461726765741c000000000100157468726f776e5f6f7665725f66656e63655f6469722000000004000000",
            "01001547726170706c655468726f774f76657246656e6365000000000000",
        );
        let mut bytes = (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect::<Vec<_>>();
        let state = super::PlayerLocomotionState::decode(&bytes).unwrap();
        assert!(state.entering);
        assert_eq!(state.corpse_drag_target, Some(13385));
        assert_eq!(state.corpse_drag_fence, Some(4));
        let direction_end = bytes.windows(5).rposition(|window| window == [32, 0, 0, 0, 4]).unwrap() + 4;
        bytes[direction_end] = 5;
        assert!(super::PlayerLocomotionState::decode(&bytes).is_err());
    }

    use super::*;
    use crate::write_utf;

    // 42.23 PlayerActionsState parameter sets from two-client timed actions.
    fn action_pose(
        variables: &[(&str, &str)],
        models: &[(&str, &str)],
        events: &[&str],
        entering: bool,
    ) -> Vec<u8> {
        let mut p = vec![0; 14];
        p.push(1);
        write_utf(&mut p, ACTIONS);
        p.push(1);
        p.extend((5 + models.len() as i32).to_be_bytes());
        for (hand, name) in models {
            p.push(1);
            write_utf(&mut p, hand);
            p.push(1);
            write_utf(&mut p, name);
        }
        let stage = if entering { 0i32 } else { 2 };
        p.push(1);
        write_utf(&mut p, "stage");
        p.push(37);
        p.extend(stage.to_be_bytes());
        for (key, value) in [("override", entering), ("sitonground", false)] {
            p.push(1);
            write_utf(&mut p, key);
            p.extend([5, u8::from(value)]);
        }
        p.push(1);
        write_utf(&mut p, "reload_speed");
        p.push(28);
        p.extend(1f32.to_be_bytes());
        p.push(1);
        write_utf(&mut p, "variables");
        p.push(38);
        p.extend((variables.len() as i32).to_be_bytes());
        for (key, value) in variables {
            write_utf(&mut p, key);
            write_utf(&mut p, value);
        }
        p.extend((events.len() as i32).to_be_bytes());
        for event in events {
            write_utf(&mut p, event);
            write_utf(&mut p, "");
        }
        p.extend(stage.to_be_bytes());
        p
    }

    #[test]
    fn concurrent_action_poses_preserve_hand_models_and_typed_variables() {
        let craft = [("primary", "Umbrella_Closed_Blue"), ("secondary", "Base.CraftingMetalPart")];
        let bandage = [("BandageType", "LeftArm"), ("PerformingAction", "Bandage")];
        for packet in [
            action_pose(&[("PerformingAction", "Making")], &craft, &[], true),
            action_pose(&[("PerformingAction", "")], &craft, &[], false),
            action_pose(&[("PerformingAction", "SlicingFood_Surface")],
                &[("secondary", "Base.CraftingCarrot"), ("primary", "Base.Knife")], &[], true),
            action_pose(&[("PerformingAction", "Loot"), ("LootPosition", "Low")], &[], &["EventLootItem"], true),
            action_pose(&[("PerformingAction", "BuildLow")], &[], &["Turn180Started"], true),
            action_pose(&[("PerformingAction", "Disassemble")], &[("primary", "Screwdriver")], &[], true),
            action_pose(&[("PerformingAction", "DigTrowel")], &[("primary", "Trowel")], &[], true),
            action_pose(&bandage, &[], &["EventBandage"], true),
            action_pose(&bandage, &[], &[], true),
            action_pose(&[("BandageType", ""), ("PerformingAction", "")], &[], &[], false),
            action_pose(&[], &[], &[], false),
        ] {
            let state = PlayerLocomotionState::decode(&packet).unwrap();
            assert!(state.action_animation);
            assert_eq!(state.entering, packet.last() == Some(&0));
        }
    }

    #[test]
    fn inventory_animation_events_are_specific_to_the_slot_and_action() {
        let pose = |vars: &[(&str, &str)], events: &[&str], entering: bool| {
            PlayerLocomotionState::decode(&action_pose(vars, &[], events, entering))
        };
        for action in ["UnequipItem", "TransferItemOnSelf", "DropWhileMoving"] {
            let vars = [("PerformingAction", action)];
            assert!(pose(&vars, &[], true).unwrap().action_animation);
            assert!(pose(&vars, &["EventAttachItem"], true).is_err());
        }
        for action in ["AttachItem", "DetachItem"] {
            let vars = [("AttachAnim", "belt left"), ("PerformingAction", action)];
            assert!(pose(&vars, &["EventAttachItem"], true).unwrap().entering);
            assert!(pose(&vars, &[], true).is_err());
            assert!(pose(&vars, &[], false).is_err());
        }
        let bag = [("PerformingAction", "WearClothing"), ("WearClothingLocation", "")];
        assert!(pose(&bag, &["EventWearClothing"], true).is_ok());
        assert!(pose(&bag, &[], true).is_ok());
        assert!(pose(&bag[..1], &[], true).is_ok());
        assert!(pose(&bag[..1], &["EventAttachItem"], true).is_err());
        let jacket = [bag[0], ("WearClothingLocation", "Jacket")];
        assert!(pose(&jacket, &["EventWearClothing"], true).is_ok());
        assert!(pose(&jacket, &[], true).is_err());
        assert!(!pose(&[("PerformingAction", ""), bag[1]], &[], false).unwrap().entering);
        for invalid in [
            [("PerformingAction", "AttachItem"), ("AttachAnim", "unknown")],
            [bag[0], ("AttachAnim", "back")],
            [bag[0], ("WearClothingLocation", "unknown")],
        ] {
            assert!(pose(&invalid, &["EventAttachItem"], true).is_err());
            assert!(pose(&invalid, &["EventWearClothing"], true).is_err());
        }
    }

    #[test]
    fn food_and_drink_relay_after_rack_without_accepting_arbitrary_animation_variables() {
        let pose = |vars: &[(&str, &str)], event: &[&str], entering: bool| {
            let mut p = action_pose(vars, &[("secondary", "Base.Apple_Ground")], event, entering);
            let offset = p.windows(12).position(|w| w == b"reload_speed").unwrap() + 13;
            p[offset..offset+4].copy_from_slice(&0f32.to_be_bytes());
            PlayerLocomotionState::decode(&p)
        };
        let eat = [("PerformingAction", "Eat")];
        let drink = [("FoodType", "bottle"), ("PerformingAction", "Drink")];
        let event = ["EventEating"];
        for vars in [&eat[..], &drink[..]] {
            let state = pose(vars, &event, true).unwrap();
            assert!(state.entering && state.action_animation);
            assert!(pose(vars, &["EventReloading"], true).is_err());
            assert!(pose(vars, &[], false).is_err());
        }
        assert!(!pose(&[("FoodType", ""), ("PerformingAction", "")], &[], false).unwrap().entering);
        for vars in [
            [("FoodType", "unknown"), ("PerformingAction", "Drink")],
            [("FoodType", "bottle"), ("PerformingAction", "Loot")],
            [("LootPosition", "Low"), ("PerformingAction", "Eat")],
        ] {
            assert!(pose(&vars, &event, true).is_err());
        }
    }

    #[test]
    fn native_rack_pose_validates_variables_speed_and_exit() {
        let mut vars = [("PerformingAction", "Reload"), ("WeaponReloadType", "shotgun"),
                        ("isRacking", "true"), ("RackAiming", "true")];
        let packet = |vars: &[(&str, &str)], speed: f32| {
            let mut p = action_pose(vars, &[("primary", "Shotgun")], &["EventReloading"], true);
            let offset = p.windows(12).position(|w| w == b"reload_speed").unwrap() + 13;
            p[offset..offset+4].copy_from_slice(&speed.to_be_bytes());
            p
        };
        assert!(PlayerLocomotionState::decode(&packet(&vars, 1.2)).unwrap().entering);
        let mut late = action_pose(&vars, &[("primary", "Shotgun")], &[], true);
        assert!(PlayerLocomotionState::decode(&late).unwrap().entering);
        late[17 + ACTIONS.len()] = 0;
        assert!(PlayerLocomotionState::decode(&late).is_err());
        for bad in [0.0, f32::NAN, 4.0] {
            assert!(PlayerLocomotionState::decode(&packet(&vars, bad)).is_err());
        }
        vars[1].1 = "unknown";
        assert!(PlayerLocomotionState::decode(&packet(&vars, 1.2)).is_err());
        vars.iter_mut().for_each(|v| v.1 = "");
        assert!(!PlayerLocomotionState::decode(&action_pose(&vars, &[], &[], false)).unwrap().entering);
    }

    #[test]
    fn action_animation_rejects_unrelated_or_duplicate_fields_and_events() {
        let v = [("PerformingAction", "Making")];
        for packet in [
            action_pose(&v, &[("primary", "../model")], &[], true),
            action_pose(&v, &[("primary", "Hammer"), ("primary", "Hammer")], &[], true),
            action_pose(&v, &[], &["EventBandage"], true),
            action_pose(&[("PerformingAction", "Loot")], &[], &[], true),
            action_pose(&[("PerformingAction", "Making"), ("LootPosition", "Low")], &[], &[], true),
            action_pose(&[("PerformingAction", "Bandage"), ("BandageType", "Bad")], &[], &[], true),
            action_pose(&[("PerformingAction", "Bandage"), ("PerformingAction", "Bandage")], &[], &[], true),
            action_pose(&[("PerformingAction", "Making"), ("Unknown", "true")], &[], &[], true),
            action_pose(&v, &[], &[], false),
            action_pose(&[], &[], &[], true),
        ] {
            assert!(PlayerLocomotionState::decode(&packet).is_err());
        }
    }

    #[test]
    fn fishing_pose_tracks_stock_entry_strike_pickup_and_exit() {
        // Stock 42.23 frames 3236, 3290, 6742, 6786 and 6978.
        for stage in ["Idle", "Cast", "StrikeMedium", "PickUp", ""] {
            let mut packet = vec![0; 14];
            packet.push(1);
            write_utf(&mut packet, FISHING);
            packet.extend([0, 0, 0, 0, 5]);
            let finished = stage.is_empty();
            let pickup = finished || stage == "PickUp";
            let mut string = |key: &str, value: &str| {
                packet.push(1);
                write_utf(&mut packet, key);
                packet.push(1);
                write_utf(&mut packet, value);
            };
            string("fishing_x", if pickup { "-0.09213207083117543" } else { "" });
            string("fishing_stage", stage);
            string("fishing_y", if pickup { "-0.18585984262508654" } else { "" });
            for (key, value) in [("aim", !finished), ("fishing_finished", finished)] {
                packet.push(1);
                write_utf(&mut packet, key);
                packet.extend([5, u8::from(value)]);
            }
            packet.extend(i32::from(stage == "Idle").to_be_bytes());
            if stage == "Idle" {
                write_utf(&mut packet, "EventFishing");
                write_utf(&mut packet, "");
            }
            packet.extend(if finished { 2i32 } else { 0 }.to_be_bytes());
            let state = PlayerLocomotionState::decode(&packet).unwrap();
            assert!(state.action_animation);
            assert_eq!(state.entering, !finished);
            let x = packet.windows(9).position(|w| w == b"fishing_x").unwrap();
            packet[x + 8] = b'y';
            assert!(PlayerLocomotionState::decode(&packet).is_err());
        }
    }

    #[test]
    fn aim_and_strafe_delegate_carry_the_current_aim_flag_on_enter_and_exit() {
        for (state, aiming, stage) in [(AIM, true, 0), (STRAFE, true, 0), (STRAFE, false, 2)] {
            let mut packet = vec![0; 12];
            packet.extend([0, 7, 1]);
            write_utf(&mut packet, state);
            packet.push(0);
            packet.extend(if state == AIM { 3i32 } else { 2 }.to_be_bytes());
            packet.push(1);
            write_utf(&mut packet, "aim");
            let mut invalid = packet.clone();
            invalid.extend([5, 2]);
            packet.extend([5, u8::from(aiming)]);
            if state == AIM {
                packet.push(1);
                write_utf(&mut packet, "aim_floor");
                packet.extend([5, 0]);
            }
            packet.push(1);
            write_utf(&mut packet, if state == AIM { "aim_floor_distance" } else { "strafe_speed" });
            packet.push(28);
            packet.extend(1.0f32.to_be_bytes());
            packet.extend(0i32.to_be_bytes()); // no events
            packet.extend((stage as i32).to_be_bytes());
            let suffix = packet.len() - invalid.len();
            invalid.extend_from_slice(&packet[packet.len() - suffix..]);
            let decoded = PlayerLocomotionState::decode(&packet).unwrap();
            assert_eq!(decoded.player, 7);
            assert_eq!(decoded.entering, stage == 0);
            assert_eq!(decoded.aiming, Some(aiming));
            if stage == 0 {
                packet.truncate(packet.len() - 8);
                packet.extend(1i32.to_be_bytes());
                write_utf(&mut packet, "Turn180Started");
                write_utf(&mut packet, "");
                packet.extend(0i32.to_be_bytes());
                assert_eq!(PlayerLocomotionState::decode(&packet).unwrap().aiming, Some(true));
                let i = packet.len() - 7;
                packet[i] = b'?';
                assert!(PlayerLocomotionState::decode(&packet).is_err());
            }
            assert!(PlayerLocomotionState::decode(&invalid).is_err());
        }
    }

    #[test]
    fn vertical_climb_rope_top_combines_automatic_and_manual_descent() {
        for (hex, direction, entering) in [
            (concat!(
                "45fe3c504637a99140400000000401001b7a6f6d6269652e61692e7374617465732e436c696d625374",
                "617465000000000201000573706565641c3da3d70a010005636c696d6205000000000200124576656e",
                "74436c696d62446f776e526f70650000000e4576656e74436c696d62446f776e000000000002",
            ), VerticalClimb::Up, false),
            (concat!(
                "45fe3c504637a99140400000000401001f7a6f6d6269652e61692e7374617465732e436c696d62446f",
                "776e5374617465000000000201000573706565641c3da3d70a010005636c696d620501000000020012",
                "4576656e74436c696d62446f776e526f70650000000e4576656e74436c696d62446f776e0000000000",
                "00",
            ), VerticalClimb::Down, true),
        ] {
            let mut packet = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect::<Vec<_>>();
            let state = PlayerLocomotionState::decode(&packet).unwrap();
            assert_eq!(state.vertical_climb, Some(direction));
            assert_eq!(state.entering, entering);
            let second_event = packet.len() - 7;
            packet[second_event] = b'x';
            assert!(PlayerLocomotionState::decode(&packet).is_err());
        }
    }

    #[test]
    fn vertical_climb_transitions_keep_the_stock_parameters_and_position() {
        // The ladder fixture's stock owner sent this position, object and event.
        for (state, direction, ascending, event) in [
            (CLIMB_UP, VerticalClimb::Up, true, "EventClimbLadder"),
            (CLIMB_DOWN, VerticalClimb::Down, false, "EventClimbDownRope"),
        ] {
            let enter_transition = if ascending {
                "EventClimb"
            } else {
                "EventClimbDown"
            };
            let exit_transition = if ascending {
                "EventClimbDown"
            } else {
                "EventClimb"
            };
            for (entering, event) in [
                (true, event),
                (false, ""),
                (true, enter_transition),
                (false, exit_transition),
            ] {
                let position = [8137.5_f32, 11754.5, if ascending { 0.0 } else { 1.0 }];
                let mut packet = Vec::new();
                for coordinate in position {
                    packet.extend(coordinate.to_be_bytes());
                }
                packet.extend(1_i16.to_be_bytes());
                packet.push(1);
                write_utf(&mut packet, state);
                packet.push(0);
                let ladder = ascending && entering;
                packet.extend((2_i32 + i32::from(ladder)).to_be_bytes());
                packet.push(1);
                write_utf(&mut packet, "speed");
                packet.push(28);
                packet.extend(0.08_f32.to_be_bytes());
                packet.push(1);
                write_utf(&mut packet, "climb");
                packet.extend([5, u8::from(entering)]);
                if ladder {
                    packet.push(1);
                    write_utf(&mut packet, "climbingLadder");
                    packet.extend([7, 1]);
                    packet.extend(1_i16.to_be_bytes());
                    packet.extend(8137_i32.to_be_bytes());
                    packet.extend(11754_i32.to_be_bytes());
                    packet.push(0);
                }
                packet.extend(i32::from(!event.is_empty()).to_be_bytes());
                if !event.is_empty() {
                    write_utf(&mut packet, event);
                    write_utf(&mut packet, "");
                }
                packet.extend((if entering { 0_i32 } else { 2 }).to_be_bytes());
                let parsed = PlayerLocomotionState::decode(&packet).unwrap();
                assert_eq!(parsed.vertical_climb, Some(direction));
                assert_eq!(parsed.position, position);
                assert_eq!(parsed.entering, entering);

                packet.pop();
                packet.push(1);
                assert!(PlayerLocomotionState::decode(&packet).is_err());
            }
        }
    }
    #[test]
    fn captured_ladder_reversal_contains_events_on_exit_and_entry() {
        let decode = |hex: &str| -> Vec<u8> {
            hex.as_bytes()
                .chunks_exact(2)
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
                .collect()
        };
        let exit = decode(concat!(
            "45fe4c504637aa653fbfbe80000001001b7a6f6d6269652e61692e7374617465732e436c696d6253",
            "746174650000000003010009646972656374696f6e270000000001000573706565641c3ca3d70a01",
            "0005636c696d62050000000001000e4576656e74436c696d62446f776e000000000002",
        ));
        let enter = decode(concat!(
            "45fe4c504637aa653fbfbe80000001001f7a6f6d6269652e61692e7374617465732e436c696d6244",
            "6f776e5374617465000000000401000573706565641c3da3d70a010005636c696d62050101000964",
            "6972656374696f6e270000000101000e636c696d62696e674c61646465720701000000001fc90000",
            "2dea0100000001000e4576656e74436c696d62446f776e000000000000",
        ));
        let a = PlayerLocomotionState::decode(&exit).unwrap();
        let b = PlayerLocomotionState::decode(&enter).unwrap();
        assert_eq!(
            (a.vertical_climb, a.entering),
            (Some(VerticalClimb::Up), false)
        );
        assert_eq!(
            (b.vertical_climb, b.entering),
            (Some(VerticalClimb::Down), true)
        );
    }
    #[test]
    fn captured_get_up_enter_and_exit_decode() {
        let hex = concat!(
            "45fe50fb4637a8070000000000010100217a6f6d6269652e61692e7374617465732e506c61796572",
            "47657455705374617465000000000301000d69736f5f646972656374696f6e200000000601000566",
            "6f72636505000100066d6f76696e6705000000000000000000",
        );
        let mut bytes: Vec<u8> = hex
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        assert!(PlayerLocomotionState::decode(&bytes).unwrap().entering);
        *bytes.last_mut().unwrap() = 2;
        assert!(!PlayerLocomotionState::decode(&bytes).unwrap().entering);
        let direction = bytes
            .windows(4)
            .position(|window| window == [32, 0, 0, 0])
            .unwrap();
        bytes[direction + 4] = 8;
        assert!(PlayerLocomotionState::decode(&bytes).is_err());
    }

    #[test]
    fn stock_rope_fall_carries_landing_impact_only_on_exit() {
        let decode = |hex: &str| -> Vec<u8> {
            hex.as_bytes()
                .chunks_exact(2)
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
                .collect()
        };
        let enter = decode(concat!(
            "45fe4c504637a9913eb5911100000100237a6f6d6269652e61692e7374617465732e506c61796572",
            "46616c6c696e6753746174650000000001010008636c696d62696e6705000000000000000000",
        ));
        let exit = decode(concat!(
            "45fe4c504637a9bc0000000000000100237a6f6d6269652e61692e7374617465732e506c61796572",
            "46616c6c696e6753746174650000000002010008636c696d62696e67050001000e6c616e64696e67",
            "5f696d706163741c402a19080000000000000002",
        ));
        let a = PlayerLocomotionState::decode(&enter).unwrap();
        let b = PlayerLocomotionState::decode(&exit).unwrap();
        assert!(
            a.entering
                && !a.falling.unwrap().climbing
                && a.falling.unwrap().landing_impact.is_none()
        );
        assert!(!b.entering && !b.falling.unwrap().climbing);
        let mut repeated_entry = exit.clone();
        *repeated_entry.last_mut().unwrap() = 0;
        let repeated = PlayerLocomotionState::decode(&repeated_entry).unwrap();
        assert!(repeated.entering && repeated.falling.unwrap().landing_impact.is_some());
        let mut missing_impact_exit = enter.clone();
        *missing_impact_exit.last_mut().unwrap() = 2;
        assert!(PlayerLocomotionState::decode(&missing_impact_exit).is_err());
        assert!((b.falling.unwrap().landing_impact.unwrap() - 2.6577778).abs() < 0.001);
        let impact = exit
            .windows(4)
            .position(|bytes| bytes == [0x40, 0x2a, 0x19, 0x08])
            .unwrap();
        let mut invalid = exit.clone();
        invalid[impact..impact + 4].copy_from_slice(&f32::NAN.to_be_bytes());
        assert!(PlayerLocomotionState::decode(&invalid).is_err());
        invalid[impact..impact + 4].copy_from_slice(&(-1.0_f32).to_be_bytes());
        assert!(PlayerLocomotionState::decode(&invalid).is_err());
    }
}
